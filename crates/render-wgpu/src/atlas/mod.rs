//! CPU-side glyph rasterization and a GPU-resident, multi-page coverage atlas.
//!
//! The atlas is a `texture_2d_array` of `R8Unorm` pages. Terminal glyphs are
//! masks, not colored images: storing one byte of coverage per texel is enough,
//! and the foreground color travels per instance. A page is 1024x1024 by
//! default; the default configuration uses four pages (4 MiB of GPU memory,
//! up from 1 MiB in the single-page prototype), while small explicitly-sized
//! atlases can keep using one page.
//!
//! Packing is a shelf allocator per page. Pages fill sequentially; once every
//! page has been opened, [`GlyphAtlas::ensure`] recycles the least-recently-used
//! page that the current frame has not pinned. If every page is pinned (the
//! visible glyph set genuinely exceeds the atlas), the text renderer falls back
//! to [`GlyphAtlas::reset`] and retries the frame once, so a long-lived process
//! re-rasterizes only the visible glyphs instead of disabling the GPU path.
//! Silently dropping glyphs is still not allowed; a frame that cannot fit even
//! an empty atlas surfaces the error.
//!
//! The pure packing/directory logic lives in [`pages`]; it has no wgpu or
//! fontdue dependency and is unit-tested without a GPU adapter.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use fontdue::{Font, FontSettings, Metrics};
use harfrust::{script, Direction, Feature, FontRef, ShapeOptions, ShaperData, Tag, UnicodeBuffer};
use owned_ttf_parser::{AsFaceRef, OwnedFace};

use xtervo_scene::TextAttributes;

use crate::color;

mod pages;

use pages::{effective_pages, AllocError, GlyphDirectory, PageAllocator};

/// Format of the monochrome glyph coverage atlas.
pub const ATLAS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// Format of the lazily created color glyph atlas (COLR v0/v1 / SVG / color bitmaps).
pub const COLOR_ATLAS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Default number of lazily created RGBA color atlas pages. 1024x1024 RGBA = 4 MiB.
pub const DEFAULT_COLOR_ATLAS_PAGES: u32 = 1;

/// Default atlas edge length. 1024x1024 R8 = 1 MiB per page.
pub const DEFAULT_ATLAS_SIZE: u32 = 1024;

/// Default number of atlas pages (4 MiB with 1024x1024 pages).
pub const DEFAULT_ATLAS_PAGES: u32 = 4;

/// Maximum number of atlas pages accepted from configuration.
pub const MAX_ATLAS_PAGES: u32 = 8;

/// Default number of empty texels between packed glyphs.
pub const DEFAULT_PADDING: u32 = 1;

/// Font face selected by [`TextAttributes`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontStyle {
    #[default]
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

impl FontStyle {
    /// Resolves the style requested by terminal cell attributes.
    ///
    /// `dim` maps to the bold face, matching the legacy CPU renderer's
    /// `style_of` (`bold || dim`).
    pub fn from_attributes(attributes: TextAttributes) -> Self {
        match (attributes.bold || attributes.dim, attributes.italic) {
            (false, false) => Self::Regular,
            (true, false) => Self::Bold,
            (false, true) => Self::Italic,
            (true, true) => Self::BoldItalic,
        }
    }

    /// Stable index into per-style arrays (no `HashMap` needed in hot paths).
    fn index(self) -> usize {
        match self {
            Self::Regular => 0,
            Self::Bold => 1,
            Self::Italic => 2,
            Self::BoldItalic => 3,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::BoldItalic => "bold-italic",
        }
    }
}

/// All primary style indices, used for constructor-time shaping setup.
const PRIMARY_STYLES: [FontStyle; 4] = [
    FontStyle::Regular,
    FontStyle::Bold,
    FontStyle::Italic,
    FontStyle::BoldItalic,
];

/// Monospace metrics used to lay out one cell at a given pixel size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    pub cell_width: f32,
    pub cell_height: f32,
    /// Distance from the top of the cell to the text baseline.
    pub baseline: f32,
    pub ascent: f32,
    pub descent: f32,
}

/// Atlas construction parameters.
///
/// The default is four 1024x1024 R8 pages = 4 MiB of GPU memory (the previous
/// single-page default was 1 MiB). [`AtlasConfig::new`] keeps `pages = 1` so
/// small explicitly-sized overflow tests still exercise the reset path.
///
/// `ligatures` is **off by default**: the atlas and text renderer then take the
/// exact per-character path they took before shaping existed. Opting in keeps
/// the primary face's font bytes in memory and shapes contiguous ASCII runs;
/// see [`GlyphAtlas::ligatures_enabled`] and [`GlyphAtlas::ensure_glyph_id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasConfig {
    pub width: u32,
    pub height: u32,
    pub padding: u32,
    /// Number of texture-array layers. Clamped to 1..=[`MAX_ATLAS_PAGES`] and
    /// to `device.limits().max_texture_array_layers` when the atlas is created.
    pub pages: u32,
    /// Enable primary-face run shaping/ligatures (default `false`).
    pub ligatures: bool,
    /// Enable color glyphs (COLR v0/v1 + SVG + CBDT/CBLC/sbix color bitmaps, default
    /// `true`). The separate RGBA atlas is created lazily on the first color
    /// glyph, so sessions without color emoji keep the R8-only memory budget.
    pub color_emoji: bool,
    /// Number of lazily created RGBA color atlas pages (default 1, clamped
    /// like `pages` when allocated).
    pub color_pages: u32,
}

impl Default for AtlasConfig {
    fn default() -> Self {
        Self {
            width: DEFAULT_ATLAS_SIZE,
            height: DEFAULT_ATLAS_SIZE,
            padding: DEFAULT_PADDING,
            pages: DEFAULT_ATLAS_PAGES,
            ligatures: false,
            color_emoji: true,
            color_pages: DEFAULT_COLOR_ATLAS_PAGES,
        }
    }
}

impl AtlasConfig {
    /// Small explicitly-sized, single-page atlas (failure-mode tests).
    ///
    /// Use [`Self::with_pages`] to request multiple pages.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            padding: DEFAULT_PADDING,
            pages: 1,
            ligatures: false,
            color_emoji: true,
            color_pages: DEFAULT_COLOR_ATLAS_PAGES,
        }
    }

    /// Sets the requested page count (clamped again at atlas creation).
    pub fn with_pages(mut self, pages: u32) -> Self {
        self.pages = pages;
        self
    }

    /// Opts into primary-face shaping/ligatures. Default is off.
    pub fn with_ligatures(mut self, ligatures: bool) -> Self {
        self.ligatures = ligatures;
        self
    }

    /// Enables or disables color glyphs (COLR v0/v1 / SVG / color bitmaps). Default on.
    pub fn with_color_emoji(mut self, enabled: bool) -> Self {
        self.color_emoji = enabled;
        self
    }

    /// Sets the requested color atlas page count (clamped again at creation).
    pub fn with_color_pages(mut self, pages: u32) -> Self {
        self.color_pages = pages;
        self
    }
}

/// One cached glyph inside the atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlyphSlot {
    /// Texture-array page (layer) that contains this bitmap.
    pub page: u16,
    /// Left edge of the coverage bitmap in atlas texels.
    pub x: u32,
    /// Top edge of the coverage bitmap in atlas texels.
    pub y: u32,
    /// Coverage bitmap width in texels.
    pub w: u32,
    /// Coverage bitmap height in texels.
    pub h: u32,
    /// Whole-pixel horizontal offset from the pen position.
    pub xmin: i32,
    /// Whole-pixel offset from the baseline to the bitmap bottom.
    pub ymin: i32,
    /// Rounded advance width of the face that produced this glyph.
    ///
    /// Wide/fallback glyphs are centered inside their cell span exactly like
    /// the CPU renderer, which needs the advance even when the bitmap is empty.
    /// Unused for color slots.
    pub advance: i32,
    /// True when this slot lives in the separate RGBA color atlas. For color
    /// slots `xmin`/`ymin` are cell-relative offsets (from the cell's left/top
    /// edge), matching the CPU renderer's centered color-glyph geometry.
    pub color: bool,
}

impl GlyphSlot {
    /// Whether this glyph has no drawable coverage (space, or a missing outline).
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// Page-local atlas UV rectangle as `[u0, v0, u1, v1]`.
    ///
    /// The layer comes from [`GlyphSlot::page`]; every page has identical
    /// dimensions, so the same UV mapping is valid for all pages.
    pub fn uv(&self, atlas_width: u32, atlas_height: u32) -> [f32; 4] {
        let aw = atlas_width.max(1) as f32;
        let ah = atlas_height.max(1) as f32;
        [
            self.x as f32 / aw,
            self.y as f32 / ah,
            (self.x + self.w) as f32 / aw,
            (self.y + self.h) as f32 / ah,
        ]
    }
}

/// Result of one atlas lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlyphLookup {
    /// The coverage slot, or `None` for whitespace/zero-size outlines.
    pub slot: Option<GlyphSlot>,
    /// The requested bold/italic face was unavailable and regular was used.
    pub style_fallback: bool,
    /// The primary face had no glyph and a fallback font was used.
    pub glyph_fallback: bool,
    /// No loaded font covers this character; renderers must draw an explicit
    /// fallback marker and count it instead of silently dropping/misplacing it.
    pub missing: bool,
}

/// Cumulative atlas counters. Per-frame deltas are produced by the renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasStats {
    pub lookups: u64,
    pub hits: u64,
    pub misses: u64,
    pub rasterized: u64,
    /// Atlas pages opened so far (0 after a reset, then grows up to capacity).
    pub pages_active: u32,
    /// Configured page capacity, after device-limit clamping.
    pub pages_capacity: u32,
    /// Whole pages recycled because every page was full and at least one was
    /// not pinned by the current frame.
    pub page_evictions: u64,
    /// Number of `queue.write_texture` calls for newly rasterized glyphs.
    pub uploads: u64,
    /// Bytes uploaded by those calls. This is glyph-sized, never full-screen.
    pub uploaded_bytes: u64,
    /// Color glyph lookups that resolved to a color atlas slot.
    pub color_glyphs: u64,
    /// Per-format breakdown of `color_glyphs` (cache hits + misses), so
    /// evidence can distinguish COLRv0/COLRv1/SVG fixture hits from system
    /// CBDT/sbix fallback hits. Their sum equals `color_glyphs`.
    pub color_colr_v0: u64,
    pub color_colr_v1: u64,
    pub color_svg: u64,
    pub color_bitmap: u64,
    /// `queue.write_texture` calls into the separate RGBA color atlas.
    pub color_uploads: u64,
    /// Bytes uploaded into the RGBA color atlas.
    pub color_uploaded_bytes: u64,
    /// Glyphs whose fontdue bitmap was empty (whitespace etc.).
    pub empty_glyphs: u64,
    /// Lookups that requested a style face which was not loaded.
    pub style_fallbacks: u64,
    /// Glyphs rasterized from a fallback font because the primary face lacked
    /// the character (CJK/symbol/emoji outline chain).
    pub glyph_fallbacks: u64,
    /// Fallback font files parsed on demand.
    pub fallback_fonts_loaded: u64,
    /// Characters no loaded font covers. The renderer draws a deterministic
    /// `?` marker and counts them; this is never a silent drop.
    pub missing_glyphs: u64,
    /// Frames/glyphs rejected because the shelf allocator could not fit them.
    /// Includes the overflow that triggered a successful reset+retry.
    pub full_errors: u64,
    /// Times the atlas was cleared because the shelf allocator filled up.
    pub resets: u64,
}

/// Failures while loading a font, creating the atlas, or packing a glyph.
#[derive(Debug)]
pub enum AtlasError {
    /// No usable monospace font was found.
    FontNotFound { tried: Vec<PathBuf> },
    /// A font file could not be read.
    FontIo {
        path: PathBuf,
        source: std::io::Error,
    },
    /// fontdue rejected the file.
    FontParse { path: PathBuf, message: String },
    /// Atlas dimensions are invalid for the device.
    InvalidConfig { width: u32, height: u32, max: u32 },
    /// A single glyph cannot fit even in an empty atlas.
    GlyphTooLarge {
        ch: char,
        style: FontStyle,
        px: u16,
        width: u32,
        height: u32,
        atlas_width: u32,
        atlas_height: u32,
    },
    /// Every atlas page is full and all of them are pinned by the current
    /// frame, so no whole-page eviction is possible.
    Full {
        ch: char,
        style: FontStyle,
        px: u16,
        width: u32,
        height: u32,
        atlas_width: u32,
        atlas_height: u32,
    },
}

impl fmt::Display for AtlasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FontNotFound { tried } => {
                write!(f, "no monospace font found; tried: ")?;
                for (index, path) in tried.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", path.display())?;
                }
                f.write_str(" (set XTERVO_WGPU_FONT=/path/to/font.ttf)")
            }
            Self::FontIo { path, source } => {
                write!(f, "failed to read font {}: {source}", path.display())
            }
            Self::FontParse { path, message } => {
                write!(f, "failed to parse font {}: {message}", path.display())
            }
            Self::InvalidConfig { width, height, max } => write!(
                f,
                "atlas {width}x{height} is invalid (edges must be 1..={max},                  padding must be smaller than both edges)"
            ),
            Self::GlyphTooLarge {
                ch,
                style,
                px,
                width,
                height,
                atlas_width,
                atlas_height,
            } => write!(
                f,
                "glyph {ch:?} ({}, {px}px) rasterizes to {width}x{height}, \
                 larger than the {atlas_width}x{atlas_height} atlas",
                style.label()
            ),
            Self::Full {
                ch,
                style,
                px,
                width,
                height,
                atlas_width,
                atlas_height,
            } => write!(
                f,
                "glyph atlas full: {ch:?} ({}, {px}px, {width}x{height}) \
                 does not fit in {atlas_width}x{atlas_height}; every page is \
                 full and pinned for this frame; increase AtlasConfig.pages \
                 or reduce the number of sizes",
                style.label()
            ),
        }
    }
}

impl std::error::Error for AtlasError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::FontIo { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Reads a font file and parses it with fontdue.
fn load_font_at(path: &Path, collection_index: u32) -> Result<Font, AtlasError> {
    let bytes = std::fs::read(path).map_err(|source| AtlasError::FontIo {
        path: path.to_path_buf(),
        source,
    })?;
    let settings = FontSettings {
        collection_index,
        ..FontSettings::default()
    };
    Font::from_bytes(bytes, settings).map_err(|message| AtlasError::FontParse {
        path: path.to_path_buf(),
        message: message.to_string(),
    })
}

fn load_font(path: &Path) -> Result<Font, AtlasError> {
    load_font_at(path, 0)
}

/// Which face produced a glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaceId {
    Primary(FontStyle),
    Fallback(usize),
}

/// One lazily loaded fallback face.
///
/// `unavailable` only records a file/parse failure, not "does not cover this
/// character": the same font may cover the next one.
struct FallbackFace {
    path: PathBuf,
    collection_index: u32,
    group: u8,
    font: Option<Font>,
    unavailable: bool,
}

impl FallbackFace {
    fn new(path: PathBuf, collection_index: u32, group: u8) -> Self {
        Self {
            path,
            collection_index,
            group,
            font: None,
            unavailable: false,
        }
    }

    /// Cheap coverage probe using `ttf-parser`'s cmap only, so a missing emoji
    /// does not make fontdue parse every 18 MB CJK collection in the chain.
    fn covers(&self, ch: char) -> bool {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return false;
        };
        OwnedFace::from_vec(bytes, self.collection_index)
            .ok()
            .is_some_and(|face| face.as_face_ref().glyph_index(ch).is_some())
    }
}

/// Result of choosing the face for one character.
struct FaceSelection {
    face: FaceId,
    style_fallback: bool,
    glyph_fallback: bool,
    missing: bool,
    fonts_loaded: u64,
}

/// Regular + optional bold/italic faces sharing one atlas, plus the on-demand
/// CJK/symbol/emoji outline fallback chain.
struct FontFaces {
    regular: Font,
    bold: Option<Font>,
    italic: Option<Font>,
    bold_italic: Option<Font>,
    regular_path: PathBuf,
    /// File that produced each primary style, when a real face was loaded.
    /// Shaping needs the same bytes; missing styles fall back to `regular`.
    style_paths: [Option<PathBuf>; 4],
    fallbacks: Vec<FallbackFace>,
}

impl FontFaces {
    fn load_regular(path: &Path) -> Result<Self, AtlasError> {
        let regular = load_font(path)?;
        let bold = try_load_variant(path, FontStyle::Bold);
        let italic = try_load_variant(path, FontStyle::Italic);
        let bold_italic = try_load_variant(path, FontStyle::BoldItalic);
        let mut style_paths = [None, None, None, None];
        style_paths[0] = Some(path.to_path_buf());
        let (bold, bold_path) = split_loaded(bold);
        let (italic, italic_path) = split_loaded(italic);
        let (bold_italic, bold_italic_path) = split_loaded(bold_italic);
        style_paths[FontStyle::Bold.index()] = bold_path;
        style_paths[FontStyle::Italic.index()] = italic_path;
        style_paths[FontStyle::BoldItalic.index()] = bold_italic_path;
        Ok(Self::with_faces(
            regular,
            bold,
            italic,
            bold_italic,
            path.to_path_buf(),
            style_paths,
            true,
        ))
    }

    fn load_explicit(
        regular_path: &Path,
        bold: Option<&Path>,
        italic: Option<&Path>,
        bold_italic: Option<&Path>,
    ) -> Result<Self, AtlasError> {
        let regular = load_font(regular_path)?;
        let load_optional = |path: Option<&Path>| {
            path.filter(|path| path.is_file())
                .and_then(|path| load_font(path).ok().map(|font| (font, path.to_path_buf())))
        };
        let mut style_paths = [None, None, None, None];
        style_paths[0] = Some(regular_path.to_path_buf());
        let (bold, bold_path) = split_loaded(load_optional(bold));
        let (italic, italic_path) = split_loaded(load_optional(italic));
        let (bold_italic, bold_italic_path) = split_loaded(load_optional(bold_italic));
        style_paths[FontStyle::Bold.index()] = bold_path;
        style_paths[FontStyle::Italic.index()] = italic_path;
        style_paths[FontStyle::BoldItalic.index()] = bold_italic_path;
        Ok(Self::with_faces(
            regular,
            bold,
            italic,
            bold_italic,
            regular_path.to_path_buf(),
            style_paths,
            true,
        ))
    }

    fn with_faces(
        regular: Font,
        bold: Option<Font>,
        italic: Option<Font>,
        bold_italic: Option<Font>,
        regular_path: PathBuf,
        style_paths: [Option<PathBuf>; 4],
        with_fallbacks: bool,
    ) -> Self {
        let fallbacks = if with_fallbacks {
            fallback_candidates()
                .into_iter()
                .map(|(path, index, group)| FallbackFace::new(path, index, group))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            regular,
            bold,
            italic,
            bold_italic,
            regular_path,
            style_paths,
            fallbacks,
        }
    }

    fn face(&self, style: FontStyle) -> (&Font, bool) {
        match style {
            FontStyle::Regular => (&self.regular, false),
            FontStyle::Bold => self
                .bold
                .as_ref()
                .map_or((&self.regular, true), |font| (font, false)),
            FontStyle::Italic => self
                .italic
                .as_ref()
                .map_or((&self.regular, true), |font| (font, false)),
            FontStyle::BoldItalic => self
                .bold_italic
                .as_ref()
                .map_or((&self.regular, true), |font| (font, false)),
        }
    }

    fn style_available(&self, style: FontStyle) -> bool {
        match style {
            FontStyle::Regular => true,
            FontStyle::Bold => self.bold.is_some(),
            FontStyle::Italic => self.italic.is_some(),
            FontStyle::BoldItalic => self.bold_italic.is_some(),
        }
    }

    fn path_for_style(&self, style: FontStyle) -> Option<&Path> {
        self.style_paths[style.index()].as_deref()
    }

    /// Face selection for an already-mapped glyph id. Glyph ids are only valid
    /// for a specific face, so this never consults the fallback chain.
    fn select_primary(&self, style: FontStyle) -> FaceSelection {
        let (_, style_fallback) = self.face(style);
        FaceSelection {
            face: FaceId::Primary(style),
            style_fallback,
            glyph_fallback: false,
            missing: false,
            fonts_loaded: 0,
        }
    }

    /// Chooses the primary style face or the first fallback font that covers
    /// `ch`. Fallback fonts are parsed with fontdue only after a cheap cmap
    /// probe says they cover the character.
    fn select(&mut self, ch: char, style: FontStyle) -> FaceSelection {
        let (primary, style_fallback) = self.face(style);
        if primary.has_glyph(ch) {
            return FaceSelection {
                face: FaceId::Primary(style),
                style_fallback,
                glyph_fallback: false,
                missing: false,
                fonts_loaded: 0,
            };
        }

        let mut fonts_loaded = 0;
        // Probe the group that matches the character first. Without this a
        // single snowman can make the first frame parse every CJK collection
        // in the chain (multi-second stall) before reaching DejaVu.
        for group in fallback_group_order(ch) {
            for index in 0..self.fallbacks.len() {
                if self.fallbacks[index].group != group {
                    continue;
                }
                let fallback = &mut self.fallbacks[index];
                if fallback.unavailable {
                    continue;
                }
                if fallback.font.is_none() {
                    if !fallback.covers(ch) {
                        continue;
                    }
                    match load_font_at(&fallback.path, fallback.collection_index) {
                        Ok(font) => {
                            fallback.font = Some(font);
                            fonts_loaded += 1;
                        }
                        Err(_) => {
                            fallback.unavailable = true;
                            continue;
                        }
                    }
                }
                if fallback
                    .font
                    .as_ref()
                    .is_some_and(|font| font.has_glyph(ch))
                {
                    return FaceSelection {
                        face: FaceId::Fallback(index),
                        style_fallback,
                        glyph_fallback: true,
                        missing: false,
                        fonts_loaded,
                    };
                }
            }
        }

        FaceSelection {
            face: FaceId::Primary(style),
            style_fallback,
            glyph_fallback: false,
            missing: true,
            fonts_loaded,
        }
    }

    fn font(&self, face: FaceId) -> &Font {
        match face {
            FaceId::Primary(primary_style) => self.face(primary_style).0,
            FaceId::Fallback(index) => self.fallbacks[index]
                .font
                .as_ref()
                .expect("selected fallback face is loaded"),
        }
    }

    fn fallback_paths(&self) -> Vec<PathBuf> {
        self.fallbacks
            .iter()
            .map(|face| face.path.clone())
            .collect()
    }
}

/// Fallback groups: probe order depends on the missing character's class.
const GROUP_CJK: u8 = 0;
const GROUP_SYMBOL: u8 = 1;
const GROUP_EMOJI: u8 = 2;
const GROUP_ICON: u8 = 3;

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x11FF | 0x2E80..=0xA4CF | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF
        | 0x20000..=0x3FFFF)
}

fn is_emoji_like(ch: char) -> bool {
    // 0x1F1E6..=0x1F1FF (regional indicators) is already inside 0x1F000..=0x1FAFF;
    // 0xFE0F is VS16, which is only meaningful as part of an emoji sequence.
    matches!(ch as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE0F)
}

fn is_private_use(ch: char) -> bool {
    matches!(ch as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

/// Probe order for a missing character: CJK first for CJK, symbol/emoji first
/// for emoji-like code points, icon fonts first for PUA/Nerd Font glyphs.
fn fallback_group_order(ch: char) -> [u8; 4] {
    if is_cjk(ch) {
        [GROUP_CJK, GROUP_SYMBOL, GROUP_EMOJI, GROUP_ICON]
    } else if is_emoji_like(ch) {
        [GROUP_EMOJI, GROUP_SYMBOL, GROUP_ICON, GROUP_CJK]
    } else if is_private_use(ch) {
        [GROUP_ICON, GROUP_SYMBOL, GROUP_EMOJI, GROUP_CJK]
    } else {
        [GROUP_SYMBOL, GROUP_CJK, GROUP_EMOJI, GROUP_ICON]
    }
}

/// Fallback outline fonts shared with the CPU renderer's chain. Paths absent on
/// the host are skipped; the first file that covers a character is parsed.
///
/// `XTERVO_FALLBACK_FONTS` may add `path[:path...]`, with an optional
/// `#face_index` for collections, matching the app's CPU fallback syntax.
/// Extra fonts are treated as icon/symbol faces and probed after the built-ins.
fn fallback_candidates() -> Vec<(PathBuf, u32, u8)> {
    let mut candidates: Vec<(PathBuf, u32, u8)> = [
        (
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            0,
            GROUP_CJK,
        ),
        (
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
            0,
            GROUP_CJK,
        ),
        (
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            7,
            GROUP_CJK,
        ),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 1, GROUP_CJK),
        (
            "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
            0,
            GROUP_SYMBOL,
        ),
        (
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            0,
            GROUP_SYMBOL,
        ),
        (
            "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
            0,
            GROUP_SYMBOL,
        ),
        (
            "/usr/share/fonts/truetype/ancient-scripts/Symbola_hint.ttf",
            0,
            GROUP_EMOJI,
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoEmoji-Regular.ttf",
            0,
            GROUP_EMOJI,
        ),
        (
            "/usr/share/fonts/truetype/nerd-fonts/SymbolsNerdFontMono-Regular.ttf",
            0,
            GROUP_ICON,
        ),
        (
            "/usr/share/fonts/TTF/SymbolsNerdFontMono-Regular.ttf",
            0,
            GROUP_ICON,
        ),
    ]
    .into_iter()
    .map(|(path, index, group)| (PathBuf::from(path), index, group))
    .collect();

    if let Some(value) = std::env::var_os("XTERVO_FALLBACK_FONTS") {
        for entry in value.to_string_lossy().split(':') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let (path, index) = match entry.rsplit_once('#') {
                Some((path, index)) => (path, index.parse().unwrap_or(0)),
                None => (entry, 0),
            };
            candidates.push((PathBuf::from(path), index, GROUP_ICON));
        }
    }
    candidates
}

/// Candidate family suffixes for common system monospace fonts.
fn style_variant_candidates(regular: &Path, style: FontStyle) -> Vec<PathBuf> {
    if style == FontStyle::Regular {
        return vec![regular.to_path_buf()];
    }
    let env_key = match style {
        FontStyle::Bold => "XTERVO_WGPU_FONT_BOLD",
        FontStyle::Italic => "XTERVO_WGPU_FONT_ITALIC",
        FontStyle::BoldItalic => "XTERVO_WGPU_FONT_BOLD_ITALIC",
        FontStyle::Regular => unreachable!(),
    };
    let mut candidates = Vec::new();
    if let Some(value) = std::env::var_os(env_key) {
        candidates.push(PathBuf::from(value));
    }

    let parent = regular.parent().unwrap_or_else(|| Path::new(""));
    let stem = regular
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("font");
    let suffix = match style {
        FontStyle::Bold => "Bold",
        FontStyle::Italic => "Italic",
        FontStyle::BoldItalic => "BoldItalic",
        FontStyle::Regular => unreachable!(),
    };
    let dejavu_suffix = match style {
        FontStyle::Bold => "Bold",
        FontStyle::Italic => "Oblique",
        FontStyle::BoldItalic => "BoldOblique",
        FontStyle::Regular => unreachable!(),
    };

    // The regular file name either already contains "Regular" or is a bare
    // family name (DejaVuSansMono.ttf).
    if let Some(prefix) = stem.strip_suffix("-Regular") {
        candidates.push(parent.join(format!("{prefix}-{suffix}.ttf")));
    }
    if let Some(prefix) = stem.strip_suffix("Regular") {
        candidates.push(parent.join(format!("{prefix}{suffix}.ttf")));
    }
    // Weight-named regular faces ("JetBrainsMono-Medium") do not contain
    // "Regular"; strip the weight so the sibling Bold/Italic files are found.
    for weight in [
        "-ExtraBold",
        "-SemiBold",
        "-ExtraLight",
        "-Medium",
        "-Light",
        "-Thin",
    ] {
        if let Some(prefix) = stem.strip_suffix(weight) {
            candidates.push(parent.join(format!("{prefix}-{suffix}.ttf")));
            candidates.push(parent.join(format!("{prefix}{suffix}.ttf")));
        }
    }
    candidates.push(parent.join(format!("{stem}-{suffix}.ttf")));
    candidates.push(parent.join(format!("{stem}-{dejavu_suffix}.ttf")));

    candidates
}

fn try_load_variant(regular: &Path, style: FontStyle) -> Option<(Font, PathBuf)> {
    for candidate in style_variant_candidates(regular, style) {
        if candidate == regular {
            continue;
        }
        if let Ok(font) = load_font(&candidate) {
            return Some((font, candidate));
        }
    }
    None
}

/// Splits an optional `(font, path)` pair into its parts for struct assembly.
fn split_loaded(loaded: Option<(Font, PathBuf)>) -> (Option<Font>, Option<PathBuf>) {
    match loaded {
        Some((font, path)) => (Some(font), Some(path)),
        None => (None, None),
    }
}

/// Default system font candidates. Assets are preferred when present; the
/// repository does not currently bundle a monospace font.
pub fn default_font_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(value) = std::env::var_os("XTERVO_WGPU_FONT") {
        candidates.push(PathBuf::from(value));
    }
    if let Some(value) = std::env::var_os("XTERVO_FONT_PATH") {
        candidates.push(PathBuf::from(value));
    }
    candidates.extend(
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
            "assets/fonts/DejaVuSansMono.ttf",
            "crates/app/assets/DejaVuSansMono.ttf",
            "/System/Library/Fonts/Menlo.ttc",
        ]
        .into_iter()
        .map(PathBuf::from),
    );
    candidates
}

/// Resolves the font used by the atlas: `XTERVO_WGPU_FONT` / `XTERVO_FONT_PATH`
/// first, then DejaVu/JetBrains/Liberation and repository asset candidates.
pub fn discover_font_path() -> Result<PathBuf, AtlasError> {
    let tried = default_font_candidates();
    for path in &tried {
        if path.is_file() {
            return Ok(path.clone());
        }
    }
    Err(AtlasError::FontNotFound { tried })
}

/// Reads the primary face files when shaping is enabled.
///
/// A style whose file cannot be read gets `None`; [`GlyphAtlas`] then refuses
/// to shape that style rather than shaping with the wrong face's glyph ids.
fn shape_fonts_for(faces: &FontFaces, config: AtlasConfig) -> [Option<Vec<u8>>; 4] {
    let mut bytes = std::array::from_fn(|_| None);
    if !config.ligatures {
        return bytes;
    }
    for style in PRIMARY_STYLES {
        if let Some(path) = faces.path_for_style(style) {
            bytes[style.index()] = std::fs::read(path).ok();
        }
    }
    bytes
}

#[derive(Clone, Copy, Debug)]
struct CachedGlyph {
    slot: Option<GlyphSlot>,
    style_fallback: bool,
    glyph_fallback: bool,
    missing: bool,
}

/// Atlas directory key.
///
/// The character key is the pre-shaping entry point and stays exactly as it
/// was. The glyph-id key is used after shaping: an OpenType ligature is one
/// glyph id, not a character, and must not alias the per-character cache entry
/// for the first character of the ligature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum GlyphKey {
    Char { ch: char, px: u16, style: FontStyle },
    GlyphId { id: u16, px: u16, style: FontStyle },
}

impl GlyphKey {
    fn char(ch: char, px: u16, style: FontStyle) -> Self {
        Self::Char { ch, px, style }
    }

    fn glyph_id(id: u16, px: u16, style: FontStyle) -> Self {
        Self::GlyphId { id, px, style }
    }
}

/// One positioned glyph from a shaped run, in pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShapedGlyph {
    pub id: u16,
    /// Offset from the pen at the start of its cluster.
    pub x: f32,
    /// Advance width in pixels.
    pub advance: f32,
}

/// One cluster emitted by the shaper, with its UTF-8 byte range in the run.
#[derive(Clone, Debug)]
pub(crate) struct ShapedCluster {
    pub source_start: u32,
    pub source_end: u32,
    pub glyphs: Vec<ShapedGlyph>,
}

impl ShapedCluster {
    /// A single-glyph cluster that consumed multiple source characters.
    pub(crate) fn ligature(&self) -> Option<ShapedGlyph> {
        if self.source_end.saturating_sub(self.source_start) < 2 || self.glyphs.len() != 1 {
            return None;
        }
        self.glyphs.first().copied()
    }
}

/// Result of shaping one text run with the primary face.
#[derive(Clone, Debug)]
pub(crate) struct ShapedRun {
    pub clusters: Vec<ShapedCluster>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ShapeCacheKey {
    px: u16,
    style: FontStyle,
    text: String,
}

/// Bounds shaping-cache host memory. Entries are tiny (one row of glyphs), but
/// a terminal can see unbounded distinct rows over its lifetime.
const SHAPE_CACHE_CAPACITY: usize = 512;

/// Uploads one zeroed page to `page` of the coverage texture array.
///
/// The caller supplies the scratch buffer so reset/eviction never allocate a
/// whole-atlas (`pages * page_size`) buffer at once.
fn write_zero_layer(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    zeros: &[u8],
    width: u32,
    height: u32,
    page: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: 0,
                y: 0,
                z: page,
            },
            aspect: wgpu::TextureAspect::All,
        },
        zeros,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

/// Lazily loaded color font source (primary face or fallback color candidate).
///
/// Bytes are retained only when the face actually contains a supported color
/// table (COLR v0/v1 + CPAL, `SVG ` or CBDT/CBLC/sbix); a non-color primary/env font is
/// read once, rejected, and its bytes are dropped.
struct ColorFontSource {
    path: Option<PathBuf>,
    /// Log/evidence label (file path or in-memory source name).
    label: String,
    index: u32,
    bytes: Option<Vec<u8>>,
    formats: Option<color::ColorFontFormats>,
    checked: bool,
    /// Number of glyphs rasterized from this candidate (per source).
    hits: u64,
}

impl ColorFontSource {
    fn from_path(path: PathBuf, index: u32) -> Self {
        let label = path.display().to_string();
        Self {
            path: Some(path),
            label,
            index,
            bytes: None,
            formats: None,
            checked: false,
            hits: 0,
        }
    }

    fn from_retained_bytes(bytes: Vec<u8>, index: u32, label: impl Into<String>) -> Self {
        let formats = color::color_font_formats(&bytes, index);
        Self {
            path: None,
            label: label.into(),
            index,
            bytes: Some(bytes),
            formats,
            checked: true,
            hits: 0,
        }
    }

    fn bytes(&mut self) -> Option<&[u8]> {
        if !self.checked {
            self.checked = true;
            let bytes = self
                .path
                .as_deref()
                .and_then(|path| std::fs::read(path).ok());
            if let Some(bytes) = bytes {
                if let Some(formats) = color::color_font_formats(&bytes, self.index) {
                    self.formats = Some(formats);
                    eprintln!(
                        "[color-font] loaded color_font={} index={} formats={}",
                        self.label,
                        self.index,
                        formats.describe()
                    );
                    self.bytes = Some(bytes);
                } else {
                    eprintln!(
                        "[color-font] skipped non-color candidate={} index={}",
                        self.label, self.index
                    );
                }
            }
        }
        self.bytes.as_deref()
    }

    /// Human-readable `label#index[formats]:hits=N` evidence record.
    fn report(&self) -> Option<String> {
        let formats = self.formats?;
        Some(format!(
            "{}#{}[{}]:hits={}",
            self.label,
            self.index,
            formats.describe(),
            self.hits
        ))
    }
}

/// Color glyph directory key. Color glyphs ignore terminal style/foreground
/// (matching the CPU color-emoji cache) but depend on the grid cell box used
/// to fit/center the bitmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ColorGlyphKey {
    ch: char,
    px: u16,
    span: u8,
    cell_w: u16,
    cell_h: u16,
}

#[derive(Clone, Copy, Debug)]
struct CachedColorGlyph {
    slot: Option<GlyphSlot>,
    format: color::ColorGlyphFormat,
    source_index: usize,
}

/// Separate lazily created RGBA8 color atlas with the same page allocator,
/// whole-page LRU eviction, directory and per-page CPU mirror design as the
/// monochrome atlas.
struct ColorAtlas {
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    allocator: PageAllocator,
    cpu_pages: Vec<Option<Vec<u8>>>,
    directory: GlyphDirectory<ColorGlyphKey, CachedColorGlyph>,
}

impl ColorAtlas {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        padding: u32,
        pages: u32,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("xtervo-wgpu-color-glyph-atlas"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: pages,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_ATLAS_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("xtervo-wgpu-color-glyph-atlas-view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        for page in 0..pages {
            write_zero_color_layer(queue, &texture, width, height, page);
        }
        Self {
            width,
            height,
            texture,
            view,
            allocator: PageAllocator::new(width, height, padding, pages),
            cpu_pages: (0..pages).map(|_| None).collect(),
            directory: GlyphDirectory::new(pages),
        }
    }

    fn gpu_bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * 4 * u64::from(self.allocator.capacity())
    }

    fn reset(&mut self, queue: &wgpu::Queue) {
        let active = self.allocator.active_pages();
        for page in 0..active {
            write_zero_color_layer(queue, &self.texture, self.width, self.height, page);
        }
        self.allocator.reset();
        self.directory.clear();
        self.cpu_pages.fill(None);
    }
}

/// Uploads one zeroed RGBA8 layer. Allocates a page-sized scratch buffer only
/// for this call so reset/eviction never retain a whole-atlas CPU buffer.
fn write_zero_color_layer(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    page: u32,
) {
    let zeros = vec![0u8; (width as usize) * (height as usize) * 4];
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: 0,
                y: 0,
                z: page,
            },
            aspect: wgpu::TextureAspect::All,
        },
        &zeros,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

/// Color fallback candidates matching the CPU renderer: explicit
/// `XTERVO_COLOR_FONT` override first, then `XTERVO_FALLBACK_FONTS` entries,
/// then built-in system Noto color emoji paths. Paths absent on the host or
/// non-color fonts are skipped lazily on the first emoji query (`ColorFontSource`
/// only retains bytes that pass `color_font_formats`).
fn color_fallback_candidates() -> Vec<(PathBuf, u32)> {
    let mut candidates: Vec<(PathBuf, u32)> = Vec::new();
    if let Some(value) = std::env::var_os("XTERVO_COLOR_FONT") {
        let entry = value.to_string_lossy();
        let entry = entry.trim();
        if !entry.is_empty() {
            // Matches the CPU chain: a plain path with face index 0.
            candidates.push((PathBuf::from(entry), 0));
        }
    }
    if let Some(value) = std::env::var_os("XTERVO_FALLBACK_FONTS") {
        for entry in value.to_string_lossy().split(':') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let (path, index) = match entry.rsplit_once('#') {
                Some((path, index)) => (path, index.parse().unwrap_or(0)),
                None => (entry, 0),
            };
            candidates.push((PathBuf::from(path), index));
        }
    }
    for path in [
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/opentype/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/google-noto-emoji/NotoColorEmoji.ttf",
        "/usr/share/fonts/truetype/google-noto-emoji/NotoColorEmoji.ttf",
    ] {
        candidates.push((PathBuf::from(path), 0));
    }
    candidates
}

fn color_sources_for_path(regular: &Path) -> Vec<ColorFontSource> {
    let mut sources = vec![ColorFontSource::from_path(regular.to_path_buf(), 0)];
    for (path, index) in color_fallback_candidates() {
        if path != regular || index != 0 {
            sources.push(ColorFontSource::from_path(path, index));
        }
    }
    sources
}

fn charge_color_format(stats: &mut AtlasStats, format: color::ColorGlyphFormat) {
    match format {
        color::ColorGlyphFormat::ColrV0 => stats.color_colr_v0 += 1,
        color::ColorGlyphFormat::ColrV1 => stats.color_colr_v1 += 1,
        color::ColorGlyphFormat::Svg => stats.color_svg += 1,
        color::ColorGlyphFormat::Bitmap => stats.color_bitmap += 1,
    }
}

/// GPU coverage texture array plus lazy CPU mirrors and the glyph directory.
///
/// The CPU mirrors exist so the validation-only reference compositor can read
/// the exact same coverage bytes the GPU sampled, one mirror per page. They are
/// allocated only when a page receives its first glyph and freed on eviction or
/// reset. The production render path never downloads a framebuffer.
pub struct GlyphAtlas {
    device: wgpu::Device,
    width: u32,
    height: u32,
    padding: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    queue: wgpu::Queue,
    faces: FontFaces,
    /// Lazily created RGBA8 color atlas (COLR v0/v1 / SVG / color bitmaps).
    color_atlas: Option<ColorAtlas>,
    /// 1x1 placeholder RGBA view bound until the first color glyph allocates
    /// the real color atlas. Keeps the text pipeline bind group valid.
    _color_placeholder_texture: wgpu::Texture,
    color_placeholder_view: wgpu::TextureView,
    /// Incremented when the real color atlas view replaces the placeholder so
    /// the text renderer knows to recreate its bind group.
    color_serial: u64,
    color_enabled: bool,
    color_pages_config: u32,
    /// Color font sources tried in order (primary face + env/builtin color
    /// fallback candidates). Loaded lazily and only retained if color-capable.
    color_fonts: Vec<ColorFontSource>,
    /// Negative color lookup cache: a character no color source covers must
    /// not reload/probe the color chain every frame. Does not allocate a color
    /// atlas.
    color_negative: HashSet<ColorGlyphKey>,
    allocator: PageAllocator,
    /// One optional mirror per texture-array page; `None` until first use.
    cpu_pages: Vec<Option<Vec<u8>>>,
    directory: GlyphDirectory<GlyphKey, CachedGlyph>,
    /// Whether primary-face shaping/ligatures are enabled for this atlas.
    ligatures: bool,
    /// Font bytes per primary style, retained only when shaping is enabled.
    /// Missing optional styles are shape-fallback to the regular bytes by
    /// [`Self::shape_font_bytes`].
    shape_fonts: [Option<Vec<u8>>; 4],
    /// HarfBuzz shaping caches per primary style, built lazily from the
    /// retained bytes. `None` means "no real face for this style": shaping
    /// falls back to the regular bytes only when the rasterizer does too.
    shape_data: [Option<ShaperData>; 4],
    /// Shaped runs keyed by `(px, style, text)`; `None` records "not shapeable"
    /// so a complex/unsupported run is not re-shaped every frame.
    shape_cache: HashMap<ShapeCacheKey, Option<ShapedRun>>,
    /// Single zero page reused for layer clears. Never grows with page count.
    zero_page: Vec<u8>,
    stats: AtlasStats,
}

impl fmt::Debug for GlyphAtlas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlyphAtlas")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("padding", &self.padding)
            .field("pages", &self.pages())
            .field("pages_active", &self.pages_active())
            .field("cached_glyphs", &self.cached_glyph_count())
            .field("color_glyphs", &self.color_cached_glyph_count())
            .field("gpu_bytes", &self.gpu_bytes())
            .field("font_path", &self.faces.regular_path)
            .finish_non_exhaustive()
    }
}

impl GlyphAtlas {
    /// Creates an atlas from the discovered system font.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        config: AtlasConfig,
    ) -> Result<Self, AtlasError> {
        let path = discover_font_path()?;
        Self::from_path(device, queue, &path, config)
    }

    /// Creates an atlas from explicit regular/bold/italic/bold-italic files.
    ///
    /// Used by the app integration so the GPU path rasterizes the exact same
    /// font bytes as the CPU renderer. Missing variant files fall back to the
    /// regular face (counted as `style_fallbacks`).
    pub fn from_paths(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        regular: impl AsRef<Path>,
        bold: Option<&Path>,
        italic: Option<&Path>,
        bold_italic: Option<&Path>,
        config: AtlasConfig,
    ) -> Result<Self, AtlasError> {
        let faces = FontFaces::load_explicit(regular.as_ref(), bold, italic, bold_italic)?;
        let shape_fonts = shape_fonts_for(&faces, config);
        let color_fonts = if config.color_emoji {
            color_sources_for_path(regular.as_ref())
        } else {
            Vec::new()
        };
        Self::from_faces(device, queue, faces, shape_fonts, color_fonts, config)
    }

    /// Creates an atlas from an explicit regular font file.
    ///
    /// Bold/italic siblings are auto-discovered. The CJK/symbol/emoji fallback
    /// chain is loaded on demand.
    pub fn from_path(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        path: impl AsRef<Path>,
        config: AtlasConfig,
    ) -> Result<Self, AtlasError> {
        let path = path.as_ref();
        let faces = FontFaces::load_regular(path)?;
        let shape_fonts = shape_fonts_for(&faces, config);
        let color_fonts = if config.color_emoji {
            color_sources_for_path(path)
        } else {
            Vec::new()
        };
        Self::from_faces(device, queue, faces, shape_fonts, color_fonts, config)
    }

    /// Creates an atlas from in-memory font bytes (used by deterministic tests).
    ///
    /// No system fallback chain is attached so tests stay host-independent.
    pub fn from_font_bytes(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bytes: Vec<u8>,
        source: impl AsRef<Path>,
        config: AtlasConfig,
    ) -> Result<Self, AtlasError> {
        let source = source.as_ref();
        // Retain the bytes only for shaping/color; disabled paths stay lean.
        let shape_bytes = config.ligatures.then(|| bytes.clone());
        let color_bytes =
            (config.color_emoji && color::has_color_support(&bytes, 0)).then(|| bytes.clone());
        let regular = Font::from_bytes(bytes, FontSettings::default()).map_err(|message| {
            AtlasError::FontParse {
                path: source.to_path_buf(),
                message: message.to_string(),
            }
        })?;
        let faces = FontFaces::with_faces(
            regular,
            None,
            None,
            None,
            source.to_path_buf(),
            std::array::from_fn(|_| None),
            false,
        );
        let mut shape_fonts = std::array::from_fn(|_| None);
        shape_fonts[FontStyle::Regular.index()] = shape_bytes;
        let color_fonts = color_bytes
            .map(|bytes| {
                vec![ColorFontSource::from_retained_bytes(
                    bytes,
                    0,
                    source.display().to_string(),
                )]
            })
            .unwrap_or_default();
        Self::from_faces(device, queue, faces, shape_fonts, color_fonts, config)
    }

    fn from_faces(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        faces: FontFaces,
        shape_fonts: [Option<Vec<u8>>; 4],
        color_fonts: Vec<ColorFontSource>,
        config: AtlasConfig,
    ) -> Result<Self, AtlasError> {
        let limits = device.limits();
        let max = limits.max_texture_dimension_2d;
        if config.width == 0
            || config.height == 0
            || config.width > max
            || config.height > max
            || config.padding >= config.width
            || config.padding >= config.height
        {
            return Err(AtlasError::InvalidConfig {
                width: config.width,
                height: config.height,
                max,
            });
        }
        let capacity = effective_pages(config.pages, limits.max_texture_array_layers);
        let color_pages_config =
            effective_pages(config.color_pages, limits.max_texture_array_layers);

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("xtervo-wgpu-glyph-atlas"),
            size: wgpu::Extent3d {
                width: config.width,
                height: config.height,
                depth_or_array_layers: capacity,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: ATLAS_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("xtervo-wgpu-glyph-atlas-view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });

        // Create a defined zero-filled atlas. Only glyph rectangles are ever
        // sampled, but zero padding keeps debugging readbacks deterministic.
        // One page-sized scratch buffer is reused for every layer so creation
        // does not allocate `capacity * page_size` CPU bytes at once.
        let zero_page = vec![0u8; (config.width as usize) * (config.height as usize)];
        for page in 0..capacity {
            write_zero_layer(
                queue,
                &texture,
                &zero_page,
                config.width,
                config.height,
                page,
            );
        }

        // Placeholder RGBA view for the color atlas binding until the first
        // color glyph lazily creates the real (larger) color texture array.
        let color_placeholder_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("xtervo-wgpu-color-atlas-placeholder"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_ATLAS_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let color_placeholder_view =
            color_placeholder_texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("xtervo-wgpu-color-atlas-placeholder-view"),
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            });

        Ok(Self {
            device: device.clone(),
            width: config.width,
            height: config.height,
            padding: config.padding,
            texture,
            view,
            queue: queue.clone(),
            faces,
            color_atlas: None,
            _color_placeholder_texture: color_placeholder_texture,
            color_placeholder_view,
            color_serial: 0,
            color_enabled: config.color_emoji,
            color_pages_config,
            color_fonts,
            color_negative: HashSet::new(),
            allocator: PageAllocator::new(config.width, config.height, config.padding, capacity),
            cpu_pages: (0..capacity).map(|_| None).collect(),
            directory: GlyphDirectory::new(capacity),
            ligatures: config.ligatures,
            shape_fonts,
            shape_data: std::array::from_fn(|_| None),
            shape_cache: HashMap::new(),
            zero_page,
            stats: AtlasStats {
                pages_capacity: capacity,
                ..AtlasStats::default()
            },
        })
    }

    /// Atlas width in texels (one page).
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Atlas height in texels (one page).
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Number of texture-array pages (after device-limit clamping).
    pub fn pages(&self) -> u32 {
        self.allocator.capacity()
    }

    /// Pages that contain live glyphs (opened since the last reset).
    pub fn pages_active(&self) -> u32 {
        self.allocator.active_pages()
    }

    /// The GPU texture view bound by the text pipeline.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// The underlying `R8Unorm` monochrome texture array.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// View of the color glyph atlas (the lazy RGBA8 array, or a 1x1
    /// placeholder before the first color glyph).
    pub fn color_view(&self) -> &wgpu::TextureView {
        self.color_atlas
            .as_ref()
            .map_or(&self.color_placeholder_view, |atlas| &atlas.view)
    }

    /// Serial bumped whenever the color view changes (placeholder → real
    /// atlas); the text renderer recreates its bind group when it differs.
    pub fn color_serial(&self) -> u64 {
        self.color_serial
    }

    /// The lazily created `Rgba8Unorm` color texture array, if a color glyph
    /// has been rasterized.
    pub fn color_texture(&self) -> Option<&wgpu::Texture> {
        self.color_atlas.as_ref().map(|atlas| &atlas.texture)
    }

    /// Whether color glyph rendering is enabled by configuration.
    pub fn color_enabled(&self) -> bool {
        self.color_enabled
    }

    /// GPU memory occupied by the monochrome and allocated color atlases.
    ///
    /// The color atlas is lazy, so non-color sessions stay at the R8 budget.
    pub fn gpu_bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * u64::from(self.pages())
            + self.color_gpu_bytes()
    }

    /// GPU memory of the lazily created color atlas (0 until first color glyph).
    pub fn color_gpu_bytes(&self) -> u64 {
        self.color_atlas.as_ref().map_or(0, ColorAtlas::gpu_bytes)
    }

    pub fn color_pages_active(&self) -> u32 {
        self.color_atlas
            .as_ref()
            .map_or(0, |atlas| atlas.allocator.active_pages())
    }

    pub fn color_pages_capacity(&self) -> u32 {
        self.color_atlas
            .as_ref()
            .map_or(0, |atlas| atlas.allocator.capacity())
    }

    pub fn color_cached_glyph_count(&self) -> usize {
        self.color_atlas
            .as_ref()
            .map_or(0, |atlas| atlas.directory.len())
    }

    /// Whole-page LRU evictions performed in the color atlas.
    pub fn color_page_evictions(&self) -> u64 {
        self.color_atlas
            .as_ref()
            .map_or(0, |atlas| atlas.allocator.evictions())
    }

    /// Number of distinct `(glyph, size, style)` entries, including
    /// whitespace/empty outlines.
    pub fn cached_glyph_count(&self) -> usize {
        self.directory.len()
    }

    /// Font file backing the regular face.
    pub fn font_path(&self) -> &Path {
        &self.faces.regular_path
    }

    /// Configured fallback font paths (diagnostics/evidence; not all are
    /// parsed, only faces that cover a missing character are loaded).
    pub fn fallback_font_paths(&self) -> Vec<PathBuf> {
        self.faces.fallback_paths()
    }

    /// Configured color-font candidate list in lookup order (labels include
    /// `#face_index`; loading remains lazy).
    pub fn color_font_candidates(&self) -> Vec<String> {
        self.color_fonts
            .iter()
            .map(|source| format!("{}#{}", source.label, source.index))
            .collect()
    }

    /// Loaded color-font sources with their detected formats and hit counts,
    /// e.g. `path#0[COLRv1]:hits=16,...`. Empty before the first color lookup.
    pub fn color_font_report(&self) -> String {
        self.color_fonts
            .iter()
            .filter_map(ColorFontSource::report)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Whether a real bold/italic face was loaded.
    pub fn style_available(&self, style: FontStyle) -> bool {
        self.faces.style_available(style)
    }

    /// CPU mirror of one coverage page. Validation/reference only.
    ///
    /// `None` means the page has no mirror yet (never used, evicted, or reset).
    pub fn cpu_page(&self, page: u16) -> Option<&[u8]> {
        self.cpu_pages.get(page as usize)?.as_deref()
    }

    /// CPU mirror of page 0. Compatibility accessor for single-page callers.
    ///
    /// Validation/reference code that draws multi-page glyphs must use
    /// [`Self::cpu_page`] with the page carried by the glyph instance.
    pub fn cpu_pixels(&self) -> &[u8] {
        self.cpu_page(0).unwrap_or(&[])
    }

    /// CPU mirror of one RGBA color atlas page (straight-alpha RGBA8).
    pub fn cpu_color_page(&self, page: u16) -> Option<&[u8]> {
        self.color_atlas
            .as_ref()?
            .cpu_pages
            .get(page as usize)?
            .as_deref()
    }

    /// Cumulative counters. Take a snapshot before and after a frame to get
    /// per-frame deltas.
    pub fn stats(&self) -> AtlasStats {
        AtlasStats {
            pages_active: self.allocator.active_pages(),
            pages_capacity: self.allocator.capacity(),
            page_evictions: self.allocator.evictions(),
            ..self.stats
        }
    }

    /// Starts a new pin epoch before building one frame.
    ///
    /// Cache hits and fresh allocations pin the page they reference for the
    /// current epoch; whole-page eviction never recycles a pinned page. The
    /// text renderer calls this once per prepared frame. Callers that use
    /// [`Self::ensure`] directly must do the same before each frame, otherwise
    /// pins accumulate and the atlas can only fall back to [`Self::reset`].
    pub fn begin_frame(&mut self) {
        self.allocator.begin_frame();
        if let Some(atlas) = self.color_atlas.as_mut() {
            atlas.allocator.begin_frame();
        }
    }

    /// Monospace cell metrics for a pixel size, derived from the regular face.
    pub fn metrics(&self, px: u16) -> FontMetrics {
        let px_f = f32::from(px.max(1));
        let advance = self.faces.regular.metrics('M', px_f).advance_width;
        let line = self.faces.regular.horizontal_line_metrics(px_f);
        let (ascent, descent, new_line_size) = line.map_or((px_f * 0.8, -px_f * 0.2, px_f), |m| {
            (m.ascent, m.descent, m.new_line_size)
        });
        FontMetrics {
            cell_width: advance.round().max(1.0),
            // +2 leaves one pixel above the ascent and below the descent.
            cell_height: new_line_size.round().max(1.0) + 2.0,
            baseline: ascent.round() + 1.0,
            ascent,
            descent,
        }
    }

    /// Drops every cached glyph and clears all opened pages.
    ///
    /// This is the last-resort path: whole-page LRU eviction handles normal
    /// long-lived growth, but a frame whose visible glyph set is larger than
    /// all pages (or pins every page) cannot be made to fit. Re-rasterizing only
    /// the glyphs visible in the next frame is much cheaper than failing the
    /// frame forever.
    ///
    /// Clears one page-sized layer at a time with a single reusable zero buffer;
    /// it never allocates `pages * page_size` CPU bytes.
    pub fn reset(&mut self) {
        let active = self.allocator.active_pages();
        for page in 0..active {
            write_zero_layer(
                &self.queue,
                &self.texture,
                &self.zero_page,
                self.width,
                self.height,
                page,
            );
        }
        self.allocator.reset();
        self.directory.clear();
        self.cpu_pages.fill(None);
        if let Some(atlas) = self.color_atlas.as_mut() {
            atlas.reset(&self.queue);
        }
        self.stats.resets += 1;
    }

    /// Returns an atlas slot for `ch` at `px`, rasterizing and uploading on a
    /// miss. Empty glyphs (space) are cached as `None`.
    ///
    /// On [`AtlasError::Full`]/[`AtlasError::GlyphTooLarge`] the cache and
    /// counter state reflect real work, but no render pass is submitted by the
    /// caller, so the target texture is left untouched.
    pub fn ensure(
        &mut self,
        ch: char,
        px: u16,
        style: FontStyle,
    ) -> Result<GlyphLookup, AtlasError> {
        let px = px.max(1);
        let key = GlyphKey::char(ch, px, style);
        self.ensure_key(
            key,
            ch,
            px,
            style,
            |faces| faces.select(ch, style),
            |font, px| font.rasterize(ch, px),
        )
    }

    /// Returns an atlas slot for an already-shaped glyph id in the primary face.
    ///
    /// Glyph ids are face-specific, so this never consults the fallback chain.
    /// The id is validated against the font's glyph count before rasterizing
    /// (fontdue indexes its glyph vector directly); an invalid/zero id caches
    /// an empty slot instead of panicking.
    pub fn ensure_glyph_id(
        &mut self,
        glyph_id: u16,
        px: u16,
        style: FontStyle,
    ) -> Result<GlyphLookup, AtlasError> {
        let px = px.max(1);
        let key = GlyphKey::glyph_id(glyph_id, px, style);
        self.ensure_key(
            key,
            '\u{fffd}',
            px,
            style,
            |faces| faces.select_primary(style),
            |font, px| {
                if glyph_id == 0 || glyph_id >= font.glyph_count() {
                    (Metrics::default(), Vec::new())
                } else {
                    font.rasterize_indexed(glyph_id, px)
                }
            },
        )
    }

    /// Whether primary-face run shaping/ligatures are enabled.
    pub fn ligatures_enabled(&self) -> bool {
        self.ligatures
    }

    /// Whether the primary style face (not the fallback chain) has a glyph for
    /// `ch`. Shaping only accepts runs the primary face fully covers.
    pub fn primary_covers(&self, ch: char, style: FontStyle) -> bool {
        self.faces.face(style).0.has_glyph(ch)
    }

    /// Nominal (cmap) glyph id of `ch` in the primary style face.
    ///
    /// Used to tell whether shaping substituted a cell's glyph. A font without
    /// substitutions returns the same id for every cell, so the renderer keeps
    /// the byte-identical per-character path even with shaping enabled.
    pub fn primary_glyph_id(&self, ch: char, style: FontStyle) -> u16 {
        self.faces.face(style).0.lookup_glyph_index(ch)
    }

    /// Shapes one primary-face run and returns its clusters.
    ///
    /// Returns `None` when shaping is disabled, the face bytes are unavailable,
    /// the text produces an invalid glyph id, or a non-finite position. Results
    /// (including `None`) are cached per `(px, style, text)` so repeated rows do
    /// not re-run the shaper.
    pub(crate) fn shape_run(&mut self, text: &str, px: u16, style: FontStyle) -> Option<ShapedRun> {
        if !self.ligatures || text.len() < 2 {
            return None;
        }
        let px = px.max(1);
        let key = ShapeCacheKey {
            px,
            style,
            text: text.to_owned(),
        };
        if let Some(cached) = self.shape_cache.get(&key) {
            return cached.clone();
        }

        let shaped = self.shape_run_uncached(text, px, style);
        if self.shape_cache.len() >= SHAPE_CACHE_CAPACITY {
            self.shape_cache.clear();
        }
        self.shape_cache.insert(key, shaped.clone());
        shaped
    }

    fn shape_run_uncached(&mut self, text: &str, px: u16, style: FontStyle) -> Option<ShapedRun> {
        let glyph_count = self.faces.face(style).0.glyph_count();
        // A style with a real face but no retained bytes must not shape with
        // the regular face's glyph ids. Missing optional faces use regular
        // bytes, matching the rasterizer's style fallback.
        let font_index = if self.shape_fonts[style.index()].is_some() {
            style.index()
        } else if self.faces.style_available(style) {
            return None;
        } else {
            FontStyle::Regular.index()
        };
        let bytes = self.shape_fonts[font_index].as_deref()?;
        let font = FontRef::from_index(bytes, 0).ok()?;
        // HarfBuzz shapes in font units; scale to pixels with 6 fractional
        // bits, matching conventional `font_size * 64` shaping.
        let scale = i32::from(px.max(1)) * 64;
        let features = [
            Feature::new(Tag::new(b"liga"), 1, ..),
            Feature::new(Tag::new(b"clig"), 1, ..),
            Feature::new(Tag::new(b"calt"), 1, ..),
        ];
        let data = self.shape_data[font_index].get_or_insert_with(|| ShaperData::new(&font));
        let shaper = data.shaper(&font).build();
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.set_direction(Direction::LeftToRight);
        buffer.set_script(script::LATIN);
        let shaped = shaper.shape(
            buffer,
            ShapeOptions::new().scale(Some(scale)).features(&features),
        );
        let infos = shaped.glyph_infos();
        let positions = shaped.glyph_positions();
        if infos.len() != positions.len() {
            return None;
        }
        let mut clusters = Vec::new();
        let mut index = 0usize;
        while index < infos.len() {
            let start = infos[index].cluster;
            // HarfBuzz emits one cluster value per source cluster; glyphs of a
            // ligature/expansion share it, and the next different value is the
            // end of the source range.
            let mut next = index + 1;
            while next < infos.len() && infos[next].cluster == start {
                next += 1;
            }
            let stop = if next < infos.len() {
                infos[next].cluster
            } else {
                text.len() as u32
            };
            if stop <= start || stop as usize > text.len() {
                return None;
            }
            let mut glyphs = Vec::with_capacity(next - index);
            for glyph_index in index..next {
                let id = u16::try_from(infos[glyph_index].glyph_id).ok()?;
                if id == 0 || id >= glyph_count {
                    return None;
                }
                let position = &positions[glyph_index];
                let x = position.x_offset as f32 / 64.0;
                let advance = position.x_advance as f32 / 64.0;
                if !(x.is_finite() && advance.is_finite()) {
                    return None;
                }
                glyphs.push(ShapedGlyph { id, x, advance });
            }
            clusters.push(ShapedCluster {
                source_start: start,
                source_end: stop,
                glyphs,
            });
            index = next;
        }
        Some(ShapedRun { clusters })
    }

    /// Returns a color glyph slot for `ch` when color glyphs are enabled and
    /// a color-capable font covers it, rasterizing into the lazy RGBA atlas on
    /// a miss. Returns `None` when the caller should fall back to the normal
    /// monochrome/placeholder path.
    ///
    /// `span`, `cell_w` and `cell_h` are the grid cell box used to fit and
    /// center the color image; they match the CPU renderer's color-emoji
    /// layout. A `Full`/`TooLarge` color atlas never fails the frame: it falls
    /// back to monochrome for this glyph.
    pub fn ensure_color(
        &mut self,
        ch: char,
        px: u16,
        span: u8,
        cell_w: u32,
        cell_h: u32,
    ) -> Option<GlyphSlot> {
        if !self.color_enabled || ch == '\0' || cell_w == 0 || cell_h == 0 {
            return None;
        }
        let px = px.max(1);
        let span = span.max(1);
        let key = ColorGlyphKey {
            ch,
            px,
            span,
            cell_w: cell_w.min(u16::MAX as u32) as u16,
            cell_h: cell_h.min(u16::MAX as u32) as u16,
        };
        if let Some(atlas) = self.color_atlas.as_mut() {
            if let Some(cached) = atlas.directory.get(&key) {
                let slot = cached.slot;
                let format = cached.format;
                let source_index = cached.source_index;
                if let Some(slot) = slot {
                    atlas.allocator.pin(slot.page);
                    if let Some(source) = self.color_fonts.get_mut(source_index) {
                        source.hits += 1;
                    }
                    self.stats.color_glyphs += 1;
                    charge_color_format(&mut self.stats, format);
                }
                return slot;
            }
        }
        if self.color_negative.contains(&key) {
            return None;
        }

        let mut selected: Option<(color::ColorGlyphImage, color::ColorGlyphFormat, usize)> = None;
        for (source_index, source) in self.color_fonts.iter_mut().enumerate() {
            let index = source.index;
            let outcome = {
                let Some(bytes) = source.bytes() else {
                    continue;
                };
                color::rasterize_color_glyph_with_format(bytes, index, ch, span, cell_w, cell_h)
            };
            if let Some((found, format)) = outcome {
                source.hits += 1;
                if source.hits == 1 {
                    eprintln!(
                        "[color-font] selected color_font={} index={} format={} first_glyph=U+{:04X}",
                        source.label,
                        source.index,
                        format.log_name(),
                        ch as u32
                    );
                }
                selected = Some((found, format, source_index));
                break;
            }
        }
        let Some((image, format, source_index)) = selected else {
            if self.color_negative.len() >= 4096 {
                self.color_negative.clear();
            }
            self.color_negative.insert(key);
            return None;
        };
        let w = u32::from(image.width);
        let h = u32::from(image.height);
        if w == 0
            || h == 0
            || image.rgba.len() != (w as usize) * (h as usize) * 4
            || w > self.width
            || h > self.height
        {
            self.stats.full_errors += 1;
            if self.color_negative.len() >= 4096 {
                self.color_negative.clear();
            }
            self.color_negative.insert(key);
            return None;
        }
        if self.color_atlas.is_none() {
            let atlas = ColorAtlas::new(
                &self.device,
                &self.queue,
                self.width,
                self.height,
                self.padding,
                self.color_pages_config,
            );
            self.color_atlas = Some(atlas);
            self.color_serial = self.color_serial.wrapping_add(1);
        }
        let queue = self.queue.clone();
        let atlas = self
            .color_atlas
            .as_mut()
            .expect("color atlas created above");
        let allocation = match atlas.allocator.allocate(w, h) {
            Ok(allocation) => allocation,
            Err(AllocError::Full) => {
                // Every color page is pinned by this frame: fall back to the
                // monochrome path instead of invalidating earlier color quads.
                self.stats.full_errors += 1;
                return None;
            }
            Err(AllocError::TooLarge) => {
                self.stats.full_errors += 1;
                if self.color_negative.len() >= 4096 {
                    self.color_negative.clear();
                }
                self.color_negative.insert(key);
                return None;
            }
        };
        let page = allocation.page;
        if allocation.evicted {
            atlas.directory.remove_page(page);
            atlas.cpu_pages[page as usize] = None;
            write_zero_color_layer(
                &queue,
                &atlas.texture,
                self.width,
                self.height,
                u32::from(page),
            );
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &atlas.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: allocation.x,
                    y: allocation.y,
                    z: u32::from(page),
                },
                aspect: wgpu::TextureAspect::All,
            },
            &image.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let page_width = self.width as usize;
        let mirror = atlas.cpu_pages[page as usize]
            .get_or_insert_with(|| vec![0u8; page_width * self.height as usize * 4]);
        for row in 0..h as usize {
            let src = &image.rgba[row * w as usize * 4..(row + 1) * w as usize * 4];
            let dst = ((allocation.y as usize + row) * page_width + allocation.x as usize) * 4;
            mirror[dst..dst + w as usize * 4].copy_from_slice(src);
        }
        let slot = GlyphSlot {
            page,
            x: allocation.x,
            y: allocation.y,
            w,
            h,
            xmin: i32::from(image.x_off),
            ymin: i32::from(image.y_off),
            advance: 0,
            color: true,
        };
        atlas.directory.insert(
            key,
            Some(page),
            CachedColorGlyph {
                slot: Some(slot),
                format,
                source_index,
            },
        );
        self.stats.color_glyphs += 1;
        charge_color_format(&mut self.stats, format);
        self.stats.color_uploads += 1;
        self.stats.color_uploaded_bytes += u64::from(w) * u64::from(h) * 4;
        Some(slot)
    }

    /// Shared lookup/rasterize/upload path for character and glyph-id keys.
    fn ensure_key<S, F>(
        &mut self,
        key: GlyphKey,
        ch: char,
        px: u16,
        style: FontStyle,
        select: S,
        rasterize: F,
    ) -> Result<GlyphLookup, AtlasError>
    where
        S: FnOnce(&mut FontFaces) -> FaceSelection,
        F: FnOnce(&Font, f32) -> (Metrics, Vec<u8>),
    {
        self.stats.lookups += 1;
        if let Some(&cached) = self.directory.get(&key) {
            self.stats.hits += 1;
            if cached.style_fallback {
                self.stats.style_fallbacks += 1;
            }
            if cached.glyph_fallback {
                self.stats.glyph_fallbacks += 1;
            }
            if cached.missing {
                self.stats.missing_glyphs += 1;
            }
            // The glyph is about to be drawn this frame: keep its page from
            // being recycled while the frame is being built.
            if let Some(slot) = cached.slot {
                self.allocator.pin(slot.page);
            }
            return Ok(GlyphLookup {
                slot: cached.slot,
                style_fallback: cached.style_fallback,
                glyph_fallback: cached.glyph_fallback,
                missing: cached.missing,
            });
        }

        self.stats.misses += 1;
        let selection = select(&mut self.faces);
        if selection.style_fallback {
            self.stats.style_fallbacks += 1;
        }
        self.stats.fallback_fonts_loaded += selection.fonts_loaded;
        if selection.glyph_fallback {
            self.stats.glyph_fallbacks += 1;
        }

        // A character no face covers must never be rasterized from the wrong
        // font (fontdue would produce .notdef / tofu). Report it so the text
        // layer can draw an explicit '?' marker and count it.
        if selection.missing {
            self.stats.missing_glyphs += 1;
            self.directory.insert(
                key,
                None,
                CachedGlyph {
                    slot: None,
                    style_fallback: selection.style_fallback,
                    glyph_fallback: false,
                    missing: true,
                },
            );
            return Ok(GlyphLookup {
                slot: None,
                style_fallback: selection.style_fallback,
                glyph_fallback: false,
                missing: true,
            });
        }

        let font = self.faces.font(selection.face);
        let (metrics, bitmap) = rasterize(font, f32::from(px));
        self.stats.rasterized += 1;

        if metrics.width == 0 || metrics.height == 0 {
            self.stats.empty_glyphs += 1;
            self.directory.insert(
                key,
                None,
                CachedGlyph {
                    slot: None,
                    style_fallback: selection.style_fallback,
                    glyph_fallback: selection.glyph_fallback,
                    missing: false,
                },
            );
            return Ok(GlyphLookup {
                slot: None,
                style_fallback: selection.style_fallback,
                glyph_fallback: selection.glyph_fallback,
                missing: false,
            });
        }

        let w = metrics.width as u32;
        let h = metrics.height as u32;
        let allocation = match self.allocator.allocate(w, h) {
            Ok(allocation) => allocation,
            Err(AllocError::TooLarge) => {
                self.stats.full_errors += 1;
                return Err(AtlasError::GlyphTooLarge {
                    ch,
                    style,
                    px,
                    width: w,
                    height: h,
                    atlas_width: self.width,
                    atlas_height: self.height,
                });
            }
            Err(AllocError::Full) => {
                self.stats.full_errors += 1;
                return Err(AtlasError::Full {
                    ch,
                    style,
                    px,
                    width: w,
                    height: h,
                    atlas_width: self.width,
                    atlas_height: self.height,
                });
            }
        };
        let page = allocation.page;

        // Whole-page LRU eviction: every cached glyph on the recycled layer is
        // gone, so drop its directory entries and CPU mirror before the layer is
        // zeroed. Only this one page is cleared (never the whole atlas).
        if allocation.evicted {
            let removed = self.directory.remove_page(page);
            debug_assert!(
                !removed.is_empty(),
                "evicted atlas page {page} had no directory entries"
            );
            self.cpu_pages[page as usize] = None;
            write_zero_layer(
                &self.queue,
                &self.texture,
                &self.zero_page,
                self.width,
                self.height,
                u32::from(page),
            );
        }

        // Upload only the glyph rectangle; never the atlas or a framebuffer.
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: allocation.x,
                    y: allocation.y,
                    z: u32::from(page),
                },
                aspect: wgpu::TextureAspect::All,
            },
            &bitmap,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.stats.uploads += 1;
        self.stats.uploaded_bytes += u64::from(w) * u64::from(h);

        // CPU mirror for the reference compositor. Mirrors are per page and
        // allocated lazily: a page only costs host memory once it has a glyph.
        let page_width = self.width as usize;
        let page_height = self.height as usize;
        let mirror = self.cpu_pages[page as usize]
            .get_or_insert_with(|| vec![0u8; page_width * page_height]);
        for row in 0..h as usize {
            let src = &bitmap[row * w as usize..(row + 1) * w as usize];
            let dst = (allocation.y as usize + row) * page_width + allocation.x as usize;
            mirror[dst..dst + w as usize].copy_from_slice(src);
        }

        let slot = GlyphSlot {
            page,
            x: allocation.x,
            y: allocation.y,
            w,
            h,
            xmin: metrics.xmin,
            ymin: metrics.ymin,
            advance: metrics.advance_width.round() as i32,
            color: false,
        };
        self.directory.insert(
            key,
            Some(page),
            CachedGlyph {
                slot: Some(slot),
                style_fallback: selection.style_fallback,
                glyph_fallback: selection.glyph_fallback,
                missing: false,
            },
        );
        Ok(GlyphLookup {
            slot: Some(slot),
            style_fallback: selection.style_fallback,
            glyph_fallback: selection.glyph_fallback,
            missing: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_is_part_of_the_public_contract() {
        let config = AtlasConfig::default();
        assert_eq!(config.width, DEFAULT_ATLAS_SIZE);
        assert_eq!(config.padding, DEFAULT_PADDING);
        assert_eq!(config.pages, DEFAULT_ATLAS_PAGES);
        assert!(!config.ligatures, "shaping/ligatures must stay opt-in");
        assert!(config.with_ligatures(true).ligatures);
        assert!(config.color_emoji, "color glyphs default on");
        assert_eq!(config.color_pages, DEFAULT_COLOR_ATLAS_PAGES);
        assert!(!config.with_color_emoji(false).color_emoji);
        assert_eq!(ATLAS_FORMAT, wgpu::TextureFormat::R8Unorm);
        assert_eq!(COLOR_ATLAS_FORMAT, wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(config.width as u64 * config.height as u64, 1024 * 1024);
        // Default GPU memory grew from 1 MiB to 4 MiB on purpose; document the
        // contract in a test so an accidental default change is caught.
        assert_eq!(
            config.width as u64 * config.height as u64 * u64::from(config.pages),
            4 * 1024 * 1024
        );
    }

    #[test]
    fn explicitly_sized_atlas_defaults_to_one_page() {
        let config = AtlasConfig::new(64, 64);
        assert_eq!(config.pages, 1, "overflow tests rely on a single page");
        assert_eq!(config.with_pages(3).pages, 3);
    }

    #[test]
    fn style_resolution_covers_all_attribute_combinations() {
        assert_eq!(
            FontStyle::from_attributes(TextAttributes::default()),
            FontStyle::Regular
        );
        assert_eq!(
            FontStyle::from_attributes(TextAttributes {
                bold: true,
                ..TextAttributes::default()
            }),
            FontStyle::Bold
        );
        assert_eq!(
            FontStyle::from_attributes(TextAttributes {
                italic: true,
                ..TextAttributes::default()
            }),
            FontStyle::Italic
        );
        assert_eq!(
            FontStyle::from_attributes(TextAttributes {
                bold: true,
                italic: true,
                ..TextAttributes::default()
            }),
            FontStyle::BoldItalic
        );
        // Faint/dim maps to the bold face, matching the CPU renderer.
        assert_eq!(
            FontStyle::from_attributes(TextAttributes {
                dim: true,
                ..TextAttributes::default()
            }),
            FontStyle::Bold
        );
        assert_eq!(
            FontStyle::from_attributes(TextAttributes {
                dim: true,
                italic: true,
                ..TextAttributes::default()
            }),
            FontStyle::BoldItalic
        );
    }
}
