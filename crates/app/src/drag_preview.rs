// SPDX-License-Identifier: GPL-3.0-only
//! X11 Tab 拖出即时预览浮窗。
//!
//! 不画在源窗口内的 Slint overlay（会被窗口边界裁剪），而是用 x11rb 创建
//! override-redirect 小窗：不受 WM 管理、不抢焦点、可跨出源窗口跟随根坐标
//! 指针；入场 scale 动画 + 合并目标脉冲提示；松手/取消时销毁。
//!
//! 线程模型：UI 线程只做文本光栅化 + 发轻量命令；独立 X11 线程持有连接，
//! 每 8ms 轮询指针更新位置/动画并 PutImage。Wayland 不走这里（原生 DnD）。

use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::glyph::{FontSet, GlyphCache, Style, ATLAS_W};

const CARD_W: u32 = 248;
const CARD_H: u32 = 62;
const PREVIEW_TITLE: &str = "xtervo-drag-preview";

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

/// UI 线程调用：指针在源窗口外时显示/更新预览；相同标题+提示不重复发送命令
/// （位置由预览线程自己查询根指针持续跟随）。
pub fn update(title: &str, mode: DragPreviewMode, zh: bool) {
    let hint = match (mode, zh) {
        (DragPreviewMode::TearOff, true) => "松开拖出新窗口",
        (DragPreviewMode::TearOff, false) => "Release to tear off",
        (DragPreviewMode::Merge, true) => "松开合并到此窗口",
        (DragPreviewMode::Merge, false) => "Release to merge",
        (DragPreviewMode::NeedOtherWindow, true) => "拖到其他窗口合并",
        (DragPreviewMode::NeedOtherWindow, false) => "Drop on another window",
    };
    let merge = matches!(mode, DragPreviewMode::Merge);
    let key = format!("{title}\0{hint}");
    let mut st = ui_state().lock().unwrap();
    if st.visible && st.key == key {
        return;
    }
    let (w, h, pixels) = render_card(title, hint, merge, zh);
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
// 卡片渲染（UI 线程，结果缓存在全局 Painter；每帧只跑一次）
// ---------------------------------------------------------------------------

struct LineFont {
    fonts: FontSet,
    glyphs: GlyphCache,
}

struct Painter {
    title: LineFont,
    hint: LineFont,
}

thread_local! {
    // GlyphCache 含 Rc（彩色字形），不能跨线程共享；渲染只在 UI 线程发生。
    static PAINTER: RefCell<Option<Painter>> = const { RefCell::new(None) };
}

fn with_painter<R>(f: impl FnOnce(&mut Painter) -> R) -> Option<R> {
    PAINTER.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.is_none() {
            let a = FontSet::load(13.0);
            let b = FontSet::load(10.0);
            let painter = match (a, b) {
                (Some(title), Some(hint)) => Some(Painter {
                    title: LineFont {
                        fonts: title,
                        glyphs: GlyphCache::default(),
                    },
                    hint: LineFont {
                        fonts: hint,
                        glyphs: GlyphCache::default(),
                    },
                }),
                _ => None,
            };
            *guard = painter;
        }
        guard.as_mut().map(f)
    })
}

#[derive(Clone, Copy)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const BG: Rgb = Rgb { r: 13, g: 17, b: 23 };
    const CARD: Rgb = Rgb { r: 22, g: 27, b: 34 };
    const TEXT: Rgb = Rgb { r: 240, g: 246, b: 252 };
    const MUTED: Rgb = Rgb { r: 139, g: 148, b: 158 };
    const BLUE: Rgb = Rgb { r: 88, g: 166, b: 255 };
    const GREEN: Rgb = Rgb { r: 63, g: 185, b: 150 };
    const AMBER: Rgb = Rgb { r: 232, g: 163, b: 61 };
}

struct CardCanvas {
    w: u32,
    h: u32,
    rgb: Vec<Rgb>,
}

impl CardCanvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            rgb: vec![Rgb::BG; (w * h) as usize],
        }
    }
    fn px(&mut self, x: i32, y: i32, c: Rgb, alpha: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let idx = (y as u32 * self.w + x as u32) as usize;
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
    fn rounded_contains(x: i32, y: i32, w: i32, h: i32, r: i32) -> bool {
        if x < 0 || y < 0 || x >= w || y >= h {
            return false;
        }
        let r = r.min(w / 2).min(h / 2);
        let cx = if x < r {
            r
        } else if x >= w - r {
            w - r - 1
        } else {
            return true;
        };
        let cy = if y < r {
            r
        } else if y >= h - r {
            h - r - 1
        } else {
            return true;
        };
        let dx = x - cx;
        let dy = y - cy;
        dx * dx + dy * dy <= r * r
    }
    fn fill_rounded(&mut self, x0: i32, y0: i32, w: i32, h: i32, radius: i32, c: Rgb) {
        for y in 0..h {
            for x in 0..w {
                if Self::rounded_contains(x, y, w, h, radius) {
                    self.px(x0 + x, y0 + y, c, 255);
                }
            }
        }
    }
    fn stroke_rounded(&mut self, x0: i32, y0: i32, w: i32, h: i32, radius: i32, thick: i32, c: Rgb) {
        for y in 0..h {
            for x in 0..w {
                if !Self::rounded_contains(x, y, w, h, radius) {
                    continue;
                }
                let inner = Self::rounded_contains(x - thick, y - thick, w - thick * 2, h - thick * 2, (radius - thick).max(0));
                if !inner {
                    self.px(x0 + x, y0 + y, c, 255);
                }
            }
        }
    }
    fn to_bgrx(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.w * self.h * 4) as usize);
        for p in &self.rgb {
            out.extend_from_slice(&[p.b, p.g, p.r, 0]);
        }
        out
    }
}

fn text_width(line: &LineFont, style: Style, text: &str) -> f32 {
    let face = line.fonts.face(style);
    text.chars()
        .map(|ch| face.metrics(ch, line.fonts.size).advance_width)
        .sum()
}

fn draw_text(
    canvas: &mut CardCanvas,
    line: &mut LineFont,
    style: Style,
    x: i32,
    baseline: i32,
    text: &str,
    color: Rgb,
    max_w: f32,
) {
    // 截断过长的 Tab 标题，末尾用 "...".
    let mut fitted = text.to_string();
    if text_width(line, style, &fitted) > max_w {
        let ell = "...";
        let ell_w = text_width(line, style, ell);
        let mut out = String::new();
        let face = line.fonts.face(style);
        let mut width = 0.0f32;
        for ch in text.chars() {
            let adv = face.metrics(ch, line.fonts.size).advance_width;
            if width + adv + ell_w > max_w {
                break;
            }
            width += adv;
            out.push(ch);
        }
        out.push_str(ell);
        fitted = out;
    }
    let mut pen_x = x as f32;
    for ch in fitted.chars() {
        let advance = line
            .fonts
            .face(style)
            .metrics(ch, line.fonts.size)
            .advance_width;
        // 空白/控制字符没有轮廓位图；不要走 GlyphCache::get（会沿回退链探测
        // 所有字体，空格尤其慢），只按字体 advance 前进笔位。
        if !ch.is_whitespace() && !ch.is_control() {
            if let Some(g) = line.glyphs.get(&line.fonts, ch, style, 1) {
                let gx = pen_x.round() as i32 + g.left as i32;
                let gy = baseline + g.top as i32;
                let atlas = line.glyphs.atlas();
                for row in 0..g.h as usize {
                    for col in 0..g.w as usize {
                        let a = atlas[(g.y as usize + row) * ATLAS_W + g.x as usize + col];
                        if a != 0 {
                            canvas.px(gx + col as i32, gy + row as i32, color, a);
                        }
                    }
                }
            }
        }
        pen_x += advance;
    }
}

fn render_card(title: &str, hint: &str, merge: bool, zh: bool) -> (u32, u32, Vec<u8>) {
    let accent = if merge { Rgb::GREEN } else { Rgb::BLUE };
    let title_text = if title.trim().is_empty() {
        if zh { "终端标签" } else { "Terminal tab" }
    } else {
        title.trim()
    };
    let mut canvas = CardCanvas::new(CARD_W, CARD_H);
    // 卡片底 + 2px 圆角描边 + 品牌色竖条。
    canvas.fill_rounded(0, 0, CARD_W as i32, CARD_H as i32, 10, Rgb::BG);
    canvas.fill_rounded(2, 2, CARD_W as i32 - 4, CARD_H as i32 - 4, 8, Rgb::CARD);
    canvas.stroke_rounded(0, 0, CARD_W as i32, CARD_H as i32, 10, 2, accent);
    canvas.fill_rounded(12, 14, 4, CARD_H as i32 - 28, 2, if merge { accent } else { Rgb::AMBER });
    with_painter(|painter| {
        let title_baseline = 10 + painter.title.fonts.baseline;
        draw_text(
            &mut canvas,
            &mut painter.title,
            Style::Bold,
            24,
            title_baseline,
            title_text,
            Rgb::TEXT,
            (CARD_W - 24 - 14) as f32,
        );
        let hint_baseline = 35 + painter.hint.fonts.baseline;
        draw_text(
            &mut canvas,
            &mut painter.hint,
            Style::Regular,
            24,
            hint_baseline,
            hint,
            Rgb::MUTED,
            (CARD_W - 24 - 14) as f32,
        );
    });
    (CARD_W, CARD_H, canvas.to_bgrx())
}

// ---------------------------------------------------------------------------
// X11 worker 线程
// ---------------------------------------------------------------------------

struct X11Preview {
    xid: u32,
    gc: u32,
    depth: u8,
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
    preview: Option<X11Preview>,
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
    let mut w = Worker {
        conn,
        screen_num,
        root,
        screen_w,
        screen_h,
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
            Cmd::Show {
                w,
                h,
                pixels,
                mode,
            } => {
                self.destroy_preview();
                match self.create_window(w, h, pixels, mode) {
                    Ok(p) => {
                        self.preview = Some(p);
                    }
                    Err(error) => eprintln!("[drag-preview] 创建预览窗失败: {error}"),
                }
            }
            Cmd::UpdatePixels {
                w,
                h,
                pixels,
                mode,
            } => {
                let xid = if let Some(p) = self.preview.as_mut() {
                    p.base_w = w;
                    p.base_h = h;
                    p.pixels = pixels;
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
        base_w: u32,
        base_h: u32,
        pixels: Vec<u8>,
        mode: &str,
    ) -> Result<X11Preview, String> {
        use x11rb::connection::Connection;
        use x11rb::protocol::shape::{self, SK, SO};
        use x11rb::protocol::xproto::{
            AtomEnum, BackingStore, ChangeGCAux, ConnectionExt as _, CreateGCAux, CreateWindowAux,
            EventMask, PropMode, WindowClass,
        };
        let screen = &self.conn.setup().roots[self.screen_num];
        let depth = screen.root_depth;
        let visual = screen.root_visual;
        let xid = self.conn.generate_id().map_err(|e| format!("generate_id: {e}"))?;
        self.conn
            .create_window(
                depth,
                xid,
                self.root,
                0,
                0,
                base_w.max(1) as u16,
                base_h.max(1) as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &CreateWindowAux::new()
                    .background_pixel(0x000d1117)
                    .override_redirect(1u32)
                    .event_mask(EventMask::EXPOSURE)
                    .backing_store(BackingStore::ALWAYS),
            )
            .map_err(|e| format!("create_window: {e}"))?
            .check()
            .map_err(|e| format!("create_window check: {e}"))?;
        let gc = self.conn.generate_id().map_err(|e| format!("generate_id gc: {e}"))?;
        self.conn
            .create_gc(gc, xid, &CreateGCAux::new().foreground(0))
            .map_err(|e| format!("create_gc: {e}"))?
            .check()
            .map_err(|e| format!("create_gc check: {e}"))?;

        // 测试/诊断可识别名称；xwininfo 读取 WM_NAME/_NET_WM_NAME。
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
        // 只设 WM_NAME（STRING）；xwininfo/诊断以此识别预览窗。
        // 输入穿透：空 INPUT 区域，浮窗不接收指针事件（不设置 BOUNDING，
        // 避免创建时尺寸较小被 Shape 裁剪后续动画放大）。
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
            base_w,
            base_h,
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
        let Some(p) = self.preview.as_mut() else { return };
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
        let x = (px - dw / 2 + 12).clamp(0, (self.screen_w - dw).max(0));
        let y = (py + 18).clamp(0, (self.screen_h - dh).max(0));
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

/// 双线性缩放 BGRX 缓冲（预览动画每帧 ~15k 像素，开销可忽略）。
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

    #[test]
    fn card_buffer_has_expected_shape_and_merge_color() {
        let (w, h, normal) = render_card("Terminal 1", "Release to tear off", false, false);
        assert_eq!((w, h), (CARD_W, CARD_H));
        assert_eq!(normal.len(), (CARD_W * CARD_H * 4) as usize);
        let (_, _, merge) = render_card("Terminal 1", "Release to merge", true, false);
        assert_eq!(merge.len(), normal.len());
        assert_ne!(normal, merge, "合并目标提示应有不同的边框/竖条颜色");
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
