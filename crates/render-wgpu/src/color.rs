//! Shared CPU-side color-glyph rasterization (Slices C + D).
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
//!   palette.
//! - **COLR v1** (`COLR` version 1 + `CPAL`): paint graphs are walked by
//!   `skrifa`'s `ColorGlyph`/`ColorPainter` and rasterized with `tiny-skia`:
//!   solid fills, linear/radial/sweep gradients, transforms (affine,
//!   translate/scale/rotate/skew + around-center forms), glyph/clip-box
//!   clipping, `COLR` layers, and composite layers with the standard blend
//!   modes. Palette 0 is used; `palette_index == 0xFFFF` (and out-of-range
//!   indices) fall back to the foreground white used by Slice C. Negative
//!   projected radial-gradient radii are resolved per the COLR spec note:
//!   Pad truncates the color line at radius 0 with an interpolated stop,
//!   Repeat/Reflect shift circles by whole color-line periods to the positive
//!   side, and equal negative radii draw nothing. The raw paint graph is
//!   pre-validated with read-fonts before skrifa traverses it, so the expanded
//!   traversal (layers/DAGs/glyph nesting), depth, cycles, gradient stops,
//!   canvas pixels, layer surfaces and callbacks are all bounded before any
//!   rendering work; failures return `None`. Default variation instance only
//!   (`LocationRef::default()` normalized zeros).
//! - **OpenType `SVG ` table**: a bounded document (raw <= 256 KiB, optional
//!   gzip decompressed <= 512 KiB, no DTD/entities) is XML-preflighted (no
//!   patterns/filters/masks/scripts, no external stylesheet/href/CSS import,
//!   bounded element/use-expansion count, viewBox, text and embedded
//!   raster-image payloads), parsed with `usvg` without external resources,
//!   validated for render-node/segment/gradient/image/text/intermediate
//!   layer/clip budgets, and rasterized with `resvg`/`tiny-skia` directly at
//!   the fit-to-cell size. `<image>` accepts only bounded
//!   `data:image/{png,jpeg,jpg,gif,webp};base64,...` payloads; external/string
//!   hrefs and `image/svg+xml` are always rejected. Plain `<text>`/`<tspan>`
//!   is supported with strict bounds (text char/element/glyph counts, finite
//!   coordinates/attributes, no textPath/tref/altGlyph, no mixed text+image
//!   documents) using only the single locally resolved terminal mono font;
//!   missing/unusable font fails closed before usvg. In shared documents only
//!   the requested `glyph<ID>` element is rendered (legacy documents without
//!   glyph IDs render the whole tree). Malformed/oversized documents return
//!   `None`.
//! - **CBDT/CBLC/sbix color bitmaps**: decoded through `swash`'s color-bitmap
//!   scaler. PNG-backed strikes (Noto Color Emoji on this host) are supported;
//!   swash has no JPEG/TIFF sbix decoder and ttf-parser 0.25.1's sbix parser
//!   returns `None` for non-PNG graphic types, so JPEG/TIFF sbix entries remain
//!   unsupported and fall back to monochrome.
//!
//! Every glyph is fit proportionally into the character's cell box (`span *
//! cell_w` x `cell_h`, shrink-only) and centered, matching the existing CPU
//! color-emoji layout. Font table reads are bounded and failures return `None`
//! so the caller can fall back to the monochrome outline/placeholder path.

use owned_ttf_parser::{AsFaceRef, Face};
use skrifa::color::Transform as ColorTransform;
use skrifa::color::{
    Brush, ColorGlyphFormat as SkrifaColorGlyphFormat, ColorPainter, ColorStop as SkrifaColorStop,
    CompositeMode, Extend as ColorExtend,
};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::prelude::{LocationRef, Size};
use skrifa::raw::tables::colr::{Colr as RawColr, Paint as RawPaint};
use skrifa::raw::types::BoundingBox;
use skrifa::raw::TableProvider;
use skrifa::{FontRef as SkrifaFontRef, GlyphId as SkrifaGlyphId, MetadataProvider};
use std::sync::{Arc, OnceLock};
use swash::scale::image::Content;
use swash::scale::{ScaleContext, StrikeWith};
use swash::zeno::{Fill, Format, Mask, Origin, Scratch, Style};
use swash::FontRef as SwashFontRef;
use tiny_skia::{
    BlendMode, Color as TsColor, FillRule, GradientStop as TsGradientStop, IntRect,
    LinearGradient as TsLinearGradient, Mask as TsMask, Paint as TsPaint, Path as TsPath,
    PathBuilder as TsPathBuilder, Pixmap, PixmapPaint, Point as TsPoint,
    RadialGradient as TsRadialGradient, Rect as TsRect, SpreadMode,
    SweepGradient as TsSweepGradient, Transform as TsTransform,
};

/// Maximum accepted source bitmap/outline canvas edge before fit-scaling.
const MAX_SOURCE_DIM: u32 = 2048;
/// Maximum accepted cell-box edge to keep offsets within `i16`.
const MAX_CELL_DIM: u32 = 2048;
/// Foreground fallback for `palette_index == 0xFFFF` (matches Slice C COLR v0).
const FOREGROUND_COLOR: [u8; 4] = [255, 255, 255, 255];
/// COLR v1 resource bounds (defensive limits for malformed/malicious fonts).
const MAX_COLR_PAINTS: usize = 2048;
const MAX_COLR_LAYERS: usize = 16;
const MAX_COLR_CLIPS: usize = 32;
const MAX_COLR_GRADIENT_STOPS: usize = 256;
/// Total RGBA pixels across the root canvas and all active composite layers
/// (8M pixels * 4 bytes = 32 MiB worst case).
const MAX_COLR_TOTAL_PIXELS: u64 = 8 * 1024 * 1024;
/// Upper bound on fill/composite pixel work (canvas pixels charged per fill,
/// clip-masked fill, and layer composite) to avoid pathological CPU stalls.
const MAX_COLR_PIXEL_WORK: u64 = 64 * 1024 * 1024;
/// OpenType SVG document bounds (before/after optional gzip decompression).
const MAX_SVG_RAW_BYTES: usize = 256 * 1024;
const MAX_SVG_DECOMPRESSED_BYTES: usize = 512 * 1024;
/// Maximum SVG root viewport edge; rejects oversized absolute dimensions
/// before usvg/resvg can derive huge intermediate transforms.
const MAX_SVG_DOC_DIM: f32 = 65_536.0;
/// XML preflight bounds (before usvg expansion). `MAX_SVG_PATH_SEGMENTS` is
/// also enforced on `<path>`/polyline segment work multiplied by `<use>`
/// expansion before `usvg::Tree::from_data`, so shared paths cannot force
/// path parsing/allocation over budget during tree building.
const MAX_SVG_XML_ELEMENTS: usize = 4096;
const MAX_SVG_XML_DEPTH: usize = 128;
const MAX_SVG_EXPANDED_ELEMENTS: usize = 8192;
/// Post-parse render-tree bounds (selected glyph subtree and its subroots).
const MAX_SVG_NODES: usize = 8192;
const MAX_SVG_GRADIENT_STOPS: usize = 256;
const MAX_SVG_PATH_SEGMENTS: usize = 65_536;
/// Nested clipPath application allocates one full-canvas pixmap per level.
const MAX_SVG_CLIP_DEPTH: usize = 8;
/// Intermediate group-layer/resvg allocation budget along a render path, and
/// the maximum edge of any single temporary group layer.
const MAX_SVG_INTERMEDIATE_DIM: u32 = 4096;
const MAX_SVG_INTERMEDIATE_PIXELS: u64 = 8 * 1024 * 1024;
/// Embedded raster image bounds inside OpenType SVG documents. Only bounded
/// `data:image/{png,jpeg,jpg,gif,webp};base64,...` URLs are accepted.
const MAX_SVG_IMAGE_DIM: u32 = MAX_SVG_DOC_DIM as u32;
const MAX_SVG_IMAGES: usize = 64;
const MAX_SVG_IMAGE_BYTES: usize = 64 * 1024;
const MAX_SVG_IMAGE_BASE64_BYTES: usize = 88 * 1024;
const MAX_SVG_IMAGE_TOTAL_BYTES: usize = 128 * 1024;
const MAX_SVG_IMAGE_URL_BYTES: usize = MAX_SVG_IMAGE_BASE64_BYTES + 64;
/// Bounded plain SVG `<text>`/`<tspan>` support. Only one locally available
/// terminal mono font is loaded into an in-memory fontdb; document text is
/// bounded before shaping and again after layout.
const MAX_SVG_TEXT_CHARS: usize = 256;
const MAX_SVG_TEXT_ELEMENTS: usize = 64;
const MAX_SVG_TEXT_GLYPHS: usize = 512;
const MAX_SVG_FONT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum skrifa COLR v1 traversal depth (matches skrifa's own limit).
const MAX_COLR_TRAVERSAL_DEPTH: usize = 64;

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
    matches!(
        ch as u32,
        0x25AA | 0x25AB | 0x25B6 | 0x25C0 | 0x25FB | 0x25FC
    )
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

/// Source format that produced a color glyph. Used in renderer logs and
/// per-format hit counters so soak evidence can distinguish COLRv1/SVG fixture
/// hits from system CBDT/sbix fallback hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorGlyphFormat {
    ColrV0,
    ColrV1,
    Svg,
    Bitmap,
}

impl ColorGlyphFormat {
    /// Stable lowercase log token.
    pub const fn log_name(self) -> &'static str {
        match self {
            Self::ColrV0 => "colr_v0",
            Self::ColrV1 => "colr_v1",
            Self::Svg => "svg",
            Self::Bitmap => "bitmap",
        }
    }
}

/// Color formats present in a font face (table-level capability probe).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorFontFormats {
    pub colr_v0: bool,
    pub colr_v1: bool,
    pub svg: bool,
    pub bitmap: bool,
}

impl ColorFontFormats {
    pub fn is_empty(self) -> bool {
        !(self.colr_v0 || self.colr_v1 || self.svg || self.bitmap)
    }

    /// Human/log-friendly description (e.g. `"COLRv1"` or
    /// `"CBDT/CBLC/sbix"`).
    pub fn describe(self) -> String {
        let mut kinds = Vec::new();
        if self.colr_v0 {
            kinds.push("COLRv0");
        }
        if self.colr_v1 {
            kinds.push("COLRv1");
        }
        if self.svg {
            kinds.push("SVG");
        }
        if self.bitmap {
            kinds.push("CBDT/CBLC/sbix");
        }
        kinds.join("+")
    }
}

/// Classifies the supported color tables in one font face. Returns `None` for
/// missing/invalid/non-color fonts so callers can safely skip a candidate.
pub fn color_font_formats(bytes: &[u8], index: u32) -> Option<ColorFontFormats> {
    let face = Face::parse(bytes, index).ok()?;
    let tables = face.as_face_ref().tables();
    let colr_is_v0 = tables.colr.as_ref().map(|colr| colr.is_simple());
    let formats = ColorFontFormats {
        colr_v0: matches!(colr_is_v0, Some(true)),
        colr_v1: matches!(colr_is_v0, Some(false)),
        svg: tables.svg.is_some(),
        bitmap: tables.cbdt.is_some()
            || tables.sbix.is_some()
            || tables.bdat.is_some()
            || tables.ebdt.is_some(),
    };
    (!formats.is_empty()).then_some(formats)
}

/// Cheap table probe: does this face contain any color source we support
/// (COLR v0/v1 + CPAL, an `SVG ` table, or CBDT/CBLC/sbix bitmap tables)?
pub fn has_color_support(bytes: &[u8], index: u32) -> bool {
    color_font_formats(bytes, index).is_some()
}

/// Rasterizes a color glyph from `bytes` (collection face `index`).
///
/// Order: COLR (v0 or v1 paint graph), then OpenType `SVG ` document, then
/// color bitmap strikes. Any unsupported/malformed/failed source returns
/// `None` so the caller can fall back to the monochrome path.
pub fn rasterize_color_glyph(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<ColorGlyphImage> {
    rasterize_color_glyph_with_format(bytes, index, ch, span, cell_w, cell_h)
        .map(|(image, _)| image)
}

/// Same routing as [`rasterize_color_glyph`], also reporting which source
/// format produced the image.
pub fn rasterize_color_glyph_with_format(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<(ColorGlyphImage, ColorGlyphFormat)> {
    let Ok(face) = Face::parse(bytes, index) else {
        return None;
    };
    let colr_is_v0 = face
        .as_face_ref()
        .tables()
        .colr
        .as_ref()
        .map(|colr| colr.is_simple());
    let colr = match colr_is_v0 {
        Some(true) => rasterize_colr_v0(bytes, index, ch, span, cell_w, cell_h)
            .map(|image| (image, ColorGlyphFormat::ColrV0)),
        Some(false) => rasterize_colr_v1(bytes, index, ch, span, cell_w, cell_h)
            .map(|image| (image, ColorGlyphFormat::ColrV1)),
        None => None,
    };
    if let Some(found) = colr {
        return Some(found);
    }
    if let Some(image) = rasterize_svg(bytes, index, ch, span, cell_w, cell_h) {
        return Some((image, ColorGlyphFormat::Svg));
    }
    rasterize_color_bitmap(bytes, index, ch, span, cell_w, cell_h)
        .map(|image| (image, ColorGlyphFormat::Bitmap))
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

// ---------------------------------------------------------------------------
// COLR v1 paint graphs (Slice D)
// ---------------------------------------------------------------------------

/// Converts a skrifa/read-fonts affine matrix into tiny-skia's row layout.
fn color_transform_to_tiny(t: ColorTransform) -> TsTransform {
    TsTransform::from_row(t.xx, t.yx, t.xy, t.yy, t.dx, t.dy)
}

/// Rasterizes a COLR v1 (paint graph) glyph. Returns `None` for non-COLR-v1
/// fonts/glyphs or when the paint graph cannot be rendered safely.
pub fn rasterize_colr_v1(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<ColorGlyphImage> {
    let font = SkrifaFontRef::from_index(bytes, index).ok()?;
    let gid = font.charmap().map(ch)?;
    let palettes = font.color_palettes();
    if palettes.is_empty() {
        return None;
    }
    let palette = palettes.get(0)?;
    let palette_colors: Vec<[u8; 4]> = palette
        .colors()
        .iter()
        .map(|c| [c.red, c.green, c.blue, c.alpha])
        .collect();
    if palette_colors.is_empty() {
        return None;
    }
    // Pre-validate the raw graph before skrifa traverses it; callback-only
    // counters cannot stop traversal of a huge or cyclic paint graph.
    preflight_colr_v1_graph(&font, gid).ok()?;
    let color_glyph = font
        .color_glyphs()
        .get_with_format(gid, SkrifaColorGlyphFormat::ColrV1)?;

    // Pass 1: conservative root-space bounds of all painted geometry.
    let mut bounds_painter = BoundsPainter::new(font.clone());
    color_glyph
        .paint(LocationRef::default(), &mut bounds_painter)
        .ok()?;
    let bounds = bounds_painter.finish()?;
    let bounds_w = bounds.width();
    let bounds_h = bounds.height();
    if !bounds_w.is_finite() || !bounds_h.is_finite() || bounds_w <= 0.0 || bounds_h <= 0.0 {
        return None;
    }

    let upem = u32::from(
        font.metrics(Size::unscaled(), LocationRef::default())
            .units_per_em,
    );
    if upem == 0 {
        return None;
    }
    let span = u32::from(span.max(1));
    let max_w = cell_w.clamp(1, MAX_CELL_DIM).saturating_mul(span);
    let max_h = cell_h.clamp(1, MAX_CELL_DIM);
    if max_w > MAX_SOURCE_DIM || max_h > MAX_SOURCE_DIM {
        return None;
    }
    let nominal_scale = max_h as f32 / upem as f32;
    let nominal_w = bounds_w * nominal_scale;
    let nominal_h = bounds_h * nominal_scale;
    if !nominal_w.is_finite() || !nominal_h.is_finite() || nominal_w <= 0.0 || nominal_h <= 0.0 {
        return None;
    }
    let fit = (max_w as f32 / nominal_w)
        .min(max_h as f32 / nominal_h)
        .min(1.0);
    if !fit.is_finite() || fit <= 0.0 {
        return None;
    }
    let w = (nominal_w * fit).round().clamp(1.0, max_w as f32) as u32;
    let h = (nominal_h * fit).round().clamp(1.0, max_h as f32) as u32;
    if u64::from(w) * u64::from(h) > MAX_COLR_TOTAL_PIXELS {
        return None;
    }

    // Map font units (y up) into top-down pixel space covering the bounds.
    let sx = w as f32 / bounds_w;
    let sy = h as f32 / bounds_h;
    let root_ts =
        TsTransform::from_row(sx, 0.0, 0.0, -sy, -bounds.left() * sx, bounds.bottom() * sy);
    if !root_ts.is_finite() {
        return None;
    }

    let mut painter = ColrV1Painter::new(font, palette_colors, w, h, root_ts)?;
    color_glyph
        .paint(LocationRef::default(), &mut painter)
        .ok()?;
    let pixmap = painter.finish()?;
    let rgba = pixmap.take_demultiplied();
    if !has_visible_pixel(&rgba) {
        return None;
    }
    finish_color_image(&rgba, w, h, span as u8, cell_w, cell_h)
}

fn has_visible_pixel(rgba: &[u8]) -> bool {
    rgba.chunks_exact(4).any(|px| px[3] != 0)
}

/// Converts a font outline into a tiny-skia path in unscaled font units.
struct SkiaPathPen {
    builder: TsPathBuilder,
    failed: bool,
}

impl SkiaPathPen {
    fn new() -> Self {
        Self {
            builder: TsPathBuilder::new(),
            failed: false,
        }
    }

    fn point(&mut self, x: f32, y: f32) -> bool {
        if x.is_finite() && y.is_finite() {
            true
        } else {
            self.failed = true;
            false
        }
    }
}

impl OutlinePen for SkiaPathPen {
    fn move_to(&mut self, x: f32, y: f32) {
        if self.point(x, y) {
            self.builder.move_to(x, y);
        }
    }

    fn line_to(&mut self, x: f32, y: f32) {
        if self.point(x, y) {
            self.builder.line_to(x, y);
        }
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        if self.point(cx0, cy0) && self.point(x, y) {
            self.builder.quad_to(cx0, cy0, x, y);
        }
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        if self.point(cx0, cy0) && self.point(cx1, cy1) && self.point(x, y) {
            self.builder.cubic_to(cx0, cy0, cx1, cy1, x, y);
        }
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

fn glyph_outline_path(font: &SkrifaFontRef<'_>, gid: SkrifaGlyphId) -> Option<TsPath> {
    let outline = font.outline_glyphs().get(gid)?;
    let mut pen = SkiaPathPen::new();
    outline
        .draw(
            DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
            &mut pen,
        )
        .ok()?;
    if pen.failed {
        return None;
    }
    let path = pen.builder.finish()?;
    let bounds = path.bounds();
    if !bounds.width().is_finite()
        || !bounds.height().is_finite()
        || bounds.width() <= 0.0
        || bounds.height() <= 0.0
    {
        return None;
    }
    Some(path)
}

fn glyph_bounds_in_space(
    font: &SkrifaFontRef<'_>,
    gid: SkrifaGlyphId,
    transform: TsTransform,
) -> Option<TsRect> {
    let path = glyph_outline_path(font, gid)?;
    let transformed = path.transform(transform)?;
    let bounds = transformed.bounds();
    if !bounds.width().is_finite()
        || !bounds.height().is_finite()
        || bounds.width() <= 0.0
        || bounds.height() <= 0.0
    {
        return None;
    }
    Some(bounds)
}

fn transform_rect(ts: TsTransform, rect: TsRect) -> Option<TsRect> {
    if !ts.is_finite() {
        return None;
    }
    let mut points = [
        TsPoint::from_xy(rect.left(), rect.top()),
        TsPoint::from_xy(rect.right(), rect.top()),
        TsPoint::from_xy(rect.left(), rect.bottom()),
        TsPoint::from_xy(rect.right(), rect.bottom()),
    ];
    ts.map_points(&mut points);
    if points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return None;
    }
    let min_x = points.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
    let min_y = points.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
    let max_x = points.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
    let max_y = points.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
    TsRect::from_ltrb(min_x, min_y, max_x, max_y)
}

fn intersect_rect(a: TsRect, b: TsRect) -> Option<TsRect> {
    TsRect::from_ltrb(
        a.left().max(b.left()),
        a.top().max(b.top()),
        a.right().min(b.right()),
        a.bottom().min(b.bottom()),
    )
}

fn union_rect(acc: Option<TsRect>, rect: TsRect) -> Option<TsRect> {
    Some(match acc {
        Some(a) => TsRect::from_ltrb(
            a.left().min(rect.left()),
            a.top().min(rect.top()),
            a.right().max(rect.right()),
            a.bottom().max(rect.bottom()),
        )?,
        None => rect,
    })
}

/// Bounds-only painter used before allocating the raster surface.
struct BoundsPainter<'a> {
    font: SkrifaFontRef<'a>,
    transform: TsTransform,
    transforms: Vec<TsTransform>,
    clips: Vec<Option<TsRect>>,
    bounds: Option<TsRect>,
    ops: usize,
    failed: bool,
}

impl<'a> BoundsPainter<'a> {
    fn new(font: SkrifaFontRef<'a>) -> Self {
        Self {
            font,
            transform: TsTransform::identity(),
            transforms: Vec::new(),
            clips: Vec::new(),
            bounds: None,
            ops: 0,
            failed: false,
        }
    }

    fn step(&mut self) -> bool {
        if self.failed {
            return false;
        }
        self.ops += 1;
        if self.ops > MAX_COLR_PAINTS {
            self.failed = true;
            return false;
        }
        true
    }

    fn clipped_region(&self, mut region: TsRect) -> Option<TsRect> {
        for clip in &self.clips {
            region = intersect_rect(region, (*clip)?)?;
        }
        Some(region)
    }

    fn add_bounds(&mut self, region: TsRect) {
        if let Some(merged) = union_rect(self.bounds, region) {
            self.bounds = Some(merged);
        }
    }

    fn finish(self) -> Option<TsRect> {
        if self.failed || !self.transforms.is_empty() || !self.clips.is_empty() {
            return None;
        }
        let bounds = self.bounds?;
        if !bounds.width().is_finite()
            || !bounds.height().is_finite()
            || bounds.width() <= 0.0
            || bounds.height() <= 0.0
        {
            return None;
        }
        Some(bounds)
    }
}

impl ColorPainter for BoundsPainter<'_> {
    fn push_transform(&mut self, transform: ColorTransform) {
        if !self.step() {
            return;
        }
        let ts = color_transform_to_tiny(transform);
        if !ts.is_finite() {
            self.failed = true;
            return;
        }
        self.transforms.push(self.transform);
        self.transform = self.transform.pre_concat(ts);
    }

    fn pop_transform(&mut self) {
        match self.transforms.pop() {
            Some(prev) => self.transform = prev,
            None => self.failed = true,
        }
    }

    fn push_clip_glyph(&mut self, glyph_id: SkrifaGlyphId) {
        if !self.step() {
            return;
        }
        if self.clips.len() >= MAX_COLR_CLIPS {
            self.failed = true;
            return;
        }
        let rect = glyph_bounds_in_space(&self.font, glyph_id, self.transform);
        self.clips.push(rect);
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox<f32>) {
        if !self.step() {
            return;
        }
        if self.clips.len() >= MAX_COLR_CLIPS {
            self.failed = true;
            return;
        }
        let rect = TsRect::from_ltrb(
            clip_box.x_min,
            clip_box.y_min,
            clip_box.x_max,
            clip_box.y_max,
        )
        .and_then(|r| transform_rect(self.transform, r));
        self.clips.push(rect);
    }

    fn pop_clip(&mut self) {
        if self.clips.pop().is_none() {
            self.failed = true;
        }
    }

    fn fill(&mut self, _brush: Brush<'_>) {
        if !self.step() {
            return;
        }
        if self.clips.is_empty() {
            // Unclipped fills have no bounded geometry; ignore like usvg.
            return;
        }
        let mut region: Option<TsRect> = None;
        for clip in &self.clips {
            let Some(rect) = *clip else {
                return;
            };
            region = match region {
                Some(existing) => match intersect_rect(existing, rect) {
                    Some(r) => Some(r),
                    None => return,
                },
                None => Some(rect),
            };
        }
        if let Some(region) = region {
            self.add_bounds(region);
        }
    }

    fn fill_glyph(
        &mut self,
        glyph_id: SkrifaGlyphId,
        _brush_transform: Option<ColorTransform>,
        _brush: Brush<'_>,
    ) {
        if !self.step() {
            return;
        }
        let Some(rect) = glyph_bounds_in_space(&self.font, glyph_id, self.transform) else {
            return;
        };
        if let Some(region) = self.clipped_region(rect) {
            self.add_bounds(region);
        }
    }

    fn push_layer(&mut self, _composite_mode: CompositeMode) {}

    fn pop_layer(&mut self) {}
}

#[derive(Clone, Copy)]
struct ColrGradientStop {
    offset: f32,
    rgba: [u8; 4],
}

/// Samples a pad-extended color line at `w` (stops sorted by offset).
fn sample_colr_color_line(stops: &[ColrGradientStop], w: f32) -> Option<[u8; 4]> {
    let first = *stops.first()?;
    let last = *stops.last()?;
    if w < first.offset {
        return Some(first.rgba);
    }
    if w > last.offset {
        return Some(last.rgba);
    }
    // At a duplicate offset the last stop at that offset applies from there
    // upward; `partition_point` finds the last stop with offset <= w.
    let after = stops.partition_point(|stop| stop.offset <= w);
    let index = after.checked_sub(1)?;
    let a = stops[index];
    if w == a.offset || index + 1 >= stops.len() {
        return Some(a.rgba);
    }
    let b = stops[index + 1];
    let span = b.offset - a.offset;
    if !(span > 0.0) || !span.is_finite() {
        return Some(b.rgba);
    }
    let t = ((w - a.offset) / span).clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 {
        (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Some([
        lerp(a.rgba[0], b.rgba[0]),
        lerp(a.rgba[1], b.rgba[1]),
        lerp(a.rgba[2], b.rgba[2]),
        lerp(a.rgba[3], b.rgba[3]),
    ])
}

enum AdjustedRadial {
    Draw {
        c0: TsPoint,
        r0: f32,
        c1: TsPoint,
        r1: f32,
        stops: Vec<ColrGradientStop>,
    },
    Nothing,
}

/// Recasts a two-circle radial gradient so neither circle has a negative
/// radius, following the COLR v1 spec note on radial gradients:
///
/// - Circles of negative radius are not drawn; only the side of the
///   radius-0 circle where the radius is positive is painted.
/// - For Pad, the color line is truncated at the radius-0 position with an
///   interpolated color stop; stops exactly at the tip stay on the drawn side.
/// - For Repeat/Reflect, whole periods of the extended color line are used to
///   move both circles onto the drawn side, preserving the repeated pattern.
///
/// Returns `None` for non-finite/overflowing derived geometry (fail closed) and
/// `Some(AdjustedRadial::Nothing)` when no circle is drawn (e.g. equal negative
/// radii).
fn adjust_radial_negative_radii(
    c0: TsPoint,
    r0: f32,
    c1: TsPoint,
    r1: f32,
    mut stops: Vec<ColrGradientStop>,
    mode: SpreadMode,
) -> Option<AdjustedRadial> {
    if (r0 >= 0.0 && r1 >= 0.0) || stops.is_empty() {
        return Some(AdjustedRadial::Draw {
            c0,
            r0,
            c1,
            r1,
            stops,
        });
    }
    if r0 == r1 {
        return Some(AdjustedRadial::Nothing);
    }
    stops.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    let r0d = f64::from(r0);
    let r1d = f64::from(r1);
    let tip = r0d / (r0d - r1d);
    if !tip.is_finite() {
        return None;
    }
    let grows = r1d > r0d;
    let (from, to, stops) = match mode {
        SpreadMode::Repeat | SpreadMode::Reflect => {
            let (period, stops) = if mode == SpreadMode::Reflect {
                let mut reflected = Vec::with_capacity(stops.len().saturating_mul(2));
                for stop in &stops {
                    reflected.push(ColrGradientStop {
                        offset: stop.offset * 0.5,
                        rgba: stop.rgba,
                    });
                }
                for stop in stops.iter().rev() {
                    reflected.push(ColrGradientStop {
                        offset: 1.0 - stop.offset * 0.5,
                        rgba: stop.rgba,
                    });
                }
                (2.0, reflected)
            } else {
                (1.0, stops)
            };
            let from = if grows {
                (tip / period).ceil() * period
            } else {
                (tip / period).floor() * period - period
            };
            (from, from + period, stops)
        }
        SpreadMode::Pad => {
            let first = stops
                .first()
                .map_or(0.0, |stop| f64::from(stop.offset).min(0.0));
            let last = stops
                .last()
                .map_or(1.0, |stop| f64::from(stop.offset).max(1.0));
            let (from, to) = if grows {
                if tip < last {
                    (tip, last)
                } else {
                    (tip, tip + 1.0)
                }
            } else if tip > first {
                (first, tip)
            } else {
                (tip - 1.0, tip)
            };
            let span = to - from;
            if !from.is_finite() || !to.is_finite() || !(span > 0.0) || !span.is_finite() {
                return None;
            }
            let at = |w: f64, offset: f32| -> Option<ColrGradientStop> {
                if !w.is_finite() || w.abs() > 1_000_000.0 {
                    return None;
                }
                Some(ColrGradientStop {
                    offset,
                    rgba: sample_colr_color_line(&stops, w as f32)?,
                })
            };
            let mut kept: Vec<ColrGradientStop> = stops
                .iter()
                .filter(|stop| {
                    let offset = f64::from(stop.offset);
                    offset >= from - 1e-6 && offset <= to + 1e-6
                })
                .map(|stop| ColrGradientStop {
                    offset: (((f64::from(stop.offset) - from) / span).clamp(0.0, 1.0)) as f32,
                    rgba: stop.rgba,
                })
                .collect();
            // Keep stops exactly at the radius-0 tip, then add interpolated
            // end stops only where the kept slice does not reach 0/1.
            let eps = 1e-6;
            if grows {
                if kept.first().is_none_or(|stop| stop.offset > eps) {
                    kept.insert(0, at(tip, 0.0)?);
                }
                if kept.last().is_none_or(|stop| stop.offset < 1.0 - eps) {
                    kept.push(at(to, 1.0)?);
                }
            } else {
                if kept.last().is_none_or(|stop| stop.offset < 1.0 - eps) {
                    kept.push(at(tip, 1.0)?);
                }
                if kept.first().is_none_or(|stop| stop.offset > eps) {
                    kept.insert(0, at(from, 0.0)?);
                }
            }
            (from, to, kept)
        }
    };
    if !from.is_finite() || !to.is_finite() || !(to > from) {
        return None;
    }
    let circle = |w: f64| -> Option<(TsPoint, f32)> {
        let x = f64::from(c0.x) + (f64::from(c1.x) - f64::from(c0.x)) * w;
        let y = f64::from(c0.y) + (f64::from(c1.y) - f64::from(c0.y)) * w;
        let radius = (r0d + w * (r1d - r0d)).max(0.0);
        if !x.is_finite()
            || !y.is_finite()
            || !radius.is_finite()
            || x.abs() > 1_000_000.0
            || y.abs() > 1_000_000.0
            || radius > 1_000_000.0
        {
            return None;
        }
        let (x, y, radius) = (x as f32, y as f32, radius as f32);
        if !x.is_finite() || !y.is_finite() || !radius.is_finite() {
            return None;
        }
        Some((TsPoint::from_xy(x, y), radius))
    };
    let (nc0, nr0) = circle(from)?;
    let (nc1, nr1) = circle(to)?;
    Some(AdjustedRadial::Draw {
        c0: nc0,
        r0: nr0,
        c1: nc1,
        r1: nr1,
        stops,
    })
}

struct ClipPath {
    /// Pixel-space clip path; `None` means an empty clip (draws nothing).
    path: Option<TsPath>,
}

struct Layer {
    pixmap: Option<Pixmap>,
    mode: CompositeMode,
}

/// Full rasterizing painter: paints paths/gradients/clip masks into a
/// premultiplied RGBA pixmap (with offscreen layers for composite paints).
struct ColrV1Painter<'a> {
    font: SkrifaFontRef<'a>,
    palette: Vec<[u8; 4]>,
    width: u32,
    height: u32,
    root: Pixmap,
    layers: Vec<Layer>,
    transform: TsTransform,
    transforms: Vec<TsTransform>,
    clips: Vec<ClipPath>,
    ops: usize,
    work: u64,
    failed: bool,
    active_pixels: u64,
}

impl<'a> ColrV1Painter<'a> {
    fn new(
        font: SkrifaFontRef<'a>,
        palette: Vec<[u8; 4]>,
        width: u32,
        height: u32,
        root_ts: TsTransform,
    ) -> Option<Self> {
        let root = Pixmap::new(width, height)?;
        Some(Self {
            font,
            palette,
            width,
            height,
            root,
            layers: Vec::new(),
            transform: root_ts,
            transforms: Vec::new(),
            clips: Vec::new(),
            ops: 0,
            work: 0,
            failed: false,
            active_pixels: u64::from(width) * u64::from(height),
        })
    }

    fn step(&mut self) -> bool {
        if self.failed {
            return false;
        }
        self.ops += 1;
        if self.ops > MAX_COLR_PAINTS {
            self.failed = true;
            return false;
        }
        true
    }

    fn charge_work(&mut self, pixels: u64) -> bool {
        self.work = self.work.saturating_add(pixels);
        if self.work > MAX_COLR_PIXEL_WORK {
            self.failed = true;
            false
        } else {
            true
        }
    }

    fn canvas_pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    fn target(&mut self) -> Option<&mut Pixmap> {
        match self.layers.last_mut() {
            Some(layer) => layer.pixmap.as_mut(),
            None => Some(&mut self.root),
        }
    }

    fn palette_rgba(&self, palette_index: u16, alpha: f32) -> [u8; 4] {
        let mut color = if palette_index == u16::MAX {
            FOREGROUND_COLOR
        } else {
            self.palette
                .get(usize::from(palette_index))
                .copied()
                .unwrap_or(FOREGROUND_COLOR)
        };
        let alpha = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        color[3] = (f32::from(color[3]) * alpha).round().clamp(0.0, 255.0) as u8;
        color
    }

    fn gradient_stops(&mut self, stops: &[SkrifaColorStop]) -> Option<Vec<ColrGradientStop>> {
        if stops.is_empty() {
            return None;
        }
        if stops.len() > MAX_COLR_GRADIENT_STOPS {
            self.failed = true;
            return None;
        }
        let mut out = Vec::with_capacity(stops.len());
        for stop in stops {
            if !stop.offset.is_finite() || !stop.alpha.is_finite() {
                self.failed = true;
                return None;
            }
            let rgba = self.palette_rgba(stop.palette_index, stop.alpha);
            out.push(ColrGradientStop {
                offset: stop.offset,
                rgba,
            });
        }
        Some(out)
    }

    fn ts_gradient_stops(stops: &[ColrGradientStop]) -> Vec<TsGradientStop> {
        stops
            .iter()
            .map(|stop| {
                TsGradientStop::new(
                    stop.offset,
                    TsColor::from_rgba8(stop.rgba[0], stop.rgba[1], stop.rgba[2], stop.rgba[3]),
                )
            })
            .collect()
    }

    fn brush_paint(
        &mut self,
        brush: &Brush<'_>,
        shader_ts: TsTransform,
    ) -> Option<TsPaint<'static>> {
        let mut paint = TsPaint::default();
        paint.anti_alias = true;
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => {
                let rgba = self.palette_rgba(*palette_index, *alpha);
                if rgba[3] == 0 {
                    return None;
                }
                paint.set_color(TsColor::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
            }
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => {
                if ![p0.x, p0.y, p1.x, p1.y].iter().all(|v| v.is_finite()) {
                    self.failed = true;
                    return None;
                }
                let stops = self.gradient_stops(color_stops)?;
                let shader = TsLinearGradient::new(
                    TsPoint::from_xy(p0.x, p0.y),
                    TsPoint::from_xy(p1.x, p1.y),
                    Self::ts_gradient_stops(&stops),
                    spread_mode(*extend),
                    shader_ts,
                )?;
                paint.shader = shader;
            }
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                if ![c0.x, c0.y, c1.x, c1.y, *r0, *r1]
                    .iter()
                    .all(|v| v.is_finite())
                {
                    self.failed = true;
                    return None;
                }
                let stops = self.gradient_stops(color_stops)?;
                let mode = spread_mode(*extend);
                let Some(adjusted) = adjust_radial_negative_radii(
                    TsPoint::from_xy(c0.x, c0.y),
                    *r0,
                    TsPoint::from_xy(c1.x, c1.y),
                    *r1,
                    stops,
                    mode,
                ) else {
                    self.failed = true;
                    return None;
                };
                let AdjustedRadial::Draw {
                    c0,
                    r0,
                    c1,
                    r1,
                    stops,
                } = adjusted
                else {
                    return None;
                };
                let shader = TsRadialGradient::new(
                    c0,
                    r0,
                    c1,
                    r1,
                    Self::ts_gradient_stops(&stops),
                    mode,
                    shader_ts,
                )?;
                paint.shader = shader;
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => {
                if ![c0.x, c0.y, *start_angle, *end_angle]
                    .iter()
                    .all(|v| v.is_finite())
                    || *start_angle > *end_angle
                {
                    self.failed = true;
                    return None;
                }
                let stops = self.gradient_stops(color_stops)?;
                let shader = TsSweepGradient::new(
                    TsPoint::from_xy(c0.x, c0.y),
                    *start_angle,
                    *end_angle,
                    Self::ts_gradient_stops(&stops),
                    spread_mode(*extend),
                    shader_ts,
                )?;
                paint.shader = shader;
            }
        }
        Some(paint)
    }

    /// Intersects all active clip paths into a pixel-space alpha mask.
    /// `Ok(None)` means the clip is empty (nothing should be drawn).
    fn clip_mask(&self) -> Result<Option<TsMask>, ()> {
        if self.clips.is_empty() {
            return Ok(None);
        }
        let mut mask = TsMask::new(self.width, self.height).ok_or(())?;
        let mut first = true;
        for clip in &self.clips {
            let Some(path) = clip.path.as_ref() else {
                return Ok(None);
            };
            if first {
                mask.fill_path(path, FillRule::Winding, true, TsTransform::identity());
                first = false;
            } else {
                mask.intersect_path(path, FillRule::Winding, true, TsTransform::identity());
            }
        }
        Ok(Some(mask))
    }

    fn finish(self) -> Option<Pixmap> {
        if self.failed
            || !self.transforms.is_empty()
            || !self.clips.is_empty()
            || !self.layers.is_empty()
        {
            return None;
        }
        Some(self.root)
    }
}

fn spread_mode(extend: ColorExtend) -> SpreadMode {
    match extend {
        ColorExtend::Pad | ColorExtend::Unknown => SpreadMode::Pad,
        ColorExtend::Repeat => SpreadMode::Repeat,
        ColorExtend::Reflect => SpreadMode::Reflect,
    }
}

fn composite_blend_mode(mode: CompositeMode) -> Option<BlendMode> {
    Some(match mode {
        CompositeMode::Clear => BlendMode::Clear,
        CompositeMode::Src => BlendMode::Source,
        CompositeMode::Dest => BlendMode::Destination,
        CompositeMode::SrcOver => BlendMode::SourceOver,
        CompositeMode::DestOver => BlendMode::DestinationOver,
        CompositeMode::SrcIn => BlendMode::SourceIn,
        CompositeMode::DestIn => BlendMode::DestinationIn,
        CompositeMode::SrcOut => BlendMode::SourceOut,
        CompositeMode::DestOut => BlendMode::DestinationOut,
        CompositeMode::SrcAtop => BlendMode::SourceAtop,
        CompositeMode::DestAtop => BlendMode::DestinationAtop,
        CompositeMode::Xor => BlendMode::Xor,
        CompositeMode::Plus => BlendMode::Plus,
        CompositeMode::Screen => BlendMode::Screen,
        CompositeMode::Overlay => BlendMode::Overlay,
        CompositeMode::Darken => BlendMode::Darken,
        CompositeMode::Lighten => BlendMode::Lighten,
        CompositeMode::ColorDodge => BlendMode::ColorDodge,
        CompositeMode::ColorBurn => BlendMode::ColorBurn,
        CompositeMode::HardLight => BlendMode::HardLight,
        CompositeMode::SoftLight => BlendMode::SoftLight,
        CompositeMode::Difference => BlendMode::Difference,
        CompositeMode::Exclusion => BlendMode::Exclusion,
        CompositeMode::Multiply => BlendMode::Multiply,
        CompositeMode::HslHue => BlendMode::Hue,
        CompositeMode::HslSaturation => BlendMode::Saturation,
        CompositeMode::HslColor => BlendMode::Color,
        CompositeMode::HslLuminosity => BlendMode::Luminosity,
        CompositeMode::Unknown => return None,
    })
}

impl ColorPainter for ColrV1Painter<'_> {
    fn push_transform(&mut self, transform: ColorTransform) {
        if !self.step() {
            return;
        }
        let ts = color_transform_to_tiny(transform);
        if !ts.is_finite() {
            self.failed = true;
            return;
        }
        self.transforms.push(self.transform);
        self.transform = self.transform.pre_concat(ts);
    }

    fn pop_transform(&mut self) {
        match self.transforms.pop() {
            Some(prev) => self.transform = prev,
            None => self.failed = true,
        }
    }

    fn push_clip_glyph(&mut self, glyph_id: SkrifaGlyphId) {
        if !self.step() {
            return;
        }
        if self.clips.len() >= MAX_COLR_CLIPS {
            self.failed = true;
            return;
        }
        let path =
            glyph_outline_path(&self.font, glyph_id).and_then(|p| p.transform(self.transform));
        self.clips.push(ClipPath { path });
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox<f32>) {
        if !self.step() {
            return;
        }
        if self.clips.len() >= MAX_COLR_CLIPS {
            self.failed = true;
            return;
        }
        let path = TsRect::from_ltrb(
            clip_box.x_min,
            clip_box.y_min,
            clip_box.x_max,
            clip_box.y_max,
        )
        .map(TsPathBuilder::from_rect)
        .and_then(|p| p.transform(self.transform));
        self.clips.push(ClipPath { path });
    }

    fn pop_clip(&mut self) {
        if self.clips.pop().is_none() {
            self.failed = true;
        }
    }

    fn fill(&mut self, brush: Brush<'_>) {
        if !self.step() {
            return;
        }
        if self.clips.is_empty() {
            // Unclipped fills have no bounded geometry; ignore like usvg.
            return;
        }
        let canvas_pixels = self.canvas_pixels();
        if !self.charge_work(canvas_pixels) {
            return;
        }
        let mask = match self.clip_mask() {
            Ok(Some(mask)) => mask,
            Ok(None) => return,
            Err(()) => {
                self.failed = true;
                return;
            }
        };
        let Some(paint) = self.brush_paint(&brush, self.transform) else {
            return;
        };
        let Some(rect) = TsRect::from_ltrb(0.0, 0.0, self.width as f32, self.height as f32) else {
            return;
        };
        let path = TsPathBuilder::from_rect(rect);
        if let Some(target) = self.target() {
            target.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                TsTransform::identity(),
                Some(&mask),
            );
        }
    }

    fn fill_glyph(
        &mut self,
        glyph_id: SkrifaGlyphId,
        brush_transform: Option<ColorTransform>,
        brush: Brush<'_>,
    ) {
        if !self.step() {
            return;
        }
        let canvas_pixels = self.canvas_pixels();
        let work = if self.clips.is_empty() {
            canvas_pixels
        } else {
            canvas_pixels.saturating_mul(2)
        };
        if !self.charge_work(work) {
            return;
        }
        let Some(path) = glyph_outline_path(&self.font, glyph_id) else {
            return;
        };
        let brush_ts = match brush_transform {
            Some(t) => {
                let ts = color_transform_to_tiny(t);
                if !ts.is_finite() {
                    self.failed = true;
                    return;
                }
                ts
            }
            None => TsTransform::identity(),
        };
        let Some(paint) = self.brush_paint(&brush, brush_ts) else {
            return;
        };
        let mask = if self.clips.is_empty() {
            None
        } else {
            match self.clip_mask() {
                Ok(Some(mask)) => Some(mask),
                Ok(None) => return,
                Err(()) => {
                    self.failed = true;
                    return;
                }
            }
        };
        let transform = self.transform;
        if let Some(target) = self.target() {
            target.fill_path(&path, &paint, FillRule::Winding, transform, mask.as_ref());
        }
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        if !self.step() {
            return;
        }
        if self.layers.len() >= MAX_COLR_LAYERS {
            self.failed = true;
            return;
        }
        let pixels = u64::from(self.width) * u64::from(self.height);
        if self.active_pixels.saturating_add(pixels) > MAX_COLR_TOTAL_PIXELS {
            self.failed = true;
            return;
        }
        match Pixmap::new(self.width, self.height) {
            Some(pixmap) => {
                self.active_pixels += pixels;
                self.layers.push(Layer {
                    pixmap: Some(pixmap),
                    mode: composite_mode,
                });
            }
            None => self.failed = true,
        }
    }

    fn pop_layer(&mut self) {
        let mode = self
            .layers
            .last()
            .map(|layer| layer.mode)
            .unwrap_or(CompositeMode::SrcOver);
        self.pop_layer_with_mode(mode);
    }

    fn pop_layer_with_mode(&mut self, composite_mode: CompositeMode) {
        if self.failed {
            return;
        }
        let Some(layer) = self.layers.pop() else {
            self.failed = true;
            return;
        };
        let Some(top) = layer.pixmap else {
            return;
        };
        let pixels = u64::from(self.width) * u64::from(self.height);
        self.active_pixels = self.active_pixels.saturating_sub(pixels);
        if !self.charge_work(pixels) {
            return;
        }
        let Some(blend) = composite_blend_mode(composite_mode) else {
            self.failed = true;
            return;
        };
        let mask = if self.clips.is_empty() {
            None
        } else {
            match self.clip_mask() {
                Ok(Some(mask)) => Some(mask),
                Ok(None) => return,
                Err(()) => {
                    self.failed = true;
                    return;
                }
            }
        };
        let paint = PixmapPaint {
            opacity: 1.0,
            blend_mode: blend,
            quality: tiny_skia::FilterQuality::Nearest,
        };
        if let Some(parent) = self.target() {
            parent.draw_pixmap(
                0,
                0,
                top.as_ref(),
                &paint,
                TsTransform::identity(),
                mask.as_ref(),
            );
        }
    }
}

/// Pre-validates the raw COLR v1 paint graph before handing it to skrifa.
///
/// `skrifa::ColorPainter` callbacks cannot abort traversal, and nested
/// `PaintGlyph`/layer DAGs can expand exponentially even when the packed
/// table is tiny. This walk uses the same read-fonts parsing and cycle/depth
/// rules as skrifa, charges an upper bound for the expanded traversal
/// (including skrifa's double traversal of a `PaintGlyph` child when its
/// fill-glyph fast path fails), and aborts as soon as the budget is exceeded.
/// On success skrifa's own traversal is guaranteed to stay within the same
/// callback/node budget.
fn preflight_colr_v1_graph<'a>(font: &SkrifaFontRef<'a>, gid: SkrifaGlyphId) -> Result<(), usize> {
    struct Preflight<'a> {
        colr: RawColr<'a>,
        visited: usize,
        callbacks: usize,
        active: Vec<usize>,
    }

    impl<'a> Preflight<'a> {
        fn charge(&mut self, nodes: usize, callbacks: usize) -> Result<(), ()> {
            let next_nodes = self.visited.checked_add(nodes).ok_or(())?;
            let next_callbacks = self.callbacks.checked_add(callbacks).ok_or(())?;
            if next_nodes > MAX_COLR_PAINTS || next_callbacks > MAX_COLR_PAINTS {
                return Err(());
            }
            self.visited = next_nodes;
            self.callbacks = next_callbacks;
            Ok(())
        }

        fn enter(&mut self, id: usize) -> Result<(), ()> {
            if self.active.contains(&id) {
                return Err(());
            }
            self.active.push(id);
            Ok(())
        }

        fn check_gradient(&mut self, stops: usize, line_ok: bool) -> Result<(), ()> {
            if !line_ok || stops > MAX_COLR_GRADIENT_STOPS {
                return Err(());
            }
            self.charge(0, 1)
        }

        fn check_child(&mut self, paint: RawPaint<'a>, depth: usize) -> Result<(), ()> {
            self.charge(0, 2)?;
            self.check_paint(paint, depth + 1)
        }

        fn check_paint(&mut self, paint: RawPaint<'a>, depth: usize) -> Result<(), ()> {
            if depth >= MAX_COLR_TRAVERSAL_DEPTH {
                return Err(());
            }
            self.charge(1, 0)?;
            match paint {
                RawPaint::ColrLayers(layers) => {
                    let start = layers.first_layer_index() as usize;
                    let count = layers.num_layers() as usize;
                    for i in 0..count {
                        let index = start.checked_add(i).ok_or(())?;
                        let (child, id) = self.colr.v1_layer(index).map_err(|_| ())?;
                        self.enter(id)?;
                        let result = self.check_paint(child, depth + 1);
                        self.active.pop();
                        result?;
                    }
                }
                RawPaint::Solid(_) | RawPaint::VarSolid(_) => self.charge(0, 1)?,
                RawPaint::LinearGradient(g) => {
                    let line = g.color_line();
                    self.check_gradient(
                        line.as_ref().map(|l| l.color_stops().len()).unwrap_or(0),
                        line.is_ok(),
                    )?;
                }
                RawPaint::VarLinearGradient(g) => {
                    let line = g.color_line();
                    self.check_gradient(
                        line.as_ref().map(|l| l.color_stops().len()).unwrap_or(0),
                        line.is_ok(),
                    )?;
                }
                RawPaint::RadialGradient(g) => {
                    let line = g.color_line();
                    self.check_gradient(
                        line.as_ref().map(|l| l.color_stops().len()).unwrap_or(0),
                        line.is_ok(),
                    )?;
                }
                RawPaint::VarRadialGradient(g) => {
                    let line = g.color_line();
                    self.check_gradient(
                        line.as_ref().map(|l| l.color_stops().len()).unwrap_or(0),
                        line.is_ok(),
                    )?;
                }
                RawPaint::SweepGradient(g) => {
                    let line = g.color_line();
                    self.check_gradient(
                        line.as_ref().map(|l| l.color_stops().len()).unwrap_or(0),
                        line.is_ok(),
                    )?;
                }
                RawPaint::VarSweepGradient(g) => {
                    let line = g.color_line();
                    self.check_gradient(
                        line.as_ref().map(|l| l.color_stops().len()).unwrap_or(0),
                        line.is_ok(),
                    )?;
                }
                RawPaint::Glyph(glyph) => {
                    let child = glyph.paint().map_err(|_| ())?;
                    let nodes_before = self.visited;
                    let callbacks_before = self.callbacks;
                    self.check_paint(child, depth + 1)?;
                    let nodes = self.visited - nodes_before;
                    let callbacks = self.callbacks - callbacks_before;
                    // Worst case: skrifa's fill-glyph optimization fails and it
                    // re-traverses the child under push_clip_glyph/pop_clip.
                    self.charge(nodes, callbacks)?;
                    self.charge(0, 2)?;
                }
                RawPaint::ColrGlyph(glyph) => {
                    let target: SkrifaGlyphId = glyph.glyph_id().into();
                    let (child, id) = self.colr.v1_base_glyph(target).map_err(|_| ())?.ok_or(())?;
                    if self.colr.v1_clip_box(target).ok().flatten().is_some() {
                        self.charge(0, 2)?;
                    }
                    self.enter(id)?;
                    let result = self.check_paint(child, depth + 1);
                    self.active.pop();
                    result?;
                }
                RawPaint::Transform(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::VarTransform(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::Translate(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::VarTranslate(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::Scale(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::VarScale(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::ScaleAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::VarScaleAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::ScaleUniform(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::VarScaleUniform(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::ScaleUniformAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::VarScaleUniformAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::Rotate(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::VarRotate(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::RotateAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::VarRotateAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::Skew(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::VarSkew(g) => self.check_child(g.paint().map_err(|_| ())?, depth)?,
                RawPaint::SkewAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::VarSkewAroundCenter(g) => {
                    self.check_child(g.paint().map_err(|_| ())?, depth)?
                }
                RawPaint::Composite(g) => {
                    self.charge(0, 4)?;
                    let source = g.source_paint().map_err(|_| ())?;
                    let backdrop = g.backdrop_paint().map_err(|_| ())?;
                    self.check_paint(backdrop, depth + 1)?;
                    self.check_paint(source, depth + 1)?;
                }
            }
            Ok(())
        }
    }

    let colr = font.colr().map_err(|_| 0usize)?;
    let (root_paint, root_id) = colr.v1_base_glyph(gid).map_err(|_| 0usize)?.ok_or(0usize)?;
    let clipped = colr.v1_clip_box(gid).ok().flatten().is_some();
    let mut preflight = Preflight {
        colr,
        visited: 0,
        callbacks: 0,
        active: Vec::new(),
    };
    let result = (|| -> Result<(), ()> {
        if clipped {
            preflight.charge(0, 2)?;
        }
        preflight.enter(root_id)?;
        preflight.check_paint(root_paint, 0)
    })();
    result.map_err(|_| preflight.visited)
}

// ---------------------------------------------------------------------------
// OpenType SVG table (Slice D)
// ---------------------------------------------------------------------------

/// Validates and decodes one `SVG ` table document, with bounded gzip
/// decompression and DTD/entity rejection.
pub(crate) fn decode_svg_document(data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() > MAX_SVG_RAW_BYTES {
        return None;
    }
    let decoded = if data.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read as _;
        let decoder = flate2::read::GzDecoder::new(data);
        let mut out = Vec::new();
        let mut limited = decoder.take((MAX_SVG_DECOMPRESSED_BYTES as u64).saturating_add(1));
        limited.read_to_end(&mut out).ok()?;
        if out.len() > MAX_SVG_DECOMPRESSED_BYTES {
            return None;
        }
        out
    } else {
        data.to_vec()
    };
    let text = std::str::from_utf8(&decoded).ok()?;
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return None;
    }
    Some(decoded)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SvgImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl SvgImageFormat {
    fn from_mime(mime: &str) -> Option<Self> {
        if mime.eq_ignore_ascii_case("image/png") {
            Some(Self::Png)
        } else if mime.eq_ignore_ascii_case("image/jpeg") || mime.eq_ignore_ascii_case("image/jpg")
        {
            Some(Self::Jpeg)
        } else if mime.eq_ignore_ascii_case("image/gif") {
            Some(Self::Gif)
        } else if mime.eq_ignore_ascii_case("image/webp") {
            Some(Self::Webp)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SvgImageInfo {
    width: u32,
    height: u32,
    pixels: u64,
    bytes: usize,
}

#[derive(Clone, Copy, Debug)]
struct SvgImageDims {
    width: u32,
    height: u32,
    pixels: u64,
}

fn svg_image_dims_in_bounds(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= MAX_SVG_IMAGE_DIM && height <= MAX_SVG_IMAGE_DIM
}

fn svg_image_dims(width: u32, height: u32) -> Option<SvgImageDims> {
    if !svg_image_dims_in_bounds(width, height) {
        return None;
    }
    let pixels = u64::from(width).checked_mul(u64::from(height))?;
    if pixels == 0 || pixels > MAX_COLR_TOTAL_PIXELS {
        return None;
    }
    Some(SvgImageDims {
        width,
        height,
        pixels,
    })
}

fn svg_png_dimensions(data: &[u8]) -> Option<SvgImageDims> {
    if data.len() < 33 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    if data.get(8..12) != Some(&13u32.to_be_bytes()[..]) || data.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let width = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
    svg_image_dims(width, height)
}

fn svg_jpeg_dimensions(data: &[u8]) -> Option<SvgImageDims> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 || data[2] != 0xFF {
        return None;
    }
    let mut index = 2usize;
    while index < data.len() {
        if data[index] != 0xFF {
            return None;
        }
        while index < data.len() && data[index] == 0xFF {
            index += 1;
        }
        let marker = *data.get(index)?;
        index = index.checked_add(1)?;
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        let len_bytes = data.get(index..index.checked_add(2)?)?;
        let segment_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        if segment_len < 2 || index.checked_add(segment_len)? > data.len() {
            return None;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if segment_len < 7 {
                return None;
            }
            let height = u32::from(u16::from_be_bytes([
                *data.get(index + 3)?,
                *data.get(index + 4)?,
            ]));
            let width = u32::from(u16::from_be_bytes([
                *data.get(index + 5)?,
                *data.get(index + 6)?,
            ]));
            return svg_image_dims(width, height);
        }
        index = index.checked_add(segment_len)?;
    }
    None
}

fn svg_gif_dimensions(data: &[u8]) -> Option<SvgImageDims> {
    if data.len() < 13 || !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        return None;
    }
    let logical_w = u32::from(u16::from_le_bytes([data[6], data[7]]));
    let logical_h = u32::from(u16::from_le_bytes([data[8], data[9]]));
    let logical = svg_image_dims(logical_w, logical_h)?;
    let packed = data[10];
    let mut index = 13usize;
    if packed & 0x80 != 0 {
        let entries = 1usize.checked_shl(u32::from(packed & 0x07) + 1)?;
        let table_bytes = entries.checked_mul(3)?;
        index = index.checked_add(table_bytes)?;
        if index > data.len() {
            return None;
        }
    }
    loop {
        let block = *data.get(index)?;
        index = index.checked_add(1)?;
        match block {
            0x2C => {
                let desc = data.get(index..index.checked_add(9)?)?;
                let frame_w = u32::from(u16::from_le_bytes([desc[4], desc[5]]));
                let frame_h = u32::from(u16::from_le_bytes([desc[6], desc[7]]));
                if !svg_image_dims_in_bounds(frame_w, frame_h) {
                    return None;
                }
                let frame_pixels = u64::from(frame_w).checked_mul(u64::from(frame_h))?;
                if frame_pixels == 0 || frame_pixels > MAX_COLR_TOTAL_PIXELS {
                    return None;
                }
                return Some(SvgImageDims {
                    width: logical.width,
                    height: logical.height,
                    pixels: logical.pixels.max(frame_pixels),
                });
            }
            0x21 => {
                // Extension block: label byte, then length-prefixed sub-blocks.
                data.get(index)?;
                index = index.checked_add(1)?;
                loop {
                    let block_len = usize::from(*data.get(index)?);
                    index = index.checked_add(1)?;
                    if block_len == 0 {
                        break;
                    }
                    index = index.checked_add(block_len)?;
                    if index > data.len() {
                        return None;
                    }
                }
            }
            _ => return None,
        }
    }
}

fn svg_webp_dimensions(data: &[u8]) -> Option<SvgImageDims> {
    if data.len() < 20 || data.get(0..4) != Some(b"RIFF") || data.get(8..12) != Some(b"WEBP") {
        return None;
    }
    let riff_size = usize::try_from(u32::from_le_bytes(data.get(4..8)?.try_into().ok()?)).ok()?;
    let declared = riff_size.checked_add(8)?;
    if riff_size < 12 || declared > data.len() {
        return None;
    }
    let chunk_size =
        usize::try_from(u32::from_le_bytes(data.get(16..20)?.try_into().ok()?)).ok()?;
    let chunk_end = 20usize.checked_add(chunk_size)?;
    if chunk_end > data.len() {
        return None;
    }
    match data.get(12..16)? {
        b"VP8X" => {
            if chunk_size < 10 || data.len() < 30 {
                return None;
            }
            let width = 1u32
                + u32::from(data[24])
                + (u32::from(data[25]) << 8)
                + (u32::from(data[26]) << 16);
            let height = 1u32
                + u32::from(data[27])
                + (u32::from(data[28]) << 8)
                + (u32::from(data[29]) << 16);
            svg_image_dims(width, height)
        }
        b"VP8L" => {
            if chunk_size < 5 || data.len() < 25 || data[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes(data.get(21..25)?.try_into().ok()?);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            svg_image_dims(width, height)
        }
        b"VP8 " => {
            if chunk_size < 10 || data.len() < 30 || data.get(23..26) != Some(&[0x9D, 0x01, 0x2A]) {
                return None;
            }
            let width = u32::from(u16::from_le_bytes([data[26], data[27]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([data[28], data[29]]) & 0x3FFF);
            svg_image_dims(width, height)
        }
        _ => None,
    }
}

fn svg_image_dimensions(format: SvgImageFormat, data: &[u8]) -> Option<SvgImageDims> {
    match format {
        SvgImageFormat::Png => svg_png_dimensions(data),
        SvgImageFormat::Jpeg => svg_jpeg_dimensions(data),
        SvgImageFormat::Gif => svg_gif_dimensions(data),
        SvgImageFormat::Webp => svg_webp_dimensions(data),
    }
}

fn svg_base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_svg_base64(payload: &str) -> Option<Vec<u8>> {
    let bytes = payload.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SVG_IMAGE_BASE64_BYTES {
        return None;
    }
    let mut pad = 0usize;
    while pad < bytes.len() && bytes[bytes.len() - 1 - pad] == b'=' {
        pad += 1;
    }
    if pad > 2 {
        return None;
    }
    let data_len = bytes.len().checked_sub(pad)?;
    if data_len == 0 || bytes[..data_len].contains(&b'=') {
        return None;
    }
    let rem = data_len % 4;
    if rem == 1 {
        return None;
    }
    let expected_pad = match rem {
        0 => 0,
        2 => 2,
        3 => 1,
        _ => return None,
    };
    if pad > 0 && (bytes.len() % 4 != 0 || pad != expected_pad) {
        return None;
    }
    let decoded_len = (data_len / 4) * 3
        + match rem {
            2 => 1,
            3 => 2,
            _ => 0,
        };
    if decoded_len == 0 || decoded_len > MAX_SVG_IMAGE_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(decoded_len);
    let groups = data_len / 4;
    for group in 0..groups {
        let index = group * 4;
        let a = svg_base64_value(bytes[index])?;
        let b = svg_base64_value(bytes[index + 1])?;
        let c = svg_base64_value(bytes[index + 2])?;
        let d = svg_base64_value(bytes[index + 3])?;
        out.push((a << 2) | (b >> 4));
        out.push(((b & 0x0F) << 4) | (c >> 2));
        out.push(((c & 0x03) << 6) | d);
    }
    let tail = &bytes[groups * 4..data_len];
    match tail.len() {
        0 => {}
        2 => {
            let a = svg_base64_value(tail[0])?;
            let b = svg_base64_value(tail[1])?;
            out.push((a << 2) | (b >> 4));
        }
        3 => {
            let a = svg_base64_value(tail[0])?;
            let b = svg_base64_value(tail[1])?;
            let c = svg_base64_value(tail[2])?;
            out.push((a << 2) | (b >> 4));
            out.push(((b & 0x0F) << 4) | (c >> 2));
        }
        _ => return None,
    }
    if out.len() != decoded_len {
        return None;
    }
    Some(out)
}

fn validate_svg_image_data(format: SvgImageFormat, data: &[u8]) -> Option<SvgImageInfo> {
    if data.is_empty() || data.len() > MAX_SVG_IMAGE_BYTES {
        return None;
    }
    let dims = svg_image_dimensions(format, data)?;
    Some(SvgImageInfo {
        width: dims.width,
        height: dims.height,
        pixels: dims.pixels,
        bytes: data.len(),
    })
}

fn parse_svg_data_url(href: &str) -> Option<SvgImageInfo> {
    if href.is_empty() || href.len() > MAX_SVG_IMAGE_URL_BYTES {
        return None;
    }
    let bytes = href.as_bytes();
    if !bytes.iter().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    if bytes.len() < 5 || !bytes.get(..5)?.eq_ignore_ascii_case(b"data:") {
        return None;
    }
    let rest = href.get(5..)?;
    let (header, payload) = rest.split_once(',')?;
    if payload.contains(',') {
        return None;
    }
    let (mime, suffix) = header.split_once(';')?;
    if !suffix.eq_ignore_ascii_case("base64") {
        return None;
    }
    let format = SvgImageFormat::from_mime(mime)?;
    let decoded = decode_svg_base64(payload)?;
    validate_svg_image_data(format, &decoded)
}

fn svg_image_href<'a, 'input>(node: resvg::usvg::roxmltree::Node<'a, 'input>) -> Option<&'a str> {
    let mut href = None;
    for attr in node.attributes().filter(|attr| attr.name() == "href") {
        if !matches!(attr.namespace(), None | Some(SVG_ATTR_XLINK_NS)) || href.is_some() {
            return None;
        }
        href = Some(attr.value());
    }
    href
}

fn resolve_svg_image_data(mime: &str, data: Arc<Vec<u8>>) -> Option<resvg::usvg::ImageKind> {
    let format = SvgImageFormat::from_mime(mime)?;
    validate_svg_image_data(format, &data)?;
    Some(match format {
        SvgImageFormat::Png => resvg::usvg::ImageKind::PNG(data),
        SvgImageFormat::Jpeg => resvg::usvg::ImageKind::JPEG(data),
        SvgImageFormat::Gif => resvg::usvg::ImageKind::GIF(data),
        SvgImageFormat::Webp => resvg::usvg::ImageKind::WEBP(data),
    })
}

/// Summary of a validated SVG XML document used to select/render one glyph.
pub(crate) struct SvgXmlSummary {
    has_explicit_glyph_ids: bool,
    target_found: bool,
    target_is_root: bool,
    has_text: bool,
    root_start_tag_end: usize,
    root_close_tag_start: usize,
    root_end: usize,
    root_self_closing: bool,
}

const SVG_ATTR_SVG_NS: &str = "http://www.w3.org/2000/svg";
const SVG_ATTR_XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const SVG_ATTR_XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// usvg's attribute namespace filter: null, SVG, XLink and XML namespaces are
/// accepted, then matched by local name.
fn usvg_attr_namespace_allowed(namespace: Option<&str>) -> bool {
    matches!(
        namespace,
        None | Some(SVG_ATTR_SVG_NS) | Some(SVG_ATTR_XLINK_NS) | Some(SVG_ATTR_XML_NS)
    )
}

/// Read the first attribute accepted by usvg's namespace filter.
fn svg_attr<'a, 'input>(
    node: resvg::usvg::roxmltree::Node<'a, 'input>,
    name: &str,
) -> Option<&'a str> {
    node.attributes()
        .find(|attr| attr.name() == name && usvg_attr_namespace_allowed(attr.namespace()))
        .map(|attr| attr.value())
}

fn svg_bounded_number(value: f64, allow_negative: bool, max: f64) -> bool {
    value.is_finite() && value.abs() <= max && (allow_negative || value >= 0.0)
}

fn svg_length_attr_ok(value: &str, allow_negative: bool, max: f64) -> bool {
    value
        .trim()
        .parse::<svgtypes::Length>()
        .ok()
        .is_some_and(|length| svg_bounded_number(length.number, allow_negative, max))
}

fn svg_length_list_attr_ok(value: &str, allow_negative: bool, max: f64) -> bool {
    let mut any = false;
    for item in svgtypes::LengthListParser::from(value) {
        let Ok(length) = item else {
            return false;
        };
        any = true;
        if !svg_bounded_number(length.number, allow_negative, max) {
            return false;
        }
    }
    any || value.trim().is_empty()
}

fn svg_number_list_attr_ok(value: &str, allow_negative: bool, max: f64) -> bool {
    let mut any = false;
    for item in svgtypes::NumberListParser::from(value) {
        let Ok(number) = item else {
            return false;
        };
        any = true;
        if !svg_bounded_number(number, allow_negative, max) {
            return false;
        }
    }
    any || value.trim().is_empty()
}

fn svg_font_size_attr_ok(value: &str) -> bool {
    let value = value.trim();
    if matches!(
        value,
        "xx-small"
            | "x-small"
            | "small"
            | "medium"
            | "large"
            | "x-large"
            | "xx-large"
            | "smaller"
            | "larger"
    ) {
        return true;
    }
    svg_length_attr_ok(value, false, f64::from(MAX_SVG_DOC_DIM))
}

fn svg_text_attr_ok(name: &str, value: &str) -> bool {
    let max = f64::from(MAX_SVG_DOC_DIM);
    match name {
        "x" | "y" | "dx" | "dy" => svg_length_list_attr_ok(value, true, max),
        "rotate" => svg_number_list_attr_ok(value, true, max),
        "font-size" => svg_font_size_attr_ok(value),
        "letter-spacing" | "word-spacing" => {
            value.trim() == "normal" || svg_length_attr_ok(value, true, max)
        }
        "baseline-shift" => {
            matches!(value.trim(), "baseline" | "sub" | "super" | "normal")
                || svg_length_attr_ok(value, true, max)
        }
        "textLength" => svg_length_attr_ok(value, false, max),
        _ => true,
    }
}

/// Rejects CSS `@import`/`@font-face` and any `url(...)` other than a local
/// `#id` reference. This covers both `<style>` elements and inline `style`
/// attributes before usvg parses CSS.
fn svg_css_is_safe(css: &str) -> bool {
    let lower = css.to_ascii_lowercase();
    if lower.contains("@import") || lower.contains("@font-face") {
        return false;
    }
    let mut rest = lower.as_str();
    while let Some(index) = rest.find("url(") {
        let after = &rest[index + 4..];
        let Some(end) = after.find(')') else {
            return false;
        };
        let mut inner = after[..end].trim();
        if inner.len() >= 2 {
            let bytes = inner.as_bytes();
            if (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
                || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            {
                inner = inner[1..inner.len() - 1].trim();
            }
        }
        if !inner.starts_with('#') {
            return false;
        }
        rest = &after[end + 1..];
    }
    true
}

/// Rejects `url(...)` references outside CSS too (e.g. `fill="url(http://...)"`),
/// allowing only local `#id` paint-server/clip references.
fn svg_attr_url_refs_ok(value: &str) -> bool {
    if !value.to_ascii_lowercase().contains("url(") {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(index) = rest.find("url(") {
        let after = &rest[index + 4..];
        let Some(end) = after.find(')') else {
            return false;
        };
        let mut inner = after[..end].trim();
        if inner.len() >= 2 {
            let bytes = inner.as_bytes();
            if (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
                || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            {
                inner = inner[1..inner.len() - 1].trim();
            }
        }
        if !inner.starts_with('#') {
            return false;
        }
        rest = &after[end + 1..];
    }
    true
}

fn svg_style_attr_ok(value: &str) -> bool {
    let max = f64::from(MAX_SVG_DOC_DIM);
    if !svg_css_is_safe(value) {
        return false;
    }
    for declaration in value.split(';') {
        let declaration = declaration.trim();
        if declaration.is_empty() {
            continue;
        }
        let Some((property, val)) = declaration.split_once(':') else {
            return false;
        };
        let property = property.trim().to_ascii_lowercase();
        let val = val.trim();
        let ok = match property.as_str() {
            "font-size" => svg_font_size_attr_ok(val),
            "letter-spacing" | "word-spacing" => {
                val.eq_ignore_ascii_case("normal") || svg_length_attr_ok(val, true, max)
            }
            "baseline-shift" => {
                matches!(
                    val.to_ascii_lowercase().as_str(),
                    "baseline" | "sub" | "super" | "normal"
                ) || svg_length_attr_ok(val, true, max)
            }
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    true
}

fn svg_direct_text_chars(node: resvg::usvg::roxmltree::Node<'_, '_>) -> Option<usize> {
    let mut total = 0usize;
    for child in node.children().filter(|child| child.is_text()) {
        let count = child.text().unwrap_or("").chars().count();
        total = total.checked_add(count)?;
    }
    Some(total)
}

/// Per-element path-building work usvg performs while converting shapes.
/// `<path d>` is counted with the same `svgtypes` simplifying parser usvg
/// uses; polygon/polyline coordinates conservatively charge digit count, and
/// basic shapes charge a fixed upper bound on generated path segments.
fn svg_shape_segment_work(node: resvg::usvg::roxmltree::Node<'_, '_>) -> Option<u64> {
    let name = node.tag_name().name();
    let charge = |bytes: &[u8]| -> Option<u64> {
        let mut count = 0u64;
        for byte in bytes {
            if byte.is_ascii_digit() {
                count = count.checked_add(1)?;
                if count > MAX_SVG_PATH_SEGMENTS as u64 {
                    return None;
                }
            }
        }
        Some(count)
    };
    match name {
        "path" => {
            let mut best = 0u64;
            for attr in node
                .attributes()
                .filter(|attr| attr.name() == "d" && usvg_attr_namespace_allowed(attr.namespace()))
            {
                let mut count = 0u64;
                for segment in svgtypes::SimplifyingPathParser::from(attr.value()) {
                    if segment.is_err() {
                        break;
                    }
                    count = count.checked_add(1)?;
                    if count > MAX_SVG_PATH_SEGMENTS as u64 {
                        return None;
                    }
                }
                best = best.max(count);
            }
            Some(best)
        }
        "polyline" | "polygon" => {
            let mut best = 0u64;
            for attr in node.attributes().filter(|attr| {
                attr.name() == "points" && usvg_attr_namespace_allowed(attr.namespace())
            }) {
                best = best.max(charge(attr.value().as_bytes())?);
            }
            Some(best)
        }
        "line" => Some(2),
        "rect" => {
            let has_radius = node.attributes().any(|attr| {
                (attr.name() == "rx" || attr.name() == "ry")
                    && usvg_attr_namespace_allowed(attr.namespace())
            });
            if has_radius {
                Some(32)
            } else {
                Some(5)
            }
        }
        "circle" | "ellipse" => Some(32),
        _ => Some(0),
    }
}

/// Preflights raw SVG XML before usvg expansion/parsing: rejects dangerous or
/// expandable constructs (patterns, filters, masks, markers, text, scripts,
/// `objectBoundingBox` clip paths), bounds XML size/depth, validates embedded
/// `<image>` data URLs (bounded PNG/JPEG/GIF/WebP base64 payloads, headers,
/// dimensions and byte/pixel budgets across `<use>` expansion), and bounds
/// both the node count and path-building segment work produced by `<use>`
/// expansion (cycle-safe, depth-limited, with checked arithmetic).
/// When `target_id` is supplied, also reports whether the document defines
/// explicit `glyph<ID>` elements and whether/where the requested target
/// appears.
pub(crate) fn preflight_svg_xml(decoded: &[u8], target_id: Option<&str>) -> Option<SvgXmlSummary> {
    use resvg::usvg::roxmltree::{
        Document as XmlDocument, Node as XmlNode, ParsingOptions as XmlParsingOptions,
    };

    #[derive(Clone, Copy)]
    struct Work {
        elements: usize,
        segments: u64,
        height: usize,
        images: usize,
        image_bytes: u64,
        image_pixels: u64,
        text_chars: usize,
        text_elements: usize,
    }

    impl Work {
        fn add(&mut self, other: Work) -> Option<()> {
            self.elements = self.elements.checked_add(other.elements)?;
            self.segments = self.segments.checked_add(other.segments)?;
            self.images = self.images.checked_add(other.images)?;
            self.image_bytes = self.image_bytes.checked_add(other.image_bytes)?;
            self.image_pixels = self.image_pixels.checked_add(other.image_pixels)?;
            self.text_chars = self.text_chars.checked_add(other.text_chars)?;
            self.text_elements = self.text_elements.checked_add(other.text_elements)?;
            if self.elements > MAX_SVG_EXPANDED_ELEMENTS
                || self.segments > MAX_SVG_PATH_SEGMENTS as u64
                || self.images > MAX_SVG_IMAGES
                || self.image_bytes > MAX_SVG_IMAGE_TOTAL_BYTES as u64
                || self.image_pixels > MAX_COLR_TOTAL_PIXELS
                || self.text_chars > MAX_SVG_TEXT_CHARS
                || self.text_elements > MAX_SVG_TEXT_ELEMENTS
            {
                return None;
            }
            Some(())
        }
    }

    struct Expansion<'a, 'input> {
        ids: std::collections::HashMap<String, XmlNode<'a, 'input>>,
        image_metrics: std::collections::HashMap<usize, SvgImageInfo>,
        memo: std::collections::HashMap<usize, Work>,
        active: Vec<usize>,
    }

    impl<'a, 'input> Expansion<'a, 'input> {
        fn use_target(&self, node: XmlNode<'a, 'input>) -> Option<XmlNode<'a, 'input>> {
            // Mirror usvg's href precedence: unprefixed `href` first, then
            // xlink:href, parsed as an SVG IRI (`#id`).
            let href = node
                .attributes()
                .find(|a| a.name() == "href" && a.namespace().is_none())
                .or_else(|| {
                    node.attributes().find(|a| {
                        a.name() == "href" && a.namespace() == Some("http://www.w3.org/1999/xlink")
                    })
                })?
                .value();
            let id = svgtypes::IRI::from_str(href).ok()?.0;
            self.ids.get(id).copied()
        }

        fn work(&mut self, node: XmlNode<'a, 'input>, depth: usize) -> Option<Work> {
            let key = node.range().start;
            if self.active.contains(&key) {
                // Recursive/cyclic `<use>` chains are rejected fail-closed
                // before usvg can reject or expand them.
                return None;
            }
            if let Some(&memo) = self.memo.get(&key) {
                if depth.checked_add(memo.height)? > MAX_SVG_XML_DEPTH {
                    return None;
                }
                return Some(memo);
            }
            if depth >= MAX_SVG_XML_DEPTH {
                return None;
            }
            self.active.push(key);
            let name = node.tag_name().name();
            let (images, image_bytes, image_pixels) = if name == "image" {
                let info = self.image_metrics.get(&key)?;
                (1usize, info.bytes as u64, info.pixels)
            } else {
                (0, 0, 0)
            };
            let (text_chars, text_elements) = if name == "text" || name == "tspan" {
                (svg_direct_text_chars(node)?, 1usize)
            } else {
                (0, 0)
            };
            let mut total = Work {
                elements: 1,
                segments: svg_shape_segment_work(node)?,
                height: 1,
                images,
                image_bytes,
                image_pixels,
                text_chars,
                text_elements,
            };
            if total.segments > MAX_SVG_PATH_SEGMENTS as u64
                || total.images > MAX_SVG_IMAGES
                || total.image_bytes > MAX_SVG_IMAGE_TOTAL_BYTES as u64
                || total.image_pixels > MAX_COLR_TOTAL_PIXELS
                || total.text_chars > MAX_SVG_TEXT_CHARS
                || total.text_elements > MAX_SVG_TEXT_ELEMENTS
            {
                return None;
            }
            if name == "use" {
                if let Some(target) = self.use_target(node) {
                    let child = self.work(target, depth + 1)?;
                    total.add(child)?;
                    total.height = total.height.max(child.height.checked_add(1)?);
                }
            } else {
                for child_node in node.children().filter(|n| n.is_element()) {
                    let child = self.work(child_node, depth + 1)?;
                    total.add(child)?;
                    total.height = total.height.max(child.height.checked_add(1)?);
                }
            }
            if depth.checked_add(total.height)? > MAX_SVG_XML_DEPTH {
                return None;
            }
            self.active.pop();
            self.memo.insert(key, total);
            Some(total)
        }
    }

    fn start_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
        let mut quote = None;
        let mut index = start.checked_add(1)?;
        while index < bytes.len() {
            let byte = bytes[index];
            if let Some(q) = quote {
                if byte == q {
                    quote = None;
                }
            } else if byte == b'"' || byte == b'\'' {
                quote = Some(byte);
            } else if byte == b'>' {
                return Some(index + 1);
            }
            index += 1;
        }
        None
    }

    let text = std::str::from_utf8(decoded).ok()?;
    if text.to_ascii_lowercase().contains("<?xml-stylesheet") {
        return None;
    }
    let options = XmlParsingOptions {
        allow_dtd: false,
        nodes_limit: (MAX_SVG_XML_ELEMENTS * 4) as u32,
        ..Default::default()
    };
    let doc = XmlDocument::parse_with_options(text, options).ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return None;
    }
    for attr in root
        .attributes()
        .filter(|attr| attr.name() == "viewBox" && usvg_attr_namespace_allowed(attr.namespace()))
    {
        let nums: Vec<f32> = attr
            .value()
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<f32>().ok())
            .collect::<Option<Vec<_>>>()?;
        if nums.len() != 4
            || nums
                .iter()
                .any(|v| !v.is_finite() || v.abs() > MAX_SVG_DOC_DIM)
            || nums[2] <= 0.0
            || nums[3] <= 0.0
        {
            return None;
        }
    }

    let mut ids = std::collections::HashMap::new();
    let mut image_metrics = std::collections::HashMap::new();
    let mut image_elements = 0usize;
    let mut elements = 0usize;
    let mut text_elements = 0usize;
    let mut has_text = false;
    let mut has_explicit_glyph_ids = false;
    let mut target_found = false;
    let mut target_is_root = false;
    let root_range = root.range();
    for node in doc.descendants().filter(|n| n.is_element()) {
        let name = node.tag_name().name();
        if matches!(
            name,
            "pattern"
                | "filter"
                | "mask"
                | "marker"
                | "textPath"
                | "tref"
                | "altGlyph"
                | "altGlyphDef"
                | "altGlyphItem"
                | "glyphRef"
                | "foreignObject"
                | "script"
                | "feImage"
        ) {
            return None;
        }
        // usvg only caches `userSpaceOnUse` clip paths; `objectBoundingBox`
        // clip children are re-converted per referencing shape, which could
        // multiply the tree beyond the XML/use-expansion budget.
        if name == "clipPath"
            && node.attributes().any(|attr| {
                attr.name() == "clipPathUnits"
                    && usvg_attr_namespace_allowed(attr.namespace())
                    && attr.value().trim() == "objectBoundingBox"
            })
        {
            return None;
        }
        elements = elements.checked_add(1)?;
        if elements > MAX_SVG_XML_ELEMENTS {
            return None;
        }
        let depth = node.ancestors().filter(|n| n.is_element()).count();
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        let parent_is_text = node
            .ancestors()
            .skip(1)
            .find(|n| n.is_element())
            .is_some_and(|parent| matches!(parent.tag_name().name(), "text" | "tspan"));
        let inside_text = node
            .ancestors()
            .skip(1)
            .filter(|n| n.is_element())
            .any(|ancestor| matches!(ancestor.tag_name().name(), "text" | "tspan"));
        if name == "text" || name == "tspan" {
            has_text = true;
            text_elements = text_elements.checked_add(1)?;
            if text_elements > MAX_SVG_TEXT_ELEMENTS {
                return None;
            }
            if name == "text" && inside_text {
                return None;
            }
            if name == "tspan" && !parent_is_text {
                return None;
            }
            for attr in node.attributes() {
                if !usvg_attr_namespace_allowed(attr.namespace()) {
                    continue;
                }
                if !svg_text_attr_ok(attr.name(), attr.value()) {
                    return None;
                }
            }
        } else if inside_text {
            // Plain `<text>`/`<tspan>` only: no nested graphics or links.
            return None;
        }
        for attr in node.attributes() {
            if !usvg_attr_namespace_allowed(attr.namespace()) {
                continue;
            }
            let attr_name = attr.name();
            if attr_name == "style" && !svg_style_attr_ok(attr.value()) {
                return None;
            }
            if matches!(
                attr_name,
                "font-size" | "letter-spacing" | "word-spacing" | "baseline-shift"
            ) && !svg_text_attr_ok(attr_name, attr.value())
            {
                // Inherited textual attributes on ancestors are checked too.
                return None;
            }
            if attr_name == "href" && name != "image" && !attr.value().starts_with('#') {
                return None;
            }
            if attr_name != "style" && !svg_attr_url_refs_ok(attr.value()) {
                return None;
            }
        }
        if name == "style" {
            let mut css = String::new();
            for child in node.children() {
                if child.is_element() {
                    return None;
                }
                if let Some(text) = child.text() {
                    css.push_str(text);
                }
            }
            if !svg_css_is_safe(&css) {
                return None;
            }
        }
        if name == "image" {
            image_elements = image_elements.checked_add(1)?;
            if image_elements > MAX_SVG_IMAGES {
                return None;
            }
            if node.children().any(|child| child.is_element()) {
                return None;
            }
            let href = svg_image_href(node)?;
            let info = parse_svg_data_url(href)?;
            image_metrics.insert(node.range().start, info);
        }
        if let Some(id) = node.attribute("id") {
            if is_explicit_glyph_id(id) {
                has_explicit_glyph_ids = true;
            }
            if target_id.is_some_and(|target| target == id) {
                target_found = true;
                target_is_root = node.range() == root_range;
            }
            ids.entry(id.to_string()).or_insert(node);
        }
    }
    // Embedded raster images and SVG text are supported independently, but
    // mixing them in one document stays fail-closed (no combined resource
    // expansion path).
    if has_text && image_elements > 0 {
        return None;
    }
    let mut expansion = Expansion {
        ids,
        image_metrics,
        memo: std::collections::HashMap::new(),
        active: Vec::new(),
    };
    expansion.work(root, 0)?;

    let root_start_tag_end = start_tag_end(decoded, root_range.start)?;
    if root_start_tag_end > root_range.end {
        return None;
    }
    let mut before_end = root_start_tag_end.saturating_sub(2);
    while before_end > root_range.start && decoded[before_end].is_ascii_whitespace() {
        before_end -= 1;
    }
    let root_self_closing = decoded.get(before_end) == Some(&b'/');
    let root_close_tag_start = if root_self_closing {
        if root_range.end != root_start_tag_end {
            return None;
        }
        root_start_tag_end
    } else {
        let close = decoded
            .get(root_start_tag_end..root_range.end)?
            .iter()
            .rposition(|&byte| byte == b'<')
            .map(|offset| offset + root_start_tag_end)?;
        if !decoded.get(close..root_range.end)?.starts_with(b"</") {
            return None;
        }
        close
    };
    Some(SvgXmlSummary {
        has_explicit_glyph_ids,
        target_found,
        target_is_root,
        has_text,
        root_start_tag_end,
        root_close_tag_start,
        root_end: root_range.end,
        root_self_closing,
    })
}

/// Renders a shared glyph element with OpenType `<use>` semantics: all original
/// root children (including `<defs>`, styles and the target element itself) are
/// moved into a `<defs>` and the root renders only `<use href="#glyph<ID>"/>`.
fn rewrite_svg_with_glyph_use(
    decoded: &[u8],
    summary: &SvgXmlSummary,
    target_id: &str,
) -> Option<Vec<u8>> {
    if summary.root_self_closing
        || summary.root_start_tag_end > summary.root_close_tag_start
        || summary.root_close_tag_start > summary.root_end
    {
        return None;
    }
    let mut out = Vec::with_capacity(decoded.len() + target_id.len() + 64);
    out.extend_from_slice(decoded.get(..summary.root_start_tag_end)?);
    out.extend_from_slice(b"<defs>");
    out.extend_from_slice(decoded.get(summary.root_start_tag_end..summary.root_close_tag_start)?);
    out.extend_from_slice(b"</defs><use href=\"#");
    out.extend_from_slice(target_id.as_bytes());
    out.extend_from_slice(b"\"/>");
    out.extend_from_slice(decoded.get(summary.root_close_tag_start..summary.root_end)?);
    out.extend_from_slice(decoded.get(summary.root_end..)?);
    Some(out)
}

/// Applies XML preflight and OpenType `glyph<ID>` document selection. Legacy
/// documents without explicit glyph IDs keep whole-document rendering; a shared
/// document is rewritten so usvg materializes only the requested target via
/// `<use>` semantics, preserving its defs/styles. The rewritten document is
/// preflighted again so the injected `<use>` expansion counts against bounds.
struct PreparedSvg<'a> {
    document: std::borrow::Cow<'a, [u8]>,
    has_text: bool,
}

fn prepare_svg_document<'a>(decoded: &'a [u8], gid: u16) -> Option<PreparedSvg<'a>> {
    use std::borrow::Cow;

    let target_id = format!("glyph{gid}");
    let summary = preflight_svg_xml(decoded, Some(&target_id))?;
    if !summary.has_explicit_glyph_ids || summary.target_is_root {
        return Some(PreparedSvg {
            document: Cow::Borrowed(decoded),
            has_text: summary.has_text,
        });
    }
    if !summary.target_found {
        return None;
    }
    let rewritten = rewrite_svg_with_glyph_use(decoded, &summary, &target_id)?;
    let rewritten_summary = preflight_svg_xml(&rewritten, None)?;
    Some(PreparedSvg {
        document: Cow::Owned(rewritten),
        has_text: rewritten_summary.has_text,
    })
}

fn is_explicit_glyph_id(id: &str) -> bool {
    id.strip_prefix("glyph")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Copy)]
struct SvgSurface {
    pixels: u64,
}

impl SvgSurface {
    fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        if width > MAX_SVG_INTERMEDIATE_DIM || height > MAX_SVG_INTERMEDIATE_DIM {
            return None;
        }
        let pixels = u64::from(width).checked_mul(u64::from(height))?;
        if pixels > MAX_SVG_INTERMEDIATE_PIXELS {
            return None;
        }
        Some(Self { pixels })
    }
}

struct SvgTreeValidator {
    fit_ts: TsTransform,
    width: u32,
    height: u32,
    nodes: usize,
    segments: usize,
    images: usize,
    image_bytes: u64,
    text_chars: usize,
    text_glyphs: usize,
}

impl SvgTreeValidator {
    fn charge_node(&mut self) -> Option<()> {
        self.nodes = self.nodes.checked_add(1)?;
        if self.nodes > MAX_SVG_NODES {
            return None;
        }
        Some(())
    }

    fn max_filter_bbox(&self) -> Option<IntRect> {
        // Mirrors resvg's `max_filter_bbox(width, height)` for the final
        // glyph canvas; isolated layers are clamped to this rectangle.
        let width = i32::try_from(self.width).ok()?;
        let height = i32::try_from(self.height).ok()?;
        IntRect::from_xywh(
            width.saturating_mul(-2),
            height.saturating_mul(-2),
            self.width.saturating_mul(5),
            self.height.saturating_mul(5),
        )
    }

    fn validate_gradient(&self, gradient: &resvg::usvg::BaseGradient) -> Option<()> {
        if !gradient.transform().is_finite() || gradient.stops().len() > MAX_SVG_GRADIENT_STOPS {
            return None;
        }
        Some(())
    }

    fn validate_paint(&self, paint: &resvg::usvg::Paint) -> Option<()> {
        match paint {
            resvg::usvg::Paint::Color(_) => Some(()),
            resvg::usvg::Paint::LinearGradient(g) => self.validate_gradient(g),
            resvg::usvg::Paint::RadialGradient(g) => self.validate_gradient(g),
            // Patterns allocate a temporary pixmap from pattern bounds in
            // resvg, independent of the terminal cell budget.
            resvg::usvg::Paint::Pattern(_) => None,
        }
    }

    fn charge_surface(&mut self, surface: SvgSurface, budget: &mut u64) -> Option<()> {
        *budget = budget.checked_add(surface.pixels)?;
        if *budget > MAX_SVG_INTERMEDIATE_PIXELS {
            return None;
        }
        Some(())
    }

    fn validate_image(
        &mut self,
        image: &resvg::usvg::Image,
        parent_transform: TsTransform,
        budget: &mut u64,
    ) -> Option<()> {
        self.charge_node()?;
        self.images = self.images.checked_add(1)?;
        if self.images > MAX_SVG_IMAGES {
            return None;
        }
        if !parent_transform.is_finite()
            || !image.abs_transform().is_finite()
            || !self.fit_ts.pre_concat(parent_transform).is_finite()
        {
            return None;
        }
        let size = image.size();
        let source_w = size.width();
        let source_h = size.height();
        if !source_w.is_finite()
            || !source_h.is_finite()
            || source_w <= 0.0
            || source_h <= 0.0
            || source_w > MAX_SVG_DOC_DIM
            || source_h > MAX_SVG_DOC_DIM
        {
            return None;
        }
        let bbox = image.abs_bounding_box();
        let bounds = [bbox.left(), bbox.top(), bbox.right(), bbox.bottom()];
        if !bounds.iter().all(|value| value.is_finite())
            || bbox.width() <= 0.0
            || bbox.height() <= 0.0
            || bounds.iter().any(|value| value.abs() > MAX_SVG_DOC_DIM)
            || bbox.width() > MAX_SVG_DOC_DIM
            || bbox.height() > MAX_SVG_DOC_DIM
        {
            return None;
        }
        let (format, data) = match image.kind() {
            resvg::usvg::ImageKind::PNG(data) => (SvgImageFormat::Png, data),
            resvg::usvg::ImageKind::JPEG(data) => (SvgImageFormat::Jpeg, data),
            resvg::usvg::ImageKind::GIF(data) => (SvgImageFormat::Gif, data),
            resvg::usvg::ImageKind::WEBP(data) => (SvgImageFormat::Webp, data),
            resvg::usvg::ImageKind::SVG(_) => return None,
        };
        if data.is_empty() || data.len() > MAX_SVG_IMAGE_BYTES {
            return None;
        }
        self.image_bytes = self.image_bytes.checked_add(data.len() as u64)?;
        if self.image_bytes > MAX_SVG_IMAGE_TOTAL_BYTES as u64 {
            return None;
        }
        let info = validate_svg_image_data(format, data.as_slice())?;
        if (info.width as f32 - source_w).abs() > 0.5 || (info.height as f32 - source_h).abs() > 0.5
        {
            return None;
        }
        *budget = budget.checked_add(info.pixels)?;
        if *budget > MAX_SVG_INTERMEDIATE_PIXELS {
            return None;
        }
        Some(())
    }

    fn validate_path(
        &mut self,
        path: &resvg::usvg::Path,
        parent_transform: TsTransform,
    ) -> Option<()> {
        if !parent_transform.is_finite()
            || !path.abs_transform().is_finite()
            || !self.fit_ts.pre_concat(path.abs_transform()).is_finite()
        {
            return None;
        }
        let bounds = path.data().bounds();
        let rect = [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()];
        if !rect
            .iter()
            .all(|value| value.is_finite() && value.abs() <= MAX_SVG_DOC_DIM)
            || bounds.width() > MAX_SVG_DOC_DIM
            || bounds.height() > MAX_SVG_DOC_DIM
        {
            return None;
        }
        let segments = path.data().segments().count();
        self.segments = self.segments.checked_add(segments)?;
        if self.segments > MAX_SVG_PATH_SEGMENTS {
            return None;
        }
        if let Some(fill) = path.fill() {
            self.validate_paint(fill.paint())?;
        }
        if let Some(stroke) = path.stroke() {
            self.validate_paint(stroke.paint())?;
        }
        Some(())
    }

    fn validate_text(
        &mut self,
        text: &resvg::usvg::Text,
        parent_transform: TsTransform,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        self.charge_node()?;
        if !parent_transform.is_finite() || !text.abs_transform().is_finite() {
            return None;
        }
        let abs = text.abs_bounding_box();
        let bounds = [abs.left(), abs.top(), abs.right(), abs.bottom()];
        if !bounds
            .iter()
            .all(|value| value.is_finite() && value.abs() <= MAX_SVG_DOC_DIM)
            || abs.width() > MAX_SVG_DOC_DIM
            || abs.height() > MAX_SVG_DOC_DIM
        {
            return None;
        }
        let mut chars = 0usize;
        for chunk in text.chunks() {
            chars = chars.checked_add(chunk.text().chars().count())?;
        }
        self.text_chars = self.text_chars.checked_add(chars)?;
        if self.text_chars > MAX_SVG_TEXT_CHARS {
            return None;
        }
        let mut glyphs = 0usize;
        for span in text.layouted() {
            glyphs = glyphs.checked_add(span.positioned_glyphs.len())?;
        }
        self.text_glyphs = self.text_glyphs.checked_add(glyphs)?;
        if self.text_glyphs > MAX_SVG_TEXT_GLYPHS {
            return None;
        }
        // resvg renders a text node by rendering `flattened()` as a group.
        self.validate_render_group(text.flattened(), parent_transform, depth, budget)
    }

    /// Walks rendered children using the same accumulated transform resvg
    /// uses, so nested isolated groups get their actual layer bounds.
    fn validate_render_children(
        &mut self,
        parent: &resvg::usvg::Group,
        parent_transform: TsTransform,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        for child in parent.children() {
            self.validate_render_node(child, parent_transform, depth + 1, budget)?;
        }
        Some(())
    }

    fn validate_render_node(
        &mut self,
        node: &resvg::usvg::Node,
        parent_transform: TsTransform,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        match node {
            resvg::usvg::Node::Group(group) => {
                self.validate_render_group(group, parent_transform, depth, budget)
            }
            resvg::usvg::Node::Path(path) => {
                self.charge_node()?;
                self.validate_path(path, parent_transform)
            }
            resvg::usvg::Node::Image(image) => self.validate_image(image, parent_transform, budget),
            resvg::usvg::Node::Text(text) => {
                self.validate_text(text, parent_transform, depth, budget)
            }
        }
    }

    fn validate_render_group(
        &mut self,
        group: &resvg::usvg::Group,
        parent_transform: TsTransform,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        self.charge_node()?;
        if !group.transform().is_finite() || !group.abs_transform().is_finite() {
            return None;
        }
        let transform = parent_transform.pre_concat(group.transform());
        if !transform.is_finite() {
            return None;
        }
        if !group.filters().is_empty() || group.mask().is_some() {
            return None;
        }
        if !group.should_isolate() {
            return self.validate_render_children(group, transform, depth, budget);
        }

        // Mirror resvg's isolated-group layer allocation exactly:
        // IntRect(floor(x)-2, floor(y)-2, ceil(w)+4, ceil(h)+4), clamped to
        // the root canvas max_bbox. The pixmap is charged at its actual size,
        // which may be larger than the final glyph canvas.
        let bbox = group.layer_bounding_box().transform(transform)?;
        if ![bbox.left(), bbox.top(), bbox.right(), bbox.bottom()]
            .iter()
            .all(|v| v.is_finite())
        {
            return None;
        }
        let x = (bbox.x().floor() as i32).checked_sub(2)?;
        let y = (bbox.y().floor() as i32).checked_sub(2)?;
        let width = (bbox.width().ceil() as u32).checked_add(4)?;
        let height = (bbox.height().ceil() as u32).checked_add(4)?;
        let right = x.checked_add(i32::try_from(width).ok()?)?;
        let bottom = y.checked_add(i32::try_from(height).ok()?)?;
        let max_bbox = self.max_filter_bbox()?;
        let left = x.max(max_bbox.left());
        let top = y.max(max_bbox.top());
        let right = right.min(max_bbox.right());
        let bottom = bottom.min(max_bbox.bottom());
        let width = u32::try_from(right.checked_sub(left)?).ok()?;
        let height = u32::try_from(bottom.checked_sub(top)?).ok()?;
        let surface = SvgSurface::new(width, height)?;
        self.charge_surface(surface, budget)?;

        let shift_ts = {
            let mut dx = bbox.x();
            let mut dy = bbox.y();
            dx -= bbox.x() - left as f32;
            dy -= bbox.y() - top as f32;
            TsTransform::from_translate(-dx, -dy)
        };
        if !shift_ts.is_finite() {
            return None;
        }
        let child_transform = shift_ts.pre_concat(transform);
        if !child_transform.is_finite() {
            return None;
        }
        if let Some(clip) = group.clip_path() {
            self.validate_clip_chain(clip, child_transform, surface, depth + 1, budget)?;
        }
        self.validate_render_children(group, child_transform, depth, budget)
    }

    /// Every clip level in resvg's `clip::apply` allocates a temporary pixmap
    /// sized to the target layer's sub-pixmap (not the final glyph canvas),
    /// so charge the actual layer surface per level and per nested clip group.
    fn validate_clip_chain(
        &mut self,
        clip: &resvg::usvg::ClipPath,
        base_transform: TsTransform,
        surface: SvgSurface,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        let mut chain_len = 0usize;
        let mut current = Some(clip);
        while let Some(clip) = current {
            chain_len += 1;
            if chain_len > MAX_SVG_CLIP_DEPTH
                || !clip.transform().is_finite()
                || !base_transform.is_finite()
            {
                return None;
            }
            let clip_transform = base_transform.pre_concat(clip.transform());
            if !clip_transform.is_finite() {
                return None;
            }
            self.charge_surface(surface, budget)?;
            self.validate_clip_group(
                clip.root(),
                clip_transform,
                surface,
                depth.checked_add(chain_len)?,
                budget,
            )?;
            current = clip.clip_path();
        }
        Some(())
    }

    fn validate_clip_group(
        &mut self,
        group: &resvg::usvg::Group,
        parent_transform: TsTransform,
        surface: SvgSurface,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        self.charge_node()?;
        if !group.transform().is_finite() || !group.abs_transform().is_finite() {
            return None;
        }
        if !group.filters().is_empty() || group.mask().is_some() {
            return None;
        }
        let transform = parent_transform.pre_concat(group.transform());
        if !transform.is_finite() {
            return None;
        }
        self.validate_clip_children(group, transform, surface, depth + 1, budget)
    }

    fn validate_clip_children(
        &mut self,
        group: &resvg::usvg::Group,
        parent_transform: TsTransform,
        surface: SvgSurface,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        for child in group.children() {
            self.validate_clip_child(child, parent_transform, surface, depth + 1, budget)?;
        }
        Some(())
    }

    fn validate_clip_child(
        &mut self,
        node: &resvg::usvg::Node,
        parent_transform: TsTransform,
        surface: SvgSurface,
        depth: usize,
        budget: &mut u64,
    ) -> Option<()> {
        if depth > MAX_SVG_XML_DEPTH {
            return None;
        }
        match node {
            resvg::usvg::Node::Path(path) => {
                self.charge_node()?;
                self.validate_path(path, parent_transform)
            }
            resvg::usvg::Node::Group(group) => {
                self.charge_node()?;
                if !group.transform().is_finite() || !group.abs_transform().is_finite() {
                    return None;
                }
                if !group.filters().is_empty() || group.mask().is_some() {
                    return None;
                }
                let transform = parent_transform.pre_concat(group.transform());
                if !transform.is_finite() {
                    return None;
                }
                if let Some(clip) = group.clip_path() {
                    // resvg's clip_group allocates an extra same-sized pixmap
                    // before clipping the nested group inside a clipPath.
                    self.charge_surface(surface, budget)?;
                    self.validate_clip_children(group, transform, surface, depth + 1, budget)?;
                    self.validate_clip_chain(clip, transform, surface, depth + 1, budget)?;
                } else {
                    self.validate_clip_children(group, transform, surface, depth + 1, budget)?;
                }
                Some(())
            }
            resvg::usvg::Node::Image(image) => self.validate_image(image, parent_transform, budget),
            resvg::usvg::Node::Text(text) => {
                self.validate_text(text, parent_transform, depth, budget)
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static SVG_USVG_TREE_BUILDS: std::cell::Cell<usize> = std::cell::Cell::new(0);
}

#[cfg(test)]
fn reset_usvg_tree_builds() {
    SVG_USVG_TREE_BUILDS.with(|count| count.set(0));
}

#[cfg(test)]
fn usvg_tree_builds() -> usize {
    SVG_USVG_TREE_BUILDS.with(|count| count.get())
}

/// Safe in-memory font database for bounded SVG `<text>` shaping. It contains
/// only the single terminal monospace font resolved by
/// `discover_font_path()` (never a system font scan, never network I/O), and
/// all generic font families are mapped to that face so SVG `font-family`
/// requests cannot trigger external or additional font loading.
#[derive(Clone)]
struct SvgFontSource {
    db: Arc<resvg::usvg::fontdb::Database>,
    default_family: String,
}

impl SvgFontSource {
    fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_SVG_FONT_BYTES {
            return None;
        }
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_font_data(bytes);
        let family = {
            let mut first = None;
            let mut monospaced = None;
            for face in db.faces() {
                if first.is_none() {
                    first = Some(face);
                }
                if face.monospaced {
                    monospaced = Some(face);
                    break;
                }
            }
            let face = monospaced.or(first)?;
            face.families.first()?.0.clone()
        };
        db.set_serif_family(family.clone());
        db.set_sans_serif_family(family.clone());
        db.set_cursive_family(family.clone());
        db.set_fantasy_family(family.clone());
        db.set_monospace_family(family.clone());
        Some(Self {
            db: Arc::new(db),
            default_family: family,
        })
    }
}

fn discovered_svg_font() -> Option<SvgFontSource> {
    static CACHE: OnceLock<Option<SvgFontSource>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let path = crate::atlas::discover_font_path().ok()?;
            let metadata = std::fs::metadata(&path).ok()?;
            if !metadata.is_file()
                || metadata.len() == 0
                || metadata.len() > MAX_SVG_FONT_BYTES as u64
            {
                return None;
            }
            let file = std::fs::File::open(&path).ok()?;
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            use std::io::Read as _;
            file.take(MAX_SVG_FONT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() > MAX_SVG_FONT_BYTES {
                return None;
            }
            SvgFontSource::from_bytes(bytes)
        })
        .clone()
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
enum SvgTextFont<'a> {
    Discovered,
    Provided(&'a SvgFontSource),
    Unavailable,
}

/// Rasterizes a glyph from the OpenType `SVG ` table. The document is parsed
/// by usvg/resvg without external resources, at the fit-to-cell size.
/// Shared documents render only the requested `glyph<ID>` element via `<use>`
/// semantics; dangerous constructs, unsafe/oversized embedded images and
/// oversized/intermediate allocations are rejected before render. Bounded
/// plain `<text>`/`<tspan>` documents use only the single locally resolved
/// terminal mono font; if that font is unavailable the glyph fails closed.
pub fn rasterize_svg(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
) -> Option<ColorGlyphImage> {
    rasterize_svg_with_text_font(
        bytes,
        index,
        ch,
        span,
        cell_w,
        cell_h,
        SvgTextFont::Discovered,
    )
}

fn rasterize_svg_with_text_font(
    bytes: &[u8],
    index: u32,
    ch: char,
    span: u8,
    cell_w: u32,
    cell_h: u32,
    text_font: SvgTextFont<'_>,
) -> Option<ColorGlyphImage> {
    let face = Face::parse(bytes, index).ok()?;
    let face = face.as_face_ref();
    let gid = face.glyph_index(ch)?;
    let doc = face.tables().svg?.documents.find(gid)?;
    let decoded = decode_svg_document(doc.data)?;
    let prepared = prepare_svg_document(&decoded, gid.0)?;

    let font = if prepared.has_text {
        match text_font {
            SvgTextFont::Discovered => Some(discovered_svg_font()?),
            SvgTextFont::Provided(font) => Some(font.clone()),
            SvgTextFont::Unavailable => return None,
        }
    } else {
        None
    };

    let mut options = resvg::usvg::Options::default();
    options.resources_dir = None;
    options.image_href_resolver = resvg::usvg::ImageHrefResolver {
        resolve_data: Box::new(|mime, data, _| resolve_svg_image_data(mime, data)),
        resolve_string: Box::new(|_, _| None),
    };
    if let Some(font) = font {
        options.font_family = font.default_family;
        options.fontdb = font.db;
    }
    #[cfg(test)]
    SVG_USVG_TREE_BUILDS.with(|count| count.set(count.get() + 1));
    let tree = resvg::usvg::Tree::from_data(&prepared.document, &options).ok()?;
    let size = tree.size();
    let svg_w = size.width();
    let svg_h = size.height();
    if !svg_w.is_finite()
        || !svg_h.is_finite()
        || svg_w <= 0.0
        || svg_h <= 0.0
        || svg_w > MAX_SVG_DOC_DIM
        || svg_h > MAX_SVG_DOC_DIM
    {
        return None;
    }

    let span = u32::from(span.max(1));
    let max_w = cell_w.clamp(1, MAX_CELL_DIM).saturating_mul(span);
    let max_h = cell_h.clamp(1, MAX_CELL_DIM);
    if max_w == 0 || max_h == 0 || max_w > MAX_SOURCE_DIM || max_h > MAX_SOURCE_DIM {
        return None;
    }
    let scale = (max_w as f64 / svg_w as f64)
        .min(max_h as f64 / svg_h as f64)
        .min(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let w = ((svg_w as f64 * scale).round() as i64).clamp(1, max_w as i64) as u32;
    let h = ((svg_h as f64 * scale).round() as i64).clamp(1, max_h as i64) as u32;
    if u64::from(w) * u64::from(h) > MAX_COLR_TOTAL_PIXELS {
        return None;
    }
    let fit_ts = TsTransform::from_scale(w as f32 / svg_w, h as f32 / svg_h);
    if !fit_ts.is_finite() {
        return None;
    }

    let mut validator = SvgTreeValidator {
        fit_ts,
        width: w,
        height: h,
        nodes: 0,
        segments: 0,
        images: 0,
        image_bytes: 0,
        text_chars: 0,
        text_glyphs: 0,
    };
    let mut budget = 0u64;
    validator.charge_node()?;
    if !tree.root().transform().is_finite()
        || !tree.root().abs_transform().is_finite()
        || !tree.root().filters().is_empty()
        || tree.root().mask().is_some()
        || tree.root().clip_path().is_some()
    {
        return None;
    }
    // resvg::render iterates tree.root()'s children directly (the root group
    // itself is not rendered as an isolated layer).
    validator.validate_render_children(tree.root(), fit_ts, 0, &mut budget)?;

    let mut pixmap = Pixmap::new(w, h)?;
    resvg::render(&tree, fit_ts, &mut pixmap.as_mut());
    let rgba = pixmap.take_demultiplied();
    if !has_visible_pixel(&rgba) {
        return None;
    }
    finish_color_image(&rgba, w, h, span as u8, cell_w, cell_h)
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
    let (w, h) = fit_color_dims(
        src_w as usize,
        src_h as usize,
        max_w as usize,
        max_h as usize,
    );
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
    const COLR_V1_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/colr-v1-test.ttf");
    const COLR_V1_OVERSIZED_FIXTURE: &[u8] =
        include_bytes!("../tests/fixtures/colr-v1-oversized-test.ttf");
    const COLR_V1_NEG_RADIAL_FIXTURE: &[u8] =
        include_bytes!("../tests/fixtures/colr-v1-neg-radial-test.ttf");
    const COLR_V1_VAR_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/colr-v1-var-test.ttf");
    const SVG_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/svg-test.ttf");
    const SVG_SHARED_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/svg-shared-test.ttf");
    const SVG_DEFS_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/svg-defs-test.ttf");
    const SVG_BUDGET_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/svg-budget-test.ttf");
    const SVG_IMAGE_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/svg-image-test.ttf");
    const SVG_TEXT_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/svg-text-test.ttf");

    // Fixture codepoints in colr-v1-neg-radial-test.ttf.
    const NEG_RADIAL_R0: char = '\u{1F620}';
    const NEG_RADIAL_R1: char = '\u{1F621}';
    const NEG_RADIAL_BOTH: char = '\u{1F622}';
    const NEG_RADIAL_TIP: char = '\u{1F623}';

    // Fixture codepoints in svg-text-test.ttf.
    const TEXT_BASIC: char = '\u{1F620}';
    const TEXT_PATH: char = '\u{1F621}';
    const TEXT_MANY: char = '\u{1F622}';
    const TEXT_HUGE_X: char = '\u{1F623}';
    const TEXT_CSS_IMPORT: char = '\u{1F624}';
    const TEXT_HUGE_LEN: char = '\u{1F625}';
    const TEXT_EXTERNAL_HREF: char = '\u{1F626}';

    // Fixture codepoints in svg-image-test.ttf (see scripts/gen_color_fixtures.py).
    const IMG_PNG: char = '\u{1F610}';
    const IMG_JPEG: char = '\u{1F611}';
    const IMG_GIF: char = '\u{1F612}';
    const IMG_WEBP: char = '\u{1F613}';
    const IMG_SHARED_PNG: char = '\u{1F614}';
    const IMG_SHARED_JPEG: char = '\u{1F615}';
    const IMG_EXTERNAL_HTTP: char = '\u{1F616}';
    const IMG_EXTERNAL_FILE: char = '\u{1F617}';
    const IMG_HUGE_PIXELS: char = '\u{1F618}';
    const IMG_HUGE_DIM: char = '\u{1F619}';
    const IMG_INVALID_BASE64: char = '\u{1F61A}';
    const IMG_INVALID_MIME: char = '\u{1F61B}';
    const IMG_SVG_MIME: char = '\u{1F61C}';
    const IMG_OVERSIZED_PAYLOAD: char = '\u{1F61D}';
    const IMG_TEXT: char = '\u{1F61E}';
    const IMG_CHILD: char = '\u{1F61F}';

    const PNG_RED_BLUE_DATA_URL: &str = concat!(
        "data:image/png;base64,",
        "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAAG0lEQVR4nGP8z8DAwMDAyPCf",
        "gYGBiQEJ4OYAAF7TAge/1IRjAAAAAElFTkSuQmCC"
    );
    const PNG_2048_HEADER_URL: &str = concat!(
        "data:image/png;base64,",
        "iVBORw0KGgoAAAANSUhEUgAACAAAAAgACAIAAAA9xURn"
    );
    const PNG_65537X1_HEADER_URL: &str = concat!(
        "data:image/png;base64,",
        "iVBORw0KGgoAAAANSUhEUgABAAEAAAABCAIAAAAL0h+x"
    );

    fn svg_document_for(bytes: &[u8], ch: char) -> Vec<u8> {
        let font = Face::parse(bytes, 0).expect("fixture font");
        let face = font.as_face_ref();
        let gid = face.glyph_index(ch).expect("fixture glyph mapping");
        face.tables()
            .svg
            .as_ref()
            .and_then(|svg| svg.documents.find(gid))
            .expect("fixture SVG document")
            .data
            .to_vec()
    }

    fn pixel_stats(image: &ColorGlyphImage) -> (usize, usize, usize, usize, usize, usize) {
        let (mut red, mut blue, mut white, mut magenta, mut green, mut yellow) = (0, 0, 0, 0, 0, 0);
        for px in image.rgba.chunks_exact(4) {
            let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
            if a < 200 {
                continue;
            }
            if r > 180 && g < 70 && b < 70 {
                red += 1;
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
            if g > 180 && r < 70 && b < 70 {
                green += 1;
            }
            if r > 180 && g > 180 && b < 80 {
                yellow += 1;
            }
        }
        (red, blue, white, magenta, green, yellow)
    }

    fn table_offset(bytes: &[u8], tag: &[u8; 4]) -> Option<usize> {
        let num_tables = u16::from_be_bytes(bytes.get(4..6)?.try_into().ok()?) as usize;
        for i in 0..num_tables {
            let rec = bytes.get(12 + i * 16..28 + i * 16)?;
            if &rec[0..4] == tag {
                return Some(u32::from_be_bytes(rec[8..12].try_into().ok()?) as usize);
            }
        }
        None
    }

    #[test]
    fn colr_v1_negative_radial_radii_truncate_at_radius_zero() {
        assert!(has_color_support(COLR_V1_NEG_RADIAL_FIXTURE, 0));
        let formats = color_font_formats(COLR_V1_NEG_RADIAL_FIXTURE, 0)
            .expect("negative radial fixture must be COLR v1");
        assert!(formats.colr_v1 && !formats.colr_v0 && !formats.svg && !formats.bitmap);

        // r0 < 0: red at 0 to blue at 1 extrapolates to circles -100 -> 300.
        // Truncating at radius 0 keeps 0.25..1: the center is the interpolated
        // 25% blue color (191, 0, 64), not pure red, and the edge is blue.
        let start = rasterize_colr_v1(COLR_V1_NEG_RADIAL_FIXTURE, 0, NEG_RADIAL_R0, 1, 32, 32)
            .expect("r0<0 radial gradient must render instead of falling back");
        assert!(start.width >= 8 && start.height >= 8);
        let center =
            ((start.height as usize / 2) * start.width as usize + start.width as usize / 2) * 4;
        let center_px = &start.rgba[center..center + 4];
        assert!(
            center_px[3] > 200 && center_px[0] > 140 && (30..140).contains(&center_px[2]),
            "r0<0 center should be the interpolated tip color, got {center_px:?}"
        );
        assert_eq!(center_px[1], 0, "tip color should have no green");
        let edge = &start.rgba[0..4];
        assert!(
            edge[2] > 140 && edge[0] < 110,
            "r0<0 outer edge should lean blue, got {edge:?}"
        );

        // r1 < 0: red at 0 to blue at 1.5 extrapolates 300 -> -150; truncating
        // keeps 0..2/3. The center is the radius-0 color (85, 0, 170).
        let end = rasterize_colr_v1(COLR_V1_NEG_RADIAL_FIXTURE, 0, NEG_RADIAL_R1, 1, 32, 32)
            .expect("r1<0 radial gradient must render instead of falling back");
        let center = ((end.height as usize / 2) * end.width as usize + end.width as usize / 2) * 4;
        let center_px = &end.rgba[center..center + 4];
        assert!(
            center_px[3] > 200 && (40..130).contains(&center_px[0]) && center_px[2] > 130,
            "r1<0 center should be the interpolated tip color, got {center_px:?}"
        );
        assert_eq!(center_px[1], 0, "tip color should have no green");

        // Both projected radii negative: only the positive side of the radius-0
        // circle is drawn; Pad uses the last stop color (blue).
        let both = rasterize_colr_v1(COLR_V1_NEG_RADIAL_FIXTURE, 0, NEG_RADIAL_BOTH, 1, 32, 32)
            .expect("both-negative radial gradient must render safely");
        let (red, blue, white, magenta, green, yellow) = pixel_stats(&both);
        assert_eq!(red, 0, "both-negative gradient should not paint red");
        assert_eq!(white + magenta + green + yellow, 0);
        assert!(
            blue >= 50,
            "both-negative Pad tip should paint blue: {blue}"
        );

        // Non-concentric projected negative start radius: the rendered cone
        // starts at the interpolated radius-0 circle (tip) and must contain
        // multiple gradient colors, never falling back to monochrome.
        let tip = rasterize_colr_v1(COLR_V1_NEG_RADIAL_FIXTURE, 0, NEG_RADIAL_TIP, 1, 32, 32)
            .expect("non-concentric r0<0 radial gradient must render");
        let mut opaque = 0usize;
        let mut distinct = std::collections::HashSet::new();
        for px in tip.rgba.chunks_exact(4) {
            if px[3] > 200 {
                opaque += 1;
                distinct.insert([px[0], px[1], px[2]]);
            }
        }
        assert!(opaque > 50, "tip gradient painted too little: {opaque}");
        assert!(
            distinct.len() > 5,
            "tip gradient should interpolate colors, got only {distinct:?}"
        );
    }

    #[test]
    fn adjust_radial_negative_radii_handles_degenerate_and_repeat_modes() {
        let line = || {
            vec![
                ColrGradientStop {
                    offset: 0.0,
                    rgba: [255, 0, 0, 255],
                },
                ColrGradientStop {
                    offset: 1.0,
                    rgba: [0, 0, 255, 255],
                },
            ]
        };
        assert!(matches!(
            adjust_radial_negative_radii(
                TsPoint::from_xy(10.0, 10.0),
                -25.0,
                TsPoint::from_xy(20.0, 20.0),
                -25.0,
                line(),
                SpreadMode::Pad,
            ),
            Some(AdjustedRadial::Nothing)
        ));
        for mode in [SpreadMode::Repeat, SpreadMode::Reflect, SpreadMode::Pad] {
            let adjusted = adjust_radial_negative_radii(
                TsPoint::from_xy(300.0, 500.0),
                -100.0,
                TsPoint::from_xy(500.0, 500.0),
                300.0,
                line(),
                mode,
            )
            .expect("finite geometry");
            let AdjustedRadial::Draw {
                c0,
                r0,
                c1,
                r1,
                stops,
            } = adjusted
            else {
                panic!("one positive radius must draw");
            };
            assert!(r0 >= 0.0 && r1 >= 0.0, "{mode:?}: {r0} {r1}");
            assert!(c0.x.is_finite() && c0.y.is_finite());
            assert!(c1.x.is_finite() && c1.y.is_finite());
            assert!(stops.len() >= 2);
            assert!(stops
                .iter()
                .all(|stop| stop.offset.is_finite() && (0.0..=1.0).contains(&stop.offset)));
        }
        // Overflowing/non-finite derived geometry fails closed.
        assert!(adjust_radial_negative_radii(
            TsPoint::from_xy(0.0, 0.0),
            -1.0,
            TsPoint::from_xy(0.0, 0.0),
            1.0,
            vec![
                ColrGradientStop {
                    offset: 0.0,
                    rgba: [0; 4],
                },
                ColrGradientStop {
                    offset: 1.0,
                    rgba: [0; 4],
                }
            ],
            SpreadMode::Pad,
        )
        .is_some());
    }

    #[test]
    fn colr_v1_default_instance_ignores_variation_deltas_and_axes_are_exposed() {
        let font = SkrifaFontRef::from_index(COLR_V1_VAR_FIXTURE, 0).expect("variable fixture");
        let axes = font.axes();
        assert_eq!(axes.len(), 1, "fixture must expose one fvar axis");
        let axis = axes.get(0).expect("wght axis");
        assert_eq!(axis.default_value(), 400.0);
        assert_eq!(axis.max_value(), 700.0);
        let default_loc = axes.location(Vec::<(&str, f32)>::new());
        assert!(
            default_loc
                .coords()
                .iter()
                .all(|c| *c == skrifa::prelude::NormalizedCoord::default()),
            "default location must be all normalized zeros"
        );
        let bold_loc = axes.location([("wght", 700.0)]);
        assert!(
            bold_loc.coords()[0].to_f32() > 0.99,
            "wght=700 should normalize to +1: {:?}",
            bold_loc.coords()
        );

        // The fixture's VarSolid paint changes alpha 1.0 -> 0.0 at wght=700.
        // Verify the variation data is live on a non-default instance.
        struct SolidAlphaPainter {
            alpha: Option<f32>,
        }
        impl ColorPainter for SolidAlphaPainter {
            fn push_transform(&mut self, _: ColorTransform) {}
            fn pop_transform(&mut self) {}
            fn push_clip_glyph(&mut self, _: SkrifaGlyphId) {}
            fn push_clip_box(&mut self, _: BoundingBox<f32>) {}
            fn pop_clip(&mut self) {}
            fn fill(&mut self, brush: Brush<'_>) {
                if let Brush::Solid { alpha, .. } = brush {
                    self.alpha = Some(alpha);
                }
            }
            fn push_layer(&mut self, _: CompositeMode) {}
        }
        let gid = font.charmap().map('\u{1F600}').expect("emoji mapping");
        let glyph = font
            .color_glyphs()
            .get_with_format(gid, SkrifaColorGlyphFormat::ColrV1)
            .expect("COLR v1 glyph");
        let mut default_painter = SolidAlphaPainter { alpha: None };
        glyph
            .paint(LocationRef::default(), &mut default_painter)
            .expect("default paint traversal");
        assert_eq!(
            default_painter.alpha,
            Some(1.0),
            "default instance must use base alpha and ignore deltas"
        );
        let mut bold_painter = SolidAlphaPainter { alpha: None };
        glyph
            .paint(&bold_loc, &mut bold_painter)
            .expect("bold paint traversal");
        assert!(
            bold_painter.alpha.is_some_and(|alpha| alpha.abs() < 0.01),
            "non-default wght=700 would apply the alpha delta: {:?}",
            bold_painter.alpha
        );

        // Public rasterizer uses the default instance and paints the red dot.
        let image = rasterize_colr_v1(COLR_V1_VAR_FIXTURE, 0, '\u{1F600}', 1, 32, 32)
            .expect("default variable COLR v1 instance renders");
        let (red, blue, white, magenta, green, yellow) = pixel_stats(&image);
        assert!(red > 50, "default instance red missing: {red}");
        assert_eq!(blue + white + magenta + green + yellow, 0);
    }

    #[test]
    fn svg_text_fixture_renders_plain_text_and_tspan_with_discovered_font() {
        assert!(has_color_support(SVG_TEXT_FIXTURE, 0));
        // Preflight accepts bounded plain text/tspan, and does so without
        // running usvg's tree builder.
        let basic_doc = svg_document_for(SVG_TEXT_FIXTURE, TEXT_BASIC);
        assert!(
            preflight_svg_xml(&basic_doc, None).is_some(),
            "bounded plain <text>/<tspan> must pass XML preflight"
        );
        reset_usvg_tree_builds();
        let rendered = rasterize_svg(SVG_TEXT_FIXTURE, 0, TEXT_BASIC, 2, 12, 20);
        if crate::discover_font_path().is_ok() {
            let image = rendered.expect("plain SVG text should render with discovered mono font");
            assert_eq!(usvg_tree_builds(), 1);
            assert_eq!((image.width, image.height), (20, 20));
            let (red, _, _, magenta, green, yellow) = pixel_stats(&image);
            assert!(green > 5, "green <text> missing: {green}");
            assert!(red > 5, "red <tspan> missing: {red}");
            assert_eq!(magenta + yellow, 0);
        } else {
            assert!(
                rendered.is_none(),
                "plain SVG text must fail closed when no safe font is available"
            );
            assert_eq!(usvg_tree_builds(), 0);
        }
    }

    #[test]
    fn svg_text_provided_font_renders_and_missing_font_fails_closed() {
        let source = SvgFontSource::from_bytes(SVG_TEXT_FIXTURE.to_vec()).expect("fixture font db");
        reset_usvg_tree_builds();
        let image = rasterize_svg_with_text_font(
            SVG_TEXT_FIXTURE,
            0,
            TEXT_BASIC,
            2,
            12,
            20,
            SvgTextFont::Provided(&source),
        )
        .expect("plain text with provided mono font");
        assert_eq!(usvg_tree_builds(), 1);
        assert_eq!((image.width, image.height), (20, 20));
        let (red, _, _, magenta, green, yellow) = pixel_stats(&image);
        assert!(green > 5, "green <text> missing: {green}");
        assert!(red > 5, "red <tspan> missing: {red}");
        assert_eq!(magenta + yellow, 0);
        let again = rasterize_svg_with_text_font(
            SVG_TEXT_FIXTURE,
            0,
            TEXT_BASIC,
            2,
            12,
            20,
            SvgTextFont::Provided(&source),
        )
        .expect("deterministic repeat");
        assert_eq!(image, again);

        reset_usvg_tree_builds();
        assert!(
            rasterize_svg_with_text_font(
                SVG_TEXT_FIXTURE,
                0,
                TEXT_BASIC,
                2,
                12,
                20,
                SvgTextFont::Unavailable,
            )
            .is_none(),
            "text must fail closed when no font source is available"
        );
        assert_eq!(usvg_tree_builds(), 0);

        // Non-text SVG glyphs must not require or touch the font source.
        let plain = rasterize_svg_with_text_font(
            SVG_FIXTURE,
            0,
            '\u{1F600}',
            2,
            12,
            20,
            SvgTextFont::Unavailable,
        )
        .expect("non-text SVG does not need a font");
        assert_eq!((plain.width, plain.height), (20, 20));

        assert!(SvgFontSource::from_bytes(Vec::new()).is_none());
        assert!(SvgFontSource::from_bytes(b"not a font".to_vec()).is_none());
        assert!(SvgFontSource::from_bytes(vec![0; MAX_SVG_FONT_BYTES + 1]).is_none());
    }

    #[test]
    fn svg_text_abuse_documents_rejected_before_usvg() {
        for (ch, label) in [
            (TEXT_PATH, "<textPath>"),
            (TEXT_MANY, "over MAX_SVG_TEXT_CHARS"),
            (TEXT_HUGE_X, "huge text x coordinate"),
            (TEXT_CSS_IMPORT, "CSS @import"),
            (TEXT_HUGE_LEN, "huge textLength"),
            (TEXT_EXTERNAL_HREF, "external <use> href"),
        ] {
            let decoded = decode_svg_document(&svg_document_for(SVG_TEXT_FIXTURE, ch))
                .unwrap_or_else(|| panic!("{label}: decode fixture document"));
            assert!(
                decoded.windows(5).any(|w| w == b"<text"),
                "{label}: fixture must contain <text>"
            );
            assert!(
                preflight_svg_xml(&decoded, None).is_none(),
                "{label}: must be rejected in XML preflight"
            );
            reset_usvg_tree_builds();
            assert!(
                rasterize_svg(SVG_TEXT_FIXTURE, 0, ch, 2, 12, 20).is_none(),
                "{label}: rasterize_svg must fail closed"
            );
            assert_eq!(
                usvg_tree_builds(),
                0,
                "{label}: rejection must happen before usvg::Tree::from_data"
            );
        }

        let svg = |body: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">{body}</svg>"##
            )
        };
        let bad_docs = [
            (
                svg(r#"<text x="NaN" y="50">M</text>"#),
                "non-finite text coordinate",
            ),
            (
                svg(r#"<text x="10" y="50" dx="1e999">M</text>"#),
                "overflowing text dx",
            ),
            (
                svg(r#"<text x="10" y="50" font-size="1e999">M</text>"#),
                "overflowing font-size",
            ),
            (
                svg(r#"<text x="10" y="50" letter-spacing="100000000">M</text>"#),
                "huge letter-spacing",
            ),
            (
                svg(r#"<text x="10" y="50" rotate="0,100000000">M</text>"#),
                "huge rotate angle",
            ),
            (
                svg(r##"<text x="10" y="50"><textPath href="#p">M</textPath></text>"##),
                "textPath without definition",
            ),
            (
                svg(r#"<defs><text id="t">M</text></defs><tspan>M</tspan>"#),
                "tspan outside text",
            ),
            (
                svg(
                    r#"<defs><style>@font-face{font-family:x;src:url(https://example.com/x.woff)}</style></defs><text x="10" y="50">M</text>"#,
                ),
                "CSS @font-face external font",
            ),
            (
                svg(r#"<text x="10" y="50"><title>M</title>M</text>"#),
                "non-plain element inside text",
            ),
            (
                svg(r#"<text x="10" y="50" textLength="-5">M</text>"#),
                "negative textLength",
            ),
            (
                svg(r#"<use href="file:///etc/passwd#x"/><text x="10" y="50">M</text>"#),
                "external href on use",
            ),
            (
                svg(r#"<text x="10" y="50" style="font-size:1e999">M</text>"#),
                "huge inline-style font-size",
            ),
            (
                svg(r#"<g font-size="1e999"><text x="10" y="50">M</text></g>"#),
                "huge inherited font-size",
            ),
            (
                svg(
                    r#"<text x="10" y="50" style="fill:url(https://example.com/x.svg#g)">M</text>"#,
                ),
                "external CSS url in inline style",
            ),
            (
                svg(r#"<text x="10" y="50" fill="url(https://example.com/x.svg#g)">M</text>"#),
                "external paint server url",
            ),
        ];
        for (doc, label) in &bad_docs {
            assert!(
                preflight_svg_xml(doc.as_bytes(), None).is_none(),
                "{label}: must be rejected in XML preflight"
            );
        }
        let char_doc = |count: usize| {
            svg(&format!(
                r#"<text x="10" y="50" font-size="5">{}</text>"#,
                "M".repeat(count)
            ))
        };
        assert!(preflight_svg_xml(char_doc(MAX_SVG_TEXT_CHARS).as_bytes(), None).is_some());
        assert!(preflight_svg_xml(char_doc(MAX_SVG_TEXT_CHARS + 1).as_bytes(), None).is_none());
        let too_many_text_nodes = "<text>M</text>".repeat(MAX_SVG_TEXT_ELEMENTS + 1);
        assert!(preflight_svg_xml(svg(&too_many_text_nodes).as_bytes(), None).is_none());

        // Expanded <use> repeats multiply text characters toward the budget.
        let text_use_doc = |count: usize| {
            let mut doc = String::from(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><text id="t" x="0" y="50" font-size="5">MMMM</text></defs>"##,
            );
            for _ in 0..count {
                doc.push_str(r##"<use href="#t"/>"##);
            }
            doc.push_str("</svg>");
            doc
        };
        assert!(
            preflight_svg_xml(text_use_doc(2).as_bytes(), None).is_some(),
            "bounded text <use> expansion must pass"
        );
        assert!(
            preflight_svg_xml(text_use_doc(70).as_bytes(), None).is_none(),
            "expanded text characters over budget must be rejected"
        );

        // Mixing embedded raster images with text stays rejected (existing
        // image fixture documents rely on this conservative fail-closed rule).
        let mixed = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><image width="10" height="10" href="{}"/><text x="10" y="50">M</text></svg>"##,
            PNG_RED_BLUE_DATA_URL
        );
        assert!(preflight_svg_xml(mixed.as_bytes(), None).is_none());
    }

    #[test]
    fn colr_v1_fixture_renders_solid_layers_gradients_transform_and_composite() {
        assert!(has_color_support(COLR_V1_FIXTURE, 0));
        // Solid layers: red left, blue right, white dot (same as COLR v0).
        let solid = rasterize_color_glyph(COLR_V1_FIXTURE, 0, '\u{1F600}', 2, 12, 20)
            .expect("COLR v1 solid layers glyph");
        assert_eq!((solid.width, solid.height), (20, 16));
        assert_eq!(solid.x_off, 2);
        assert_eq!(solid.y_off, 2);
        let (red, blue, white, _, _, _) = pixel_stats(&solid);
        assert!(red > 20, "COLR v1 red layer missing: {red}");
        assert!(blue > 20, "COLR v1 blue layer missing: {blue}");
        assert!(white > 0, "COLR v1 white layer missing: {white}");

        // Linear gradient: red -> blue across glyph 4 (x 0..450).
        let gradient = rasterize_colr_v1(COLR_V1_FIXTURE, 0, '\u{1F601}', 2, 12, 20)
            .expect("COLR v1 linear gradient glyph");
        let (g_red, g_blue, _, _, _, _) = pixel_stats(&gradient);
        let mut mid = 0;
        for px in gradient.rgba.chunks_exact(4) {
            if px[3] > 200 && px[0] > 60 && px[2] > 60 {
                mid += 1;
            }
        }
        assert!(g_red > 0, "linear gradient red end missing");
        assert!(g_blue > 0, "linear gradient blue end missing");
        assert!(mid > 0, "linear gradient has no interpolated pixels");

        // Composite(Screen): red backdrop + translated blue dot => magenta
        // overlap; bounds stay at the backdrop's 450x800 => 9x16 pixels.
        let composite = rasterize_colr_v1(COLR_V1_FIXTURE, 0, '\u{1F602}', 2, 12, 20)
            .expect("COLR v1 composite/transform glyph");
        assert_eq!(
            (composite.width, composite.height),
            (9, 16),
            "PaintTranslate should shift the source dot inside the backdrop bounds"
        );
        let (c_red, c_blue, _, magenta, _, _) = pixel_stats(&composite);
        assert!(c_red > 0, "composite red backdrop missing");
        assert!(magenta > 0, "Screen composite overlap should be magenta");
        assert_eq!(
            c_blue, 0,
            "Screen composite should not leave pure blue source"
        );

        // Radial gradient: red center fading to blue edge on the 300x300 dot.
        let radial = rasterize_colr_v1(COLR_V1_FIXTURE, 0, '\u{1F603}', 2, 12, 20)
            .expect("COLR v1 radial gradient glyph");
        assert_eq!((radial.width, radial.height), (6, 6));
        let center_off = (3 * 6 + 3) * 4;
        let center = &radial.rgba[center_off..center_off + 4];
        assert!(
            center[0] > 180 && center[2] < 90,
            "radial center should be red, got {center:?}"
        );
        let corner = &radial.rgba[0..4];
        assert!(
            corner[2] > corner[0],
            "radial edge should lean blue, got {corner:?}"
        );

        // Sweep gradient on M: should paint both red and blue sectors.
        let sweep = rasterize_colr_v1(COLR_V1_FIXTURE, 0, '\u{1F604}', 1, 12, 20)
            .expect("COLR v1 sweep gradient glyph");
        let (s_red, s_blue, ..) = pixel_stats(&sweep);
        assert!(
            s_red > 0 && s_blue > 0,
            "sweep gradient missing sectors: red={s_red} blue={s_blue}"
        );
    }

    #[test]
    fn colr_v1_palette_zero_and_foreground_fallback_semantics() {
        let font = SkrifaFontRef::from_index(COLR_V1_FIXTURE, 0).expect("fixture font");
        let painter = ColrV1Painter::new(
            font,
            vec![[255, 0, 0, 255], [0, 0, 255, 255], [255, 255, 255, 255]],
            2,
            2,
            TsTransform::identity(),
        )
        .expect("painter");
        // Palette 0 entries pass through, alpha is multiplied and rounded.
        assert_eq!(painter.palette_rgba(0, 1.0), [255, 0, 0, 255]);
        assert_eq!(painter.palette_rgba(1, 0.5), [0, 0, 255, 128]);
        assert_eq!(painter.palette_rgba(2, 0.0), [255, 255, 255, 0]);
        // 0xFFFF (foreground) and out-of-range indices use white.
        assert_eq!(painter.palette_rgba(0xFFFF, 1.0), FOREGROUND_COLOR);
        assert_eq!(painter.palette_rgba(99, 1.0), FOREGROUND_COLOR);
        // Cell boxes that exceed the bounded surface edge are rejected before
        // allocating a surface (cell_w/h clamp to 2048; span 2 => 4096 wide).
        assert!(rasterize_colr_v1(COLR_V1_FIXTURE, 0, '\u{1F600}', 2, 2048, 2048).is_none());
    }

    #[test]
    fn svg_fixture_renders_plain_gzip_and_rejects_malformed() {
        assert!(has_color_support(SVG_FIXTURE, 0));
        let plain = rasterize_color_glyph(SVG_FIXTURE, 0, '\u{1F600}', 2, 12, 20)
            .expect("SVG plain document");
        assert_eq!((plain.width, plain.height), (20, 20));
        assert_eq!((plain.x_off, plain.y_off), (2, 0));
        let (red, blue, white, ..) = pixel_stats(&plain);
        assert!(red > 100, "SVG red half missing: {red}");
        assert!(blue > 100, "SVG blue half missing: {blue}");
        assert!(white > 0, "SVG white circle missing: {white}");

        let green = rasterize_svg(SVG_FIXTURE, 0, '\u{1F601}', 2, 12, 20)
            .expect("SVG solid green document");
        let (_, _, _, _, green_px, _) = pixel_stats(&green);
        assert!(green_px > 300, "SVG green document missing: {green_px}");

        let gz = rasterize_svg(SVG_FIXTURE, 0, '\u{1F602}', 2, 12, 20).expect("SVG gzip document");
        let (_, _, _, magenta, _, yellow) = pixel_stats(&gz);
        assert!(magenta > 20, "SVGZ magenta corner missing: {magenta}");
        assert!(yellow > 50, "SVGZ yellow field missing: {yellow}");

        // Malformed SVG XML falls back safely.
        let mut broken = SVG_FIXTURE.to_vec();
        let pos = broken
            .windows(4)
            .position(|w| w == b"<svg")
            .expect("fixture contains <svg");
        broken[pos + 1] = b'x';
        assert!(rasterize_color_glyph(&broken, 0, '\u{1F600}', 2, 12, 20).is_none());
        // Self-closing empty root is valid XML preflight input (then renders no pixels).
        assert!(preflight_svg_xml(br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#, None).is_some());
        // Out-of-range glyph / missing tables / garbage never panic.
        assert!(rasterize_svg(SVG_FIXTURE, 0, 'M', 2, 12, 20).is_none());
        assert!(rasterize_svg(b"not a font", 0, '\u{1F600}', 2, 12, 20).is_none());
    }

    #[test]
    fn svg_shared_document_selects_only_requested_glyph_element() {
        assert!(has_color_support(SVG_SHARED_FIXTURE, 0));
        let first = rasterize_svg(SVG_SHARED_FIXTURE, 0, '\u{1F600}', 2, 12, 20)
            .expect("glyph3 from shared SVG document");
        let second = rasterize_svg(SVG_SHARED_FIXTURE, 0, '\u{1F601}', 2, 12, 20)
            .expect("glyph4 from shared SVG document");
        assert_eq!((first.width, first.height), (20, 20));
        assert_eq!((second.width, second.height), (20, 20));

        let (red, blue, white, _, green, _) = pixel_stats(&first);
        assert!(red > 100, "glyph3 red field missing: {red}");
        assert!(white > 5, "glyph3 white circle missing: {white}");
        assert_eq!(green, 0, "glyph3 must not include glyph4 green");
        assert_eq!(blue, 0, "glyph3 must not include glyph4 blue");
        let center = (10 * 20 + 10) * 4;
        assert!(
            first.rgba[center..center + 3].iter().all(|c| *c > 200),
            "glyph3 center should be the white circle, got {:?}",
            &first.rgba[center..center + 4]
        );

        let (red, blue, white, _, green, _) = pixel_stats(&second);
        assert!(green > 100, "glyph4 green field missing: {green}");
        assert!(blue > 20, "glyph4 blue triangle missing: {blue}");
        assert_eq!(red, 0, "glyph4 must not include glyph3 red");
        assert_eq!(white, 0, "glyph4 must not include glyph3 white");
        assert!(
            second.rgba[center + 2] > 180 && second.rgba[center] < 70,
            "glyph4 center should be blue triangle, got {:?}",
            &second.rgba[center..center + 4]
        );
        // Whole-document fallback is only for legacy single-glyph docs.
        assert_ne!(first.rgba, second.rgba);
    }

    #[test]
    fn svg_defs_document_selects_glyph_inside_defs_and_preserves_resources() {
        assert!(has_color_support(SVG_DEFS_FIXTURE, 0));
        let formats = color_font_formats(SVG_DEFS_FIXTURE, 0).expect("SVG font formats");
        assert!(formats.svg && !formats.colr_v0 && !formats.colr_v1 && !formats.bitmap);
        assert_eq!(formats.describe(), "SVG");

        // glyph3/glyph4 definitions live inside <defs>, using a gradient, CSS
        // class styles, and a shared <use> element also defined in <defs>.
        // The top-level magenta decoy must never render.
        let first = rasterize_color_glyph_with_format(SVG_DEFS_FIXTURE, 0, '\u{1F600}', 2, 12, 20)
            .expect("glyph3 inside defs");
        assert_eq!(first.1, ColorGlyphFormat::Svg);
        let second =
            rasterize_svg(SVG_DEFS_FIXTURE, 0, '\u{1F601}', 2, 12, 20).expect("glyph4 inside defs");
        assert_eq!((first.0.width, first.0.height), (20, 20));
        assert_eq!((second.width, second.height), (20, 20));

        let (red, blue, white, magenta, green, _) = pixel_stats(&first.0);
        assert!(red > 50, "glyph3 gradient red missing: {red}");
        assert!(blue > 50, "glyph3 gradient blue missing: {blue}");
        assert!(white > 5, "glyph3 shared <use> white dot missing: {white}");
        assert_eq!(green, 0, "glyph3 leaked glyph4 green");
        assert_eq!(magenta, 0, "glyph3 leaked top-level decoy");
        let (red, blue, white, magenta, green, _) = pixel_stats(&second);
        assert!(
            green > 100,
            "glyph4 CSS-styled green field missing: {green}"
        );
        assert!(blue > 20, "glyph4 CSS-styled blue triangle missing: {blue}");
        assert_eq!(red, 0, "glyph4 leaked glyph3 red");
        assert_eq!(white, 0, "glyph4 leaked glyph3 white");
        assert_eq!(magenta, 0, "glyph4 leaked top-level decoy");
        assert_ne!(first.0.rgba, second.rgba);
    }

    #[test]
    fn svg_marker_fixture_is_rejected_by_xml_preflight_before_usvg() {
        let decoded = decode_svg_document(&svg_document_for(SVG_DEFS_FIXTURE, '\u{1F602}'))
            .expect("marker fixture document");
        assert!(
            decoded.windows(7).any(|w| w == b"<marker"),
            "fixture must contain a marker definition"
        );
        let started = std::time::Instant::now();
        assert!(
            preflight_svg_xml(&decoded, None).is_none(),
            "<marker> must be rejected in XML preflight before usvg expands it per path vertex"
        );
        assert!(rasterize_svg(SVG_DEFS_FIXTURE, 0, '\u{1F602}', 2, 12, 20).is_none());
        assert!(
            rasterize_color_glyph_with_format(SVG_DEFS_FIXTURE, 0, '\u{1F602}', 2, 12, 20)
                .is_none()
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "marker rejection should be immediate: {:?}",
            started.elapsed()
        );

        // Other pre-usvg expansion risks: objectBoundingBox clip paths are
        // re-converted per referencing shape by usvg, so reject them upfront.
        let obb = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect width="1" height="1"/></clipPath></defs><rect width="10" height="10" clip-path="url(#c)" fill="#ff0000"/></svg>"##;
        assert!(preflight_svg_xml(obb, None).is_none());
    }

    #[test]
    fn svg_shared_path_work_is_rejected_in_preflight_before_usvg() {
        assert!(has_color_support(SVG_BUDGET_FIXTURE, 0));
        let abuse_doc = decode_svg_document(&svg_document_for(SVG_BUDGET_FIXTURE, '\u{1F600}'))
            .expect("shared path abuse document");
        assert!(
            abuse_doc.windows(9).any(|w| w == b"<use href"),
            "fixture must expand a shared path through <use>"
        );
        assert!(
            preflight_svg_xml(&abuse_doc, None).is_none(),
            "800 uses of a 101-segment shared path must exceed the pre-tree path budget"
        );
        reset_usvg_tree_builds();
        let started = std::time::Instant::now();
        assert!(rasterize_svg(SVG_BUDGET_FIXTURE, 0, '\u{1F600}', 2, 12, 20).is_none());
        assert_eq!(
            usvg_tree_builds(),
            0,
            "path-work rejection must happen before usvg::Tree::from_data"
        );
        assert!(rasterize_color_glyph(SVG_BUDGET_FIXTURE, 0, '\u{1F600}', 2, 12, 20).is_none());
        assert_eq!(usvg_tree_builds(), 0);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "preflight rejection should be immediate: {:?}",
            started.elapsed()
        );

        // The same shared-path pattern with a bounded number of references
        // must still pass preflight and render.
        let bounded_doc = decode_svg_document(&svg_document_for(SVG_BUDGET_FIXTURE, '\u{1F601}'))
            .expect("bounded shared path document");
        assert!(preflight_svg_xml(&bounded_doc, None).is_some());
        reset_usvg_tree_builds();
        let bounded = rasterize_svg(SVG_BUDGET_FIXTURE, 0, '\u{1F601}', 2, 12, 20)
            .expect("bounded shared <use> path renders");
        assert_eq!(usvg_tree_builds(), 1);
        let (_, _, _, _, green, _) = pixel_stats(&bounded);
        assert!(green > 100, "bounded shared path green missing: {green}");

        // Cyclic and overly deep <use> chains fail closed in preflight.
        let cycle = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><g id="a"><use href="#a"/></g></defs><use href="#a"/></svg>"##;
        assert!(preflight_svg_xml(cycle, None).is_none());
        let mut deep = String::from(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\" viewBox=\"0 0 100 100\"><defs>",
        );
        for i in 0..130 {
            deep.push_str(&format!("<g id=\"g{i}\"><use href=\"#g{}\"/></g>", i + 1));
        }
        deep.push_str(
            "<rect width=\"100\" height=\"100\" fill=\"#00ff00\"/></defs><use href=\"#g0\"/></svg>",
        );
        assert!(preflight_svg_xml(deep.as_bytes(), None).is_none());
    }

    #[test]
    fn svg_clip_layer_charges_actual_sub_pixmap_surface_not_final_canvas() {
        let decoded = decode_svg_document(&svg_document_for(SVG_BUDGET_FIXTURE, '\u{1F602}'))
            .expect("large clip layer document");
        assert!(preflight_svg_xml(&decoded, None).is_some());

        // 2048-document at 512px canvas: the isolated clip layer's scaled
        // bounds are 2x the final canvas (1028x1028 layer sub-pixmap), so
        // layer + 3 nested clip pixmaps = 4 * 1,056,784 = 4,227,136 <= 8M.
        let bounded = rasterize_svg(SVG_BUDGET_FIXTURE, 0, '\u{1F602}', 1, 512, 512)
            .expect("bounded oversized clip layer renders");
        let (_, _, _, magenta, _, _) = pixel_stats(&bounded);
        assert!(magenta > 100, "clipped magenta layer missing: {magenta}");

        // At 1024px canvas the actual layer sub-pixmap is 2052x2052 =
        // 4,210,704 px; layer + 3 clip pixmaps = 16,842,816 > 8M. The old
        // canvas-sized clip charge was only 4,210,704 + 3*1,048,576 =
        // 7,356,432 and wrongly accepted.
        let started = std::time::Instant::now();
        assert!(
            rasterize_svg(SVG_BUDGET_FIXTURE, 0, '\u{1F602}', 1, 1024, 1024).is_none(),
            "clip allocations must be charged at the actual layer bounds"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "layer budget rejection should be immediate: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn svg_clip_pixel_budget_compares_raw_sum_before_rejecting() {
        let decoded = decode_svg_document(&svg_document_for(SVG_DEFS_FIXTURE, '\u{1F603}'))
            .expect("nested clip fixture document");
        assert!(
            preflight_svg_xml(&decoded, None).is_some(),
            "clip fixture is structurally valid XML"
        );

        // 1024x1024 canvas × 3 nested clips = 3 MiB-pixels <= 8M budget.
        let within_budget = rasterize_svg(SVG_DEFS_FIXTURE, 0, '\u{1F603}', 1, 1024, 1024)
            .expect("nested clips within pixel budget");
        let (_, _, _, magenta, _, _) = pixel_stats(&within_budget);
        assert!(magenta > 100, "clipped glyph missing: {magenta}");

        // 2048x2048 canvas × 3 = 12.58M pixels > 8M budget. The old code
        // clamped `.min(cap)` before checking `> cap`, so this was accepted.
        let started = std::time::Instant::now();
        assert!(
            rasterize_svg(SVG_DEFS_FIXTURE, 0, '\u{1F603}', 1, 2048, 2048).is_none(),
            "clip pixel budget overflow must reject the glyph"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "clip budget overflow should reject before rendering: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn svg_abusive_pattern_and_oversized_dimensions_fall_back_bounded() {
        let started = std::time::Instant::now();
        // U+1F602 document contains a 100000x100000 pattern tile.
        assert!(rasterize_svg(SVG_SHARED_FIXTURE, 0, '\u{1F602}', 2, 12, 20).is_none());
        assert!(rasterize_color_glyph(SVG_SHARED_FIXTURE, 0, '\u{1F602}', 2, 12, 20).is_none());
        // U+1F603 document has 10,000,000-unit viewport/viewBox.
        assert!(rasterize_svg(SVG_SHARED_FIXTURE, 0, '\u{1F603}', 2, 12, 20).is_none());
        assert!(rasterize_color_glyph(SVG_SHARED_FIXTURE, 0, '\u{1F603}', 2, 12, 20).is_none());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "abusive SVG rejection should be immediate: {:?}",
            started.elapsed()
        );
        // Shared document with an unknown glyph ID must not render all glyphs.
        let font = Face::parse(SVG_SHARED_FIXTURE, 0).expect("fixture font");
        let svg = font.as_face_ref().tables().svg.as_ref().expect("SVG table");
        assert!(svg.documents.find(owned_ttf_parser::GlyphId(2)).is_none());
    }

    #[test]
    fn colr_v1_oversized_graph_is_rejected_before_traversal() {
        let font = SkrifaFontRef::from_index(COLR_V1_OVERSIZED_FIXTURE, 0).expect("fixture font");
        let gid = font.charmap().map('\u{1F600}').expect("emoji mapping");
        let visited = preflight_colr_v1_graph(&font, gid)
            .expect_err("expanded 87381-node paint graph must exceed traversal budget");
        assert!(
            visited <= MAX_COLR_PAINTS && visited > MAX_COLR_PAINTS / 2,
            "preflight should stop at the budget, visited={visited}"
        );
        let started = std::time::Instant::now();
        assert!(rasterize_colr_v1(COLR_V1_OVERSIZED_FIXTURE, 0, '\u{1F600}', 2, 12, 20).is_none());
        assert!(
            rasterize_color_glyph(COLR_V1_OVERSIZED_FIXTURE, 0, '\u{1F600}', 2, 12, 20).is_none()
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "oversized COLR v1 graph must fall back without unbounded traversal: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn decode_svg_document_bounds_size_gzip_and_dtd() {
        assert!(decode_svg_document(b"<svg/>").is_some());
        assert!(decode_svg_document(b"").is_none());
        assert!(decode_svg_document(&vec![b'a'; MAX_SVG_RAW_BYTES + 1]).is_none());
        assert!(decode_svg_document(b"<!DOCTYPE svg><svg/>").is_none());
        assert!(decode_svg_document(b"<!ENTITY x 'y'><svg/>").is_none());
        assert!(decode_svg_document(&[0x1f, 0x8b, 0, 0, 0]).is_none());
        // Valid gzip within bounds.
        let doc = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
        let mut gz = Vec::new();
        {
            use std::io::Write as _;
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            enc.write_all(doc).unwrap();
            enc.finish().unwrap();
        }
        assert_eq!(decode_svg_document(&gz).as_deref(), Some(&doc[..]));
        // Gzip bomb: small input, oversized output must be rejected without
        // unbounded allocation.
        let bomb_plain = vec![b' '; MAX_SVG_DECOMPRESSED_BYTES + 16];
        let mut bomb = Vec::new();
        {
            use std::io::Write as _;
            let mut enc = flate2::write::GzEncoder::new(&mut bomb, flate2::Compression::best());
            enc.write_all(&bomb_plain).unwrap();
            enc.finish().unwrap();
        }
        assert!(bomb.len() < MAX_SVG_RAW_BYTES);
        assert!(decode_svg_document(&bomb).is_none());
    }

    #[test]
    fn malformed_colr_v1_and_truncated_fixtures_fall_back_without_panicking() {
        assert!(rasterize_colr_v1(b"garbage", 0, '\u{1F600}', 2, 12, 20).is_none());
        // Truncated font bytes.
        for cut in [0usize, 12, 200, COLR_V1_FIXTURE.len() / 2] {
            assert!(
                rasterize_color_glyph(&COLR_V1_FIXTURE[..cut], 0, '\u{1F600}', 2, 12, 20).is_none()
            );
        }
        // Corrupt the COLR header's BaseGlyphList offset (byte 14..18).
        let colr = table_offset(COLR_V1_FIXTURE, b"COLR").expect("COLR table");
        let mut broken = COLR_V1_FIXTURE.to_vec();
        broken[colr + 14..colr + 18].copy_from_slice(&0xFFFF_FF00u32.to_be_bytes());
        assert!(rasterize_color_glyph(&broken, 0, '\u{1F600}', 2, 12, 20).is_none());
        // Invalid paint format byte at the BaseGlyphList's first paint record.
        let base_list =
            u32::from_be_bytes(COLR_V1_FIXTURE[colr + 14..colr + 18].try_into().unwrap()) as usize;
        let first_paint_offset = u32::from_be_bytes(
            COLR_V1_FIXTURE[colr + base_list + 4 + 2..colr + base_list + 4 + 6]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut bad_paint = COLR_V1_FIXTURE.to_vec();
        bad_paint[colr + base_list + first_paint_offset] = 0xFE;
        // gid 2 is the first base glyph record; query it via M mapping.
        assert!(rasterize_colr_v1(&bad_paint, 0, 'M', 1, 12, 20).is_none());
    }

    #[test]
    fn colr_v0_fixture_paints_red_blue_and_white_layers() {
        let image = rasterize_color_glyph(COLR_FIXTURE, 0, '\u{1F600}', 2, 12, 20)
            .expect("COLR v0 fixture glyph");
        assert!(image.width > 0 && image.height > 0);
        assert!(image.width <= 24 && image.height <= 20);
        assert_eq!(
            image.rgba.len(),
            image.width as usize * image.height as usize * 4
        );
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
    #[test]
    fn svg_preflight_ignores_foreign_namespaced_path_attributes() {
        let d = format!("M0 0{}", " L1 1".repeat(1000));
        let uses = "<use href=\"#p\"/>".repeat(70);
        let doc = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:x" width="10" height="10"><defs><path id="p" x:d="M0 0" d="{d}"/></defs>{uses}</svg>"##
        );
        assert!(
            preflight_svg_xml(doc.as_bytes(), None).is_none(),
            "foreign x:d must not mask the real d= segment work"
        );
        let bounded = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:x" width="10" height="10"><defs><path id="p" x:d="M0 0" d="{d}"/></defs><use href="#p"/></svg>"##
        );
        assert!(preflight_svg_xml(bounded.as_bytes(), None).is_some());
    }

    #[test]
    fn svg_preflight_counts_supported_namespaced_path_attributes() {
        let d = format!("M0 0{}", " L1 1".repeat(1000));
        for (prefix, ns) in [
            ("s", "http://www.w3.org/2000/svg"),
            ("xl", "http://www.w3.org/1999/xlink"),
        ] {
            let uses = format!("<use href=\"#p\"/>").repeat(70);
            let doc = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:{prefix}="{ns}" width="10" height="10"><defs><path id="p" {prefix}:d="{d}"/></defs>{uses}</svg>"##
            );
            assert!(
                preflight_svg_xml(doc.as_bytes(), None).is_none(),
                "usvg-supported {prefix}:d must be charged"
            );
            let bounded = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:{prefix}="{ns}" width="10" height="10"><defs><path id="p" {prefix}:d="{d}"/></defs><use href="#p"/></svg>"##
            );
            assert!(preflight_svg_xml(bounded.as_bytes(), None).is_some());
        }
    }

    #[test]
    fn svg_preflight_id_index_matches_usvg_local_name_rule() {
        let d = format!("M0 0{}", " L1 1".repeat(1000));
        let uses = "<use href=\"#q\"/>".repeat(70);
        // usvg's roxmltree attribute("id") picks the first local-name id,
        // even when it is foreign-namespaced. Preflight must index the same.
        let doc = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:n="urn:x" width="10" height="10"><defs><path n:id="q" id="p" d="{d}"/></defs>{uses}</svg>"##
        );
        assert!(
            preflight_svg_xml(doc.as_bytes(), None).is_none(),
            "preflight id map must match usvg's local-name-first lookup"
        );
        let one = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:n="urn:x" width="10" height="10"><defs><path n:id="q" id="p" d="{d}"/></defs><use href="#q"/></svg>"##
        );
        assert!(preflight_svg_xml(one.as_bytes(), None).is_some());
    }

    fn assert_red_left_blue_right(image: &ColorGlyphImage, label: &str) {
        assert!(
            image.width >= 8 && image.height >= 8,
            "{label}: unexpected dimensions {}x{}",
            image.width,
            image.height
        );
        let (red, blue, _, magenta, green, yellow) = pixel_stats(image);
        assert!(red > 100, "{label}: red left half missing: {red}");
        assert!(blue > 100, "{label}: blue right half missing: {blue}");
        assert_eq!(magenta, 0, "{label}: unexpected magenta pixels");
        assert_eq!(green, 0, "{label}: unexpected green pixels");
        assert_eq!(yellow, 0, "{label}: unexpected yellow pixels");
        let w = image.width as usize;
        let h = image.height as usize;
        let left = (h / 2 * w + w / 4) * 4;
        let right = (h / 2 * w + w * 3 / 4) * 4;
        assert!(
            image.rgba[left] > 180 && image.rgba[left + 2] < 80,
            "{label}: left sample should be red, got {:?}",
            &image.rgba[left..left + 4]
        );
        assert!(
            image.rgba[right + 2] > 180 && image.rgba[right] < 80,
            "{label}: right sample should be blue, got {:?}",
            &image.rgba[right..right + 4]
        );
    }

    fn assert_solid_green(image: &ColorGlyphImage, label: &str) {
        let (red, blue, _, magenta, green, yellow) = pixel_stats(image);
        assert!(green > 300, "{label}: green image missing: {green}");
        assert_eq!(red, 0, "{label}: unexpected red pixels");
        assert_eq!(blue, 0, "{label}: unexpected blue pixels");
        assert_eq!(magenta, 0, "{label}: unexpected magenta pixels");
        assert_eq!(yellow, 0, "{label}: unexpected yellow pixels");
        let center =
            (image.height as usize / 2 * image.width as usize + image.width as usize / 2) * 4;
        let px = &image.rgba[center..center + 4];
        assert!(
            px[1] > 180 && px[0] < 80 && px[2] < 80 && px[3] > 200,
            "{label}: center should be opaque green, got {px:?}"
        );
    }

    fn fixture_image_bytes(ch: char) -> Vec<u8> {
        let doc = String::from_utf8(svg_document_for(SVG_IMAGE_FIXTURE, ch))
            .expect("image fixture document UTF-8");
        let href = doc
            .split_once("href=\"")
            .expect("image fixture href")
            .1
            .split_once('"')
            .expect("image fixture href end")
            .0;
        let (_, payload) = href.split_once(',').expect("data URL comma");
        decode_svg_base64(payload).expect("fixture base64 payload")
    }

    #[test]
    fn svg_image_resolver_validates_mime_bytes_and_dimensions() {
        for (ch, mime) in [
            (IMG_PNG, "image/png"),
            (IMG_JPEG, "image/jpeg"),
            (IMG_GIF, "image/gif"),
            (IMG_WEBP, "image/webp"),
        ] {
            let raw = fixture_image_bytes(ch);
            let kind = resolve_svg_image_data(mime, Arc::new(raw.clone()))
                .unwrap_or_else(|| panic!("{mime} should resolve"));
            match (mime, kind) {
                ("image/png", resvg::usvg::ImageKind::PNG(_))
                | ("image/jpeg", resvg::usvg::ImageKind::JPEG(_))
                | ("image/gif", resvg::usvg::ImageKind::GIF(_))
                | ("image/webp", resvg::usvg::ImageKind::WEBP(_)) => {}
                (mime, _) => panic!("{mime} resolved to the wrong ImageKind"),
            }
            if mime == "image/jpeg" {
                assert!(resolve_svg_image_data("image/jpg", Arc::new(raw.clone())).is_some());
            }
            for bad_mime in [
                "image/svg+xml",
                "text/plain",
                "image/bmp",
                "application/octet-stream",
                "",
            ] {
                assert!(
                    resolve_svg_image_data(bad_mime, Arc::new(raw.clone())).is_none(),
                    "{bad_mime} must be rejected by the image resolver"
                );
            }
            let other_mime = if mime == "image/png" {
                "image/jpeg"
            } else {
                "image/png"
            };
            assert!(
                resolve_svg_image_data(other_mime, Arc::new(raw.clone())).is_none(),
                "magic/MIME mismatch must be rejected ({mime} as {other_mime})"
            );
            let mut oversized = raw.clone();
            oversized.resize(MAX_SVG_IMAGE_BYTES + 1, 0);
            assert!(
                resolve_svg_image_data(mime, Arc::new(oversized)).is_none(),
                "oversized decoded payload must be rejected"
            );
            let mut corrupt = raw;
            corrupt.truncate(8);
            assert!(resolve_svg_image_data(mime, Arc::new(corrupt)).is_none());
        }

        let mut huge_dims = fixture_image_bytes(IMG_PNG);
        huge_dims[16..20].copy_from_slice(&65_537u32.to_be_bytes());
        assert!(resolve_svg_image_data("image/png", Arc::new(huge_dims)).is_none());
        let mut zero_dims = fixture_image_bytes(IMG_PNG);
        zero_dims[16..24].fill(0);
        assert!(resolve_svg_image_data("image/png", Arc::new(zero_dims)).is_none());
        assert!(resolve_svg_image_data("image/png", Arc::new(Vec::new())).is_none());
        assert!(resolve_svg_image_data("image/png", Arc::new(b"not a png".to_vec())).is_none());

        // Base64 decoder accepts canonical padded/unpadded forms, rejects bad
        // alphabet/padding/whitespace and payloads over the decoded byte cap.
        assert_eq!(decode_svg_base64("TQ==").as_deref(), Some(&b"M"[..]));
        assert_eq!(decode_svg_base64("TQ").as_deref(), Some(&b"M"[..]));
        assert_eq!(decode_svg_base64("TWE=").as_deref(), Some(&b"Ma"[..]));
        assert_eq!(decode_svg_base64("TWE").as_deref(), Some(&b"Ma"[..]));
        for bad in [
            "", "T", "TQ=", "TQ===", "TQ==TQ==", "T Q==", "TQ==\n", "!!!!",
        ] {
            assert!(decode_svg_base64(bad).is_none(), "bad base64: {bad:?}");
        }
        let oversize = format!("{}==", "A".repeat(MAX_SVG_IMAGE_BASE64_BYTES / 4 * 4));
        assert!(decode_svg_base64(&oversize).is_none());
    }

    #[test]
    fn svg_embedded_raster_images_render_expected_colors_on_shared_path() {
        assert!(has_color_support(SVG_IMAGE_FIXTURE, 0));
        let formats = color_font_formats(SVG_IMAGE_FIXTURE, 0).expect("SVG font formats");
        assert!(formats.svg && !formats.colr_v0 && !formats.colr_v1 && !formats.bitmap);
        assert_eq!(formats.describe(), "SVG");

        for (ch, label) in [(IMG_PNG, "PNG"), (IMG_GIF, "GIF"), (IMG_WEBP, "WebP")] {
            let direct = rasterize_svg(SVG_IMAGE_FIXTURE, 0, ch, 2, 12, 20)
                .unwrap_or_else(|| panic!("{label} embedded image glyph"));
            assert_eq!((direct.width, direct.height), (20, 20), "{label}");
            assert_red_left_blue_right(&direct, label);

            let shared = rasterize_color_glyph(SVG_IMAGE_FIXTURE, 0, ch, 2, 12, 20)
                .unwrap_or_else(|| panic!("{label} via shared rasterizer"));
            assert_eq!(shared, direct, "{label}: CPU/GPU shared raster mismatch");
            let (with_format, format) =
                rasterize_color_glyph_with_format(SVG_IMAGE_FIXTURE, 0, ch, 2, 12, 20)
                    .unwrap_or_else(|| panic!("{label} with format"));
            assert_eq!(format, ColorGlyphFormat::Svg);
            assert_eq!(with_format, direct);
        }

        let jpeg_direct = rasterize_svg(SVG_IMAGE_FIXTURE, 0, IMG_JPEG, 2, 12, 20)
            .expect("JPEG embedded image glyph");
        assert_eq!((jpeg_direct.width, jpeg_direct.height), (20, 20));
        assert_solid_green(&jpeg_direct, "JPEG");
        let jpeg_shared = rasterize_color_glyph(SVG_IMAGE_FIXTURE, 0, IMG_JPEG, 2, 12, 20)
            .expect("JPEG via shared rasterizer");
        assert_eq!(jpeg_shared, jpeg_direct);
        let (jpeg_with_format, format) =
            rasterize_color_glyph_with_format(SVG_IMAGE_FIXTURE, 0, IMG_JPEG, 2, 12, 20)
                .expect("JPEG with format");
        assert_eq!(format, ColorGlyphFormat::Svg);
        assert_eq!(jpeg_with_format, jpeg_direct);
    }

    #[test]
    fn svg_shared_document_rewrite_preserves_embedded_images() {
        let png_doc = svg_document_for(SVG_IMAGE_FIXTURE, IMG_SHARED_PNG);
        let jpeg_doc = svg_document_for(SVG_IMAGE_FIXTURE, IMG_SHARED_JPEG);
        assert_eq!(png_doc, jpeg_doc, "shared fixture uses one SVG document");
        assert!(
            png_doc.windows(4).any(|w| w == b"<g i"),
            "shared image document must define glyph elements"
        );
        assert!(png_doc.windows(13).any(|w| w == b"data:image/pn"));
        assert!(png_doc.windows(13).any(|w| w == b"data:image/jp"));

        let png = rasterize_svg(SVG_IMAGE_FIXTURE, 0, IMG_SHARED_PNG, 2, 12, 20)
            .expect("shared PNG glyph");
        let jpeg = rasterize_svg(SVG_IMAGE_FIXTURE, 0, IMG_SHARED_JPEG, 2, 12, 20)
            .expect("shared JPEG glyph");
        assert_eq!((png.width, png.height), (20, 20));
        assert_eq!((jpeg.width, jpeg.height), (20, 20));
        assert_red_left_blue_right(&png, "shared PNG");
        assert_solid_green(&jpeg, "shared JPEG");
        let (_, _, _, magenta, _, _) = pixel_stats(&png);
        assert_eq!(magenta, 0, "shared image glyph leaked top-level decoy");
        let (_, _, _, magenta, _, _) = pixel_stats(&jpeg);
        assert_eq!(magenta, 0, "shared image glyph leaked top-level decoy");
        assert_ne!(png.rgba, jpeg.rgba);
        let (img, format) =
            rasterize_color_glyph_with_format(SVG_IMAGE_FIXTURE, 0, IMG_SHARED_JPEG, 2, 12, 20)
                .expect("shared JPEG via shared rasterizer");
        assert_eq!(format, ColorGlyphFormat::Svg);
        assert_eq!(img, jpeg);
    }

    #[test]
    fn svg_embedded_image_abuse_documents_rejected_before_usvg() {
        let abuse = [
            (IMG_EXTERNAL_HTTP, "external https href"),
            (IMG_EXTERNAL_FILE, "external file href"),
            (IMG_HUGE_PIXELS, "10000x10000 image"),
            (IMG_HUGE_DIM, "65537x1 image"),
            (IMG_INVALID_BASE64, "invalid base64"),
            (IMG_INVALID_MIME, "invalid data MIME"),
            (IMG_SVG_MIME, "data:image/svg+xml"),
            (IMG_OVERSIZED_PAYLOAD, "oversized decoded payload"),
            (IMG_TEXT, "<text> document"),
            (IMG_CHILD, "<image> element child"),
        ];
        let started = std::time::Instant::now();
        for (ch, label) in abuse {
            let decoded = decode_svg_document(&svg_document_for(SVG_IMAGE_FIXTURE, ch))
                .unwrap_or_else(|| panic!("{label}: decode fixture SVG document"));
            assert!(
                decoded.windows(6).any(|w| w == b"<image"),
                "{label}: fixture must contain <image>"
            );
            assert!(
                preflight_svg_xml(&decoded, None).is_none(),
                "{label}: must be rejected in XML preflight"
            );
            reset_usvg_tree_builds();
            assert!(
                rasterize_svg(SVG_IMAGE_FIXTURE, 0, ch, 2, 12, 20).is_none(),
                "{label}: rasterize_svg must fail closed"
            );
            assert_eq!(
                usvg_tree_builds(),
                0,
                "{label}: rejection must happen before usvg::Tree::from_data"
            );
            assert!(
                rasterize_color_glyph(SVG_IMAGE_FIXTURE, 0, ch, 2, 12, 20).is_none(),
                "{label}: shared rasterizer must fail closed"
            );
            assert_eq!(usvg_tree_builds(), 0);
        }
        let svg_mime_doc = svg_document_for(SVG_IMAGE_FIXTURE, IMG_SVG_MIME);
        assert!(svg_mime_doc.windows(14).any(|w| w == b"data:image/svg"));
        let text_doc = svg_document_for(SVG_IMAGE_FIXTURE, IMG_TEXT);
        assert!(text_doc.windows(5).any(|w| w == b"<text"));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "image abuse rejection should be immediate: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn svg_preflight_allows_only_bounded_raster_data_urls() {
        let image_svg = |href: &str| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" href="{href}"/></svg>"##
            )
        };
        // Valid PNG data URL, including the case-insensitive data URL syntax
        // accepted by usvg's data-url parser.
        assert!(preflight_svg_xml(image_svg(PNG_RED_BLUE_DATA_URL).as_bytes(), None).is_some());
        let upper =
            PNG_RED_BLUE_DATA_URL.replacen("data:image/png;base64,", "DATA:IMAGE/PNG;BASE64,", 1);
        assert!(preflight_svg_xml(image_svg(&upper).as_bytes(), None).is_some());
        let xlink = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10"><image width="10" height="10" xlink:href="{}"/></svg>"##,
            PNG_RED_BLUE_DATA_URL
        );
        assert!(preflight_svg_xml(xlink.as_bytes(), None).is_some());

        let bad_hrefs: Vec<String> = vec![
            "https://example.com/a.png".into(),
            "http://example.com/a.png".into(),
            "file:///etc/passwd".into(),
            "relative/a.png".into(),
            "../a.png".into(),
            "//example.com/a.png".into(),
            "data:image/png,AAAA".into(),
            "data:image/png;base64".into(),
            "data:image/png;base64,".into(),
            "data:image/png;base64,AAAAA".into(),
            "data:image/png;base64,AAAA*AAA".into(),
            "data:image/png;base64,AAAA AAA=".into(),
            "data:image/png;base64, AAAA".into(),
            "data:image/png;base64,AAAA#frag".into(),
            "data:text/plain;base64,AAAA".into(),
            "data:image/bmp;base64,Qk0=".into(),
            "data:image/svg+xml;base64,PHN2Zy8+".into(),
            "data:image/jpeg;base64,iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAAG0lEQVR4nGP8z8DAwMDAyPCfgYGBiQEJ4OYAAF7TAge/1IRjAAAAAElFTkSuQmCC".into(),
            format!("data:image/png;base64,{}", "A".repeat(100 * 1024)),
            format!("data:image/png;base64,{}", "A".repeat(88 * 1024)),
            PNG_65537X1_HEADER_URL.into(),
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAC7gAAAu4CAIAAAD+d2Iu".into(),
            "data:image/png;base64,AAAA".into(),
            " data:image/png;base64,AAAA".into(),
        ];
        for bad_href in &bad_hrefs {
            let doc = image_svg(bad_href);
            assert!(
                preflight_svg_xml(doc.as_bytes(), None).is_none(),
                "unsafe image href must be rejected: {bad_href}"
            );
        }
        // Both href forms at once (one external) must not bypass validation.
        let both = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10"><image width="10" height="10" href="{}" xlink:href="https://example.com/a.png"/></svg>"##,
            PNG_RED_BLUE_DATA_URL
        );
        assert!(preflight_svg_xml(both.as_bytes(), None).is_none());

        // Element/text content inside <image> is rejected safely.
        let child = image_svg(PNG_RED_BLUE_DATA_URL).replace(
            "/></svg>",
            "><rect width=\"1\" height=\"1\"/></image></svg>",
        );
        assert!(preflight_svg_xml(child.as_bytes(), None).is_none());
        let text_child =
            image_svg(PNG_RED_BLUE_DATA_URL).replace("/></svg>", "><text>x</text></image></svg>");
        assert!(preflight_svg_xml(text_child.as_bytes(), None).is_none());

        // Other dangerous constructs stay rejected even with a valid image.
        for tag in [
            "<feImage href=\"#x\"/>",
            "<pattern id=\"p\"/>",
            "<mask id=\"m\"/>",
            "<marker id=\"m\"/>",
            "<filter id=\"f\"/>",
            "<script>alert(1)</script>",
            "<foreignObject/>",
            "<text>hi</text>",
        ] {
            let doc = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>{tag}</defs><image width="10" height="10" href="{}"/></svg>"##,
                PNG_RED_BLUE_DATA_URL
            );
            assert!(
                preflight_svg_xml(doc.as_bytes(), None).is_none(),
                "dangerous construct must stay rejected with image present: {tag}"
            );
        }

        // Expanded <use> repeats count toward image count / byte / pixel budgets.
        let mut many_uses = String::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><image id="i" width="10" height="10" href=""##,
        );
        many_uses.push_str(PNG_RED_BLUE_DATA_URL);
        many_uses.push_str(r##""/></defs>"##);
        for _ in 0..70 {
            many_uses.push_str(r##"<use href="#i"/>"##);
        }
        many_uses.push_str("</svg>");
        assert!(
            preflight_svg_xml(many_uses.as_bytes(), None).is_none(),
            "expanded image count over budget must be rejected"
        );

        let pixel_uses = |count: usize| {
            let mut doc = String::from(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><image id="i" width="10" height="10" href=""##,
            );
            doc.push_str(PNG_2048_HEADER_URL);
            doc.push_str(r##""/></defs>"##);
            for _ in 0..count {
                doc.push_str(r##"<use href="#i"/>"##);
            }
            doc.push_str("</svg>");
            doc
        };
        // 2048x2048 = 4M pixels per image; defs + 1 use = 8M (at cap) passes
        // preflight, defs + 2 uses = 12M exceeds MAX_COLR_TOTAL_PIXELS.
        assert!(preflight_svg_xml(pixel_uses(1).as_bytes(), None).is_some());
        assert!(preflight_svg_xml(pixel_uses(2).as_bytes(), None).is_none());
    }
}
