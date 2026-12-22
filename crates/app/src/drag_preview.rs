// SPDX-License-Identifier: GPL-3.0-only
//! X11 Tab 拖出即时预览浮窗。
//!
//! 不画在源窗口内的 Slint overlay（会被窗口边界裁剪），而是用 x11rb 创建
//! override-redirect 小窗：不受 WM 管理、不抢焦点、可跨出源窗口跟随根坐标
//! 指针；入场 scale 动画 + 合并目标脉冲提示；松手/取消时销毁。
//!
//! 视觉：方案 1「直角迷你终端窗」——无圆角、无高亮外边框，标题条 + 提示区，
//! 颜色取自当前主题 `UiColors`。合成器 + depth-32 ARGB visual 可用时画硬阴影/
//! 软阴影并透明混合；否则退回不透明直角窗口（无阴影，窗口即卡片本体）。
//!
//! 线程模型：UI 线程只做文本光栅化 + 发轻量命令；独立 X11 线程持有连接，
//! 每 8ms 轮询指针更新位置/动画并 PutImage。Wayland 不走这里（原生 DnD）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use fontdue::{Font, FontSettings};
use xtervo_core::UiColors;

const CARD_W: u32 = 254;
const CARD_H: u32 = 70;
const TITLEBAR_H: i32 = 27;
const PREVIEW_TITLE: &str = "xtervo-drag-preview";

// ARGB 透明窗口的阴影留白（左/上/右/下）。
const SHADOW_PAD_L: u32 = 18;
const SHADOW_PAD_T: u32 = 16;
const SHADOW_PAD_R: u32 = 28;
const SHADOW_PAD_B: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragPreviewMode {
    /// 松手后拖出新窗口
    TearOff,
    /// 指针在另一个 xtervo 窗口上
    Merge,
    /// 单 Tab 窗口：不能新建窗口，只能合并到其他窗口
    NeedOtherWindow,
}

#[derive(Default)]
struct UiPreviewState {
    visible: bool,
    key: String,
}

static UI_STATE: OnceLock<Mutex<UiPreviewState>> = OnceLock::new();
static TX: OnceLock<Option<Sender<Cmd>>> = OnceLock::new();

enum Cmd {
    Show {
        w: u32,
        h: u32,
        pixels: Vec<u8>,
        mode: &'static str,
    },
    UpdatePixels {
        w: u32,
        h: u32,
        pixels: Vec<u8>,
        mode: &'static str,
    },
    Hide,
}

fn ui_state() -> &'static Mutex<UiPreviewState> {
    UI_STATE.get_or_init(|| Mutex::new(UiPreviewState::default()))
}

/// UI 线程调用：指针在源窗口外时显示/更新预览；相同标题+提示+主题不重复发送
/// 命令（位置由预览线程自己查询根指针持续跟随）。
pub fn update(title: &str, mode: DragPreviewMode, zh: bool, theme: UiColors) {
    let hint = match (mode, zh) {
        (DragPreviewMode::TearOff, true) => "松开拖出新窗口",
        (DragPreviewMode::TearOff, false) => "Release to tear off",
        (DragPreviewMode::Merge, true) => "松开合并到此窗口",
        (DragPreviewMode::Merge, false) => "Release to merge",
        (DragPreviewMode::NeedOtherWindow, true) => "拖到其他窗口合并",
        (DragPreviewMode::NeedOtherWindow, false) => "Drop on another window",
    };
    let chip = match (mode, zh) {
        (DragPreviewMode::TearOff, true) => "新窗口",
        (DragPreviewMode::TearOff, false) => "New",
        (DragPreviewMode::Merge, true) => "合并",
        (DragPreviewMode::Merge, false) => "Merge",
        (DragPreviewMode::NeedOtherWindow, true) => "换窗口",
        (DragPreviewMode::NeedOtherWindow, false) => "Switch",
    };
    let key = format!(
        "{title}\0{hint}\0{chip}\0{:x},{:x},{:x},{:x},{:x},{:x}",
        theme.bg, theme.raise, theme.border, theme.text, theme.muted, theme.accent
    );
    let mut st = ui_state().lock().unwrap();
    if st.visible && st.key == key {
        return;
    }
    let render_started = Instant::now();
    let (w, h, pixels) = render_card(title, hint, chip, mode, zh, theme);
    let render_ms = render_started.elapsed().as_millis();
    if render_ms >= 30 {
        eprintln!("[drag-preview] render took {render_ms}ms");
    }
    let mode_name = match mode {
        DragPreviewMode::TearOff => "tear-off",
        DragPreviewMode::Merge => "merge",
        DragPreviewMode::NeedOtherWindow => "need-other",
    };
    let cmd = if st.visible {
        Cmd::UpdatePixels {
            w,
            h,
            pixels,
            mode: mode_name,
        }
    } else {
        Cmd::Show {
            w,
            h,
            pixels,
            mode: mode_name,
        }
    };
    st.visible = true;
    st.key = key;
    drop(st);
    if let Some(tx) = sender() {
        let _ = tx.send(cmd);
    }
}

/// 隐藏并销毁预览窗；重复调用安全。
pub fn hide() {
    let mut st = ui_state().lock().unwrap();
    let was = st.visible;
    st.visible = false;
    st.key.clear();
    drop(st);
    if was {
        if let Some(tx) = sender() {
            let _ = tx.send(Cmd::Hide);
        }
    }
}

fn sender() -> Option<&'static Sender<Cmd>> {
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("xtervo-drag-preview".into())
            .spawn(move || worker(rx))
            .ok()
            .map(|_| tx)
    })
    .as_ref()
}

// ---------------------------------------------------------------------------
// 卡片渲染（UI 线程，结果缓存在线程局部 Painter；每帧只跑一次）
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CachedGlyph {
    w: usize,
    h: usize,
    left: i32,
    top: i32,
    advance: f32,
    bitmap: Vec<u8>,
}

struct PreviewLine {
    font: Option<Font>,
    fallback: Option<Font>,
    fallback_tried: bool,
    size: f32,
    cache: HashMap<char, Option<CachedGlyph>>,
}

struct Painter {
    title: PreviewLine,
    hint: PreviewLine,
}

thread_local! {
    // 字体缓存只在 UI 线程使用；每张卡片只光栅化十来个字形。
    static PAINTER: RefCell<Option<Painter>> = const { RefCell::new(None) };
}

fn load_font_file(paths: &[&str]) -> Option<Font> {
    for path in paths {
        if !Path::new(path).is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
            return Some(font);
        }
    }
    None
}

fn load_primary_font(bold: bool) -> Option<Font> {
    // 优先系统无衬线字体（只解析单个 face，避免 FontSet 四份 face 的启动开销）。
    let candidates: &[&str] = if bold {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Bold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansMono-Bold.ttf",
        ]
    } else {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
        ]
    };
    load_font_file(candidates)
}

fn load_fallback_font() -> Option<Font> {
    // CJK 回退字体按需加载（只在标题/提示含非拉丁字符时）。
    load_font_file(&[
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ])
}

impl PreviewLine {
    fn new(size: f32, bold: bool) -> Self {
        Self {
            font: load_primary_font(bold),
            fallback: None,
            fallback_tried: false,
            size,
            cache: HashMap::new(),
        }
    }

    fn primary_advance(&self, ch: char) -> f32 {
        self.font
            .as_ref()
            .map(|f| f.metrics(ch, self.size).advance_width)
            .unwrap_or(self.size * 0.55)
    }

    fn rasterize_font(font: &Font, ch: char, size: f32) -> Option<CachedGlyph> {
        let m = font.metrics(ch, size);
        if m.width == 0 || m.height == 0 {
            return None;
        }
        let (m, bitmap) = font.rasterize(ch, size);
        if m.width == 0 || m.height == 0 || bitmap.is_empty() {
            return None;
        }
        Some(CachedGlyph {
            w: m.width,
            h: m.height,
            left: m.xmin,
            top: -(m.ymin + m.height as i32),
            advance: m.advance_width,
            bitmap,
        })
    }

    fn ensure_fallback(&mut self) {
        if self.fallback_tried {
            return;
        }
        self.fallback_tried = true;
        self.fallback = load_fallback_font();
    }

    fn glyph(&mut self, ch: char) -> Option<CachedGlyph> {
        if let Some(cached) = self.cache.get(&ch) {
            return cached.clone();
        }
        let mut glyph = None;
        if let Some(font) = self.font.as_ref() {
            if font.has_glyph(ch) {
                glyph = Self::rasterize_font(font, ch, self.size);
            }
        }
        if glyph.is_none() && !ch.is_ascii() {
            self.ensure_fallback();
            if let Some(font) = self.fallback.as_ref() {
                if font.has_glyph(ch) {
                    glyph = Self::rasterize_font(font, ch, self.size);
                }
            }
        }
        self.cache.insert(ch, glyph.clone());
        glyph
    }

    /// 取字符 advance；空白/缺字按主字体度量前进，不触发字形光栅化。
    fn advance(&mut self, ch: char) -> f32 {
        if ch.is_whitespace() || ch.is_control() {
            return self.primary_advance(ch);
        }
        match self.glyph(ch) {
            Some(g) => g.advance,
            None => self.primary_advance(ch),
        }
    }
}

fn with_painter<R>(f: impl FnOnce(&mut Painter) -> R) -> Option<R> {
    PAINTER.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.is_none() {
            let t0 = Instant::now();
            let painter = Painter {
                title: PreviewLine::new(12.5, true),
                hint: PreviewLine::new(10.5, false),
            };
            if t0.elapsed().as_millis() >= 20 {
                eprintln!(
                    "[drag-preview] font load took {}ms",
                    t0.elapsed().as_millis()
                );
            }
            *guard = Some(painter);
        }
        guard.as_mut().map(f)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const WHITE: Rgb = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    const TEAR: Rgb = Rgb {
        r: 134,
        g: 170,
        b: 203,
    };
    const MERGE: Rgb = Rgb {
        r: 156,
        g: 196,
        b: 125,
    };
    const NEED: Rgb = Rgb {
        r: 217,
        g: 164,
        b: 65,
    };

    fn from_u32(v: u32) -> Self {
        Self {
            r: ((v >> 16) & 0xff) as u8,
            g: ((v >> 8) & 0xff) as u8,
            b: (v & 0xff) as u8,
        }
    }
    fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb {
            r: m(self.r, other.r),
            g: m(self.g, other.g),
            b: m(self.b, other.b),
        }
    }
    fn lighten(self, t: f32) -> Rgb {
        self.mix(Rgb::WHITE, t)
    }
    fn darken(self, t: f32) -> Rgb {
        self.mix(Rgb { r: 0, g: 0, b: 0 }, t)
    }
    fn luma(self) -> f32 {
        (0.299 * self.r as f32 + 0.587 * self.g as f32 + 0.114 * self.b as f32) / 255.0
    }
}

struct Canvas {
    w: u32,
    h: u32,
    rgb: Vec<Rgb>,
}

impl Canvas {
    fn new(w: u32, h: u32, bg: Rgb) -> Self {
        Self {
            w,
            h,
            rgb: vec![bg; (w * h) as usize],
        }
    }

    fn px(&mut self, x: i32, y: i32, c: Rgb, alpha: u8) {
        if alpha == 0 || x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let idx = (y as u32 * self.w + x as u32) as usize;
        if alpha == 255 {
            self.rgb[idx] = c;
            return;
        }
        let dst = self.rgb[idx];
        let a = alpha as u32;
        let inv = 255 - a;
        let blend = |s: u8, d: u8| ((s as u32 * a + d as u32 * inv) / 255) as u8;
        self.rgb[idx] = Rgb {
            r: blend(c.r, dst.r),
            g: blend(c.g, dst.g),
            b: blend(c.b, dst.b),
        };
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        self.fill_alpha(x, y, w, h, c, 255);
    }

    fn fill_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb, alpha: u8) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.px(xx, yy, c, alpha);
            }
        }
    }

    fn vgradient(&mut self, x: i32, y: i32, w: i32, h: i32, top: Rgb, bottom: Rgb) {
        if h <= 0 {
            return;
        }
        for row in 0..h {
            let t = row as f32 / (h - 1).max(1) as f32;
            let c = top.mix(bottom, t);
            self.fill(x, y + row, w, 1, c);
        }
    }

    /// 1px 直角描边（无圆角），用于模式标签。
    fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb, alpha: u8) {
        self.fill_alpha(x, y, w, 1, c, alpha);
        self.fill_alpha(x, y + h - 1, w, 1, c, alpha);
        self.fill_alpha(x, y, 1, h, c, alpha);
        self.fill_alpha(x + w - 1, y, 1, h, c, alpha);
    }

    /// 抗锯齿线段（距离场覆盖率），用于 14px 线性图标。
    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thick: f32, c: Rgb, alpha: u8) {
        let pad = thick * 0.5 + 1.5;
        let min_x = (x0.min(x1) - pad).floor() as i32;
        let max_x = (x0.max(x1) + pad).ceil() as i32;
        let min_y = (y0.min(y1) - pad).floor() as i32;
        let max_y = (y0.max(y1) + pad).ceil() as i32;
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = dx * dx + dy * dy;
        let half = thick * 0.5;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
                    continue;
                }
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                let t = if len2 > 0.0001 {
                    (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = x0 + dx * t;
                let cy = y0 + dy * t;
                let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.px(x, y, c, (cov * alpha as f32).round() as u8);
                }
            }
        }
    }

    fn to_bgrx(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.w * self.h * 4) as usize);
        for p in &self.rgb {
            out.extend_from_slice(&[p.b, p.g, p.r, 255]);
        }
        out
    }
}

fn text_width(line: &mut PreviewLine, text: &str) -> f32 {
    text.chars().map(|ch| line.advance(ch)).sum()
}

fn fit_text(line: &mut PreviewLine, text: &str, max_w: f32) -> String {
    if text_width(line, text) <= max_w {
        return text.to_string();
    }
    let ell = "...";
    let ell_w = text_width(line, ell);
    let mut out = String::new();
    let mut width = 0.0f32;
    for ch in text.chars() {
        let adv = line.advance(ch);
        if width + adv + ell_w > max_w {
            break;
        }
        width += adv;
        out.push(ch);
    }
    out.push_str(ell);
    out
}

fn draw_text(
    canvas: &mut Canvas,
    line: &mut PreviewLine,
    x: i32,
    baseline: i32,
    text: &str,
    color: Rgb,
    max_w: f32,
) {
    let fitted = fit_text(line, text, max_w);
    let mut pen_x = x as f32;
    for ch in fitted.chars() {
        if ch.is_whitespace() || ch.is_control() {
            pen_x += line.advance(ch);
            continue;
        }
        let advance = match line.glyph(ch) {
            Some(g) => {
                let gx = pen_x.round() as i32 + g.left;
                let gy = baseline + g.top;
                for row in 0..g.h {
                    for col in 0..g.w {
                        let a = g.bitmap[row * g.w + col];
                        if a != 0 {
                            canvas.px(gx + col as i32, gy + row as i32, color, a);
                        }
                    }
                }
                g.advance
            }
            None => line.primary_advance(ch),
        };
        pen_x += advance;
    }
}

/// 垂直中心居中的单行绘制（左对齐 x）。
fn draw_text_vcenter(
    canvas: &mut Canvas,
    line: &mut PreviewLine,
    x: i32,
    center_y: f32,
    text: &str,
    color: Rgb,
    max_w: f32,
) {
    // 无衬线字体大写/中文视觉中心约在基线上方 0.35em。
    let baseline = (center_y + line.size * 0.35).round() as i32;
    draw_text(canvas, line, x, baseline, text, color, max_w);
}

fn draw_text_centered(
    canvas: &mut Canvas,
    line: &mut PreviewLine,
    center_x: f32,
    center_y: f32,
    text: &str,
    color: Rgb,
) {
    let w = text_width(line, text);
    let x = (center_x - w / 2.0).round() as i32;
    draw_text_vcenter(canvas, line, x, center_y, text, color, w + 2.0);
}

fn draw_icon(canvas: &mut Canvas, x: f32, y: f32, size: f32, mode: DragPreviewMode, color: Rgb) {
    let s = size / 24.0;
    let p = |v: f32| v * s;
    let mut line = |x0: f32, y0: f32, x1: f32, y1: f32| {
        canvas.line(x + p(x0), y + p(y0), x + p(x1), y + p(y1), 1.35, color, 255);
    };
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32, line: &mut dyn FnMut(f32, f32, f32, f32)| {
        line(x0, y0, x1, y0);
        line(x1, y0, x1, y1);
        line(x1, y1, x0, y1);
        line(x0, y1, x0, y0);
    };
    match mode {
        DragPreviewMode::TearOff => {
            rect(3.5, 7.5, 15.5, 19.5, &mut line);
            line(9.0, 7.5, 9.0, 4.5);
            line(9.0, 4.5, 19.5, 4.5);
            line(19.5, 4.5, 19.5, 15.0);
            line(19.5, 15.0, 15.5, 15.0);
        }
        DragPreviewMode::Merge => {
            rect(3.5, 4.0, 11.5, 20.0, &mut line);
            line(11.5, 12.0, 20.0, 12.0);
            line(16.5, 8.5, 20.0, 12.0);
            line(20.0, 12.0, 16.5, 15.5);
        }
        DragPreviewMode::NeedOtherWindow => {
            rect(3.5, 5.0, 11.5, 19.0, &mut line);
            rect(12.5, 5.0, 20.5, 19.0, &mut line);
            line(11.5, 12.0, 12.5, 12.0);
        }
    }
}

struct CardPalette {
    mode: Rgb,
    mode_fg: Rgb,
    bar_top: Rgb,
    bar_bottom: Rgb,
    separator: Rgb,
    body: Rgb,
    body_top: Rgb,
    title: Rgb,
}

fn card_palette(mode: DragPreviewMode, ui: UiColors) -> CardPalette {
    let bg = Rgb::from_u32(ui.bg);
    let raise = Rgb::from_u32(ui.raise);
    let border = Rgb::from_u32(ui.border);
    let text = Rgb::from_u32(ui.text);
    let light = bg.luma() > 0.55;
    let base_mode = match mode {
        DragPreviewMode::TearOff => Rgb::TEAR,
        DragPreviewMode::Merge => Rgb::MERGE,
        DragPreviewMode::NeedOtherWindow => Rgb::NEED,
    };
    let mode_color = if light {
        base_mode.darken(0.22)
    } else {
        base_mode
    };
    let mode_fg = if light {
        mode_color
    } else {
        base_mode.mix(Rgb::WHITE, 0.35)
    };
    let body = bg.mix(raise, 0.18);
    CardPalette {
        mode: mode_color,
        mode_fg,
        bar_top: raise.lighten(0.07),
        bar_bottom: raise.lighten(0.008),
        separator: border.mix(body, 0.18),
        body,
        body_top: body.lighten(0.025),
        title: text.mix(Rgb::WHITE, 0.10),
    }
}

fn render_card(
    title: &str,
    hint: &str,
    chip: &str,
    mode: DragPreviewMode,
    zh: bool,
    ui: UiColors,
) -> (u32, u32, Vec<u8>) {
    let pal = card_palette(mode, ui);
    let title_text = if title.trim().is_empty() {
        if zh {
            "终端标签"
        } else {
            "Terminal tab"
        }
    } else {
        title.trim()
    };
    let mut canvas = Canvas::new(CARD_W, CARD_H, pal.body);
    // 直角卡片：无圆角、无高亮外边框；仅标题条渐变 + 分隔线 + 顶部内高光。
    canvas.vgradient(
        0,
        TITLEBAR_H,
        CARD_W as i32,
        CARD_H as i32 - TITLEBAR_H,
        pal.body_top,
        pal.body,
    );
    canvas.vgradient(
        0,
        0,
        CARD_W as i32,
        TITLEBAR_H - 1,
        pal.bar_top,
        pal.bar_bottom,
    );
    canvas.fill(0, TITLEBAR_H - 1, CARD_W as i32, 1, pal.separator);
    // 标题条最左侧 3px 模式色竖条。
    canvas.fill(0, 0, 3, TITLEBAR_H, pal.mode);

    with_painter(|painter| {
        let bar_center = (TITLEBAR_H - 1) as f32 / 2.0;
        // 右侧模式小标签（直角 1px 描边，不再画整圈外边框）。
        let chip_w = (text_width(&mut painter.hint, chip) + 10.0).ceil() as i32;
        let chip_h = 16;
        let chip_x = (CARD_W as i32 - 9 - chip_w).max(0);
        let chip_y = ((TITLEBAR_H - 1 - chip_h) / 2).max(0);
        canvas.fill_alpha(chip_x, chip_y, chip_w, chip_h, pal.mode, 26);
        canvas.stroke_rect(chip_x, chip_y, chip_w, chip_h, pal.mode, 96);
        draw_text_centered(
            &mut canvas,
            &mut painter.hint,
            chip_x as f32 + chip_w as f32 / 2.0,
            chip_y as f32 + chip_h as f32 / 2.0,
            chip,
            pal.mode_fg,
        );

        // 标题条小图标（14px 线性图标）。
        draw_icon(&mut canvas, 13.0, 6.0, 14.0, mode, pal.mode);
        let title_x = 35;
        let title_max = (chip_x - 8 - title_x).max(18) as f32;
        draw_text_vcenter(
            &mut canvas,
            &mut painter.title,
            title_x,
            bar_center,
            title_text,
            pal.title,
            title_max,
        );

        // 底部提示区：模式色提示文字。
        let body_center = (TITLEBAR_H as f32 + CARD_H as f32 - 1.0) / 2.0;
        draw_text_vcenter(
            &mut canvas,
            &mut painter.hint,
            12,
            body_center,
            hint,
            pal.mode_fg,
            (CARD_W - 24) as f32,
        );
    });
    (CARD_W, CARD_H, canvas.to_bgrx())
}

// ---------------------------------------------------------------------------
// ARGB 帧合成（透明阴影 + 不透明直角卡片）
// ---------------------------------------------------------------------------

fn box_blur(buf: &mut [f32], w: u32, h: u32, r: i32) {
    if w == 0 || h == 0 || r <= 0 {
        return;
    }
    let ww = w as usize;
    let hh = h as usize;
    let r = r as i32;
    let div = (2 * r + 1) as f32;
    let mut tmp = vec![0.0f32; ww * hh];
    for y in 0..hh {
        let row = y * ww;
        let mut sum = 0.0f32;
        for x in -r..=r {
            if x >= 0 && x < ww as i32 {
                sum += buf[row + x as usize];
            }
        }
        for x in 0..ww {
            tmp[row + x] = sum / div;
            let out_i = x as i32 - r;
            let in_i = x as i32 + r + 1;
            if out_i >= 0 {
                sum -= buf[row + out_i as usize];
            }
            if in_i < ww as i32 {
                sum += buf[row + in_i as usize];
            }
        }
    }
    for x in 0..ww {
        let mut sum = 0.0f32;
        for y in -r..=r {
            if y >= 0 && y < hh as i32 {
                sum += tmp[y as usize * ww + x];
            }
        }
        for y in 0..hh {
            buf[y * ww + x] = sum / div;
            let out_i = y as i32 - r;
            let in_i = y as i32 + r + 1;
            if out_i >= 0 {
                sum -= tmp[out_i as usize * ww + x];
            }
            if in_i < hh as i32 {
                sum += tmp[in_i as usize * ww + x];
            }
        }
    }
}

/// 把不透明 BGRX 卡片合成为带阴影留白的预乘 RGBA（B,G,R,A，阴影为黑+alpha）。
fn compose_argb_frame(card_bgrx: &[u8], cw: u32, ch: u32) -> (u32, u32, Vec<u8>) {
    let w = cw + SHADOW_PAD_L + SHADOW_PAD_R;
    let h = ch + SHADOW_PAD_T + SHADOW_PAD_B;
    let n = (w * h) as usize;
    let mut soft = vec![0.0f32; n];
    let sx0 = SHADOW_PAD_L as i32;
    let sy0 = SHADOW_PAD_T as i32 + 5;
    for y in sy0..sy0 + ch as i32 {
        for x in sx0..sx0 + cw as i32 {
            if x >= 0 && y >= 0 && x < w as i32 && y < h as i32 {
                soft[(y as u32 * w + x as u32) as usize] = 1.0;
            }
        }
    }
    box_blur(&mut soft, w, h, 8);
    box_blur(&mut soft, w, h, 8);

    let mut out = vec![0u8; n * 4];
    // 像素硬阴影（5,6 偏移，alpha 0.34）+ 柔和阴影。
    let hard_x0 = SHADOW_PAD_L as i32 + 5;
    let hard_y0 = SHADOW_PAD_T as i32 + 6;
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let i = (y as u32 * w + x as u32) as usize;
            let hard = if x >= hard_x0
                && x < hard_x0 + cw as i32
                && y >= hard_y0
                && y < hard_y0 + ch as i32
            {
                0.34f32
            } else {
                0.0f32
            };
            let soft_a = (soft[i] * 0.26).clamp(0.0, 1.0);
            let a = 1.0 - (1.0 - hard) * (1.0 - soft_a);
            let ai = (a * 255.0).round().clamp(0.0, 255.0) as u8;
            out[i * 4 + 3] = ai;
        }
    }
    // 直角卡片本体：完全不透明；无圆角、无高亮外边框。
    let cw_us = cw as usize;
    let ch_us = ch as usize;
    for y in 0..ch_us {
        for x in 0..cw_us {
            let si = (y * cw_us + x) * 4;
            let di = (((y as u32 + SHADOW_PAD_T) * w + (x as u32 + SHADOW_PAD_L)) * 4) as usize;
            if si + 3 < card_bgrx.len() {
                out[di] = card_bgrx[si];
                out[di + 1] = card_bgrx[si + 1];
                out[di + 2] = card_bgrx[si + 2];
                out[di + 3] = 255;
            }
        }
    }
    (w, h, out)
}

// ---------------------------------------------------------------------------
// X11 worker 线程
// ---------------------------------------------------------------------------

struct X11Preview {
    xid: u32,
    gc: u32,
    depth: u8,
    colormap: Option<u32>,
    argb: bool,
    card_w: u32,
    card_h: u32,
    base_w: u32,
    base_h: u32,
    pixels: Vec<u8>,
    mapped: bool,
    shown_at: Option<Instant>,
    pulse_at: Option<Instant>,
    last_rect: (i32, i32, u32, u32),
}

struct Worker {
    conn: x11rb::rust_connection::RustConnection,
    screen_num: usize,
    root: u32,
    screen_w: i32,
    screen_h: i32,
    argb_visual: Option<u32>,
    argb: bool,
    preview: Option<X11Preview>,
}

const ARGB_VISUAL_MASKS: (u32, u32, u32) = (0x00ff_0000, 0x0000_ff00, 0x0000_00ff);

fn find_argb_visual(
    conn: &x11rb::rust_connection::RustConnection,
    screen_num: usize,
) -> Option<u32> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::VisualClass;
    let screen = &conn.setup().roots[screen_num];
    for depth in &screen.allowed_depths {
        if depth.depth != 32 {
            continue;
        }
        for visual in &depth.visuals {
            if visual.class == VisualClass::TRUE_COLOR
                && visual.red_mask == ARGB_VISUAL_MASKS.0
                && visual.green_mask == ARGB_VISUAL_MASKS.1
                && visual.blue_mask == ARGB_VISUAL_MASKS.2
            {
                return Some(visual.visual_id);
            }
        }
    }
    None
}

fn has_compositor(conn: &x11rb::rust_connection::RustConnection, screen_num: usize) -> bool {
    use x11rb::protocol::xproto::ConnectionExt as _;
    let Ok(cookie) = conn.intern_atom(false, format!("_NET_WM_CM_S{screen_num}").as_bytes()) else {
        return false;
    };
    let Ok(reply) = cookie.reply() else {
        return false;
    };
    let Ok(owner_cookie) = conn.get_selection_owner(reply.atom) else {
        return false;
    };
    owner_cookie.reply().map(|r| r.owner != 0).unwrap_or(false)
}

fn worker(rx: Receiver<Cmd>) {
    use x11rb::connection::Connection;
    let (conn, screen_num) = match crate::xconn::connect() {
        Ok(v) => v,
        Err(error) => {
            eprintln!("[drag-preview] X11 连接失败，禁用拖拽预览: {error}");
            return;
        }
    };
    let (root, screen_w, screen_h) = {
        let screen = &conn.setup().roots[screen_num];
        (
            screen.root,
            screen.width_in_pixels as i32,
            screen.height_in_pixels as i32,
        )
    };
    let argb_visual = find_argb_visual(&conn, screen_num);
    let compositor = has_compositor(&conn, screen_num);
    let force_argb = std::env::var_os("XTERVO_DRAG_PREVIEW_ARGB").is_some();
    let force_opaque = std::env::var_os("XTERVO_DRAG_PREVIEW_OPAQUE").is_some();
    let argb = !force_opaque && argb_visual.is_some() && (compositor || force_argb);
    eprintln!(
        "[drag-preview] backend={} compositor={compositor}",
        if argb { "argb" } else { "opaque" }
    );
    let mut w = Worker {
        conn,
        screen_num,
        root,
        screen_w,
        screen_h,
        argb_visual,
        argb,
        preview: None,
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(8)) {
            Ok(cmd) => w.handle_cmd(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(cmd) = rx.try_recv() {
            w.handle_cmd(cmd);
        }
        w.tick();
    }
    w.destroy_preview();
}

impl Worker {
    fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Show { w, h, pixels, mode } => {
                self.destroy_preview();
                match self.create_window(w, h, pixels, mode) {
                    Ok(p) => {
                        self.preview = Some(p);
                    }
                    Err(error) => eprintln!("[drag-preview] 创建预览窗失败: {error}"),
                }
            }
            Cmd::UpdatePixels { w, h, pixels, mode } => {
                let frame = if self.argb {
                    let (fw, fh, p) = compose_argb_frame(&pixels, w, h);
                    (fw, fh, p)
                } else {
                    (w, h, pixels)
                };
                let xid = if let Some(p) = self.preview.as_mut() {
                    p.card_w = w;
                    p.card_h = h;
                    p.base_w = frame.0;
                    p.base_h = frame.1;
                    p.pixels = frame.2;
                    p.pulse_at = Some(Instant::now());
                    p.last_rect = (i32::MIN, i32::MIN, 0, 0);
                    Some(p.xid)
                } else {
                    None
                };
                if let Some(xid) = xid {
                    self.set_mode_prop(xid, mode);
                }
            }
            Cmd::Hide => {
                self.destroy_preview();
            }
        }
    }

    fn set_mode_prop(&self, xid: u32, mode: &str) {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
        let Ok(cookie) = self.conn.intern_atom(false, b"_XTERVO_DRAG_MODE") else {
            return;
        };
        let Ok(reply) = cookie.reply() else { return };
        let bytes = mode.as_bytes();
        let _ = self.conn.change_property(
            PropMode::REPLACE,
            xid,
            reply.atom,
            AtomEnum::STRING,
            8,
            bytes.len() as u32,
            bytes,
        );
    }

    fn create_window(
        &self,
        card_w: u32,
        card_h: u32,
        card_pixels: Vec<u8>,
        mode: &str,
    ) -> Result<X11Preview, String> {
        use x11rb::connection::Connection;
        use x11rb::protocol::shape::{self, SK, SO};
        use x11rb::protocol::xproto::{
            AtomEnum, BackingStore, ColormapAlloc, ConnectionExt as _, CreateGCAux,
            CreateWindowAux, EventMask, PropMode, WindowClass,
        };
        let (depth, visual, colormap, frame_w, frame_h, pixels) = if self.argb {
            let visual = self
                .argb_visual
                .ok_or_else(|| "no depth-32 visual".to_string())?;
            let cmap = self
                .conn
                .generate_id()
                .map_err(|e| format!("generate_id cmap: {e}"))?;
            self.conn
                .create_colormap(ColormapAlloc::NONE, cmap, self.root, visual)
                .map_err(|e| format!("create_colormap: {e}"))?
                .check()
                .map_err(|e| format!("create_colormap check: {e}"))?;
            let (fw, fh, p) = compose_argb_frame(&card_pixels, card_w, card_h);
            (32u8, visual, Some(cmap), fw, fh, p)
        } else {
            (
                self.conn.setup().roots[self.screen_num].root_depth,
                self.conn.setup().roots[self.screen_num].root_visual,
                None,
                card_w,
                card_h,
                card_pixels,
            )
        };
        let xid = self
            .conn
            .generate_id()
            .map_err(|e| format!("generate_id: {e}"))?;
        let mut aux = CreateWindowAux::new()
            .background_pixel(if self.argb { 0 } else { 0x002b2826 })
            .override_redirect(1u32)
            .event_mask(EventMask::EXPOSURE)
            .backing_store(BackingStore::ALWAYS);
        if let Some(cmap) = colormap {
            aux = aux.colormap(cmap).border_pixel(0);
        }
        self.conn
            .create_window(
                depth,
                xid,
                self.root,
                0,
                0,
                frame_w.max(1) as u16,
                frame_h.max(1) as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &aux,
            )
            .map_err(|e| format!("create_window: {e}"))?
            .check()
            .map_err(|e| format!("create_window check: {e}"))?;
        let gc = self
            .conn
            .generate_id()
            .map_err(|e| format!("generate_id gc: {e}"))?;
        self.conn
            .create_gc(gc, xid, &CreateGCAux::new().foreground(0))
            .map_err(|e| format!("create_gc: {e}"))?
            .check()
            .map_err(|e| format!("create_gc check: {e}"))?;

        // 测试/诊断可识别名称；xwininfo 读取 WM_NAME。
        let name = PREVIEW_TITLE.as_bytes();
        let _ = self.conn.change_property(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            8,
            name.len() as u32,
            name,
        );
        // 输入穿透：空 INPUT 区域，浮窗不接收指针事件。
        if let Ok(cookie) = shape::rectangles(
            &self.conn,
            SO::SET,
            SK::INPUT,
            x11rb::protocol::xproto::ClipOrdering::UNSORTED,
            xid,
            0,
            0,
            &[],
        ) {
            if let Err(error) = cookie.check() {
                eprintln!("[drag-preview] 设置输入穿透失败: {error}");
            }
        }
        self.set_mode_prop(xid, mode);
        let _ = self.conn.flush();
        Ok(X11Preview {
            xid,
            gc,
            depth,
            colormap: if self.argb { colormap } else { None },
            argb: self.argb,
            card_w,
            card_h,
            base_w: frame_w,
            base_h: frame_h,
            pixels,
            mapped: false,
            shown_at: Some(Instant::now()),
            pulse_at: None,
            last_rect: (i32::MIN, i32::MIN, 0, 0),
        })
    }

    fn destroy_preview(&mut self) {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::ConnectionExt as _;
        if let Some(p) = self.preview.take() {
            let _ = self.conn.destroy_window(p.xid);
            let _ = self.conn.free_gc(p.gc);
            if let Some(cmap) = p.colormap {
                let _ = self.conn.free_colormap(cmap);
            }
            let _ = self.conn.flush();
        }
    }

    fn tick(&mut self) {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::ConnectionExt as _;
        if self.preview.is_none() {
            // 非阻塞消费 Expose，保持事件队列不堆积。
            while let Ok(Some(_)) = self.conn.poll_for_event() {}
            let _ = self.conn.flush();
            return;
        }
        while let Ok(Some(_)) = self.conn.poll_for_event() {}
        let pointer = self
            .conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| (r.root_x as i32, r.root_y as i32));
        let Some((px, py)) = pointer else {
            return;
        };
        let now = Instant::now();
        let Some(p) = self.preview.as_mut() else {
            return;
        };
        let mut scale = 1.0f32;
        if let Some(started) = p.shown_at {
            let t = (now.duration_since(started).as_secs_f32() / 0.15).min(1.0);
            if t >= 1.0 {
                p.shown_at = None;
            } else {
                let e = 1.0 - (1.0 - t).powi(3);
                scale = 0.74 + 0.26 * e;
            }
        }
        if let Some(started) = p.pulse_at {
            let t = (now.duration_since(started).as_secs_f32() / 0.13).min(1.0);
            if t >= 1.0 {
                p.pulse_at = None;
            } else {
                scale += 0.045 * (std::f32::consts::PI * t).sin();
            }
        }
        let dw = ((p.base_w as f32 * scale).round() as i32).clamp(48, self.screen_w.max(48));
        let dh = ((p.base_h as f32 * scale).round() as i32).clamp(24, self.screen_h.max(24));
        let w = dw as u32;
        let h = dh as u32;
        // 卡片定位：让卡片中心相对指针的位置不随阴影留白变化。
        let sx = w as f32 / p.base_w.max(1) as f32;
        let sy = h as f32 / p.base_h.max(1) as f32;
        let (pad_l, pad_t) = if p.argb {
            (SHADOW_PAD_L as f32, SHADOW_PAD_T as f32)
        } else {
            (0.0, 0.0)
        };
        let card_screen_w = p.card_w as f32 * sx;
        let x_raw = px as f32 - card_screen_w / 2.0 + 12.0 - pad_l * sx;
        let y_raw = py as f32 + 18.0 - pad_t * sy;
        let x = (x_raw.round() as i32).clamp(0, (self.screen_w - dw).max(0));
        let y = (y_raw.round() as i32).clamp(0, (self.screen_h - dh).max(0));
        let rect = (x, y, w, h);
        let first = !p.mapped;
        let resized = rect != p.last_rect;
        if first {
            let _ = self.conn.map_window(p.xid);
            p.mapped = true;
        }
        if resized {
            let _ = self.conn.configure_window(
                p.xid,
                &x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .width(w)
                    .height(h),
            );
            p.last_rect = rect;
        }
        if resized || first {
            let scaled = if w == p.base_w && h == p.base_h {
                p.pixels.clone()
            } else {
                scale_bgrx(&p.pixels, p.base_w, p.base_h, w, h)
            };
            if let Err(error) = self.conn.put_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                p.xid,
                p.gc,
                w as u16,
                h as u16,
                0,
                0,
                0,
                p.depth,
                &scaled,
            ) {
                eprintln!("[drag-preview] put_image 失败: {error}");
            }
        }
        let _ = self.conn.flush();
    }
}

/// 双线性缩放 4 字节像素缓冲（不透明 BGRX 或预乘 BGRA 均逐通道缩放）。
fn scale_bgrx(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < (sw * sh * 4) as usize {
        return out;
    }
    let sx_ratio = sw as f32 / dw as f32;
    let sy_ratio = sh as f32 / dh as f32;
    let sample = |x: i32, y: i32, c: usize| -> f32 {
        let x = x.clamp(0, sw as i32 - 1) as usize;
        let y = y.clamp(0, sh as i32 - 1) as usize;
        src[(y * sw as usize + x) * 4 + c] as f32
    };
    for y in 0..dh {
        let fy = ((y as f32 + 0.5) * sy_ratio - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as i32;
        let ty = fy - y0 as f32;
        for x in 0..dw {
            let fx = ((x as f32 + 0.5) * sx_ratio - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as i32;
            let tx = fx - x0 as f32;
            let di = (y * dw + x) as usize * 4;
            for c in 0..4 {
                let a = sample(x0, y0, c) * (1.0 - tx) + sample(x0 + 1, y0, c) * tx;
                let b = sample(x0, y0 + 1, c) * (1.0 - tx) + sample(x0 + 1, y0 + 1, c) * tx;
                out[di + c] = (a * (1.0 - ty) + b * ty).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ui() -> UiColors {
        UiColors {
            bg: 0x00282828,
            surface: 0x0032302f,
            raise: 0x003c3836,
            hover: 0x00504945,
            border: 0x00504945,
            text: 0x00ebdbb2,
            subtext: 0x00d5c4a1,
            muted: 0x00a89984,
            accent: 0x00d79921,
            accent_text: 0x00282828,
            danger: 0x00fb4934,
        }
    }

    #[test]
    fn card_buffer_is_sharp_opaque_and_modes_differ() {
        let (w, h, tear) = render_card(
            "Terminal 1",
            "松开拖出新窗口",
            "新窗口",
            DragPreviewMode::TearOff,
            true,
            test_ui(),
        );
        assert_eq!((w, h), (CARD_W, CARD_H));
        assert_eq!(tear.len(), (CARD_W * CARD_H * 4) as usize);
        // 直角卡片：四个角都必须是不透明的（没有圆角透明/背景角）。
        for (x, y) in [
            (0u32, 0u32),
            (CARD_W - 1, 0),
            (0, CARD_H - 1),
            (CARD_W - 1, CARD_H - 1),
        ] {
            let i = ((y * CARD_W + x) * 4) as usize;
            assert_eq!(tear[i + 3], 255, "直角卡片角落 ({x},{y}) 应完全不透明");
        }
        let (_, _, merge) = render_card(
            "Terminal 1",
            "松开合并到此窗口",
            "合并",
            DragPreviewMode::Merge,
            true,
            test_ui(),
        );
        let (_, _, need) = render_card(
            "Terminal 1",
            "拖到其他窗口合并",
            "换窗口",
            DragPreviewMode::NeedOtherWindow,
            true,
            test_ui(),
        );
        assert_ne!(tear, merge, "合并态应使用不同模式色");
        assert_ne!(merge, need, "单 Tab 需其他窗口应使用不同模式色");
        // 顶部右侧边缘不再画高亮外边框：颜色应与标题条底色同系，而不是纯模式色。
        let top_right = ((CARD_W - 1) * 4) as usize;
        let mode_rgb = [Rgb::TEAR.b, Rgb::TEAR.g, Rgb::TEAR.r];
        assert_ne!(&tear[top_right..top_right + 3], &mode_rgb[..]);
    }

    #[test]
    fn argb_frame_has_transparent_margin_and_opaque_card() {
        let (w, h, card) = render_card(
            "Terminal 1",
            "松开拖出新窗口",
            "新窗口",
            DragPreviewMode::TearOff,
            true,
            test_ui(),
        );
        let (fw, fh, frame) = compose_argb_frame(&card, w, h);
        assert_eq!(fw, CARD_W + SHADOW_PAD_L + SHADOW_PAD_R);
        assert_eq!(fh, CARD_H + SHADOW_PAD_T + SHADOW_PAD_B);
        assert_eq!(frame.len(), (fw * fh * 4) as usize);
        // 左上角透明。
        assert_eq!(frame[3], 0, "阴影留白角落应透明");
        // 卡片区域不透明。
        let cx = SHADOW_PAD_L + 4;
        let cy = SHADOW_PAD_T + 4;
        let ci = ((cy * fw + cx) * 4 + 3) as usize;
        assert_eq!(frame[ci], 255, "直角卡片区域应完全不透明");
        // 硬阴影位置有半透明黑像素。
        let hx = SHADOW_PAD_L + CARD_W + 2;
        let hy = SHADOW_PAD_T + CARD_H / 2;
        let hi = ((hy * fw + hx) * 4 + 3) as usize;
        assert!(frame[hi] > 0 && frame[hi] < 255, "卡片右下应有半透明阴影");
    }

    #[test]
    fn scale_bgrx_changes_dimensions_and_keeps_bytes() {
        let src = vec![0x7fu8; 16 * 8 * 4];
        let dst = scale_bgrx(&src, 16, 8, 8, 4);
        assert_eq!(dst.len(), 8 * 4 * 4);
        assert!(dst.iter().all(|b| (b & 0x7f) == 0x7f));
        assert!(scale_bgrx(&[], 0, 0, 4, 4).iter().all(|&b| b == 0));
    }
}
