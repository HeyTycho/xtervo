// SPDX-License-Identifier: GPL-3.0-only
//! 终端网格 → RGBA 像素缓冲的软件光栅化。
//!
//! Phase 0 目的：把「Slint + Skia 能否以 60 FPS 承载整屏终端帧」这件事量出来。
//! 现在使用**帧缓冲池**（默认 2 块，观测到渲染端落后 >1 帧时按需扩到 3–4 块）：
//! 池内 `SharedPixelBuffer` 轮流写入，`Image` 只做 refcount clone，不再每帧整屏
//! memcpy。
//!
//! damage 恢复：目标块是「池大小-1 帧前」的内容，缺这些帧的改动。因此每次轮换
//! 只把 **history 里记录的重绘行并集**从上一帧（active）复制过来，再栅格化本帧
//! damage 行；两边始终只差这些行，旧行不会丢也不会花屏。全屏重绘（首帧/resize/
//! 主题/滚动历史）不需要复制，直接把所有行画进目标块，并把“全部行”记进 history。
//! 单行输出/按键因此只 raster + 复制 1–2 行，而不是整屏。
//!
//! 为什么需要扩池：`SharedPixelBuffer` 不暴露 refcount，Slint 持有旧 `Image`
//! 多于池深度时 `make_mut_bytes` 只能整块 CoW（正确但每帧 4K 一帧 ≈ 20 MB 拷贝）。
//! 池在观测到 detach 后按需扩一块，并把学到的持有深度带过 resize；整块 CoW 只剩
//! “发现深度”的那一帧，计入 `buffer_detaches`。

use std::rc::Rc;

use xtervo_core::{flags, CellData, CursorShape, Frame, ImageCrop, Span};

use crate::glyph::{
    is_zero_width_control, placeholder_kind, prefers_color_emoji, ColorGlyph, FontSet, Glyph,
    GlyphCache, PlaceholderKind, Style, ATLAS_W,
};

/// 内联图片的等比缩放：只缩小不放大，返回显示像素宽高。
pub(crate) fn fit_inline_image_size(
    src_w: u32,
    src_h: u32,
    avail_w: f32,
    avail_h: f32,
) -> (f32, f32) {
    if src_w == 0 || src_h == 0 || avail_w <= 1.0 || avail_h <= 1.0 {
        return (src_w as f32, src_h as f32);
    }
    let scale = (avail_w / src_w as f32)
        .min(avail_h / src_h as f32)
        .min(1.0);
    (
        (src_w as f32 * scale).max(1.0),
        (src_h as f32 * scale).max(1.0),
    )
}

/// 一帧内不可变的图片层。显示几何在绘制前固定，避免同一帧不同行因浮点
/// 边界取整不同而产生接缝。
#[derive(Clone)]
struct ImageLayerEntry {
    row: i32,
    col: u16,
    /// Full source dimensions (used to index RGBA).
    width: u32,
    height: u32,
    /// Crop inside the source, in pixels.
    source_x: f32,
    source_y: f32,
    source_w: f32,
    source_h: f32,
    data: std::sync::Arc<[u8]>,
    display_w: f32,
    display_h: f32,
    above_text: bool,
}

impl ImageLayerEntry {
    fn row_span(&self, rows: usize, cell_h: usize) -> Option<(usize, usize)> {
        if cell_h == 0 || !self.display_h.is_finite() {
            return None;
        }
        let top = self.row as f32 * cell_h as f32;
        let bottom = top + self.display_h;
        let first = (top / cell_h as f32).floor() as i32;
        let last = ((bottom - f32::EPSILON) / cell_h as f32).ceil() as i32;
        // 完全在视口上方的图片（负行 + 等比缩放后显示高度不足一行）两个端点
        // 都是负数：必须先判空再 clamp，否则负数转 usize 会得到天文数字并
        // 在 `target[first..end]` panic。prev_images 里残留的旧 placement
        // 正好会走到这里。
        if last <= 0 || first >= rows as i32 {
            return None;
        }
        let first = first.max(0) as usize;
        let last = last.min(rows as i32) as usize;
        (first < last).then_some((first, last))
    }
}

/// 0x00RRGGBB -> 内存序 RGBA(u32, LE) = r | g<<8 | b<<16 | a<<24
#[inline]
fn pack(c: u32) -> u32 {
    let r = c >> 16 & 0xff;
    let g = c >> 8 & 0xff;
    let b = c & 0xff;
    r | g << 8 | b << 16 | 0xff00_0000
}

/// 内存序 RGBA(u32, LE) -> 0x00RRGGBB（忽略 alpha）。
#[inline]
fn unpack(c: u32) -> u32 {
    let r = c & 0xff;
    let g = c >> 8 & 0xff;
    let b = c >> 16 & 0xff;
    r << 16 | g << 8 | b
}

/// 零宽标记里真正需要逐字绘制的那部分。
///
/// 组合音标/变体选择符都是“叠在基字形上”的零宽字符，照原样返回。ZWJ（U+200D）
/// 之后的组件是同一个 grapheme cluster 的后半段（`👨‍👩‍👧` 里的 👩/👧）：渲染层
/// 没有 shaping，逐个叠画只会互相覆盖，还会撑出 2 格宽字符的范围。这里把它们
/// 过滤掉，只留簇的第一个字形；网格宽度由 core 的 cell 写入层保证。
fn visible_marks<'a>(marks: &'a [char]) -> impl Iterator<Item = char> + 'a {
    let mut joined = false;
    marks.iter().copied().filter(move |mark| {
        if *mark == '\u{200D}' {
            joined = true;
            return false;
        }
        if joined {
            joined = false;
            return false;
        }
        true
    })
}

/// 背景不透明度（0.0–1.0）→ 默认背景 alpha（0..=255）。
///
/// 纯函数，便于不启动 GUI 验证。0 = 完全透出背景图，1 = 主题纯色。
/// 非有限值按不透明处理。
pub fn background_alpha(opacity: f32) -> u32 {
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    (opacity * 255.0).round().clamp(0.0, 255.0) as u32
}

/// 终端默认背景像素：**直通（非预乘）RGBA**，主题 RGB 保持不变、只改 alpha。
///
/// `image()` 用 `Image::from_rgba8` 交给 Slint，由 Slint 统一预乘；这里若先预乘
/// 会被重复乘一次（alpha=0.5 时主题底色只剩 25%，整体发黑）。
/// 文字/光标/彩色 cell 背景在绘制时 alpha 恒为 255，因此始终不透明。
#[inline]
fn default_background(theme_bg: u32, opacity: f32) -> u32 {
    (pack(theme_bg) & 0x00ff_ffff) | background_alpha(opacity) << 24
}

/// 只比较 RGB：默认背景带 opacity alpha，而 cell.bg 是不透明的主题色，
/// 不能因为 alpha 不同就把整屏 cell 背景重新填成不透明。
#[inline]
fn same_rgb(a: u32, b: u32) -> bool {
    a & 0x00ff_ffff == b & 0x00ff_ffff
}

/// 轻微 gamma 校正：暗底上的细笔画更实一些（a^(1/1.35)）。
fn gamma_alpha(a: u32) -> u32 {
    use std::sync::OnceLock;
    static LUT: OnceLock<[u8; 256]> = OnceLock::new();
    let lut = LUT.get_or_init(|| {
        let mut lut = [0u8; 256];
        for (i, slot) in lut.iter_mut().enumerate() {
            let x = i as f32 / 255.0;
            *slot = (x.powf(1.0 / 1.35) * 255.0).min(255.0) as u8;
        }
        lut
    });
    lut[(a & 0xff) as usize] as u32
}

#[inline]
fn blend(fg: u32, bg: u32, a: u32) -> u32 {
    let a = gamma_alpha(a);
    if a == 255 {
        return fg;
    }
    let inv = 255 - a;
    let ch = |shift: u32| {
        let f = (fg >> shift) & 0xff;
        let b = (bg >> shift) & 0xff;
        ((f * a + b * inv) / 255) & 0xff
    };
    ch(0) | ch(8) << 8 | ch(16) << 16 | 0xff00_0000
}

/// 彩色 emoji 的直通 alpha 混合。
///
/// 位图 alpha 不是字体 coverage，不能套 `gamma_alpha`（会把彩色图整体压暗/发灰）；
/// 前景色直接取像素 RGB，不再乘终端 fg。结果保持不透明。
#[inline]
fn blend_color(fg: u32, bg: u32) -> u32 {
    let a = fg >> 24 & 0xff;
    if a == 0 {
        return bg;
    }
    if a == 255 {
        return fg;
    }
    let inv = 255 - a;
    let ch = |shift: u32| {
        let f = (fg >> shift) & 0xff;
        let b = (bg >> shift) & 0xff;
        ((f * a + b * inv + 127) / 255) & 0xff
    };
    ch(0) | ch(8) << 8 | ch(16) << 16 | 0xff00_0000
}

/// 帧缓冲池：把「每帧整屏 memcpy 进 Slint Image」降为一次 refcount clone。
///
/// 为什么不止一块：Slint 的 `Image` 持有 `SharedPixelBuffer` 的引用，UI 还在显示
/// 某一帧时不能原地改那块内存。默认 2 块（与旧双缓冲行为一致）：本帧写 A 时
/// `Image` 持有 B，轮换到 B 时 A 已被下一次属性赋值释放，`make_mut_bytes` 原地
/// 写，不产生整块 CoW。
///
/// 但这不是保证：渲染线程/合成器可能落后不止一帧（GPU 后端把上传排到下一轮、
/// Skia 线程化栅格化），此时轮换到的块仍被持有，`make_mut` 只能整块 CoW ——
/// 内容正确，但 4K 一帧就是 20 MB 的额外拷贝。`SharedPixelBuffer` 不暴露
/// refcount，无法在写之前判定共享；因此在**观测到 detach 之后**按需扩池
/// （[`FrameBuffers::maybe_grow`]），把「渲染端落后 k 帧」变成「池里有 k+1 块」，
/// 之后每帧只按 damage 行做局部提交。池上限 [`POOL_CAP`]（默认 2 块的 2 倍），
/// 超过上限的持有深度仍然正确，只是退回整块 CoW 并计数暴露。
///
/// 池内各块的内容只差**最近 `池大小-1` 帧重绘过的行**：`history` 按帧保存这些
/// 行集合，轮换到旧块时把集合里的行从 active 复制过去（本帧要重绘的行跳过），
/// 再画本帧 damage。复制多了只会多写一遍最新内容（永远正确），复制少了才会
/// 留残影，所以这里宁可保守。
struct FrameBuffers {
    buffers: Vec<slint::SharedPixelBuffer<slint::Rgba8Pixel>>,
    /// 最近写入的那块（= `order.back()`）。
    active: usize,
    /// 写入顺序：front 是最久没写过的块（本帧目标），back 是 active。
    order: std::collections::VecDeque<usize>,
    /// 最近 `buffers.len()-1` 帧实际重绘过的行（front 最旧），与 [`Self::order`]
    /// 一一对应：轮换到某块时要同步的正是这些集合的并集。
    history: std::collections::VecDeque<Vec<usize>>,
    /// 复用的行标记，用来求 history 各集合的并集（避免每帧分配 HashSet）。
    sync_mark: Vec<u32>,
    sync_gen: u32,
    /// 最近一次 `make_mut_bytes` 是否发生了 detach（仍被共享）。
    detached: bool,
    /// 本帧观测到 detach：下一帧按需扩池。
    grow_pending: bool,
    /// 扩池次数（profile/测试用）。
    growths: u32,
}

/// 池上限：4 块。按 3000x1800 的窗口算，多出来的两块是 ~43 MB 上限；
/// 只有真的观测到渲染端落后 >2 帧才会走到这里，默认仍是 2 块。
const POOL_CAP: usize = 4;

impl FrameBuffers {
    /// 只分配、不填充：首帧/换尺寸后 `draw()` 会整屏重绘，空白像素会被完整覆盖。
    /// 这样 resize 时省掉整屏 `fill` 的写带宽。
    ///
    /// `pool_len` 至少 2；`Renderer` 会把「学到的持有深度+1」带过 resize，
    /// 这样改窗口大小之后不用重新爬坡（否则每次 resize 都会付一次整块 CoW）。
    fn new(width: usize, height: usize, pool_len: usize) -> Self {
        let pool_len = pool_len.clamp(2, POOL_CAP);
        let mut buffers = Vec::with_capacity(pool_len);
        for _ in 0..pool_len {
            buffers.push(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(
                width as u32,
                height as u32,
            ));
        }
        // 首帧整屏重绘，写哪块都行：front 当目标、back 当 active。
        let order: std::collections::VecDeque<usize> =
            (1..pool_len).rev().chain(std::iter::once(0)).collect();
        let mut history = std::collections::VecDeque::with_capacity(pool_len - 1);
        for _ in 0..pool_len - 1 {
            history.push_back(Vec::new());
        }
        Self {
            buffers,
            active: 0,
            order,
            history,
            sync_mark: Vec::new(),
            sync_gen: 0,
            detached: false,
            grow_pending: false,
            growths: 0,
        }
    }

    fn len(&self) -> usize {
        self.buffers.len()
    }

    fn growths(&self) -> u32 {
        self.growths
    }

    fn fill_all(&mut self, color: u32) {
        for buffer in &mut self.buffers {
            let pixels: &mut [u32] = bytemuck::cast_slice_mut(buffer.make_mut_bytes());
            pixels.fill(color);
        }
    }

    fn pixels(&self) -> &[u32] {
        bytemuck::cast_slice(self.buffers[self.active].as_bytes())
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        let before = self.buffers[self.active].as_bytes().as_ptr();
        let bytes = self.buffers[self.active].make_mut_bytes();
        // 一帧里 fill_row/fill_rect/blit 会多次调用；只要有一次 detach 就要
        // 保留这个事实，供 profile 判断池大小是否还够。
        self.detached |= bytes.as_ptr() != before;
        bytemuck::cast_slice_mut(bytes)
    }

    /// 观测到 detach 后扩一块：新块内容 = active（最新一帧），插到 order 最前
    /// 当下一帧目标，history 前面补空集合保持「长度 = 块数-1」。
    ///
    /// 空集合意味着「新块已经和 active 一样，无需同步行」，之后每帧照常记录
    /// 并轮换，不变式自然恢复。返回是否扩了池。
    fn maybe_grow(&mut self) -> bool {
        if !self.grow_pending {
            return false;
        }
        self.grow_pending = false;
        if self.buffers.len() >= POOL_CAP {
            return false;
        }
        let (w, h) = (
            self.buffers[self.active].width(),
            self.buffers[self.active].height(),
        );
        let mut fresh = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
        // 独享的新块：这次拷贝是扩池的一次性成本，换掉之后每帧的整块 CoW。
        fresh
            .make_mut_bytes()
            .copy_from_slice(self.buffers[self.active].as_bytes());
        self.buffers.push(fresh);
        let idx = self.buffers.len() - 1;
        self.order.push_front(idx);
        self.history.push_front(Vec::new());
        debug_assert_eq!(self.history.len() + 1, self.buffers.len());
        self.growths += 1;
        true
    }

    /// 选本帧写入目标：最久没写过的块（order.front），写完变成 active。
    /// 返回上一帧的 active 下标（同步行的来源）。
    fn rotate(&mut self) -> usize {
        let prev = self.active;
        let target = self
            .order
            .pop_front()
            .expect("frame buffer pool is never empty");
        self.order.push_back(target);
        self.active = target;
        prev
    }

    /// 把 `src`（上一帧 active）里**需要同步**的行复制到本帧目标。
    ///
    /// 需要同步的行 = `history` 各集合的并集（最多 `池大小-1` 帧的改动，去重后
    /// 恰好等于真正过期的行）。本帧已标记为脏的行会被 `draw_row` 完整覆盖，跳过。
    /// 返回实际复制的行数（profile/测试用）。
    fn copy_rows_from(&mut self, src: usize, cell_h: usize, dirty_flags: &[bool]) -> u32 {
        let dst = self.active;
        let rows = self.buffers[dst].height() as usize / cell_h.max(1);
        if src == dst || cell_h == 0 || self.history.is_empty() {
            return 0;
        }
        let n = rows;
        // 求并集：sync_mark 用代数比，避免每帧清零。
        self.sync_gen = self.sync_gen.wrapping_add(1);
        if self.sync_gen == 0 {
            self.sync_mark.iter_mut().for_each(|m| *m = 0);
            self.sync_gen = 1;
        }
        if self.sync_mark.len() < n {
            self.sync_mark.resize(n, 0);
        }
        let gen = self.sync_gen;
        for set in &self.history {
            for &row in set {
                if row < n {
                    self.sync_mark[row] = gen;
                }
            }
        }
        let width = self.buffers[dst].width() as usize;
        let row_bytes = width * 4 * cell_h;
        let (src_bytes, dst_bytes) = {
            let (src_buf, dst_buf) = if src < dst {
                let (lo, hi) = self.buffers.split_at_mut(dst);
                (&lo[src], &mut hi[0])
            } else {
                let (lo, hi) = self.buffers.split_at_mut(src);
                (&hi[0], &mut lo[dst])
            };
            let src_bytes = src_buf.as_bytes();
            let before = dst_buf.as_bytes().as_ptr();
            let dst_bytes = dst_buf.make_mut_bytes();
            self.detached |= dst_bytes.as_ptr() != before;
            (src_bytes, dst_bytes)
        };
        let mut copied = 0;
        for row in 0..n {
            if dirty_flags.get(row).copied().unwrap_or(false) {
                continue;
            }
            if self.sync_mark.get(row).copied().unwrap_or(0) != gen {
                continue;
            }
            let start = row * row_bytes;
            let end = start + row_bytes;
            if end > src_bytes.len() || end > dst_bytes.len() {
                continue;
            }
            dst_bytes[start..end].copy_from_slice(&src_bytes[start..end]);
            copied += 1;
        }
        copied
    }

    /// 整屏重绘后重置历史：本帧所有行都是新的，其它块相对 active 缺的正是
    /// 「全部行」，每个历史槽都记成全部行（多复制是安全侧）。槽位复用，滚动
    /// 历史这种连续整屏的负载不会每帧分配。
    fn history_after_full(&mut self, rows: usize) {
        let keep = self.buffers.len().saturating_sub(1);
        while self.history.len() > keep {
            self.history.pop_back();
        }
        while self.history.len() < keep {
            self.history.push_back(Vec::new());
        }
        for slot in &mut self.history {
            slot.clear();
            slot.extend(0..rows);
        }
        debug_assert_eq!(self.history.len() + 1, self.buffers.len());
    }

    /// 记录本帧重绘过的行，保持 `history.len() == buffers.len()-1`。
    ///
    /// 出一帧删一帧：溢出时弹出最旧的集合并**复用它**当新槽，稳态下每帧
    /// 零分配（soak 门禁里 RSS 必须持平）。
    fn record_changed_rows(&mut self, rows: &[usize]) {
        let mut slot = if self.history.len() >= self.buffers.len().saturating_sub(1) {
            self.history.pop_front().unwrap_or_default()
        } else {
            Vec::new()
        };
        slot.clear();
        slot.extend_from_slice(rows);
        self.history.push_back(slot);
        debug_assert_eq!(self.history.len() + 1, self.buffers.len());
    }

    fn image(&self) -> slint::Image {
        // Agent C 的 MinimalSoftwareWindow + SwappedBuffers 测试证明 Slint
        // 能正确重新栅格化原地更新的 SharedPixelBuffer；不需要每帧整屏 copy。
        slint::Image::from_rgba8(self.buffers[self.active].clone())
    }
}

/// 光标在 pane 内的像素几何（overlay 与测试共用）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct CursorRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    shape: CursorShape,
}

/// 光标 overlay：光标格大小的小图 + 在 pane 内的像素坐标。
///
/// 终端帧本身不画光标；Slint 把这张图叠在 `pane.image` 之上。闪烁只需切换
/// `cursor-visible`，不需要重绘/重新上传整屏终端帧。
#[derive(Clone, Debug)]
pub struct CursorOverlay {
    pub image: slint::Image,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// One glyph belonging to a shaped ligature group on the CPU path.
#[derive(Clone, Copy, Debug)]
struct PlannedGlyph {
    glyph_id: u16,
    /// Horizontal offset from the group's first cell, in pixels.
    x: f32,
}

/// What CPU shaping decided for one cell. Mirrors Slice A's `CellShape`.
#[derive(Clone, Debug)]
enum CellShape {
    /// Draw the shaped cluster starting at this cell, clipped to `span_cells`.
    Start {
        glyphs: Vec<PlannedGlyph>,
        span_cells: u16,
    },
    /// A preceding multi-cell cluster covers this cell's glyph. Backgrounds,
    /// selection, underline and strikeout are still drawn.
    Covered,
}

/// Resolves cell colors with the exact same order as `draw_row` / the scene
/// builder: inverse, then selection swap, then search highlight override.
fn resolved_cell_colors(cell: &CellData, selected: bool, searched: bool) -> (u32, u32) {
    let mut fg = pack(cell.fg);
    let mut bg = pack(cell.bg);
    if cell.has(flags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }
    if selected {
        std::mem::swap(&mut fg, &mut bg);
    }
    if searched {
        bg = pack(0xf9e2af);
        fg = pack(0x11111b);
    }
    (fg, bg)
}

/// A cell can participate in CPU shaping only when it is exactly one
/// printable, non-space ASCII character in a normal one-column cell, is covered
/// by the primary face for its style, and has no combining/zero-width marks.
/// This mirrors Slice A's `shape_candidate`; wide/CJK/combining/fallback/emoji
/// cells keep the established per-character path.
fn row_shape_candidate(
    fonts: &FontSet,
    frame: &Frame,
    row: usize,
    col: usize,
    sel: Option<Span>,
    search: Option<Span>,
) -> Option<(char, Style, u32)> {
    let cell = frame.cell(row, col);
    if cell.has(flags::WIDE_CHAR) || cell.has(flags::WIDE_CHAR_SPACER) || cell.has(flags::HIDDEN) {
        return None;
    }
    if frame.has_zerowidth() && !frame.zerowidth_at(row, col).is_empty() {
        return None;
    }
    let ch = cell.char();
    if !('!'..='~').contains(&ch) {
        return None;
    }
    let style = Renderer::style_of(cell);
    if !fonts.face(style).has_glyph(ch) {
        return None;
    }
    let (r16, c16) = (row as u16, col as u16);
    let selected = sel.is_some_and(|span| span.contains(r16, c16));
    let searched = search.is_some_and(|span| span.contains(r16, c16));
    let (fg, _bg) = resolved_cell_colors(cell, selected, searched);
    Some((ch, style, fg))
}

/// Groups contiguous same-row ASCII cells by style + resolved foreground,
/// shapes each run once, and maps clusters back to source cells.
///
/// This is intentionally the same algorithm as Slice A's `build_shape_plans`
/// (`crates/render-wgpu/src/text.rs`): non-substituted clusters keep the
/// per-character path, conventional multi-cell ligatures become one `Start`
/// over their cluster span, and contextual (`calt`) substitutions group
/// contiguous changed cells into one clipped span. Covered cells suppress
/// their own glyph while backgrounds/selection/underline geometry stay.
fn build_row_shape_plans(
    fonts: &FontSet,
    glyphs: &mut GlyphCache,
    cell_w: usize,
    font_size_px: u16,
    frame: &Frame,
    row: usize,
    cols: usize,
    sel: Option<Span>,
    search: Option<Span>,
) -> Vec<Option<CellShape>> {
    let mut plans: Vec<Option<CellShape>> = vec![None; cols];
    let mut col = 0usize;
    while col < cols {
        let Some((first_ch, style, foreground)) =
            row_shape_candidate(fonts, frame, row, col, sel, search)
        else {
            col += 1;
            continue;
        };

        let run_start = col;
        let mut text = String::new();
        text.push(first_ch);
        let mut end = col + 1;
        while end < cols {
            let Some((ch, next_style, next_foreground)) =
                row_shape_candidate(fonts, frame, row, end, sel, search)
            else {
                break;
            };
            if next_style != style || next_foreground != foreground {
                break;
            }
            text.push(ch);
            end += 1;
        }
        col = end;
        let run_cells = end - run_start;
        if run_cells < 2 {
            continue;
        }

        let Some(run) = glyphs.shape_run(fonts, &text, font_size_px, style) else {
            continue;
        };
        let cw = cell_w as f32;

        struct ShapedCell {
            glyphs: Vec<PlannedGlyph>,
            changed: bool,
        }

        let mut shaped_cells: Vec<Option<ShapedCell>> = (0..run_cells).map(|_| None).collect();
        let mut merged: Vec<(usize, usize, Vec<PlannedGlyph>)> = Vec::new();

        for cluster in &run.clusters {
            let start = cluster.source_start as usize;
            let stop = cluster.source_end as usize;
            if stop <= start || stop > run_cells {
                continue;
            }
            let span = stop - start;
            if span >= 2 {
                if let Some(glyph) = cluster.ligature() {
                    let expected_advance = span as f32 * cw;
                    if start + span <= run_cells && (glyph.advance - expected_advance).abs() <= 2.0
                    {
                        if glyph.x.is_finite() {
                            merged.push((
                                start,
                                span,
                                vec![PlannedGlyph {
                                    glyph_id: glyph.id,
                                    x: glyph.x,
                                }],
                            ));
                        }
                    }
                }
            } else {
                let ch = text.as_bytes()[start] as char;
                let nominal = fonts.face(style).lookup_glyph_index(ch);
                let changed = cluster.glyphs.len() == 1 && cluster.glyphs[0].id != nominal;
                let glyphs = cluster
                    .glyphs
                    .iter()
                    .map(|glyph| PlannedGlyph {
                        glyph_id: glyph.id,
                        x: glyph.x,
                    })
                    .collect();
                shaped_cells[start] = Some(ShapedCell { glyphs, changed });
            }
        }

        for (start, span, glyphs) in merged {
            let range = run_start + start..run_start + start + span;
            if range.end <= plans.len() && range.clone().all(|cell| plans[cell].is_none()) {
                plans[run_start + start] = Some(CellShape::Start {
                    glyphs,
                    span_cells: span as u16,
                });
                for covered in 1..span {
                    plans[run_start + start + covered] = Some(CellShape::Covered);
                }
            }
        }

        // Contextual substitutions (JetBrains Mono `=>`/`!=`): HarfBuzz emits
        // one cluster per source character; the leading character becomes an
        // empty glyph and the last becomes a ligature glyph with negative
        // bearing. Group contiguous changed cells into one clipped span.
        let mut cell = 0usize;
        while cell < run_cells {
            let changed = shaped_cells[cell].as_ref().is_some_and(|info| info.changed);
            if !changed || plans[run_start + cell].is_some() {
                cell += 1;
                continue;
            }
            let group_start = cell;
            let mut group_end = cell + 1;
            while group_end < run_cells
                && plans[run_start + group_end].is_none()
                && shaped_cells[group_end]
                    .as_ref()
                    .is_some_and(|info| info.changed)
            {
                group_end += 1;
            }
            let span = group_end - group_start;
            if span < 2 {
                cell += 1;
                continue;
            }
            let mut glyphs = Vec::new();
            for (offset, info) in shaped_cells[group_start..group_end].iter().enumerate() {
                let Some(info) = info else {
                    continue;
                };
                let base = offset as f32 * cw;
                for glyph in &info.glyphs {
                    glyphs.push(PlannedGlyph {
                        glyph_id: glyph.glyph_id,
                        x: base + glyph.x,
                    });
                }
            }
            plans[run_start + group_start] = Some(CellShape::Start {
                glyphs,
                span_cells: span as u16,
            });
            for covered in 1..span {
                plans[run_start + group_start + covered] = Some(CellShape::Covered);
            }
            cell = group_end;
        }
    }
    plans
}

pub struct Renderer {
    pub cols: usize,
    pub rows: usize,
    pub cell_w: usize,
    pub cell_h: usize,
    pub width: usize,
    pub height: usize,
    buffer: FrameBuffers,
    fonts: Rc<FontSet>,
    glyphs: GlyphCache,
    default_bg: u32,
    /// 主题原始背景（不透明），用于判断 cell 是否使用默认背景。
    theme_bg: u32,
    /// 当前终端背景不透明度（0.0–1.0），只影响默认背景像素 alpha。
    opacity: f32,
    /// 主题光标色（0x00RRGGBB packed）；用户覆盖见 `cursor_color_override`。
    cursor_color: u32,
    /// 用户配置的光标形状（覆盖 VTE 的 DECSCUSR；frame 显式 Hidden 仍隐藏）。
    cursor_shape: CursorShape,
    /// 用户配置的光标颜色；None = 主题光标色。
    cursor_color_override: Option<u32>,
    /// 用户配置的光标下文字颜色；None = 主题背景色。
    cursor_text_color_override: Option<u32>,
    /// 帧内光标闪烁相位（`draw` 用；app 的光标 overlay 由 UI timer 控制）。
    cursor_blink_on: bool,
    force_full: bool,
    /// 上一帧已经烘焙进帧缓冲的光标格（`draw` 兼容路径）；app 用 overlay 时为 None。
    drawn_cursor: Option<(u16, u16)>,
    last_selection: Option<Span>,
    last_search: Option<Span>,
    /// 本帧逐行脏标记（复用，避免每帧分配）。
    dirty_flags: Vec<bool>,
    /// 本帧实际重绘的行（升序）。
    dirty_rows: Vec<usize>,
    /// 帧缓冲池大小（2 = 旧双缓冲；观测到渲染端落后 >1 帧后按需扩到 3/4）。
    pub buffer_pool_len: usize,
    /// 观测到的「渲染端持有多深的旧帧」（1 = 只持有上一帧）。resize 重新分配
    /// 池时沿用这个深度，避免每次改窗口大小都重新爬坡付整块 CoW。
    hold_depth: usize,
    /// 上一帧参与合成（含透明像素）的内联图片。
    prev_images: Vec<ImageLayerEntry>,
    /// Opt-in primary-face ASCII run shaping (Slice B). Defaults to `false`
    /// so the disabled path stays byte-identical to the per-character CPU
    /// renderer; app opts in via `XTERVO_CPU_LIGATURES=1`.
    ligatures: bool,
    /// 统计
    pub last_draw_cells: u32,
    pub last_draw_rows: u32,
    /// 最近一帧 CPU shaping 产生的连字组数 / 被覆盖抑制的 cell 数。
    pub last_ligature_groups: u32,
    pub last_suppressed_cells: u32,
    /// 本次 draw 是否走了整屏路径（不是 frame.full，而是渲染器的最终判定）。
    pub last_draw_full: bool,
    /// 轮换时从旧 buffer 复制过来的行数。
    pub last_copied_rows: u32,
    pub full_redraws: u64,
    /// 池扩容次数（观测到渲染端持有 >1 帧后触发）。
    pub buffer_growths: u32,
    /// 写入时仍被共享、被迫整块 CoW 的帧数（应为 0；扩到上限仍不足才 >0）。
    pub buffer_detaches: u64,
    /// 最近一次 `draw`/`image` 的耗时（毫秒，仅用于 XTERVO_RENDER_PROFILE 日志）。
    pub last_draw_us: f64,
    pub last_image_us: f64,
    /// 最近一次写帧缓冲时是否因为仍被 Slint 共享而 detach（profile 用）。
    pub last_buffer_detached: bool,
}

impl Renderer {
    pub fn new(
        fonts: Rc<FontSet>,
        cols: usize,
        rows: usize,
        theme_bg: u32,
        cursor_color: u32,
        opacity: f32,
    ) -> Self {
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let width = cols * cell_w;
        let height = rows * cell_h;
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let default_bg = default_background(theme_bg, opacity);
        Self {
            cols,
            rows,
            cell_w,
            cell_h,
            width,
            height,
            buffer: FrameBuffers::new(width, height, 2),
            fonts,
            glyphs: GlyphCache::default(),
            default_bg,
            theme_bg: pack(theme_bg),
            opacity,
            cursor_color: pack(cursor_color),
            cursor_shape: CursorShape::Block,
            cursor_color_override: None,
            cursor_text_color_override: None,
            cursor_blink_on: true,
            force_full: true,
            drawn_cursor: None,
            last_selection: None,
            last_search: None,
            dirty_flags: vec![false; rows],
            dirty_rows: Vec::with_capacity(rows),
            prev_images: Vec::new(),
            ligatures: false,
            last_draw_cells: 0,
            last_draw_rows: 0,
            last_ligature_groups: 0,
            last_suppressed_cells: 0,
            last_draw_full: false,
            last_copied_rows: 0,
            full_redraws: 0,
            buffer_pool_len: 2,
            hold_depth: 1,
            buffer_growths: 0,
            buffer_detaches: 0,
            last_draw_us: 0.0,
            last_image_us: 0.0,
            last_buffer_detached: false,
        }
    }

    /// Opts into CPU primary-face ASCII run shaping (Slice B). Default is off;
    /// enabling after construction never happens in production because the app
    /// decides the switch before the renderer is created.
    #[must_use]
    pub fn with_ligatures(mut self, ligatures: bool) -> Self {
        self.ligatures = ligatures;
        self
    }

    /// Whether CPU primary-face shaping/ligatures are enabled.
    #[allow(dead_code)]
    pub fn ligatures_enabled(&self) -> bool {
        self.ligatures
    }

    /// 切换主题：更新默认背景与光标色，下一帧整屏重绘。
    pub fn set_theme(&mut self, theme_bg: u32, cursor_color: u32) {
        self.theme_bg = pack(theme_bg);
        self.default_bg = default_background(theme_bg, self.opacity);
        self.cursor_color = pack(cursor_color);
        self.buffer.fill_all(self.default_bg);
        self.force_full = true;
        self.drawn_cursor = None;
        self.last_selection = None;
        self.last_search = None;
    }

    /// 调整终端默认背景 alpha；文字/光标/cell 彩色背景保持不透明。
    pub fn set_opacity(&mut self, opacity: f32) {
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.opacity = opacity;
        self.default_bg = default_background(unpack(self.theme_bg), opacity);
        self.buffer.fill_all(self.default_bg);
        self.force_full = true;
        self.drawn_cursor = None;
        self.last_selection = None;
        self.last_search = None;
    }

    /// 下发光标外观（形状/颜色/文字颜色）。返回是否发生变化；颜色为
    /// 0x00RRGGBB，None = 跟随主题。
    pub fn set_cursor_style(
        &mut self,
        shape: CursorShape,
        color: Option<u32>,
        text_color: Option<u32>,
    ) -> bool {
        let color = color.map(pack);
        let text_color = text_color.map(pack);
        let changed = self.cursor_shape != shape
            || self.cursor_color_override != color
            || self.cursor_text_color_override != text_color;
        self.cursor_shape = shape;
        self.cursor_color_override = color;
        self.cursor_text_color_override = text_color;
        changed
    }

    /// 帧内光标闪烁相位。app 使用独立 overlay 时不需要调用；保留给
    /// `draw`/单测验证“闪烁 off 不画光标”。
    #[allow(dead_code)]
    pub fn set_cursor_blink_phase(&mut self, on: bool) {
        self.cursor_blink_on = on;
    }

    /// 实际绘制用的光标形状：frame 显式 Hidden（或不可见）时返回 None。
    ///
    /// 应用通过 DECSCUSR 请求的 underline/beam/hollow 优先（vim 等 TUI 会切
    /// 插入模式光标）；frame 的 Block 无法区分“默认”和“显式 block”，此时用
    /// 用户配置的 `cursor_shape`。
    fn effective_cursor_shape(&self, frame: &Frame) -> Option<CursorShape> {
        if !frame.cursor.visible {
            return None;
        }
        match frame.cursor.shape {
            CursorShape::Hidden => None,
            CursorShape::Block => Some(self.cursor_shape),
            shape => Some(shape),
        }
    }

    #[inline]
    fn cursor_fg(&self) -> u32 {
        self.cursor_color_override.unwrap_or(self.cursor_color)
    }

    #[inline]
    fn cursor_text(&self) -> u32 {
        // 块状光标下的字符用不透明主题背景反色，不能复用可能带 opacity alpha 的
        // default_bg，否则文字会跟着背景一起半透明。
        self.cursor_text_color_override.unwrap_or(self.theme_bg)
    }

    #[allow(dead_code)]
    pub fn font_path(&self) -> &str {
        &self.fonts.font_path
    }

    #[allow(dead_code)]
    pub fn glyph_count(&self) -> usize {
        self.glyphs.cached_count()
    }

    #[allow(dead_code)]
    pub fn metrics(&self) -> (usize, usize) {
        (self.cell_w, self.cell_h)
    }

    /// CPU `FontSet` 的四个 face 路径（GPU-native atlas 复用同一组文件）。
    pub fn font_paths(&self) -> [&str; 4] {
        [
            self.fonts.font_paths[0].as_str(),
            self.fonts.font_paths[1].as_str(),
            self.fonts.font_paths[2].as_str(),
            self.fonts.font_paths[3].as_str(),
        ]
    }

    /// 字号（px），GPU atlas 用同一栅格化尺寸。
    pub fn font_size(&self) -> f32 {
        self.fonts.size
    }

    /// 行顶到基线的像素距离。
    pub fn baseline(&self) -> i32 {
        self.fonts.baseline
    }

    /// 主题背景（不透明 `0x00RRGGBB`）：GPU Scene 的 clear + default cell bg。
    pub fn theme_bg_rgb(&self) -> u32 {
        unpack(self.theme_bg)
    }

    /// 当前终端默认背景像素的 alpha（0..=255）；GPU-native 以直通 RGBA
    /// 传到 Scene clear，默认背景像素使用该 alpha，其余像素保持 255。
    pub fn default_bg_alpha(&self) -> u8 {
        (self.default_bg >> 24) as u8
    }

    /// GPU-native 失败/切回 CPU 时强制下一帧整屏重绘。
    ///
    /// GPU 渲染期间没有维护 `dirty_flags`/双缓冲历史，回退首帧必须整屏，
    /// 否则会沿用旧 framebuffer 的残影。
    pub fn force_full_redraw(&mut self) {
        self.force_full = true;
        self.dirty_rows.clear();
        self.last_selection = None;
        self.last_search = None;
    }

    /// 当前可显示帧的像素（测试/诊断用；返回刚绘制的那块缓冲）。
    #[allow(dead_code)]
    pub fn pixels(&self) -> &[u32] {
        self.buffer.pixels()
    }

    /// 本帧实际重绘的行（升序）。整屏重绘时 `last_draw_full=true`，调用方应忽略
    /// 这个列表并上传整帧；GPU 纹理上传只按这里做行级更新。
    pub fn dirty_rows(&self) -> &[usize] {
        &self.dirty_rows
    }

    pub fn resize_grid(&mut self, cols: usize, rows: usize) {
        self.cols = cols;
        self.rows = rows;
        self.width = cols * self.cell_w;
        self.height = rows * self.cell_h;
        // 学到了持有深度就按深度+1 分配：resize 之后不用重新爬坡。
        self.buffer =
            FrameBuffers::new(self.width, self.height, (self.hold_depth + 1).min(POOL_CAP));
        self.buffer_pool_len = self.buffer.len();
        self.force_full = true;
        self.drawn_cursor = None;
        self.dirty_flags.clear();
        self.dirty_flags.resize(rows, false);
        self.last_selection = None;
        self.last_search = None;
    }

    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: u32) {
        let width = self.width;
        let height = self.height;
        Self::fill_rect_buf(self.buffer.pixels_mut(), width, height, x, y, w, h, color);
    }

    /// 在任意 RGBA 像素缓冲上填矩形；`fill_rect` 与光标 overlay 共用。
    fn fill_rect_buf(
        pixels: &mut [u32],
        width: usize,
        height: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        color: u32,
    ) {
        if w == 0 || h == 0 || x >= width || y >= height {
            return;
        }
        let w = w.min(width - x);
        for row in y..(y + h).min(height) {
            let start = row * width + x;
            pixels[start..start + w].fill(color);
        }
    }

    fn fill_row(&mut self, row: usize) {
        let width = self.width;
        let bg = self.default_bg;
        let start = row * self.cell_h * width;
        let end = start + self.cell_h * width;
        let pixels = self.buffer.pixels_mut();
        pixels[start..end].fill(bg);
    }

    /// 把一个已定位的字形位图混合进帧缓冲；横向严格裁剪到 `[clip_x0, clip_x1)`。
    ///
    /// 裁剪是“渲染不撑破网格”的最后一道保险：即使字体步进异常、或网格把 emoji
    /// 标成 1 格，字形也只会出现在自己的单元格里。
    #[allow(clippy::too_many_arguments)]
    fn blit_bitmap(
        &mut self,
        gx: i32,
        gy: i32,
        g: Glyph,
        color: u32,
        clip_x0: i32,
        clip_x1: i32,
        clip_y0: i32,
        clip_y1: i32,
    ) {
        let width = self.width;
        let height = self.height;
        let atlas = self.glyphs.atlas();
        let pixels = self.buffer.pixels_mut();
        Self::blit_bitmap_buf(
            pixels, width, height, atlas, gx, gy, g, color, clip_x0, clip_x1, clip_y0, clip_y1,
        );
    }

    /// 把字形位图混合进任意缓冲；`blit_bitmap` 与光标 overlay 共用。
    #[allow(clippy::too_many_arguments)]
    fn blit_bitmap_buf(
        pixels: &mut [u32],
        width: usize,
        height: usize,
        atlas: &[u8],
        gx: i32,
        gy: i32,
        g: Glyph,
        color: u32,
        clip_x0: i32,
        clip_x1: i32,
        clip_y0: i32,
        clip_y1: i32,
    ) {
        if gx >= width as i32 || gy >= height as i32 {
            return;
        }
        let (w, h) = (g.w as usize, g.h as usize);
        for row in 0..h {
            let dy = gy + row as i32;
            // 纵向也严格裁剪到本行：部分字体的重音/上半块会向相邻行伸出 1px，
            // 局部重绘不覆盖邻行时会在那里留下上一帧的混合像素（残影）。
            if dy < clip_y0 || dy >= clip_y1 || dy < 0 || dy >= height as i32 {
                continue;
            }
            let drow = dy as usize * width;
            let arow = (g.y as usize + row) * ATLAS_W + g.x as usize;
            for col in 0..w {
                let dx = gx + col as i32;
                if dx < clip_x0 || dx >= clip_x1 || dx < 0 || dx >= width as i32 {
                    continue;
                }
                let a = atlas[arow + col] as u32;
                if a == 0 {
                    continue;
                }
                let idx = drow + dx as usize;
                pixels[idx] = blend(color, pixels[idx], a);
            }
        }
    }

    /// 把彩色 emoji 位图混合进帧缓冲；横向裁剪到该字符占的 `span` 格，纵向裁剪
    /// 到本行，保证异常尺寸/损坏字体也不会画穿网格。
    fn blit_color(&mut self, x0: usize, y0: usize, g: &ColorGlyph, span: usize) {
        let (width, height) = (self.width, self.height);
        Self::blit_color_buf(
            self.buffer.pixels_mut(),
            width,
            height,
            x0,
            y0,
            g,
            span,
            self.cell_w,
            self.cell_h,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_color_buf(
        pixels: &mut [u32],
        width: usize,
        height: usize,
        x0: usize,
        y0: usize,
        g: &ColorGlyph,
        span: usize,
        cell_w: usize,
        cell_h: usize,
    ) {
        let clip_x0 = x0 as i32;
        let clip_x1 = x0.saturating_add(span.max(1) * cell_w) as i32;
        let clip_y0 = y0 as i32;
        let clip_y1 = y0.saturating_add(cell_h) as i32;
        let gx = x0 as i32 + g.x_off as i32;
        let gy = y0 as i32 + g.y_off as i32;
        let (gw, gh) = (g.w as usize, g.h as usize);
        let src = g.pixels();
        if src.len() < gw * gh {
            return;
        }
        for row in 0..gh {
            let dy = gy + row as i32;
            if dy < clip_y0 || dy >= clip_y1 || dy < 0 || dy >= height as i32 {
                continue;
            }
            let drow = dy as usize * width;
            for col in 0..gw {
                let dx = gx + col as i32;
                if dx < clip_x0 || dx >= clip_x1 || dx < 0 || dx >= width as i32 {
                    continue;
                }
                let px = src[row * gw + col];
                if px >> 24 == 0 {
                    continue;
                }
                let idx = drow + dx as usize;
                pixels[idx] = blend_color(px, pixels[idx]);
            }
        }
    }

    /// `span` = 占用的 cell 数（CJK 宽字符为 2）；字形在 span 内居中。
    ///
    /// 返回字形墨迹的水平中心，供组合音标对齐；完全画不出来（缺字/只有位图
    /// 无轮廓的字体）时返回 `None`，调用方决定是否画占位框。
    fn blit(
        &mut self,
        x: i32,
        baseline: i32,
        ch: char,
        style: Style,
        color: u32,
        span: usize,
    ) -> Option<i32> {
        let g = self.glyphs.get(&self.fonts, ch, style, span)?;
        let total = (span * self.cell_w) as i32;
        let pad = ((total - g.advance as i32) / 2).max(0);
        let gx = x + pad + g.left as i32;
        let gy = baseline + g.top as i32;
        let row_top = baseline - self.fonts.baseline;
        self.blit_bitmap(
            gx,
            gy,
            g,
            color,
            x,
            x + total,
            row_top,
            row_top + self.cell_h as i32,
        );
        Some(gx + g.w as i32 / 2)
    }

    /// 组合音标/ZWJ/变体选择符：零宽，叠在基字形上，不占新格。
    ///
    /// fontdue 没有 GPOS mark attachment，不能直接按字体锚点定位；这里把标记
    /// 位图的水平中心对齐基字形的墨迹中心。ZWJ/VS 等控制符没有可见字形，跳过。
    ///
    /// ZWJ 簇（`👨‍👩‍👧`）没有 shaping，逐个组件叠画只会互相覆盖，因此只画簇里
    /// 的第一个字形：网格宽度由 core 保证是 1 个宽字符，见 [`visible_marks`]。
    fn blit_marks(
        &mut self,
        x0: i32,
        baseline: i32,
        center_x: i32,
        marks: &[char],
        style: Style,
        color: u32,
        span: usize,
    ) {
        let total = (span * self.cell_w) as i32;
        for mark in visible_marks(marks) {
            if is_zero_width_control(mark) {
                continue;
            }
            let Some(g) = self.glyphs.get_mark(&self.fonts, mark, style, span) else {
                continue;
            };
            let gx = center_x - g.w as i32 / 2;
            let gy = baseline + g.top as i32;
            // 组合标记也裁剪在基字形占的 span/本行内，避免重音压到相邻格/行。
            let row_top = baseline - self.fonts.baseline;
            self.blit_bitmap(
                gx,
                gy,
                g,
                color,
                x0,
                x0 + total,
                row_top,
                row_top + self.cell_h as i32,
            );
        }
    }

    /// 光标 overlay 专用：把字形画进一块小型临时缓冲（坐标以该缓冲为原点）。
    #[allow(clippy::too_many_arguments)]
    fn blit_into(
        glyphs: &mut GlyphCache,
        fonts: &FontSet,
        cell_w: usize,
        pixels: &mut [u32],
        width: usize,
        height: usize,
        x: i32,
        baseline: i32,
        ch: char,
        style: Style,
        color: u32,
        span: usize,
    ) -> Option<i32> {
        let g = glyphs.get(fonts, ch, style, span)?;
        let total = (span * cell_w) as i32;
        let pad = ((total - g.advance as i32) / 2).max(0);
        let gx = x + pad + g.left as i32;
        let gy = baseline + g.top as i32;
        let atlas = glyphs.atlas();
        let row_top = baseline - fonts.baseline;
        Self::blit_bitmap_buf(
            pixels,
            width,
            height,
            atlas,
            gx,
            gy,
            g,
            color,
            x,
            x + total,
            row_top,
            row_top + fonts.cell_h as i32,
        );
        Some(gx + g.w as i32 / 2)
    }

    /// 光标 overlay 专用：把彩色 emoji 画进小型临时缓冲。返回水平中心，供零宽标记对齐。
    #[allow(clippy::too_many_arguments)]
    fn blit_color_into(
        glyphs: &mut GlyphCache,
        fonts: &FontSet,
        cell_w: usize,
        cell_h: usize,
        pixels: &mut [u32],
        width: usize,
        height: usize,
        x0: usize,
        y0: usize,
        ch: char,
        style: Style,
        span: usize,
    ) -> Option<i32> {
        let g = glyphs.get_color(fonts, ch, style, span)?;
        Self::blit_color_buf(pixels, width, height, x0, y0, &g, span, cell_w, cell_h);
        Some(x0 as i32 + g.x_off as i32 + g.w as i32 / 2)
    }

    /// 光标 overlay 专用：组合音标叠加，坐标以 overlay 缓冲为原点。
    #[allow(clippy::too_many_arguments)]
    fn blit_marks_into(
        glyphs: &mut GlyphCache,
        fonts: &FontSet,
        cell_w: usize,
        pixels: &mut [u32],
        width: usize,
        height: usize,
        x0: i32,
        baseline: i32,
        center_x: i32,
        marks: &[char],
        style: Style,
        color: u32,
        span: usize,
    ) {
        let total = (span * cell_w) as i32;
        for mark in visible_marks(marks) {
            if is_zero_width_control(mark) {
                continue;
            }
            let Some(g) = glyphs.get_mark(fonts, mark, style, span) else {
                continue;
            };
            let gx = center_x - g.w as i32 / 2;
            let gy = baseline + g.top as i32;
            let atlas = glyphs.atlas();
            let row_top = baseline - fonts.baseline;
            Self::blit_bitmap_buf(
                pixels,
                width,
                height,
                atlas,
                gx,
                gy,
                g,
                color,
                x0,
                x0 + total,
                row_top,
                row_top + fonts.cell_h as i32,
            );
        }
    }

    /// 在给定像素缓冲里画光标（block/underline/beam/hollow）。
    ///
    /// `x0`/`y0` 是光标格的左上角；帧内绘制时 `width`/`height` 是整屏尺寸，
    /// overlay 绘制时是 cell 尺寸、`x0=y0=0`。坐标与裁剪逻辑完全共用。
    #[allow(clippy::too_many_arguments)]
    fn paint_cursor(
        glyphs: &mut GlyphCache,
        fonts: &FontSet,
        cell_w: usize,
        cell_h: usize,
        pixels: &mut [u32],
        width: usize,
        height: usize,
        x0: usize,
        y0: usize,
        span: usize,
        shape: CursorShape,
        cell: Option<CellData>,
        marks: &[char],
        color: u32,
        text_color: u32,
    ) {
        let cell_px = span * cell_w;
        let baseline = y0 as i32 + fonts.baseline;
        match shape {
            CursorShape::Block => {
                Self::fill_rect_buf(pixels, width, height, x0, y0, cell_px, cell_h, color);
                if let Some(cell) = cell {
                    let ch = cell.char();
                    if ch != ' ' {
                        let style = Self::style_of(&cell);
                        // 彩色 emoji 优先（与普通渲染一致）；没有彩色字体时再走单色轮廓。
                        // 文本默认的几何图形（dsh 侧栏 ◀/▶）在无 VS16 时走字体轮廓。
                        let color_center = if prefers_color_emoji(ch, marks) {
                            Self::blit_color_into(
                                glyphs, fonts, cell_w, cell_h, pixels, width, height, x0, y0, ch,
                                style, span,
                            )
                        } else {
                            None
                        };
                        match color_center.or_else(|| {
                            Self::blit_into(
                                glyphs, fonts, cell_w, pixels, width, height, x0 as i32, baseline,
                                ch, style, text_color, span,
                            )
                        }) {
                            Some(center) if !marks.is_empty() => {
                                Self::blit_marks_into(
                                    glyphs, fonts, cell_w, pixels, width, height, x0 as i32,
                                    baseline, center, marks, style, text_color, span,
                                );
                            }
                            Some(_) => {}
                            None => {
                                // 缺字：和普通渲染一样画占位框，保证 block 光标
                                // 不会把“画不出的字符”变成纯色块。
                                if let Some(kind) = placeholder_kind(ch) {
                                    Self::draw_placeholder_buf(
                                        pixels, width, height, cell_h, x0, y0, cell_px, text_color,
                                        kind,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            CursorShape::Underline => {
                let uy = y0 + cell_h.saturating_sub(2);
                Self::fill_rect_buf(pixels, width, height, x0, uy, cell_px, 2, color);
            }
            CursorShape::Beam => {
                Self::fill_rect_buf(pixels, width, height, x0, y0, 2, cell_h, color);
            }
            CursorShape::HollowBlock => {
                Self::fill_rect_buf(pixels, width, height, x0, y0, cell_px, 1, color);
                Self::fill_rect_buf(
                    pixels,
                    width,
                    height,
                    x0,
                    y0 + cell_h.saturating_sub(1),
                    cell_px,
                    1,
                    color,
                );
                Self::fill_rect_buf(pixels, width, height, x0, y0, 1, cell_h, color);
                Self::fill_rect_buf(
                    pixels,
                    width,
                    height,
                    x0 + cell_px.saturating_sub(1),
                    y0,
                    1,
                    cell_h,
                    color,
                );
            }
            CursorShape::Hidden => {}
        }
    }

    /// 字体链完全画不出来时的明确占位：1px 空框（严格在 span 内）。
    ///
    /// 这不是字体的 .notdef tofu，而是“已识别但当前后端画不了”的主动标记：
    /// emoji 画中心点，Nerd Font/私用区图标画竖条，便于和真实字形区分。
    fn draw_placeholder(
        &mut self,
        x0: usize,
        y0: usize,
        w: usize,
        color: u32,
        kind: PlaceholderKind,
    ) {
        let width = self.width;
        let height = self.height;
        Self::draw_placeholder_buf(
            self.buffer.pixels_mut(),
            width,
            height,
            self.cell_h,
            x0,
            y0,
            w,
            color,
            kind,
        );
    }

    /// 在任意缓冲上画缺字占位框（光标 overlay 也复用）。
    fn draw_placeholder_buf(
        pixels: &mut [u32],
        width: usize,
        height: usize,
        h: usize,
        x0: usize,
        y0: usize,
        w: usize,
        color: u32,
        kind: PlaceholderKind,
    ) {
        if w < 4 || h < 4 {
            Self::fill_rect_buf(pixels, width, height, x0, y0 + h / 2, w, 1, color);
            return;
        }
        // 上下边 + 左右边，缩进 1px 留出格间距。
        Self::fill_rect_buf(pixels, width, height, x0 + 1, y0 + 2, w - 2, 1, color);
        Self::fill_rect_buf(pixels, width, height, x0 + 1, y0 + h - 3, w - 2, 1, color);
        Self::fill_rect_buf(pixels, width, height, x0 + 1, y0 + 2, 1, h - 4, color);
        Self::fill_rect_buf(pixels, width, height, x0 + w - 2, y0 + 2, 1, h - 4, color);
        match kind {
            PlaceholderKind::Emoji => {
                Self::fill_rect_buf(
                    pixels,
                    width,
                    height,
                    x0 + w / 2 - 1,
                    y0 + h / 2 - 1,
                    2,
                    2,
                    color,
                );
            }
            PlaceholderKind::Icon => {
                Self::fill_rect_buf(
                    pixels,
                    width,
                    height,
                    x0 + w / 2,
                    y0 + h / 2 - 3,
                    1,
                    6,
                    color,
                );
                Self::fill_rect_buf(
                    pixels,
                    width,
                    height,
                    x0 + w / 2,
                    y0 + h / 2 - 3,
                    3,
                    1,
                    color,
                );
            }
        }
    }

    fn style_of(cell: &CellData) -> Style {
        let bold = cell.has(flags::BOLD) || cell.has(flags::DIM);
        let italic = cell.has(flags::ITALIC);
        match (bold, italic) {
            (true, true) => Style::BoldItalic,
            (true, false) => Style::Bold,
            (false, true) => Style::Italic,
            (false, false) => Style::Regular,
        }
    }

    /// 终端块元素（U+2580–U+259F）按 cell 几何直接填充，不依赖字体字形。
    ///
    /// dsh-tui 的鲸鱼/欢迎大字是 `█/▀/▄` 字符画；字体里的半块字形宽度/高度
    /// 不总是填满 cell，逐字栅格化会出现竖缝、错位，看起来像“字母乱码”。
    /// 这类字符本来就是几何图形，直接画矩形比字形更准确，也更快。
    fn draw_block_element(
        &mut self,
        ch: char,
        x0: usize,
        y0: usize,
        w: usize,
        h: usize,
        fg: u32,
        bg: u32,
    ) -> bool {
        let cp = ch as u32;
        let (fw, fh) = (w as usize, h as usize);
        match cp {
            0x2588 => {
                // FULL BLOCK
                self.fill_rect(x0, y0, fw, fh, fg);
            }
            0x2580 => {
                // UPPER HALF BLOCK
                self.fill_rect(x0, y0, fw, fh / 2, fg);
            }
            0x2584 => {
                // LOWER HALF BLOCK
                self.fill_rect(x0, y0 + fh / 2, fw, fh - fh / 2, fg);
            }
            0x258C => {
                // LEFT HALF BLOCK
                self.fill_rect(x0, y0, fw / 2, fh, fg);
            }
            0x2590 => {
                // RIGHT HALF BLOCK
                self.fill_rect(x0 + fw / 2, y0, fw - fw / 2, fh, fg);
            }
            0x2591..=0x2593 => {
                // LIGHT/MEDIUM/DARK SHADE：用前景色和当前背景混合。
                let alpha = match cp {
                    0x2591 => 0x40,
                    0x2592 => 0x80,
                    _ => 0xc0,
                };
                self.fill_rect(x0, y0, fw, fh, blend(fg, bg, alpha));
            }
            0x2581..=0x2587 => {
                // LOWER ONE EIGHTH ... SEVEN EIGHTHS BLOCK
                let eighths = (cp - 0x2580) as usize;
                let bh = (fh * eighths / 8).max(1);
                self.fill_rect(x0, y0 + fh - bh, fw, bh, fg);
            }
            0x2594 => {
                // UPPER ONE EIGHTH BLOCK
                self.fill_rect(x0, y0, fw, (fh / 8).max(1), fg);
            }
            0x2595 => {
                // RIGHT ONE EIGHTH BLOCK
                self.fill_rect(x0 + fw - (fw / 8).max(1), y0, (fw / 8).max(1), fh, fg);
            }
            0x258F => {
                // LEFT ONE EIGHTH BLOCK
                self.fill_rect(x0, y0, (fw / 8).max(1), fh, fg);
            }
            0x2596..=0x259F => {
                // Quadrants (▖▗▘▙▚▛▜▝▞▟): 由字符位拼出左/右、上/下四个象限。
                let (left, right, top, bottom) = match cp {
                    0x2596 => (true, false, false, true),  // ▖
                    0x2597 => (false, true, false, true),  // ▗
                    0x2598 => (true, false, true, false),  // ▘
                    0x2599 => (true, true, true, true),    // ▙
                    0x259A => (true, false, true, true),   // ▚
                    0x259B => (true, true, true, false),   // ▛
                    0x259C => (false, true, true, true),   // ▜
                    0x259D => (false, false, true, false), // ▝
                    0x259E => (false, true, true, false),  // ▞
                    _ => (false, true, false, true),       // ▟
                };
                let half_w = fw / 2;
                let half_h = fh / 2;
                if left {
                    self.fill_rect(x0, y0 + if top { 0 } else { half_h }, half_w, half_h, fg);
                }
                if right {
                    self.fill_rect(
                        x0 + half_w,
                        y0 + if top { 0 } else { half_h },
                        fw - half_w,
                        half_h,
                        fg,
                    );
                }
                if bottom && !top { /* already bottom */ }
                if top && !bottom { /* top only */ }
                if bottom && top { /* full */ }
                if bottom && !top { /* bottom only */ }
                if left && !top && !bottom {
                    self.fill_rect(x0, y0, half_w, half_h, fg);
                }
                if right && !top && !bottom {
                    self.fill_rect(x0 + half_w, y0, fw - half_w, half_h, fg);
                }
                // 上面的象限分支已覆盖上下；补 right/left 的上下组合
                if left && top && !bottom {
                    self.fill_rect(x0, y0, half_w, half_h, fg);
                }
                if right && top && !bottom {
                    self.fill_rect(x0 + half_w, y0, fw - half_w, half_h, fg);
                }
                if left && bottom && !top {
                    self.fill_rect(x0, y0 + half_h, half_w, half_h, fg);
                }
                if right && bottom && !top {
                    self.fill_rect(x0 + half_w, y0 + half_h, fw - half_w, half_h, fg);
                }
            }
            _ => return false,
        }
        true
    }

    /// 把图片按 pane 可用区域等比缩放后合成到 framebuffer 的当前行。
    /// 只处理与这一行相交的源像素；文本随后覆盖在图片之上。
    fn draw_image_row(&mut self, row: usize, images: &[ImageLayerEntry]) {
        if images.is_empty() {
            return;
        }
        let cell_w = self.cell_w.max(1) as f32;
        let cell_h = self.cell_h.max(1) as f32;
        let row_top = row as f32 * cell_h;
        let row_bottom = row_top + cell_h;
        let pane_w = self.cols as f32 * cell_w;
        for img in images {
            let x = img.col as f32 * cell_w;
            let y = img.row as f32 * cell_h;
            let (dw, dh) = (img.display_w, img.display_h);
            let top = y;
            let bottom = y + dh;
            if bottom <= row_top || top >= row_bottom {
                continue;
            }
            let dy0 = (row_top.max(top) - top) as usize;
            let dy1 = (row_bottom.min(bottom) - top) as usize;
            if dy1 <= dy0 {
                continue;
            }
            let left = x;
            let right = x + dw;
            let x0 = left.max(0.0) as usize;
            let x1 = right.min(pane_w) as usize;
            if x1 <= x0 {
                continue;
            }
            let scale_x = img.source_w / dw.max(1.0);
            let scale_y = img.source_h / dh.max(1.0);
            // 目标行必须是这一行真正开始的位置。旧实现用
            // `top.max(0.0) + dy0`：图片顶部被视口裁掉（row < 0）时
            // top.max(0)=0，而 dy0 已经含 -top 的裁剪偏移，结果整张图
            // 又被向下平移 -top，画到下方错误行；这些行不在 row_span 里，
            // 图片移走/删除后不会被标记重绘，表现为“图片像素残留在错误行”。
            let dest_y0 = row_top.max(top).max(0.0).round() as usize;
            let src_y0 = (dy0 as f32 * scale_y) as usize;
            let src_x0 = (x0 as f32 - left).max(0.0) as usize;
            let pixels = self.buffer.pixels_mut();
            let width = self.width;
            let height = self.height;
            for out_dy in 0..(dy1 - dy0) {
                let py = dest_y0 + out_dy;
                if py >= height {
                    break;
                }
                let sy =
                    (src_y0 + (out_dy as f32 * scale_y) as usize).min(img.source_h as usize - 1);
                for px in x0..x1 {
                    if px >= width {
                        break;
                    }
                    let sx = if img.source_w as usize == dw.round() as usize {
                        src_x0 + (px - x0)
                    } else {
                        (src_x0 as f32 + (px - x0) as f32 * scale_x).min(img.source_w - 1.0)
                            as usize
                    }
                    .min(img.source_w as usize - 1);
                    let full_x = img.source_x as usize + sx;
                    let full_y = img.source_y as usize + sy;
                    let si = (full_y * img.width as usize + full_x) * 4;
                    if si + 3 >= img.data.len() {
                        continue;
                    }
                    let src = img.data[si] as u32
                        | (img.data[si + 1] as u32) << 8
                        | (img.data[si + 2] as u32) << 16
                        | (img.data[si + 3] as u32) << 24;
                    let di = py * width + px;
                    pixels[di] = blend_color(src, pixels[di]);
                }
            }
        }
    }

    /// Draws selection/search overlays for the whole row before any shaped
    /// glyph. CPU glyphs are normally clipped to their own cell, so the legacy
    /// loop could interleave overlays and glyphs per cell; a shaped ligature can
    /// span into the next cell, so all opaque overlays must be painted first
    /// (matching the GPU's solid-then-glyph order).
    fn draw_shaped_row_overlays(
        &mut self,
        frame: &Frame,
        row: usize,
        cols: usize,
        sel: Option<Span>,
        search: Option<Span>,
    ) {
        let y0 = row * self.cell_h;
        for col in 0..cols {
            let cell = frame.cell(row, col);
            if cell.has(flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let span = if cell.has(flags::WIDE_CHAR) { 2 } else { 1 };
            let cell_px = span * self.cell_w;
            let x0 = col * self.cell_w;
            let (r16, c16) = (row as u16, col as u16);
            let selected = sel.is_some_and(|s| s.contains(r16, c16));
            let searched = search.is_some_and(|s| s.contains(r16, c16));
            let (_fg, bg) = resolved_cell_colors(cell, selected, searched);
            if selected || searched {
                self.fill_rect(x0, y0, cell_px, self.cell_h, bg);
            }
        }
    }

    /// Draws one shaped glyph group clipped to its cell span, matching Slice A's
    /// GPU quad geometry (`x0 + planned.x`, clipped to `span * cell_w`).
    #[allow(clippy::too_many_arguments)]
    fn blit_shaped_cluster(
        &mut self,
        x0: usize,
        y0: usize,
        span_cells: u16,
        glyphs: &[PlannedGlyph],
        style: Style,
        color: u32,
    ) {
        let clip_x0 = x0 as i32;
        let clip_x1 = (x0 + usize::from(span_cells) * self.cell_w) as i32;
        let clip_y0 = y0 as i32;
        let clip_y1 = (y0 + self.cell_h) as i32;
        let baseline = y0 as i32 + self.fonts.baseline;
        for planned in glyphs {
            let Some(g) = self
                .glyphs
                .get_glyph_id(&self.fonts, planned.glyph_id, style)
            else {
                continue;
            };
            let gx = (x0 as f32 + planned.x + g.left as f32).round() as i32;
            let gy = baseline + g.top as i32;
            self.blit_bitmap(gx, gy, g, color, clip_x0, clip_x1, clip_y0, clip_y1);
        }
    }

    fn draw_row(
        &mut self,
        frame: &Frame,
        below_images: &[ImageLayerEntry],
        above_images: &[ImageLayerEntry],
        row: usize,
    ) {
        if row >= self.rows || row >= frame.rows {
            return;
        }
        let y0 = row * self.cell_h;
        let baseline = y0 as i32 + self.fonts.baseline;
        let cols = self.cols.min(frame.cols);
        let (sel, search) = (frame.selection, frame.search);

        // 图层 1：行默认底色。
        self.fill_row(row);

        // 图层 2：所有 cell 背景。TUI 常把图片区域铺成黑色 backing cell；
        // 这些背景必须在图片下面，否则滚动/局部重绘会把图片盖成黑块。
        for col in 0..cols {
            let cell = frame.cell(row, col);
            if cell.has(flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let span = if cell.has(flags::WIDE_CHAR) { 2 } else { 1 };
            let mut fg = pack(cell.fg);
            let mut bg = pack(cell.bg);
            if cell.has(flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let x0 = col * self.cell_w;
            if !same_rgb(bg, self.theme_bg) {
                self.fill_rect(x0, y0, span * self.cell_w, self.cell_h, bg);
            }
        }

        // 图层 3：负 z / below-text 图片，位于 cell 背景之上、文字之下。
        self.draw_image_row(row, below_images);

        // CPU shaping (opt-in): build one row plan before drawing glyphs. The
        // disabled path never allocates plans or touches the shaper.
        let shape_plans = if self.ligatures {
            let font_size_px = self.fonts.size.round().clamp(1.0, u16::MAX as f32) as u16;
            build_row_shape_plans(
                &self.fonts,
                &mut self.glyphs,
                self.cell_w,
                font_size_px,
                frame,
                row,
                cols,
                sel,
                search,
            )
        } else {
            Vec::new()
        };
        if self.ligatures {
            // Shaped glyphs may span into the next cell; paint all selection /
            // search overlays before any glyph so they cannot cover ligature ink.
            self.draw_shaped_row_overlays(frame, row, cols, sel, search);
        }

        // 图层 4/5：选区/搜索覆盖 + 文字字形。背景已经画过，这里不再重复铺
        // 普通 cell 背景；只补选区/搜索这类必须位于图片之上的高亮。
        for col in 0..cols {
            let cell = frame.cell(row, col);
            if cell.has(flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let span = if cell.has(flags::WIDE_CHAR) { 2 } else { 1 };
            let cell_px = span * self.cell_w;
            let x0 = col * self.cell_w;
            let mut fg = pack(cell.fg);
            let mut bg = pack(cell.bg);
            if cell.has(flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let (r16, c16) = (row as u16, col as u16);
            let selected = sel.is_some_and(|s| s.contains(r16, c16));
            let searched = search.is_some_and(|s| s.contains(r16, c16));
            if selected {
                // 选区是覆盖层：必须压在图片上，否则图片区域选不中/看不见高亮。
                std::mem::swap(&mut fg, &mut bg);
                if !self.ligatures {
                    self.fill_rect(x0, y0, cell_px, self.cell_h, bg);
                }
            }
            if searched {
                bg = pack(0xf9e2af);
                fg = pack(0x11111b);
                if !self.ligatures {
                    self.fill_rect(x0, y0, cell_px, self.cell_h, bg);
                }
            }
            if cell.has(flags::HIDDEN) {
                continue;
            }
            let ch = cell.char();
            let style = Self::style_of(cell);
            let marks = if frame.has_zerowidth() {
                frame.zerowidth_at(row, col)
            } else {
                &[][..]
            };
            let shape = if self.ligatures {
                shape_plans.get(col).and_then(Option::as_ref)
            } else {
                None
            };
            match shape {
                Some(CellShape::Covered) => {
                    self.last_suppressed_cells += 1;
                }
                Some(CellShape::Start { glyphs, span_cells }) => {
                    self.last_ligature_groups += 1;
                    self.blit_shaped_cluster(x0, y0, *span_cells, glyphs, style, fg);
                }
                None => {
                    if ch != ' ' {
                        // 块元素是几何图形，直接填 cell；不要走字体栅格化。
                        if self.draw_block_element(ch, x0, y0, cell_px, self.cell_h, fg, bg) {
                            // 继续处理 underline/strikeout，但不画字形。
                        } else {
                            // 彩色 emoji 优先；彩色字体缺失/不支持时回落到单色轮廓，再回落到占位框。
                            // 只对 emoji 码位查彩色缓存，ASCII/CJK 不增加字体探测；文本默认的
                            // 几何图形（dsh 侧栏 ◀/▶）没有 VS16 时不查彩色字体。
                            let color = if prefers_color_emoji(ch, marks) {
                                self.glyphs.get_color(&self.fonts, ch, style, span)
                            } else {
                                None
                            };
                            if let Some(g) = color {
                                self.blit_color(x0, y0, &g, span);
                                if !marks.is_empty() {
                                    let center = x0 as i32 + g.x_off as i32 + g.w as i32 / 2;
                                    self.blit_marks(
                                        x0 as i32, baseline, center, marks, style, fg, span,
                                    );
                                }
                            } else {
                                match self.blit(x0 as i32, baseline, ch, style, fg, span) {
                                    Some(center) => {
                                        if !marks.is_empty() {
                                            self.blit_marks(
                                                x0 as i32, baseline, center, marks, style, fg, span,
                                            );
                                        }
                                    }
                                    // 回退链完全画不出来：emoji/PUA 图标画明确占位框，其它缺字留空。
                                    None => {
                                        if let Some(kind) = placeholder_kind(ch) {
                                            self.draw_placeholder(x0, y0, cell_px, fg, kind);
                                        }
                                    }
                                }
                            }
                        }
                    } else if !marks.is_empty() {
                        // 空格上挂了组合音标（行首等边角情况）：居中叠在空格上。
                        let center = x0 as i32 + cell_px as i32 / 2;
                        self.blit_marks(x0 as i32, baseline, center, marks, style, fg, span);
                    }
                }
            }
            if cell.has(flags::UNDERLINE_MASK) {
                let uy = y0 + self.cell_h - 2;
                self.fill_rect(x0, uy, cell_px, 1, fg);
                if cell.has(flags::DOUBLE_UNDERLINE) {
                    self.fill_rect(x0, uy.saturating_sub(2), cell_px, 1, fg);
                }
            }
            if cell.has(flags::STRIKEOUT) {
                let sy = y0 + self.cell_h / 2;
                self.fill_rect(x0, sy, cell_px, 1, fg);
            }
        }
        // Kitty positive z / explicit above-text policy: images cover glyphs.
        self.draw_image_row(row, above_images);
        self.last_draw_cells += self.cols as u32;
    }

    /// 光标格几何：`(row, col, span)`。不可见/Hidden/越界返回 None。
    fn cursor_geometry(&self, frame: &Frame) -> Option<(usize, usize, usize)> {
        self.effective_cursor_shape(frame)?;
        let (row, col) = (frame.cursor.line as usize, frame.cursor.col as usize);
        if row >= self.rows || col >= self.cols {
            return None;
        }
        let cell = frame.cells.get(row * frame.cols + col);
        let span =
            if cell.is_some_and(|c| c.has(flags::WIDE_CHAR) || c.has(flags::WIDE_CHAR_SPACER)) {
                2
            } else {
                1
            };
        Some((row, col, span))
    }

    /// 把光标画进终端帧缓冲（`draw` 的兼容路径）。app 使用 `draw_without_cursor`
    /// + [`Renderer::cursor_overlay`]，让闪烁只切换 Slint overlay 的可见性。
    ///
    /// 返回实际画下的光标格；下一帧用它擦除旧光标/决定是否要整屏重画。
    fn draw_cursor(&mut self, frame: &Frame) -> Option<(u16, u16)> {
        if !self.cursor_blink_on {
            return None;
        }
        let shape = self.effective_cursor_shape(frame)?;
        let (row, col, span) = self.cursor_geometry(frame)?;
        let (x0, y0) = (col * self.cell_w, row * self.cell_h);
        let cell = frame.cells.get(row * frame.cols + col).copied();
        let marks = frame.zerowidth_at(row, col);
        let (color, text_color) = (self.cursor_fg(), self.cursor_text());
        let (width, height) = (self.width, self.height);
        let pixels = self.buffer.pixels_mut();
        Self::paint_cursor(
            &mut self.glyphs,
            &self.fonts,
            self.cell_w,
            self.cell_h,
            pixels,
            width,
            height,
            x0,
            y0,
            span,
            shape,
            cell,
            marks,
            color,
            text_color,
        );
        Some((row as u16, col as u16))
    }

    /// 生成光标 overlay 的像素缓冲与几何；测试直接检查像素，`cursor_overlay`
    /// 再包成 Slint Image。
    fn cursor_buffer(
        &mut self,
        frame: &Frame,
    ) -> Option<(slint::SharedPixelBuffer<slint::Rgba8Pixel>, CursorRect)> {
        let shape = self.effective_cursor_shape(frame)?;
        let (row, col, span) = self.cursor_geometry(frame)?;
        let width = span * self.cell_w;
        let height = self.cell_h;
        let mut buffer =
            slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width as u32, height as u32);
        {
            let pixels: &mut [u32] = bytemuck::cast_slice_mut(buffer.make_mut_bytes());
            pixels.fill(0); // 透明：Slint 直接按 alpha 叠在终端帧上
            let cell = frame.cells.get(row * frame.cols + col).copied();
            let marks = frame.zerowidth_at(row, col);
            let (color, text_color) = (self.cursor_fg(), self.cursor_text());
            Self::paint_cursor(
                &mut self.glyphs,
                &self.fonts,
                self.cell_w,
                self.cell_h,
                pixels,
                width,
                height,
                0,
                0,
                span,
                shape,
                cell,
                marks,
                color,
                text_color,
            );
        }
        Some((
            buffer,
            CursorRect {
                x: (col * self.cell_w) as f32,
                y: (row * self.cell_h) as f32,
                width: width as f32,
                height: height as f32,
                shape,
            },
        ))
    }

    /// 生成光标 overlay：只含光标所在格的小图（block 为整格，underline/beam
    /// 其余像素透明）。闪烁由 UI 计时器切换 `visible`，不重绘终端帧。
    pub fn cursor_overlay(&mut self, frame: &Frame) -> Option<CursorOverlay> {
        let (buffer, rect) = self.cursor_buffer(frame)?;
        Some(CursorOverlay {
            image: slint::Image::from_rgba8(buffer),
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        })
    }

    /// 按 damage 增量重绘（带帧内光标）。app 走 `draw_without_cursor` + overlay；
    /// 这个入口保留给无 overlay 的调用方/测试。
    #[allow(dead_code)]
    pub fn draw(&mut self, frame: &Frame) {
        self.draw_impl(frame, true);
    }

    /// 只画终端内容、不画光标；app 用独立的 Slint overlay 画光标，这样光标
    /// 闪烁/移动不需要重新栅格化整屏，GPU 后端也只合成一个小图层。
    pub fn draw_without_cursor(&mut self, frame: &Frame) {
        self.draw_impl(frame, false);
    }

    fn draw_impl(&mut self, frame: &Frame, with_cursor: bool) {
        let started = std::time::Instant::now();
        if frame.cols != self.cols || frame.rows != self.rows {
            self.resize_grid(frame.cols, frame.rows);
        }
        self.buffer.detached = false;
        self.last_draw_cells = 0;
        self.last_draw_rows = 0;
        self.last_ligature_groups = 0;
        self.last_suppressed_cells = 0;
        self.last_copied_rows = 0;
        self.last_draw_full = false;

        // 光标是否要烘焙进帧缓冲。app 走 overlay 路径（with_cursor=false），
        // 光标移动/闪烁不触碰终端帧；`draw` 兼容路径才需要擦旧画新。
        let cursor_target = if with_cursor && self.cursor_blink_on {
            self.cursor_geometry(frame)
                .map(|(row, col, _)| (row as u16, col as u16))
        } else {
            None
        };

        // 图片层每帧从 cell 背景重新合成。相交行即使没有文本 damage 也要
        // 重绘，否则双缓冲轮换会把图片留在旧位置、把新位置盖回旧底图。
        let images: Vec<_> = frame
            .images
            .iter()
            .filter(|img| img.width > 0 && img.height > 0)
            .map(|img| {
                let x = img.col as f32 * self.cell_w.max(1) as f32;
                let y = img.row as f32 * self.cell_h.max(1) as f32;
                let avail_w = (self.width as f32 - x).max(self.cell_w.max(1) as f32);
                let avail_h = (self.height as f32 - y.max(0.0)).max(self.cell_h.max(1) as f32);
                let meta = frame
                    .image_placements
                    .iter()
                    .find(|m| m.placement_id == img.id);
                let crop: ImageCrop = meta.and_then(|m| m.source_rect).unwrap_or(ImageCrop {
                    x: 0,
                    y: 0,
                    w: img.width,
                    h: img.height,
                });
                let source_w = crop.w.min(img.width).max(1) as f32;
                let source_h = crop.h.min(img.height).max(1) as f32;
                // Kitty placement carries an explicit cell rectangle; use it.
                // Sixel/IIP without a crop keeps the historical pane-fit behavior.
                let (display_w, display_h) = match meta {
                    Some(m) if m.source_rect.is_some() && m.cells_w > 0 && m.cells_h > 0 => (
                        m.cells_w as f32 * self.cell_w.max(1) as f32,
                        m.cells_h as f32 * self.cell_h.max(1) as f32,
                    ),
                    _ => fit_inline_image_size(source_w as u32, source_h as u32, avail_w, avail_h),
                };
                ImageLayerEntry {
                    row: img.row,
                    col: img.col,
                    width: img.width,
                    height: img.height,
                    source_x: crop.x as f32,
                    source_y: crop.y as f32,
                    source_w,
                    source_h,
                    data: img.data.clone(),
                    display_w,
                    display_h,
                    above_text: img.above_text,
                }
            })
            .collect();
        let (below_images, above_images): (Vec<_>, Vec<_>) =
            images.into_iter().partition(|entry| !entry.above_text);

        // 大范围 damage（普通屏幕滚动会脏所有行）等同整屏：逐行重绘再把
        // 上一帧未重绘的行复制过来没有收益，直接整屏更省一次复制。
        let full = frame.full || self.force_full || frame.needs_full_redraw();
        // full 帧没有“局部重绘行”；清掉上一帧遗留的 dirty_rows，避免调用方
        // 误把旧行区间当成这一帧的增量。
        self.dirty_rows.clear();

        if full {
            self.force_full = false;
            self.full_redraws += 1;
            self.last_draw_full = true;
            // 全屏重绘不依赖旧缓冲内容；切到最久没写过的块，避免与 Slint 当前
            // 持有的 Image 共用同一块内存（写前 detach 会多一次整屏 CoW）。
            self.buffer.rotate();
            for row in 0..self.rows {
                self.draw_row(frame, &below_images, &above_images, row);
            }
            self.last_draw_rows = self.rows as u32;
            // 其它块现在整体过期：每个历史槽都记成「全部行」，之后轮换时按整块
            // 同步一次（多复制是安全侧，少复制才会留残影）。
            self.buffer.history_after_full(self.rows);
        } else {
            // 行级脏标记：damage + 选区/搜索高亮新旧 span + 光标格。
            self.dirty_flags.clear();
            self.dirty_flags.resize(self.rows, false);
            let mut image_rows = vec![false; self.rows];
            let mark_image_rows = |entries: &[ImageLayerEntry], target: &mut Vec<bool>| {
                for entry in entries {
                    if let Some((first, end)) = entry.row_span(self.rows, self.cell_h) {
                        target[first..end].fill(true);
                    }
                }
            };
            mark_image_rows(&self.prev_images, &mut image_rows);
            mark_image_rows(&below_images, &mut image_rows);
            mark_image_rows(&above_images, &mut image_rows);
            for (dirty, below_image) in self.dirty_flags.iter_mut().zip(&image_rows) {
                *dirty |= *below_image;
            }
            for d in &frame.damage {
                if (d.line as usize) < self.rows {
                    self.dirty_flags[d.line as usize] = true;
                }
            }
            if self.last_selection != frame.selection || self.last_search != frame.search {
                let marks: [Option<Span>; 4] = [
                    self.last_selection,
                    frame.selection,
                    self.last_search,
                    frame.search,
                ];
                for span in marks.into_iter().flatten() {
                    for line in span.start_line..=span.end_line {
                        if (line as usize) < self.rows {
                            self.dirty_flags[line as usize] = true;
                        }
                    }
                }
            }
            if with_cursor {
                if let Some((row, _)) = self.drawn_cursor {
                    if (row as usize) < self.rows {
                        self.dirty_flags[row as usize] = true;
                    }
                }
                if let Some((row, _)) = cursor_target {
                    if (row as usize) < self.rows {
                        self.dirty_flags[row as usize] = true;
                    }
                }
            }
            self.dirty_rows.clear();
            for (row, dirty) in self.dirty_flags.iter().enumerate() {
                if *dirty {
                    self.dirty_rows.push(row);
                }
            }

            // 目标块停留在「池大小-1」帧前，缺这些帧的改动：先按历史集合把行
            // 从 active 同步过来（本帧要重绘的行跳过），再只栅格化 damage 行。
            // 若上一帧观测到 detach（渲染端持有超过池深度的旧帧），先扩池。
            self.buffer.maybe_grow();
            let prev_active = self.buffer.rotate();
            self.last_copied_rows =
                self.buffer
                    .copy_rows_from(prev_active, self.cell_h, &self.dirty_flags);
            for i in 0..self.dirty_rows.len() {
                let row = self.dirty_rows[i];
                self.draw_row(frame, &below_images, &above_images, row);
            }
            self.last_draw_rows = self.dirty_rows.len() as u32;
            self.buffer.record_changed_rows(&self.dirty_rows);
        }

        if with_cursor {
            self.drawn_cursor = self.draw_cursor(frame);
        } else {
            self.drawn_cursor = None;
        }
        self.last_selection = frame.selection;
        self.last_search = frame.search;
        self.prev_images = below_images
            .iter()
            .chain(above_images.iter())
            .cloned()
            .collect();
        self.last_draw_us = started.elapsed().as_secs_f64() * 1000.0;
        self.last_buffer_detached = self.buffer.detached;
        self.buffer_pool_len = self.buffer.len();
        self.buffer_growths = self.buffer.growths();
        if self.buffer.detached {
            self.buffer_detaches += 1;
            // 写目标时仍被共享 = 渲染端持有帧数 >= 池大小：记住这个深度、
            // 下一帧扩池，把整块 CoW 换成「多一块 buffer + 每帧按行提交」。
            self.hold_depth = self.buffer_pool_len.max(1);
            self.buffer.grow_pending = true;
        }
    }

    /// 把当前双缓冲帧交给 Slint：refcount clone，正常路径无整屏 memcpy。
    ///
    /// 纹理上传仍发生在 Skia 渲染阶段（Slint 1.18 没有安全的持久 GPU texture
    /// API）；`last_image_us` 只量这里交给 Slint 的成本，供 profile 区分
    /// “终端栅格化 / 帧缓冲交接 / Skia 合成”。
    pub fn image(&mut self) -> slint::Image {
        let started = std::time::Instant::now();
        // 只做 refcount clone：像素已经在双缓冲里，Slint 的 Image 与下一帧写入
        // 使用不同的 buffer。正常路径没有整屏 memcpy/清零。
        let image = self.buffer.image();
        self.last_image_us = started.elapsed().as_secs_f64() * 1000.0;
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xtervo_core::Theme;

    fn ink(renderer: &Renderer, x0: usize, x1: usize, y0: usize, y1: usize) -> usize {
        let bg = renderer.default_bg;
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1.min(renderer.width) {
                if renderer.pixels()[y * renderer.width + x] != bg {
                    n += 1;
                }
            }
        }
        n
    }

    /// 彩色像素数：排除背景与灰阶文字，只统计 RGB 通道明显不同的像素。
    fn color_ink(renderer: &Renderer, x0: usize, x1: usize, y0: usize, y1: usize) -> usize {
        let bg = renderer.default_bg;
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1.min(renderer.width) {
                let p = renderer.pixels()[y * renderer.width + x];
                if p == bg {
                    continue;
                }
                let (r, g, b) = (p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff);
                if r.abs_diff(g) > 8 || g.abs_diff(b) > 8 || r.abs_diff(b) > 8 {
                    n += 1;
                }
            }
        }
        n
    }

    fn blank_frame(cols: usize, rows: usize) -> Frame {
        let bg = Theme::default().bg();
        let mut f = Frame::new(cols, rows);
        for c in &mut f.cells {
            c.bg = bg;
        }
        f
    }

    #[test]
    fn background_alpha_clamps_and_rounds() {
        assert_eq!(background_alpha(1.0), 255);
        assert_eq!(background_alpha(0.5), 128);
        assert_eq!(background_alpha(0.7), 179);
        assert_eq!(background_alpha(0.2), 51);
        // 0 是合法值：完全透出背景图；越界值夹到边界。
        assert_eq!(background_alpha(0.0), 0);
        assert_eq!(background_alpha(-1.0), 0);
        assert_eq!(background_alpha(1.9), 255);
        assert_eq!(background_alpha(f32::NAN), 255);
    }

    #[test]
    fn default_background_keeps_theme_rgb_and_sets_alpha() {
        let theme_bg = 0x0012_3456;
        let px = default_background(theme_bg, 0.5);
        // 像素是内存序 RGBA（LE），低 24 位与 pack 的 RGB 布局一致。
        // 保持直通 alpha：RGB 不预乘，由 Slint 在合成前统一预乘一次。
        assert_eq!(
            px & 0x00ff_ffff,
            pack(theme_bg) & 0x00ff_ffff,
            "默认背景 RGB 保持主题色"
        );
        assert_eq!(px >> 24, 128);
        assert_eq!(default_background(theme_bg, 0.0) >> 24, 0);
        assert_eq!(
            default_background(theme_bg, 0.0) & 0x00ff_ffff,
            pack(theme_bg) & 0x00ff_ffff
        );
        assert_eq!(default_background(theme_bg, 1.0) >> 24, 255);
        assert_eq!(
            default_background(0x00ff_ffff, 1.0) & 0x00ff_ffff,
            0x00ff_ffff
        );
    }

    #[test]
    fn theme_bg_rgb_is_not_rb_swapped_and_set_opacity_keeps_rgb() {
        assert_eq!(unpack(pack(0x00ab_cdef)), 0x00ab_cdef);
        let fonts = FontSet::load(15.0).expect(
            "color regression test requires a system monospace font (install fonts-dejavu-core)",
        );
        // GitHub Dark 的 bg 是非对称 RGB：R/B 互换会变成 0x0017_110d。
        let mut renderer = Renderer::new(Rc::new(fonts), 2, 1, 0x000d_1117, 0x00ff_ffff, 1.0);
        assert_eq!(renderer.theme_bg_rgb(), 0x000d_1117);
        renderer.set_opacity(0.54);
        assert_eq!(renderer.default_bg_alpha(), 138);
        assert_eq!(renderer.theme_bg_rgb(), 0x000d_1117);
        assert_eq!(
            renderer.pixels()[0] & 0x00ff_ffff,
            pack(0x000d_1117) & 0x00ff_ffff,
            "set_opacity 不能把已打包的 theme_bg 再打包一次"
        );
    }

    #[test]
    fn drawn_frame_applies_opacity_only_to_default_background() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let theme_bg = Theme::default().bg();
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            2,
            theme_bg,
            Theme::default().cursor(),
            0.5,
        );
        let mut frame = blank_frame(4, 2);
        frame.full = true;
        // row 1 / col 0：非默认 cell 背景应保持不透明。
        frame.cells[4].bg = 0x0011_2233;
        renderer.draw(&frame);

        // 取不在光标 (0,0) 上的默认背景像素。
        let bg_idx = renderer.cell_h * renderer.width + renderer.cell_w * 3;
        assert_eq!(
            renderer.pixels()[bg_idx] >> 24,
            128,
            "默认背景应带 50% alpha"
        );
        assert_eq!(
            renderer.pixels()[bg_idx] & 0x00ff_ffff,
            pack(theme_bg) & 0x00ff_ffff,
            "默认背景 RGB 不应预乘（否则会被 Slint 再乘一次）"
        );
        assert_eq!(renderer.default_bg_alpha(), 128);
        // row 1 / col 0 的像素下标（像素缓冲按像素宽度索引，不是按 cell）。
        let idx = renderer.cell_h * renderer.width;
        assert_eq!(
            renderer.pixels()[idx] >> 24,
            255,
            "彩色 cell 背景不能跟着透明"
        );
        assert_eq!(
            renderer.pixels()[idx] & 0x00ff_ffff,
            pack(0x0011_2233) & 0x00ff_ffff
        );

        renderer.set_opacity(0.2);
        assert_eq!(
            renderer.default_bg >> 24,
            51,
            "即时调整透明度后默认背景 alpha 更新"
        );
    }

    #[test]
    fn text_stays_opaque_when_default_background_is_transparent() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let theme_bg = Theme::default().bg();
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            2,
            theme_bg,
            Theme::default().cursor(),
            0.0,
        );
        let mut frame = blank_frame(4, 2);
        frame.full = true;
        let mut cell = CellData::default();
        cell.ch = 'A' as u32;
        cell.fg = 0x00ff_ffff;
        cell.bg = theme_bg;
        frame.cells[4 + 1] = cell;
        renderer.draw(&frame);

        // 默认背景 alpha=0，字形像素必须 alpha=255：文字/光标不能跟着背景一起“半透明”。
        let mut opaque = 0;
        let mut transparent = 0;
        for y in renderer.cell_h..renderer.cell_h * 2 {
            for x in renderer.cell_w..renderer.cell_w * 2 {
                let a = renderer.pixels()[y * renderer.width + x] >> 24;
                assert!(a == 0 || a == 255, "文字帧出现半透明像素 alpha={a}");
                if a == 255 {
                    opaque += 1;
                } else {
                    transparent += 1;
                }
            }
        }
        assert!(opaque > 0, "应有不透明的字形像素");
        assert!(transparent > 0, "应有透明的默认背景像素");
        // 不透明字形像素不应被预先压暗：取字形中最亮的白色像素。
        assert!(
            renderer
                .pixels()
                .iter()
                .any(|p| *p >> 24 == 255 && p & 0x00ff_ffff == 0x00ff_ffff),
            "白色字形应保持原色"
        );
    }

    #[test]
    fn wide_cjk_is_drawn_across_two_cells() {
        let Some(fonts) = FontSet::load(15.0) else {
            eprintln!("跳过：没有可用字体");
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            8,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(8, 1);
        frame.full = true;

        let mut wide = CellData::default();
        wide.ch = '你' as u32;
        wide.fg = 0x00ffffff;
        wide.flags = flags::WIDE_CHAR;
        frame.cells[0] = wide;
        let mut spacer = CellData::default();
        spacer.flags = flags::WIDE_CHAR_SPACER;
        frame.cells[1] = spacer;

        renderer.draw(&frame);

        let in_wide = ink(&renderer, 0, 2 * cell_w, 0, cell_h);
        assert!(in_wide > 40, "中文宽字符几乎没画出像素: {in_wide}");
        // 宽字符结束后不能继续溢出到第 3 格
        let after = ink(&renderer, 2 * cell_w, 8 * cell_w, 0, cell_h);
        assert_eq!(after, 0, "宽字符溢出到了后续单元格");

        // 左右两半都应该有笔画（说明 CJK 字形确实横跨两格）
        let left = ink(&renderer, 0, cell_w, 0, cell_h);
        let right = ink(&renderer, cell_w, 2 * cell_w, 0, cell_h);
        assert!(
            left > 0 && right > 0,
            "宽字符只画了一格: left={left} right={right}"
        );
    }

    #[test]
    fn dirty_frame_across_buffer_switch_keeps_previous_cells() {
        // 双缓冲每次 draw 会切到另一块 buffer 并整屏重建；这个回归测试保证
        // 第二帧的脏行更新后，上一帧的字形仍在，不会出现花屏/空白。
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.cells[0].ch = 'A' as u32;
        frame.cells[0].fg = 0x00ff_ffff;
        renderer.draw(&frame);
        assert!(
            ink(&renderer, 0, cell_w, 0, renderer.cell_h) > 10,
            "首帧 A 未画出"
        );

        // 第二帧只声明 row 0 脏，并新增 B；A 必须从上一帧保留下来。
        frame.full = false;
        frame.damage = vec![xtervo_core::LineDamage {
            line: 0,
            left: 0,
            right: 3,
        }];
        frame.cells[2].ch = 'B' as u32;
        frame.cells[2].fg = 0x00ff_ffff;
        renderer.draw(&frame);
        assert!(
            ink(&renderer, 0, cell_w, 0, renderer.cell_h) > 10,
            "切换 buffer 后 A 丢失"
        );
        assert!(
            ink(&renderer, 2 * cell_w, 3 * cell_w, 0, renderer.cell_h) > 10,
            "切换 buffer 后 B 未画出"
        );
    }

    #[test]
    fn inline_image_is_composited_below_text_cells() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        // 两格宽的纯红图片；第一格留空，第二格写 X。
        let mut data = vec![0u8; cell_w * 2 * cell_h * 4];
        for px in data.chunks_exact_mut(4) {
            px[0] = 255;
            px[3] = 255;
        }
        frame.images.push(xtervo_core::InlineImage {
            id: 1,
            source_id: 1,
            row_id: 0,
            row: 0,
            col: 0,
            width: (cell_w * 2) as u32,
            height: cell_h as u32,
            data: std::sync::Arc::from(data.into_boxed_slice()),
            z_index: -1,
            above_text: false,
        });
        frame.cells[1].ch = 'X' as u32;
        frame.cells[1].fg = 0x00ff_ffff;
        frame.cells[1].bg = Theme::default().bg();
        renderer.draw(&frame);
        let px = |x: usize| renderer.pixels()[x];
        assert_eq!(px(1), pack(0x00ff_0000), "空白 cell 应保留图片");
        assert_ne!(
            px(cell_w + 1) & 0x00ff_ffff,
            0x00ff_0000,
            "文本应覆盖在图片上"
        );
    }

    #[test]
    fn image_is_above_cell_background_and_below_glyph() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        // 图片覆盖前两格；第一格是 TUI 的黑色 backing cell（非主题背景），
        // 第二格有字形。正确图层：黑底 -> 图片 -> 字形。
        let mut data = vec![0u8; cell_w * 2 * cell_h * 4];
        for px in data.chunks_exact_mut(4) {
            px[0] = 255;
            px[3] = 255;
        }
        frame.images.push(xtervo_core::InlineImage {
            id: 7,
            source_id: 7,
            row_id: 0,
            row: 0,
            col: 0,
            width: (cell_w * 2) as u32,
            height: cell_h as u32,
            data: std::sync::Arc::from(data.into_boxed_slice()),
            z_index: -1,
            above_text: false,
        });
        frame.cells[0].bg = 0;
        frame.cells[0].ch = ' ' as u32;
        frame.cells[1].bg = Theme::default().bg();
        frame.cells[0].ch = ' ' as u32;
        frame.cells[1].ch = 'X' as u32;
        frame.cells[1].fg = 0x00ff_ffff;
        renderer.draw(&frame);
        assert_eq!(
            renderer.pixels()[1],
            pack(0x00ff_0000),
            "非主题 cell 背景不能盖住图片"
        );
        assert_ne!(
            renderer.pixels()[cell_w + 1] & 0x00ff_ffff,
            0x00ff_0000,
            "字形应画在图片之上"
        );
    }

    fn test_image(
        id: u64,
        source_id: u64,
        row: i32,
        col: u16,
        px: [u8; 4],
    ) -> xtervo_core::InlineImage {
        let mut data = vec![0u8; 16 * 16 * 4];
        for pixel in data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&px);
        }
        xtervo_core::InlineImage {
            id,
            source_id,
            row_id: 0,
            row,
            col,
            width: 16,
            height: 16,
            data: std::sync::Arc::from(data.into_boxed_slice()),
            z_index: -1,
            above_text: false,
        }
    }

    #[test]
    fn transparent_image_preserves_backing_cell() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame
            .images
            .push(test_image(1, 1, 0, 0, [255, 255, 255, 0]));
        renderer.draw_without_cursor(&frame);
        assert_eq!(
            renderer.pixels()[0],
            pack(Theme::default().bg()),
            "透明图片不能把行背景盖成黑/零值"
        );
    }

    #[test]
    fn above_text_image_covers_block_glyph_and_below_text_does_not() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let theme_bg = Theme::default().bg();
        let make_frame = |above_text: bool| {
            let mut frame = blank_frame(1, 1);
            frame.full = true;
            frame.cells[0].ch = '\u{2588}' as u32; // full block, blue foreground
            frame.cells[0].fg = 0x0000_00ff;
            let pixels: Vec<u8> = (0..cell_w * cell_h)
                .flat_map(|_| [255, 0, 0, 255])
                .collect();
            frame.images.push(xtervo_core::InlineImage {
                id: 1,
                source_id: 1,
                row_id: 0,
                row: 0,
                col: 0,
                width: cell_w as u32,
                height: cell_h as u32,
                data: std::sync::Arc::from(pixels),
                z_index: 1,
                above_text,
            });
            frame
        };
        let mut above = Renderer::new(
            Rc::new(fonts),
            1,
            1,
            theme_bg,
            Theme::default().cursor(),
            1.0,
        );
        above.draw_without_cursor(&make_frame(true));
        let center = (cell_h / 2) * cell_w + cell_w / 2;
        assert_eq!(
            above.pixels()[center] & 0x00ff_ffff,
            pack(0x00ff_0000) & 0x00ff_ffff,
            "above-text image must cover glyph"
        );

        let Some(fonts_below) = FontSet::load(15.0) else {
            return;
        };
        let mut below = Renderer::new(
            Rc::new(fonts_below),
            1,
            1,
            theme_bg,
            Theme::default().cursor(),
            1.0,
        );
        below.draw_without_cursor(&make_frame(false));
        assert_eq!(
            below.pixels()[center] & 0x00ff_ffff,
            pack(0x0000_00ff) & 0x00ff_ffff,
            "below-text image must be covered by block glyph"
        );
    }

    #[test]
    fn same_image_geometry_recomposites_and_removal_clears_pixels() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let theme_bg = Theme::default().bg();
        let pixels: Vec<u8> = (0..cell_w * cell_h)
            .flat_map(|_| [0, 0, 255, 255])
            .collect();
        let data: std::sync::Arc<[u8]> = pixels.into();
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            2,
            theme_bg,
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(4, 2);
        frame.full = true;
        frame.images.push(xtervo_core::InlineImage {
            id: 3,
            source_id: 10,
            row_id: 0,
            row: 0,
            col: 0,
            width: cell_w as u32,
            height: cell_h as u32,
            data,
            z_index: -1,
            above_text: false,
        });
        renderer.draw_without_cursor(&frame);
        assert_eq!(renderer.pixels()[0], pack(0x000000_ff));

        // 无文本 damage、几何完全相同，但源数据变化：仍须重合成。
        frame.images[0].source_id = 11;
        frame.images[0].data = std::sync::Arc::from(vec![0u8; 4].into_boxed_slice());
        frame.images[0].width = 1;
        frame.images[0].height = 1;
        frame.full = false;
        frame.damage.clear();
        renderer.draw_without_cursor(&frame);
        assert_eq!(renderer.pixels()[0], pack(theme_bg));

        frame.images.clear();
        renderer.draw_without_cursor(&frame);
        assert_eq!(
            renderer.pixels()[0],
            pack(theme_bg),
            "图片删除后即使没有文本 damage 也必须擦除旧像素"
        );
    }

    #[test]
    fn image_scroll_partial_does_not_leave_stale_bands() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let fonts = Rc::new(fonts);
        let mut renderer = Renderer::new(
            fonts.clone(),
            4,
            4,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(4, 4);
        frame.full = true;
        let mut image = test_image(5, 5, 0, 0, [255, 0, 0, 255]);
        image.width = 1;
        image.height = renderer.cell_h as u32 * 3;
        image.data = std::sync::Arc::from(vec![255; 4 * image.height as usize].into_boxed_slice());
        frame.images.push(image);
        renderer.draw_without_cursor(&frame);

        frame.images[0].row = 1;
        frame.full = false;
        frame.damage.clear();
        renderer.draw_without_cursor(&frame);
        let mut fresh = Renderer::new(
            fonts.clone(),
            4,
            4,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut reference = frame.clone();
        reference.full = true;
        fresh.draw_without_cursor(&reference);
        assert_eq!(
            renderer.pixels(),
            fresh.pixels(),
            "图片局部滚动必须与整屏参考一致"
        );
    }

    #[test]
    fn combining_mark_is_overlaid_inside_base_cell() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            8,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut cell = CellData::default();
        cell.ch = 'x' as u32;
        cell.fg = 0x00ffffff;
        cell.bg = Theme::default().bg();

        let mut frame = blank_frame(8, 1);
        frame.full = true;
        frame.put_zerowidth(0, cell, None, &['\u{301}']);
        renderer.draw(&frame);
        let with_mark = ink(&renderer, 0, cell_w, 0, cell_h);
        assert!(with_mark > 0, "基字形没画出来");
        assert_eq!(
            ink(&renderer, cell_w, 8 * cell_w, 0, cell_h),
            0,
            "组合音标溢出到了下一格"
        );

        // 对照：没有组合音标时墨水量应更少，证明重音真的叠上去了。
        let mut plain = blank_frame(8, 1);
        plain.full = true;
        plain.cells[0] = cell;
        renderer.draw(&plain);
        let without = ink(&renderer, 0, cell_w, 0, cell_h);
        assert!(without > 0);
        assert!(
            with_mark > without,
            "组合音标没有叠加: with={with_mark} without={without}"
        );
    }

    #[test]
    fn missing_private_use_icon_draws_placeholder_inside_cell() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        // 从常见 Nerd Font 图标码位里挑一个当前字体链确实画不出来的。
        let mut missing = None;
        for ch in ['\u{F121}', '\u{E709}', '\u{E796}', '\u{F000}'] {
            if renderer
                .glyphs
                .get(&renderer.fonts, ch, Style::Regular, 1)
                .is_none()
            {
                missing = Some(ch);
                break;
            }
        }
        let Some(ch) = missing else {
            eprintln!("跳过：系统已安装覆盖这些图标的 Nerd Font");
            return;
        };
        let mut cell = CellData::default();
        cell.ch = ch as u32;
        cell.fg = 0x00ffffff;
        cell.bg = Theme::default().bg();
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put(0, cell, None);
        renderer.draw(&frame);

        assert!(
            ink(&renderer, 0, cell_w, 0, cell_h) > 0,
            "缺失的 Nerd 图标应画明确占位框，而不是空白"
        );
        assert_eq!(
            ink(&renderer, cell_w, 4 * cell_w, 0, cell_h),
            0,
            "占位框溢出到相邻格"
        );
    }

    #[test]
    fn zwj_family_keeps_every_component_inside_grid() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            8,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(8, 1);
        frame.full = true;
        for (col, ch) in [(0usize, '👨'), (2, '👩'), (4, '👧')] {
            let mut wide = CellData::default();
            wide.ch = ch as u32;
            wide.fg = 0x00ffffff;
            wide.bg = Theme::default().bg();
            wide.flags = flags::WIDE_CHAR;
            // ZWJ 零宽，挂在每个 emoji 的格子上，不额外占格。
            frame.put_zerowidth(col, wide, None, &['\u{200D}']);
            let mut spacer = CellData::default();
            spacer.flags = flags::WIDE_CHAR_SPACER;
            frame.put(col + 1, spacer, None);
        }
        renderer.draw(&frame);

        // 3 个 emoji 网格 = 6 格；无论回退到单色字体还是占位框，都必须有可见内容，
        // 且不能越过第 6 格。
        assert!(
            ink(&renderer, 0, 6 * cell_w, 0, cell_h) > 0,
            "ZWJ 家族没有可见字形"
        );
        assert_eq!(
            ink(&renderer, 6 * cell_w, 8 * cell_w, 0, cell_h),
            0,
            "ZWJ 渲染撑破网格"
        );
    }

    #[test]
    fn zwj_cluster_renders_inside_one_wide_cell() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            6,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        // core 把 👨‍👩‍👧 合并进同一格：基准格带全部组件，占 2 格。
        let mut wide = CellData::default();
        wide.ch = '👨' as u32;
        wide.fg = 0x00ffffff;
        wide.bg = Theme::default().bg();
        wide.flags = flags::WIDE_CHAR;
        let mut frame = blank_frame(6, 1);
        frame.full = true;
        frame.put_zerowidth(0, wide, None, &['\u{200D}', '👩', '\u{200D}', '👧']);
        let mut spacer = CellData::default();
        spacer.flags = flags::WIDE_CHAR_SPACER;
        frame.put(1, spacer, None);
        renderer.draw(&frame);

        assert!(
            ink(&renderer, 0, 2 * cell_w, 0, cell_h) > 0,
            "簇没有可见字形"
        );
        assert_eq!(
            ink(&renderer, 2 * cell_w, 6 * cell_w, 0, cell_h),
            0,
            "簇渲染撑破 2 格"
        );
    }

    #[test]
    fn emoji_forced_narrow_does_not_bleed_into_neighbor() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        // 人为把 emoji 放进 1 格（正常网格不会这样，但异常/损坏的帧不能画穿网格）：
        // 要么缩到 cell_w，要么画占位框，都不能溢到第 2 格。
        let mut cell = CellData::default();
        cell.ch = '😀' as u32;
        cell.fg = 0x00ffffff;
        cell.bg = Theme::default().bg();
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put(0, cell, None);
        renderer.draw(&frame);
        assert!(ink(&renderer, 0, cell_w, 0, cell_h) > 0);
        assert_eq!(
            ink(&renderer, cell_w, 4 * cell_w, 0, cell_h),
            0,
            "1 格 emoji 撑破网格"
        );
    }

    #[test]
    fn color_emoji_draws_rgb_inside_wide_cell() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        if renderer
            .glyphs
            .get_color(&renderer.fonts, '😀', Style::Regular, 2)
            .is_none()
        {
            eprintln!("跳过：系统没有彩色 emoji 位图");
            return;
        }
        let mut wide = CellData::default();
        wide.ch = '😀' as u32;
        wide.fg = 0x00ffffff;
        wide.bg = Theme::default().bg();
        wide.flags = flags::WIDE_CHAR;
        let mut spacer = CellData::default();
        spacer.flags = flags::WIDE_CHAR_SPACER;
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put(0, wide, None);
        frame.put(1, spacer, None);
        renderer.draw(&frame);

        assert!(
            color_ink(&renderer, 0, 2 * cell_w, 0, cell_h) > 10,
            "😀 没有画出彩色像素"
        );
        assert_eq!(
            ink(&renderer, 2 * cell_w, 4 * cell_w, 0, cell_h),
            0,
            "彩色 emoji 溢出到相邻格"
        );
    }

    #[test]
    fn colr_v0_color_emoji_draws_rgb_inside_wide_cell() {
        let Some(fonts) = crate::glyph::test_fonts_with_colr_fixture() else {
            eprintln!("跳过：缺少 COLR v0 测试字体或系统字体");
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut wide = CellData::default();
        wide.ch = '😀' as u32;
        wide.fg = 0x00ffffff;
        wide.bg = Theme::default().bg();
        wide.flags = flags::WIDE_CHAR;
        let mut spacer = CellData::default();
        spacer.flags = flags::WIDE_CHAR_SPACER;
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put(0, wide, None);
        frame.put(1, spacer, None);
        renderer.draw(&frame);

        assert!(
            color_ink(&renderer, 0, 2 * cell_w, 0, cell_h) > 10,
            "COLR v0 😀 没有画出彩色像素"
        );
        // Fixture layers: red left, blue right, white center. Verify all three
        // colors appear inside the two-cell box and never leak to neighbor cells.
        let (mut red, mut blue, mut white) = (0, 0, 0);
        for y in 0..cell_h.min(renderer.height) {
            for x in 0..(2 * cell_w).min(renderer.width) {
                let p = renderer.pixels()[y * renderer.width + x];
                let (r, g, b) = (p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff);
                if r > 200 && g < 60 && b < 60 {
                    red += 1;
                } else if b > 200 && r < 60 && g < 60 {
                    blue += 1;
                } else if r > 200 && g > 200 && b > 200 {
                    white += 1;
                }
            }
        }
        assert!(red > 10, "red layer missing: {red}");
        assert!(blue > 10, "blue layer missing: {blue}");
        assert!(white > 0, "white overlay missing: {white}");
        assert_eq!(
            ink(&renderer, 2 * cell_w, 4 * cell_w, 0, cell_h),
            0,
            "COLR v0 emoji 溢出到相邻格"
        );
    }

    #[test]
    fn colr_v1_and_svg_color_emoji_draw_rgb_inside_wide_cell() {
        for (fixture, ch) in [
            ("colr-v1-test.ttf", '😀'),
            ("svg-test.ttf", '😀'),
            ("svg-test.ttf", '\u{1F602}'),
        ] {
            let Some(fonts) = crate::glyph::test_fonts_with_color_fixture(fixture) else {
                eprintln!("跳过：缺少 {fixture} 或系统字体");
                continue;
            };
            let cell_w = fonts.cell_w;
            let cell_h = fonts.cell_h;
            let mut renderer = Renderer::new(
                Rc::new(fonts),
                4,
                1,
                Theme::default().bg(),
                Theme::default().cursor(),
                1.0,
            );
            let mut wide = CellData::default();
            wide.ch = ch as u32;
            wide.fg = 0x00ffffff;
            wide.bg = Theme::default().bg();
            wide.flags = flags::WIDE_CHAR;
            let mut spacer = CellData::default();
            spacer.flags = flags::WIDE_CHAR_SPACER;
            let mut frame = blank_frame(4, 1);
            frame.full = true;
            frame.put(0, wide, None);
            frame.put(1, spacer, None);
            renderer.draw(&frame);

            assert!(
                color_ink(&renderer, 0, 2 * cell_w, 0, cell_h) > 10,
                "{fixture} {ch:?} 没有画出彩色像素"
            );
            assert_eq!(
                ink(&renderer, 2 * cell_w, 4 * cell_w, 0, cell_h),
                0,
                "{fixture} {ch:?} 彩色字形溢出到相邻格"
            );
        }
    }

    #[test]
    fn svg_shared_document_draws_distinct_glyphs_cpu() {
        for (ch, expect_red) in [('\u{1F600}', true), ('\u{1F601}', false)] {
            let Some(fonts) = crate::glyph::test_fonts_with_color_fixture("svg-shared-test.ttf")
            else {
                eprintln!("跳过：缺少共享 SVG 测试字体或系统字体");
                return;
            };
            let cell_w = fonts.cell_w;
            let cell_h = fonts.cell_h;
            let mut renderer = Renderer::new(
                Rc::new(fonts),
                4,
                1,
                Theme::default().bg(),
                Theme::default().cursor(),
                1.0,
            );
            let mut wide = CellData::default();
            wide.ch = ch as u32;
            wide.fg = 0x00ffffff;
            wide.bg = Theme::default().bg();
            wide.flags = flags::WIDE_CHAR;
            let mut spacer = CellData::default();
            spacer.flags = flags::WIDE_CHAR_SPACER;
            let mut frame = blank_frame(4, 1);
            frame.full = true;
            frame.put(0, wide, None);
            frame.put(1, spacer, None);
            renderer.draw(&frame);

            let (mut red, mut green, mut blue, mut white) = (0, 0, 0, 0);
            for y in 0..cell_h.min(renderer.height) {
                for x in 0..(2 * cell_w).min(renderer.width) {
                    let p = renderer.pixels()[y * renderer.width + x];
                    let (r, g, b) = (p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff);
                    if r > 180 && g < 70 && b < 70 {
                        red += 1;
                    }
                    if g > 180 && r < 70 && b < 70 {
                        green += 1;
                    }
                    if b > 180 && r < 70 && g < 70 {
                        blue += 1;
                    }
                    if r > 200 && g > 200 && b > 200 {
                        white += 1;
                    }
                }
            }
            if expect_red {
                assert!(red > 50, "shared glyph3 red missing: {red}");
                assert!(white > 0, "shared glyph3 white circle missing: {white}");
                assert_eq!((green, blue), (0, 0), "shared glyph3 showed glyph4 colors");
            } else {
                assert!(green > 50, "shared glyph4 green missing: {green}");
                assert!(blue > 10, "shared glyph4 blue triangle missing: {blue}");
                assert_eq!((red, white), (0, 0), "shared glyph4 showed glyph3 colors");
            }
            assert_eq!(
                ink(&renderer, 2 * cell_w, 4 * cell_w, 0, cell_h),
                0,
                "shared SVG glyph {ch:?} overflowed neighboring cell"
            );
        }
    }

    #[test]
    fn svg_defs_document_draws_distinct_glyphs_cpu() {
        for (ch, expect_green) in [('\u{1F600}', false), ('\u{1F601}', true)] {
            let Some(fonts) = crate::glyph::test_fonts_with_color_fixture("svg-defs-test.ttf")
            else {
                eprintln!("跳过：缺少 defs SVG 测试字体或系统字体");
                return;
            };
            let cell_w = fonts.cell_w;
            let cell_h = fonts.cell_h;
            let mut renderer = Renderer::new(
                Rc::new(fonts),
                4,
                1,
                Theme::default().bg(),
                Theme::default().cursor(),
                1.0,
            );
            let mut wide = CellData::default();
            wide.ch = ch as u32;
            wide.fg = 0x00ffffff;
            wide.bg = Theme::default().bg();
            wide.flags = flags::WIDE_CHAR;
            let mut spacer = CellData::default();
            spacer.flags = flags::WIDE_CHAR_SPACER;
            let mut frame = blank_frame(4, 1);
            frame.full = true;
            frame.put(0, wide, None);
            frame.put(1, spacer, None);
            renderer.draw(&frame);

            let (mut red, mut green, mut blue, mut white, mut magenta) = (0, 0, 0, 0, 0);
            for y in 0..cell_h.min(renderer.height) {
                for x in 0..(2 * cell_w).min(renderer.width) {
                    let p = renderer.pixels()[y * renderer.width + x];
                    let (r, g, b) = (p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff);
                    if r > 180 && g < 70 && b < 70 {
                        red += 1;
                    }
                    if g > 180 && r < 70 && b < 70 {
                        green += 1;
                    }
                    if b > 180 && r < 70 && g < 70 {
                        blue += 1;
                    }
                    if r > 200 && g > 200 && b > 200 {
                        white += 1;
                    }
                    if r > 180 && b > 180 && g < 80 {
                        magenta += 1;
                    }
                }
            }
            assert_eq!(magenta, 0, "defs glyph {ch:?} leaked top-level decoy");
            if expect_green {
                assert!(green > 100, "defs glyph4 CSS green missing: {green}");
                assert!(blue > 20, "defs glyph4 CSS blue triangle missing: {blue}");
                assert_eq!((red, white), (0, 0), "defs glyph4 leaked glyph3 colors");
            } else {
                assert!(red > 50, "defs glyph3 gradient red missing: {red}");
                assert!(blue > 50, "defs glyph3 gradient blue missing: {blue}");
                assert!(white > 5, "defs glyph3 shared <use> dot missing: {white}");
                assert_eq!(green, 0, "defs glyph3 leaked glyph4 green");
            }
            assert_eq!(
                ink(&renderer, 2 * cell_w, 4 * cell_w, 0, cell_h),
                0,
                "defs SVG glyph {ch:?} overflowed neighboring cell"
            );
        }
    }

    #[test]
    fn abusive_svg_fixture_falls_back_without_color_pixels() {
        for (fixture, ch) in [
            ("svg-shared-test.ttf", '\u{1F602}'),
            ("svg-shared-test.ttf", '\u{1F603}'),
            ("svg-defs-test.ttf", '\u{1F602}'),
        ] {
            let Some(fonts) = crate::glyph::test_fonts_with_color_fixture(fixture) else {
                eprintln!("跳过：缺少 {fixture} 测试字体或系统字体");
                return;
            };
            let cell_w = fonts.cell_w;
            let cell_h = fonts.cell_h;
            let mut renderer = Renderer::new(
                Rc::new(fonts),
                4,
                1,
                Theme::default().bg(),
                Theme::default().cursor(),
                1.0,
            );
            let mut wide = CellData::default();
            wide.ch = ch as u32;
            wide.fg = 0x00ffffff;
            wide.bg = Theme::default().bg();
            wide.flags = flags::WIDE_CHAR;
            let mut spacer = CellData::default();
            spacer.flags = flags::WIDE_CHAR_SPACER;
            let mut frame = blank_frame(4, 1);
            frame.full = true;
            frame.put(0, wide, None);
            frame.put(1, spacer, None);
            renderer.draw(&frame);
            assert_eq!(
                color_ink(&renderer, 0, 2 * cell_w, 0, cell_h),
                0,
                "abusive SVG doc {ch:?} must fall back to monochrome"
            );
        }
    }

    #[test]
    fn malformed_svg_fixture_falls_back_without_color_pixels() {
        let bytes = include_bytes!("../../render-wgpu/tests/fixtures/svg-test.ttf").to_vec();
        let mut broken = bytes;
        // Corrupt the second SVG document (gid 4 / U+1F601).
        let mut positions = broken
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"<svg")
            .map(|(i, _)| i);
        positions.next();
        let pos = positions.next().expect("fixture contains second <svg");
        broken[pos + 1] = b'x';
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("broken-svg.ttf");
        std::fs::write(&path, &broken).expect("write broken fixture");
        let Some(fonts) = crate::glyph::test_fonts_with_color_fixture(path.to_str().unwrap())
        else {
            eprintln!("跳过：缺少系统字体");
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut wide = CellData::default();
        wide.ch = '\u{1F601}' as u32;
        wide.fg = 0x00ffffff;
        wide.bg = Theme::default().bg();
        wide.flags = flags::WIDE_CHAR;
        let mut spacer = CellData::default();
        spacer.flags = flags::WIDE_CHAR_SPACER;
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put(0, wide, None);
        frame.put(1, spacer, None);
        renderer.draw(&frame);
        assert_eq!(
            color_ink(&renderer, 0, 2 * cell_w, 0, cell_h),
            0,
            "malformed SVG must not paint color pixels"
        );
    }

    #[test]
    fn text_default_panel_arrows_render_mono_unless_vs16() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        // 黑底 + 白字：单色轮廓只会产生灰阶像素，彩色 emoji 才会出现 RGB 差异。
        let mut renderer = Renderer::new(Rc::new(fonts), 4, 1, 0x000000, 0x00ffffff, 1.0);
        let color_available = renderer
            .glyphs
            .get_color(&renderer.fonts, '\u{25C0}', Style::Regular, 1)
            .is_some();
        let mut cell = CellData::default();
        cell.ch = '\u{25C0}' as u32;
        cell.fg = 0x00ffffff;
        cell.bg = 0x000000;
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put(0, cell, None);
        renderer.draw(&frame);
        assert!(ink(&renderer, 0, cell_w, 0, cell_h) > 0, "◀ 没有画出字形");
        assert_eq!(
            color_ink(&renderer, 0, cell_w, 0, cell_h),
            0,
            "◀ 无 VS16 时应走单色字体，不能画成橙色 emoji"
        );

        if !color_available {
            eprintln!("跳过 VS16 断言：系统没有 ◀ 彩色位图");
            return;
        }
        // 同一码位带 VS16：彩色路径应重新启用，证明门控是双向的。
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put_zerowidth(0, cell, None, &['\u{FE0F}']);
        renderer.draw(&frame);
        assert!(
            color_ink(&renderer, 0, cell_w, 0, cell_h) > 0,
            "◀+VS16 应恢复彩色 emoji 呈现"
        );
    }

    #[test]
    fn vs16_heart_color_stays_in_one_cell() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        if renderer
            .glyphs
            .get_color(&renderer.fonts, '❤', Style::Regular, 1)
            .is_none()
        {
            eprintln!("跳过：系统没有 ❤ 彩色位图");
            return;
        }
        // ❤ 本身是窄字符，VS16 零宽挂在前一格：网格仍是 1 格。
        let mut cell = CellData::default();
        cell.ch = '❤' as u32;
        cell.fg = 0x00ffffff;
        cell.bg = Theme::default().bg();
        let mut frame = blank_frame(4, 1);
        frame.full = true;
        frame.put_zerowidth(0, cell, None, &['\u{FE0F}']);
        renderer.draw(&frame);

        assert!(
            color_ink(&renderer, 0, cell_w, 0, cell_h) > 0,
            "❤+VS16 没有彩色像素"
        );
        assert_eq!(
            ink(&renderer, cell_w, 4 * cell_w, 0, cell_h),
            0,
            "❤+VS16 溢出单格"
        );
    }

    #[test]
    fn zwj_family_color_components_stay_inside_grid() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            8,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        // 彩色字体可能只覆盖部分组件；至少一个能画就验证网格，否则跳过。
        let supported = ['👨', '👩', '👧'].iter().any(|ch| {
            renderer
                .glyphs
                .get_color(&renderer.fonts, *ch, Style::Regular, 2)
                .is_some()
        });
        if !supported {
            eprintln!("跳过：系统没有 ZWJ 家族组件的彩色位图");
            return;
        }
        let mut frame = blank_frame(8, 1);
        frame.full = true;
        for (col, ch) in [(0usize, '👨'), (2, '👩'), (4, '👧')] {
            let mut wide = CellData::default();
            wide.ch = ch as u32;
            wide.fg = 0x00ffffff;
            wide.bg = Theme::default().bg();
            wide.flags = flags::WIDE_CHAR;
            // ZWJ 零宽，挂在每个 emoji 上；彩色渲染逐个组件顺序覆盖，不额外占格。
            frame.put_zerowidth(col, wide, None, &['\u{200D}']);
            let mut spacer = CellData::default();
            spacer.flags = flags::WIDE_CHAR_SPACER;
            frame.put(col + 1, spacer, None);
        }
        renderer.draw(&frame);

        assert!(
            color_ink(&renderer, 0, 6 * cell_w, 0, cell_h) > 0,
            "ZWJ 家族没有彩色组件"
        );
        assert_eq!(
            ink(&renderer, 6 * cell_w, 8 * cell_w, 0, cell_h),
            0,
            "ZWJ 彩色渲染撑破网格"
        );
    }

    #[test]
    fn ascii_does_not_bleed_outside_cell() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            8,
            1,
            Theme::default().bg(),
            Theme::default().cursor(),
            1.0,
        );
        let mut frame = blank_frame(8, 1);
        frame.full = true;
        let mut c = CellData::default();
        c.ch = 'W' as u32;
        c.fg = 0x00ffffff;
        frame.cells[0] = c;
        renderer.draw(&frame);
        assert!(ink(&renderer, 0, cell_w, 0, cell_h) > 10);
        assert_eq!(ink(&renderer, cell_w, 8 * cell_w, 0, cell_h), 0);
    }

    /// 建一个光标可见的帧，光标放在 (line,col)，该格保持空格。
    fn cursor_frame(cols: usize, rows: usize, line: u16, col: u16) -> Frame {
        let mut frame = blank_frame(cols, rows);
        frame.full = true;
        frame.cursor = xtervo_core::CursorState {
            line,
            col,
            shape: CursorShape::Block,
            visible: true,
        };
        frame
    }

    fn pixel(renderer: &Renderer, x: usize, y: usize) -> u32 {
        renderer.pixels()[y * renderer.width + x]
    }

    #[test]
    fn cursor_shapes_paint_expected_regions() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let cursor = 0x00ff_0000;
        let mut renderer = Renderer::new(Rc::new(fonts), 4, 2, Theme::default().bg(), cursor, 1.0);
        let frame = cursor_frame(4, 2, 1, 1);
        let (x, y) = (cell_w, cell_h);
        let red = pack(cursor);

        // 默认 block：整格填充。
        renderer.draw(&frame);
        assert_eq!(pixel(&renderer, x, y), red, "block 左上未填");
        assert_eq!(
            pixel(&renderer, x + cell_w - 1, y + cell_h - 1),
            red,
            "block 右下未填"
        );

        // underline：只画底部 2px。
        renderer.set_cursor_style(CursorShape::Underline, None, None);
        renderer.draw(&frame);
        assert_eq!(
            pixel(&renderer, x, y + cell_h - 1),
            red,
            "underline 底线未画"
        );
        assert_eq!(
            pixel(&renderer, x, y + cell_h - 2),
            red,
            "underline 第二行未画"
        );
        assert_ne!(pixel(&renderer, x, y), red, "underline 不应填满整格");

        // ibeam：只画左侧 2px。
        renderer.set_cursor_style(CursorShape::Beam, None, None);
        renderer.draw(&frame);
        assert_eq!(pixel(&renderer, x, y), red, "ibeam 左列未画");
        assert_eq!(
            pixel(&renderer, x + 1, y + cell_h - 1),
            red,
            "ibeam 第二列未画"
        );
        assert_ne!(pixel(&renderer, x + 2, y), red, "ibeam 不应填满整格");
    }

    #[test]
    fn cursor_color_and_text_color_overrides_apply() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let mut renderer = Renderer::new(
            Rc::new(fonts),
            4,
            1,
            Theme::default().bg(),
            0x00ff_0000,
            1.0,
        );
        let mut frame = cursor_frame(4, 1, 0, 0);
        let mut cell = CellData::default();
        cell.ch = 'A' as u32;
        cell.fg = 0x00ff_ffff;
        cell.bg = Theme::default().bg();
        frame.cells[0] = cell;
        let cursor = 0x0000_ff00;
        let text = 0x0000_00ff;
        renderer.set_cursor_style(CursorShape::Block, Some(cursor), Some(text));
        renderer.draw(&frame);
        let count = |color: u32| {
            (0..cell_w * cell_h)
                .filter(|i| pixel(&renderer, i % cell_w, i / cell_w) == color)
                .count()
        };
        assert!(count(pack(cursor)) > 20, "自定义光标色未生效");
        assert!(count(pack(text)) > 0, "光标下文字颜色未生效");
        assert_eq!(count(pack(0x00ff_0000)), 0, "主题光标色不应残留");
    }

    #[test]
    fn app_requested_cursor_shape_wins_over_config_block_default() {
        // vim 等 TUI 用 DECSCUSR 切 beam/underline；frame 的形状应优先于配置。
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_h = fonts.cell_h;
        let cursor = 0x00ff_0000;
        let mut renderer = Renderer::new(Rc::new(fonts), 4, 1, Theme::default().bg(), cursor, 1.0);
        renderer.set_cursor_style(CursorShape::Beam, None, None);
        let mut frame = cursor_frame(4, 1, 0, 0);
        frame.cursor.shape = CursorShape::Underline;
        renderer.draw(&frame);
        let red = pack(cursor);
        assert_eq!(
            pixel(&renderer, 0, cell_h - 1),
            red,
            "frame 的 underline 未生效"
        );
        assert_ne!(pixel(&renderer, 0, 0), red, "不应按配置画 beam");
    }

    #[test]
    fn cursor_blink_off_does_not_draw_cursor_in_frame() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cursor = 0x00ff_0000;
        let mut renderer = Renderer::new(Rc::new(fonts), 4, 1, Theme::default().bg(), cursor, 1.0);
        let frame = cursor_frame(4, 1, 0, 1);
        renderer.set_cursor_blink_phase(false);
        renderer.draw(&frame);
        assert!(
            !renderer.pixels().iter().any(|p| *p == pack(cursor)),
            "闪烁 off 时帧缓冲里仍有光标像素"
        );
        renderer.set_cursor_blink_phase(true);
        renderer.draw(&frame);
        assert!(
            renderer.pixels().iter().any(|p| *p == pack(cursor)),
            "闪烁 on 时未画光标"
        );
    }

    #[test]
    fn draw_without_cursor_keeps_frame_clean_but_overlay_works() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let cursor = 0x00ff_0000;
        let mut renderer = Renderer::new(Rc::new(fonts), 4, 2, Theme::default().bg(), cursor, 1.0);
        let frame = cursor_frame(4, 2, 1, 2);
        renderer.draw_without_cursor(&frame);
        assert!(
            !renderer.pixels().iter().any(|p| *p == pack(cursor)),
            "终端帧不应包含光标"
        );
        let (buffer, rect) = renderer
            .cursor_buffer(&frame)
            .expect("可见光标应有 overlay");
        assert_eq!((rect.x, rect.y), ((2 * cell_w) as f32, cell_h as f32));
        assert_eq!((rect.width, rect.height), (cell_w as f32, cell_h as f32));
        let pixels: &[u32] = bytemuck::cast_slice(buffer.as_bytes());
        let opaque = pixels.iter().filter(|p| *p >> 24 == 255).count();
        assert_eq!(opaque, pixels.len(), "block overlay 应整格不透明");
    }

    #[test]
    fn cursor_overlay_underline_and_beam_are_transparent_outside_line() {
        let Some(fonts) = FontSet::load(15.0) else {
            return;
        };
        let cell_w = fonts.cell_w;
        let cell_h = fonts.cell_h;
        let cursor = 0x00ff_0000;
        let mut renderer = Renderer::new(Rc::new(fonts), 4, 1, Theme::default().bg(), cursor, 1.0);
        let frame = cursor_frame(4, 1, 0, 0);
        let red = pack(cursor);
        let opaque = |buffer: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
            let pixels: &[u32] = bytemuck::cast_slice(buffer.as_bytes());
            let rows: Vec<usize> = (0..cell_h)
                .filter(|y| (0..cell_w).any(|x| pixels[y * cell_w + x] == red))
                .collect();
            (pixels.iter().filter(|p| *p >> 24 != 0).count(), rows)
        };
        renderer.set_cursor_style(CursorShape::Underline, None, None);
        let (underline, _) = renderer.cursor_buffer(&frame).unwrap();
        let (n, rows) = opaque(&underline);
        assert_eq!(n, cell_w * 2, "underline overlay 只应有两行不透明");
        assert_eq!(rows, vec![cell_h - 2, cell_h - 1], "underline 位置不对");

        renderer.set_cursor_style(CursorShape::Beam, None, None);
        let (beam, _) = renderer.cursor_buffer(&frame).unwrap();
        let (n, _) = opaque(&beam);
        assert_eq!(n, cell_h * 2, "beam overlay 只应有两列不透明");
    }

    // ---- Slice B: CPU primary-face ASCII shaping/ligatures ----

    fn require_jetbrains_fonts() -> Option<Rc<FontSet>> {
        let fonts = crate::test_support::require_test_fonts();
        if !fonts.font_path.to_lowercase().contains("jetbrains") {
            eprintln!(
                "跳过 JetBrains Mono 连字断言：主字体为 {}（主机未安装 JetBrains Mono）",
                fonts.font_path
            );
            return None;
        }
        Some(fonts)
    }

    fn put_ascii(frame: &mut Frame, row: usize, col: usize, ch: char, fg: u32, bg: u32) {
        let mut cell = CellData::default();
        cell.ch = ch as u32;
        cell.fg = fg;
        cell.bg = bg;
        frame.cells[row * frame.cols + col] = cell;
    }

    fn put_line(frame: &mut Frame, row: usize, text: &str, fg: u32, bg: u32) {
        for (col, ch) in text.chars().enumerate() {
            put_ascii(frame, row, col, ch, fg, bg);
        }
    }

    #[test]
    fn cpu_ligatures_default_off_and_disabled_path_unchanged() {
        let fonts = crate::test_support::require_test_fonts();
        let theme = Theme::default();
        let cols = 8;
        let mut frame = blank_frame(cols, 1);
        frame.full = true;
        put_line(&mut frame, 0, "=>", 0x00ff_ffff, theme.bg());

        let mut disabled = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0);
        assert!(!disabled.ligatures_enabled(), "CPU shaping 必须默认关闭");
        disabled.draw_without_cursor(&frame);
        assert_eq!(disabled.last_ligature_groups, 0);
        assert_eq!(disabled.last_suppressed_cells, 0);
        assert_eq!(
            disabled.glyphs.shape_cache_len(),
            0,
            "关闭 shaping 时绝不能调用 shaper"
        );

        // 同一个关闭配置的第二个 Renderer 输出逐像素一致（确定性基线）。
        let mut again = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0);
        again.draw_without_cursor(&frame);
        assert_eq!(
            disabled.pixels(),
            again.pixels(),
            "关闭 shaping 的 CPU 路径输出必须稳定可复现"
        );

        // 关闭时 `=>` 仍是两个独立逐字符字形，而不是一个跨格连字：每一格
        // 的像素必须与只渲染该字符的单格画面完全一致。
        let cell_w = disabled.cell_w;
        let cell_h = disabled.cell_h;
        assert!(ink(&disabled, 0, cell_w, 0, cell_h) > 0);
        assert!(ink(&disabled, cell_w, 2 * cell_w, 0, cell_h) > 0);
        assert_eq!(ink(&disabled, 2 * cell_w, cols * cell_w, 0, cell_h), 0);
        for (col, ch) in [(0usize, '='), (1usize, '>')] {
            let mut single = blank_frame(cols, 1);
            single.full = true;
            put_ascii(&mut single, 0, col, ch, 0x00ff_ffff, theme.bg());
            let mut single_renderer =
                Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0);
            single_renderer.draw_without_cursor(&single);
            for y in 0..cell_h {
                for x in col * cell_w..(col + 1) * cell_w {
                    assert_eq!(
                        disabled.pixels()[y * disabled.width + x],
                        single_renderer.pixels()[y * single_renderer.width + x],
                        "关闭 shaping 时 {ch:?} 在第 {col} 格的像素必须与逐字符一致 (x={x}, y={y})"
                    );
                }
            }
        }

        // 开启 shaping 后（JBM 才有替换）输出必须不同；若主机字体无连字则跳过。
        if fonts.font_path.to_lowercase().contains("jetbrains") {
            let mut enabled =
                Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0)
                    .with_ligatures(true);
            enabled.draw_without_cursor(&frame);
            assert_eq!(enabled.last_ligature_groups, 1);
            assert_eq!(enabled.last_suppressed_cells, 1);
            assert_ne!(
                disabled.pixels(),
                enabled.pixels(),
                "JBM 开启 shaping 应改变 `=>` 的像素"
            );
        }
    }

    #[test]
    fn cpu_shaping_disabled_matches_enabled_for_no_ligature_font() {
        let opts = crate::glyph::FontOptions {
            family: "DejaVu Sans Mono".into(),
            ..Default::default()
        };
        let Some(fonts) = FontSet::load_with(15.0, &opts) else {
            eprintln!("跳过：系统没有 DejaVu Sans Mono");
            return;
        };
        if !fonts.font_path.to_lowercase().contains("dejavu") {
            eprintln!("跳过：族名 DejaVu Sans Mono 未解析到 DejaVu 字体");
            return;
        }
        let fonts = Rc::new(fonts);
        let theme = Theme::default();
        let line = "=> != -> == === <=> [a] (b)";
        let cols = line.chars().count() + 2;
        let mut frame = blank_frame(cols, 1);
        frame.full = true;
        put_line(&mut frame, 0, line, 0x00ff_ffff, theme.bg());

        let mut disabled = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0);
        let mut enabled = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0)
            .with_ligatures(true);
        assert!(!disabled.ligatures_enabled());
        assert!(enabled.ligatures_enabled());
        disabled.draw_without_cursor(&frame);
        enabled.draw_without_cursor(&frame);
        assert_eq!(disabled.last_ligature_groups, 0);
        assert_eq!(
            enabled.last_ligature_groups, 0,
            "DejaVu 无替换不应产生连字组"
        );
        assert_eq!(enabled.last_suppressed_cells, 0);
        assert_eq!(
            disabled.pixels(),
            enabled.pixels(),
            "无连字字体开启/关闭 shaping 必须逐像素一致"
        );
    }

    #[test]
    fn cpu_jetbrains_mono_ligatures_span_two_cells() {
        let Some(fonts) = require_jetbrains_fonts() else {
            return;
        };
        let theme = Theme::default();
        let cols = 6;
        let px = fonts.size.round().clamp(1.0, u16::MAX as f32) as u16;
        for text in ["=>", "!="] {
            let mut frame = blank_frame(cols, 1);
            frame.full = true;
            put_line(&mut frame, 0, text, 0x00ff_ffff, theme.bg());

            // Plan-level proof: one Start group spans both cells, covered cell
            // is suppressed, and exactly one rasterized glyph is non-empty.
            let mut probe = GlyphCache::default();
            let plans = build_row_shape_plans(
                &fonts,
                &mut probe,
                fonts.cell_w,
                px,
                &frame,
                0,
                cols,
                None,
                None,
            );
            let mut visible = 0usize;
            match plans[0].as_ref() {
                Some(CellShape::Start { glyphs, span_cells }) => {
                    assert_eq!(*span_cells, 2, "{text:?} 应跨两格");
                    for glyph in glyphs {
                        if probe
                            .get_glyph_id(&fonts, glyph.glyph_id, Style::Regular)
                            .is_some()
                        {
                            visible += 1;
                        }
                    }
                }
                other => panic!("{text:?} 首格应是 shaping Start，实际 {other:?}"),
            }
            assert_eq!(visible, 1, "{text:?} 只应画一个可见 glyph");
            assert!(
                matches!(plans[1].as_ref(), Some(CellShape::Covered)),
                "{text:?} 第二格应被抑制"
            );
            assert!(plans[2..].iter().all(Option::is_none));

            let mut enabled =
                Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0)
                    .with_ligatures(true);
            enabled.draw_without_cursor(&frame);
            assert_eq!(enabled.last_ligature_groups, 1, "{text:?} 应生成一个连字组");
            assert_eq!(enabled.last_suppressed_cells, 1, "{text:?} 应抑制覆盖格");
            let cell_w = enabled.cell_w;
            let cell_h = enabled.cell_h;
            assert!(
                ink(&enabled, 0, cell_w, 0, cell_h) > 0
                    && ink(&enabled, cell_w, 2 * cell_w, 0, cell_h) > 0,
                "{text:?} 连字墨迹必须覆盖两格"
            );
            assert_eq!(ink(&enabled, 2 * cell_w, cols * cell_w, 0, cell_h), 0);

            let mut disabled =
                Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0);
            disabled.draw_without_cursor(&frame);
            assert_eq!(disabled.last_ligature_groups, 0);
            assert_ne!(
                enabled.pixels(),
                disabled.pixels(),
                "{text:?} 开启连字必须改变像素"
            );
        }
    }

    #[test]
    fn cpu_ligature_preserves_backgrounds_selection_underline_and_cursor() {
        let Some(fonts) = require_jetbrains_fonts() else {
            return;
        };
        let theme = Theme::default();
        let cols = 6;

        // 1) Per-cell backgrounds survive shaping; ink spans both cells.
        let mut frame = blank_frame(cols, 1);
        frame.full = true;
        let bg0 = 0x0011_2233;
        let bg1 = 0x0044_5566;
        put_ascii(&mut frame, 0, 0, '=', 0x00ff_ffff, bg0);
        put_ascii(&mut frame, 0, 1, '>', 0x00ff_ffff, bg1);
        let mut renderer = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0)
            .with_ligatures(true);
        renderer.draw_without_cursor(&frame);
        assert_eq!(renderer.last_ligature_groups, 1);
        assert_eq!(renderer.last_suppressed_cells, 1);
        let cell_w = renderer.cell_w;
        let cell_h = renderer.cell_h;
        assert_eq!(pixel(&renderer, 0, cell_h - 1), pack(bg0), "左格背景被覆盖");
        assert_eq!(
            pixel(&renderer, cell_w, cell_h - 1),
            pack(bg1),
            "被抑制的右格背景必须保留"
        );
        let non_bg = |x0: usize, x1: usize, bg: u32| {
            (0..cell_h).any(|y| (x0..x1).any(|x| pixel(&renderer, x, y) != bg))
        };
        assert!(non_bg(0, cell_w, pack(bg0)), "连字左半无墨迹");
        assert!(non_bg(cell_w, 2 * cell_w, pack(bg1)), "连字右半无墨迹");

        // 2) Selection overlay on the covered cell is painted before the shaped
        // glyph and survives in the covered cell's background; underline is
        // still drawn across both cells.
        let mut frame = blank_frame(cols, 1);
        frame.full = true;
        let bg0 = 0x0033_4455;
        let sel_bg = 0x0011_2233;
        // Selection swaps fg/bg: right cell resolves to white foreground on
        // the selection background `sel_bg`, matching the left cell's white
        // foreground so the two cells stay in one shaped run.
        put_ascii(&mut frame, 0, 0, '=', 0x00ff_ffff, bg0);
        put_ascii(&mut frame, 0, 1, '>', 0x0011_2233, 0x00ff_ffff);
        frame.cells[0].flags |= flags::UNDERLINE;
        frame.cells[1].flags |= flags::UNDERLINE;
        frame.selection = Some(Span {
            start_line: 0,
            start_col: 1,
            end_line: 0,
            end_col: 1,
        });
        let mut renderer = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0)
            .with_ligatures(true);
        renderer.draw_without_cursor(&frame);
        assert_eq!(renderer.last_ligature_groups, 1);
        assert_eq!(renderer.last_suppressed_cells, 1);
        assert_eq!(pixel(&renderer, 0, cell_h - 1), pack(bg0));
        assert_eq!(
            pixel(&renderer, cell_w, cell_h - 1),
            pack(sel_bg),
            "覆盖格的选区背景必须保留"
        );
        let selected_pixels = (0..cell_h)
            .flat_map(|y| (cell_w..2 * cell_w).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(&renderer, x, y) == pack(sel_bg))
            .count();
        assert!(
            selected_pixels > cell_w * cell_h / 2,
            "右格大部分应是选区背景，实际 {selected_pixels}/{}",
            cell_w * cell_h
        );
        assert!(
            non_bg(cell_w, 2 * cell_w, pack(sel_bg)),
            "选区背景上应能看到连字墨迹"
        );
        let fg = pack(0x00ff_ffff);
        for x in 0..2 * cell_w {
            assert_eq!(
                pixel(&renderer, x, cell_h - 2),
                fg,
                "覆盖格也必须保留 underline（x={x}）"
            );
        }

        // 3) Cursor geometry/overlay is unchanged on a ligature row; a block
        // cursor on the covered cell is still painted.
        let mut frame = blank_frame(cols, 1);
        frame.full = true;
        put_line(&mut frame, 0, "=>", 0x00ff_ffff, theme.bg());
        frame.cursor = xtervo_core::CursorState {
            line: 0,
            col: 1,
            shape: CursorShape::Block,
            visible: true,
        };
        let cursor_color = 0x00ff_0000;
        let mut renderer = Renderer::new(fonts.clone(), cols, 1, theme.bg(), cursor_color, 1.0)
            .with_ligatures(true);
        renderer.draw(&frame);
        assert_eq!(renderer.last_ligature_groups, 1);
        assert_eq!(renderer.last_suppressed_cells, 1);
        let cursor_pixels = (0..cell_h)
            .flat_map(|y| (cell_w..2 * cell_w).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(&renderer, x, y) == pack(cursor_color))
            .count();
        assert!(cursor_pixels > 0, "被连字覆盖的格子上 block 光标仍须绘制");
        let (_buffer, rect) = renderer.cursor_buffer(&frame).expect("光标 overlay");
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (cell_w as f32, 0.0, cell_w as f32, cell_h as f32)
        );
    }

    #[test]
    fn cpu_ligature_row_damage_matches_full_redraw() {
        let Some(fonts) = require_jetbrains_fonts() else {
            return;
        };
        let theme = Theme::default();
        let (cols, rows) = (8, 2);
        let mut frame = blank_frame(cols, rows);
        frame.full = true;
        put_line(&mut frame, 0, "=>", 0x00ff_ffff, theme.bg());
        put_line(&mut frame, 1, "!=", 0x00ff_ffff, theme.bg());

        let mut incremental =
            Renderer::new(fonts.clone(), cols, rows, theme.bg(), theme.cursor(), 1.0)
                .with_ligatures(true);
        incremental.draw_without_cursor(&frame);
        assert_eq!(incremental.last_ligature_groups, 2);
        assert_eq!(incremental.last_suppressed_cells, 2);

        // Row 0 loses its ligature (`=>` -> `=a`); row 1 keeps `!=` untouched.
        frame.cells[1].ch = 'a' as u32;
        frame.full = false;
        frame.damage = vec![xtervo_core::LineDamage {
            line: 0,
            left: 0,
            right: (cols - 1) as u16,
        }];
        incremental.draw_without_cursor(&frame);
        assert_eq!(incremental.last_draw_rows, 1, "单行 damage 只重绘一行");
        assert_eq!(incremental.last_ligature_groups, 0, "第 0 行已无连字");

        let mut fresh = Renderer::new(fonts.clone(), cols, rows, theme.bg(), theme.cursor(), 1.0)
            .with_ligatures(true);
        let mut reference = frame.clone();
        reference.full = true;
        reference.damage.clear();
        fresh.draw_without_cursor(&reference);
        assert_eq!(
            incremental.pixels(),
            fresh.pixels(),
            "连字行局部重绘必须与整屏重绘逐像素一致"
        );
    }

    #[test]
    fn cpu_shaping_keeps_wide_combining_fallback_and_emoji_unchanged() {
        let fonts = crate::test_support::require_test_fonts();
        let theme = Theme::default();
        let cols = 12;
        let mut frame = blank_frame(cols, 1);
        frame.full = true;
        let mut wide = CellData::default();
        wide.ch = '你' as u32;
        wide.fg = 0x00ff_ffff;
        wide.bg = theme.bg();
        wide.flags = flags::WIDE_CHAR;
        frame.put(0, wide, None);
        let mut spacer = CellData::default();
        spacer.flags = flags::WIDE_CHAR_SPACER;
        spacer.bg = theme.bg();
        frame.put(1, spacer, None);
        let mut comb = CellData::default();
        comb.ch = 'x' as u32;
        comb.fg = 0x00ff_ffff;
        comb.bg = theme.bg();
        frame.put_zerowidth(2, comb, None, &['\u{301}']);
        let mut arrow = CellData::default();
        arrow.ch = '→' as u32;
        arrow.fg = 0x00ff_ffff;
        arrow.bg = theme.bg();
        frame.put(3, arrow, None);
        let mut emoji = CellData::default();
        emoji.ch = '😀' as u32;
        emoji.fg = 0x00ff_ffff;
        emoji.bg = theme.bg();
        emoji.flags = flags::WIDE_CHAR;
        frame.put(4, emoji, None);
        let mut spacer2 = CellData::default();
        spacer2.flags = flags::WIDE_CHAR_SPACER;
        spacer2.bg = theme.bg();
        frame.put(5, spacer2, None);

        let mut disabled = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0);
        let mut enabled = Renderer::new(fonts.clone(), cols, 1, theme.bg(), theme.cursor(), 1.0)
            .with_ligatures(true);
        disabled.draw_without_cursor(&frame);
        enabled.draw_without_cursor(&frame);
        assert_eq!(enabled.last_ligature_groups, 0);
        assert_eq!(enabled.last_suppressed_cells, 0);
        assert_eq!(
            disabled.pixels(),
            enabled.pixels(),
            "CJK/宽字符/组合音标/回退/emoji 必须保持原逐字符路径"
        );
    }

    #[test]
    fn cpu_ligature_matches_gpu_reference_geometry_and_ink() {
        let Some(fonts) = require_jetbrains_fonts() else {
            return;
        };
        let theme = Theme::default();
        let (cols, rows) = (4, 1);
        let mut frame = blank_frame(cols, rows);
        frame.full = true;
        put_line(&mut frame, 0, "=>", 0x00ff_ffff, theme.bg());

        let mut cpu = Renderer::new(fonts.clone(), cols, rows, theme.bg(), theme.cursor(), 1.0)
            .with_ligatures(true);
        cpu.draw_without_cursor(&frame);
        assert_eq!(cpu.last_ligature_groups, 1);
        assert_eq!(cpu.last_suppressed_cells, 1);

        let Ok(gpu) = xtervo_render_wgpu::request_headless_gpu() else {
            if std::env::var_os("XTERVO_TEST_STRICT_GPU").is_some()
                || std::env::var_os("XTERVO_TEST_STRICT_FONTS").is_some()
            {
                panic!(
                    "CPU/GPU reference test requires a headless wgpu adapter;                      strict test mode refuses to skip"
                );
            }
            eprintln!("跳过 CPU/GPU 参考对比：当前环境没有 headless wgpu adapter");
            return;
        };
        let paths = cpu.font_paths();
        let mut gpu_renderer = xtervo_render_wgpu::GpuTextRenderer::with_font_paths(
            gpu.device.clone(),
            gpu.queue.clone(),
            paths[0],
            Some(std::path::Path::new(paths[1])),
            Some(std::path::Path::new(paths[2])),
            Some(std::path::Path::new(paths[3])),
            xtervo_render_wgpu::AtlasConfig::default().with_ligatures(true),
        )
        .expect("create GPU renderer with CPU font paths");
        let width = cpu.width as u32;
        let height = cpu.height as u32;
        let target = xtervo_render_wgpu::TextTarget::new(
            &gpu.device,
            xtervo_scene::PhysicalSize { width, height },
        )
        .expect("GPU text target");
        let viewport = xtervo_scene::Viewport {
            cell_w: cpu.cell_w as f32,
            cell_h: cpu.cell_h as f32,
            cols,
            rows,
        };
        let scene = xtervo_scene::scene_from_frame(&frame, viewport);
        let batch = scene.text_batch().expect("scene text batch");
        let layout = xtervo_render_wgpu::TextLayout {
            origin_x: 0.0,
            origin_y: 0.0,
            cell_width: cpu.cell_w as f32,
            cell_height: cpu.cell_h as f32,
            font_size_px: cpu.font_size().round().clamp(1.0, u16::MAX as f32) as u16,
            baseline: cpu.baseline() as f32,
            default_background: Some(theme.bg() & 0x00ff_ffff),
        };
        let bg = theme.bg();
        let clear = [
            ((bg >> 16) & 0xff) as u8,
            ((bg >> 8) & 0xff) as u8,
            (bg & 0xff) as u8,
            255,
        ];
        let (stats, geometry) = gpu_renderer
            .render_with_geometry(
                &target,
                clear,
                &[xtervo_render_wgpu::TextSection::new(batch, layout)],
            )
            .expect("GPU render with shaping");
        assert_eq!(stats.ligature_quads, 1);
        assert_eq!(stats.suppressed_cells, 1);
        assert_eq!(stats.glyph_quads, 1);
        assert_eq!(geometry.glyphs.len(), 1);
        let rect = geometry.glyphs[0].rect;
        let second_x = (cpu.cell_w as f32).round();
        assert!(
            rect[0] < second_x && rect[0] + rect[2] > second_x,
            "GPU 连字 quad {:?} 应跨过格边界 x={second_x}",
            rect
        );
        assert!(rect[2] > cpu.cell_w as f32);

        let reference = xtervo_render_wgpu::rasterize_reference(
            width,
            height,
            clear,
            &geometry,
            gpu_renderer.atlas(),
        );
        let bg_px = pack(theme.bg());
        let mut cpu_left = 0usize;
        let mut cpu_right = 0usize;
        let mut gpu_left = 0usize;
        let mut gpu_right = 0usize;
        let mut xor = 0usize;
        let mut either = 0usize;
        for y in 0..height as usize {
            for x in 0..width as usize {
                let index = y * width as usize + x;
                let cpu_ink = cpu.pixels()[index] != bg_px;
                let off = index * 4;
                let gpu_ink = &reference.rgba[off..off + 4] != &clear[..];
                if cpu_ink {
                    if x < cpu.cell_w {
                        cpu_left += 1;
                    } else if x < 2 * cpu.cell_w {
                        cpu_right += 1;
                    }
                }
                if gpu_ink {
                    if x < cpu.cell_w {
                        gpu_left += 1;
                    } else if x < 2 * cpu.cell_w {
                        gpu_right += 1;
                    }
                }
                if cpu_ink || gpu_ink {
                    either += 1;
                    if cpu_ink != gpu_ink {
                        xor += 1;
                    }
                }
            }
        }
        assert!(cpu_left > 0 && cpu_right > 0, "CPU 连字应覆盖两格");
        assert!(gpu_left > 0 && gpu_right > 0, "GPU 参考连字应覆盖两格");
        let iou = if either == 0 {
            0.0
        } else {
            (either - xor) as f64 / either as f64
        };
        eprintln!(
            "CPU/GPU ref ligature ink: cpu=({cpu_left},{cpu_right}) \
             gpu=({gpu_left},{gpu_right}) iou={iou:.4} xor={xor} either={either}"
        );
        assert!(
            iou >= 0.95,
            "CPU 与 GPU 参考几何的 ink mask IoU 过低: {iou:.4} (xor={xor}, either={either})"
        );
    }
}
