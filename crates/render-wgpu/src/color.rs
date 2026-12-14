//! Shared CPU-side color-glyph rasterization (Slice C).
//!
//! This module is used by both render paths:
//!
//! - the GPU glyph atlas uploads [`ColorGlyphImage::rgba`] into its separate
//!   lazily created RGBA8 `texture_2d_array`;
//! - the CPU renderer converts the exact same image into its per-glyph RGBA
//!   cache.
//!
//! Scope:
//!
//! - **COLR v0** (`COLR` version 0 + `CPAL`): layered outlines are scaled with
//!   `swash` and composited here as straight-alpha RGBA using the first CPAL
//!   palette. COLR v1 paint graphs are not parsed or rendered (Slice D).
//! - **CBDT/CBLC/sbix color bitmaps**: decoded through `swash`'s color-bitmap
//!   scaler. PNG-backed strikes (Noto Color Emoji on this host) are supported;
//!   SVG table glyphs and JPEG/TIFF sbix entries are not.
//!
//! Every glyph is fit proportionally into the character's cell box (`span *
//! cell_w` x `cell_h`, shrink-only) and centered, matching the existing CPU
//! color-emoji layout. Font table reads are bounded and failures return `None`
//! so the caller can fall back to the monochrome outline/placeholder path.

use owned_ttf_parser::{AsFaceRef, Face};
use swash::scale::image::Content;
use swash::scale::{ScaleContext, StrikeWith};
use swash::zeno::{Fill, Format, Mask, Origin, Scratch, Style};
use swash::FontRef as SwashFontRef;

/// Maximum accepted source bitmap/outline canvas edge before fit-scaling.
const MAX_SOURCE_DIM: u32 = 2048;
/// Maximum accepted cell-box edge to keep offsets within `i16`.
const MAX_CELL_DIM: u32 = 2048;

/// Straight-alpha RGBA8 color glyph image, already fit and centered inside its
/// grid cell box. Row-major, top-down, 4 bytes per pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorGlyphImage {
    pub width: u16,
    pub height: u16,
    /// Horizontal offset from the cell's left edge.
    pub x_off: i16,
    /// Vertical offset from the cell's top edge.
    pub y_off: i16,
    pub rgba: Vec<u8>,
}

/// Color emoji code points (mirrors `crates/app/src/glyph.rs` so CPU/GPU agree).
pub fn is_emoji_codepoint(cp: u32) -> bool {
    matches!(
        cp,
        0x1F000..=0x1FAFF
            | 0x2600..=0x27BF
            | 0x2300..=0x23FF
            | 0x25A0..=0x25FF
            | 0x2B00..=0x2BFF
    )
}

fn is_zero_width_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}'..='\u{200F}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

fn is_private_use(cp: u32) -> bool {
    matches!(cp, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

fn is_text_presentation_geometric(ch: char) -> bool {
    matches!(ch as u32, 0x25AA | 0x25AB | 0x25B6 | 0x25C0 | 0x25FB | 0x25FC)
}

/// Whether a base character (with its zero-width marks) should prefer a color
/// glyph over the monochrome outline chain.
///
/// ASCII, CJK, private-use icons and text-presentation geometric arrows without
/// VS16 never trigger color font probing.
pub fn prefers_color_emoji(ch: char, marks: &[char]) -> bool {
    if is_zero_width_control(ch) || is_private_use(ch as u32) || !is_emoji_codepoint(ch as u32) {
        return false;
    }
    !is_text_presentation_geometric(ch) || marks.contains(&'\u{FE0F}')
}

/// Cheap table probe: does this face contain any color source we support
/// (COLR v0 + CPAL or CBDT/CBLC/sbix bitmap tables)?
pub fn has_color_support(bytes: &[u8], index: u32) -> bool {
    let Ok(face) = Face::parse(bytes, index) else {
        return false;
    };
    let tables = face.as_face_ref().tables();
    let has_bitmap = tables.cbdt.is_some()
        || tables.sbix.is_some()
        || tables.bdat.is_some()
        || tables.ebdt.is_some();
    let has_colr_v0 = tables.colr.as_ref().is_some_and(|colr| colr.is_simple());
    has_bitmap || has_colr_v0
}

/// Rasterizes a color glyph from `bytes` (collection face `index`).
///
/// Supports COLR v0 layered outlines first, then color bitmap strikes. COLR v1
/// and SVG-only glyphs return `None` (monochrome fallback).
pub fn rasterize_color_glyph(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<ColorGlyphImage> {
    if let Some(image) = rasterize_colr_v0(bytes, index, ch, span, cell_w, cell_h) {
        return Some(image);
    }
    rasterize_color_bitmap(bytes, index, ch, span, cell_w, cell_h)
}

/// Rasterizes a COLR v0 (layered outline) glyph. Returns `None` for non-COLR
/// v0 fonts/glyphs or unsupported COLR v1 tables.
pub fn rasterize_colr_v0(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<ColorGlyphImage> {
    let face = Face::parse(bytes, index).ok()?;
    let face = face.as_face_ref();
    let tables = face.tables();
    let colr = tables.colr.as_ref()?;
    if !colr.is_simple() {
        // COLR v1 paint graphs belong to Slice D; do not claim support.
        return None;
    }
    let gid = face.glyph_index(ch)?;
    if !face.is_color_glyph(gid) {
        return None;
    }
    let font = SwashFontRef::from_index(bytes, index as usize)?;
    let palette = font.color_palettes().next();
    if palette.is_none() {
        return None;
    }

    let render_size = cell_h.clamp(1, MAX_CELL_DIM) as f32;
    let mut ctx = ScaleContext::new();
    let mut scaler = ctx.builder(font).size(render_size).hint(false).build();
    let outline = scaler.scale_color_outline(gid.0)?;
    if !outline.is_color() || outline.is_empty() {
        return None;
    }

    let total = outline.bounds();
    let base_x = total.min.x.floor() as i32;
    let base_y = total.min.y.floor() as i32;
    let canvas_top = total.max.y.ceil() as i32;
    let base_w = (total.max.x.ceil() as i32 - base_x).max(0) as u32;
    let base_h = (canvas_top - base_y).max(0) as u32;
    if base_w == 0 || base_h == 0 || base_w > MAX_SOURCE_DIM || base_h > MAX_SOURCE_DIM {
        return None;
    }

    let mut rgba = vec![0u8; (base_w as usize) * (base_h as usize) * 4];
    let mut scratch = Scratch::new();
    for layer_index in 0..outline.len() {
        let layer = outline.get(layer_index)?;
        let color = layer
            .color_index()
            .and_then(|color_index| palette.map(|palette| palette.get(color_index)))
            .unwrap_or([255, 255, 255, 255]);
        if color[3] == 0 {
            continue;
        }
        let mut mask = Mask::with_scratch(layer.path(), &mut scratch);
        mask.origin(Origin::BottomLeft)
            .style(Style::Fill(Fill::NonZero))
            .format(Format::Alpha);
        let mut mask_buf = Vec::new();
        mask.inspect(|format, width, height| {
            mask_buf.resize(format.buffer_size(width, height), 0);
        });
        let placement = mask.render_into(&mut mask_buf, None);
        let dst_x = placement.left - base_x;
        let dst_y = canvas_top - placement.top;
        let mw = placement.width as i32;
        let mh = placement.height as i32;
        if mw <= 0 || mh <= 0 {
            continue;
        }
        for row in 0..placement.height as usize {
            let y = dst_y + row as i32;
            if y < 0 || y >= base_h as i32 {
                continue;
            }
            for col in 0..placement.width as usize {
                let x = dst_x + col as i32;
                if x < 0 || x >= base_w as i32 {
                    continue;
                }
                let coverage = mask_buf[row * placement.width as usize + col];
                if coverage == 0 {
                    continue;
                }
                let offset = ((y as u32 * base_w + x as u32) as usize) * 4;
                composite_layer_pixel(&mut rgba[offset..offset + 4], color, coverage);
            }
        }
    }

    finish_color_image(&rgba, base_w, base_h, span, cell_w, cell_h)
}

fn composite_layer_pixel(dst: &mut [u8], color: [u8; 4], coverage: u8) {
    let src_alpha = (f32::from(coverage) / 255.0) * (f32::from(color[3]) / 255.0);
    if src_alpha <= 0.0 {
        return;
    }
    let dst_alpha = f32::from(dst[3]) / 255.0;
    let out_alpha = src_alpha + dst_alpha * (1.0 - src_alpha);
    if out_alpha <= 0.0 {
        return;
    }
    for channel in 0..3 {
        let src = f32::from(color[channel]) / 255.0;
        let dstc = f32::from(dst[channel]) / 255.0;
        let out = (src * src_alpha + dstc * dst_alpha * (1.0 - src_alpha)) / out_alpha;
        dst[channel] = (out * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn rasterize_color_bitmap(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<ColorGlyphImage> {
    let face = Face::parse(bytes, index).ok()?;
    let face = face.as_face_ref();
    let gid = face.glyph_index(ch)?;
    let font = SwashFontRef::from_index(bytes, index as usize)?;
    let mut ctx = ScaleContext::new();
    // size(0.0) + LargestSize returns the native strike bitmap; fit-scaling to
    // the cell box happens in `finish_color_image` below.
    let mut scaler = ctx.builder(font).size(0.0).build();
    let image = scaler.scale_color_bitmap(gid.0, StrikeWith::LargestSize)?;
    if image.content != Content::Color {
        return None;
    }
    let width = image.placement.width;
    let height = image.placement.height;
    if width == 0 || height == 0 || width > MAX_SOURCE_DIM || height > MAX_SOURCE_DIM {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if image.data.len() < expected {
        return None;
    }
    finish_color_image(&image.data[..expected], width, height, span, cell_w, cell_h)
}

fn finish_color_image(
    pixels: &[u8],
    src_w: u32,
    src_h: u32,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<ColorGlyphImage> {
    if src_w == 0 || src_h == 0 || cell_w == 0 || cell_h == 0 {
        return None;
    }
    let span = u32::from(span.max(1));
    let max_w = cell_w.clamp(1, MAX_CELL_DIM) * span;
    let max_h = cell_h.clamp(1, MAX_CELL_DIM);
    if max_w > MAX_SOURCE_DIM || max_h > MAX_SOURCE_DIM {
        return None;
    }
    let (w, h) = fit_color_dims(src_w as usize, src_h as usize, max_w as usize, max_h as usize);
    if w == 0 || h == 0 || w > u16::MAX as usize || h > u16::MAX as usize {
        return None;
    }
    let rgba = scale_rgba(pixels, src_w as usize, src_h as usize, w, h)?;
    let x_off = i16::try_from((max_w as usize - w) / 2).ok()?;
    let y_off = i16::try_from((max_h as usize - h) / 2).ok()?;
    Some(ColorGlyphImage {
        width: w as u16,
        height: h as u16,
        x_off,
        y_off,
        rgba,
    })
}

/// Proportional shrink-only fit into `max_w x max_h` (matches CPU color emoji).
fn fit_color_dims(src_w: usize, src_h: usize, max_w: usize, max_h: usize) -> (usize, usize) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (0, 0);
    }
    let scale = (max_w as f64 / src_w as f64)
        .min(max_h as f64 / src_h as f64)
        .min(1.0);
    let w = ((src_w as f64 * scale).round() as usize).clamp(1, max_w);
    let h = ((src_h as f64 * scale).round() as usize).clamp(1, max_h);
    (w, h)
}

/// Area-average downscale with premultiplied-alpha accumulation, preserving
/// straight-alpha RGBA output. Exact copy when dimensions match.
fn scale_rgba(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Option<Vec<u8>> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh * 4 {
        return None;
    }
    if dw == sw && dh == sh {
        return Some(src[..sw * sh * 4].to_vec());
    }
    let mut out = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let sy0 = dy * sh / dh;
        let sy1 = (((dy + 1) * sh + dh - 1) / dh).max(sy0 + 1).min(sh);
        for dx in 0..dw {
            let sx0 = dx * sw / dw;
            let sx1 = (((dx + 1) * sw + dw - 1) / dw).max(sx0 + 1).min(sw);
            let (mut sr, mut sg, mut sb, mut sa, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let offset = (sy * sw + sx) * 4;
                    let a = u64::from(src[offset + 3]);
                    sr += u64::from(src[offset]) * a;
                    sg += u64::from(src[offset + 1]) * a;
                    sb += u64::from(src[offset + 2]) * a;
                    sa += a;
                    n += 1;
                }
            }
            if n == 0 || sa == 0 {
                continue;
            }
            let a = (sa / n) as u32;
            let r = (sr / sa) as u32;
            let g = (sg / sa) as u32;
            let b = (sb / sa) as u32;
            let offset = (dy * dw + dx) * 4;
            out[offset] = r.min(255) as u8;
            out[offset + 1] = g.min(255) as u8;
            out[offset + 2] = b.min(255) as u8;
            out[offset + 3] = a.min(255) as u8;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLR_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/colr-v0-test.ttf");

    #[test]
    fn colr_v0_fixture_paints_red_blue_and_white_layers() {
        let image = rasterize_color_glyph(COLR_FIXTURE, 0, '\u{1F600}', 2, 12, 20)
            .expect("COLR v0 fixture glyph");
        assert!(image.width > 0 && image.height > 0);
        assert!(image.width <= 24 && image.height <= 20);
        assert_eq!(image.rgba.len(), image.width as usize * image.height as usize * 4);
        let mut red = 0;
        let mut blue = 0;
        let mut white = 0;
        for px in image.rgba.chunks_exact(4) {
            if px[3] == 0 {
                continue;
            }
            if px[0] > 200 && px[1] < 50 && px[2] < 50 {
                red += 1;
            } else if px[2] > 200 && px[0] < 50 && px[1] < 50 {
                blue += 1;
            } else if px[0] > 200 && px[1] > 200 && px[2] > 200 {
                white += 1;
            }
        }
        assert!(red > 10, "red layer missing: red={red}");
        assert!(blue > 10, "blue layer missing: blue={blue}");
        assert!(white > 0, "white overlay missing: white={white}");
    }

    #[test]
    fn colr_v0_has_support_and_non_color_font_is_rejected() {
        assert!(has_color_support(COLR_FIXTURE, 0));
        assert!(rasterize_colr_v0(COLR_FIXTURE, 0, 'M', 1, 10, 20).is_none());
        // Missing file/garbage bytes never panic.
        assert!(!has_color_support(b"not a font", 0));
        assert!(rasterize_color_glyph(b"not a font", 0, '\u{1F600}', 2, 10, 20).is_none());
    }

    #[test]
    fn emoji_classification_matches_contract() {
        assert!(prefers_color_emoji('\u{1F600}', &[]));
        assert!(prefers_color_emoji('\u{2764}', &[]));
        assert!(!prefers_color_emoji('\u{25C0}', &[]));
        assert!(prefers_color_emoji('\u{25C0}', &['\u{FE0F}']));
        assert!(!prefers_color_emoji('A', &[]));
        assert!(!prefers_color_emoji('你', &[]));
        assert!(!prefers_color_emoji('\u{E709}', &[]));
    }
}
