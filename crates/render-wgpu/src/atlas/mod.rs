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

use std::fmt;
use std::path::{Path, PathBuf};

use fontdue::{Font, FontSettings};
use owned_ttf_parser::{AsFaceRef, OwnedFace};

use xtervo_scene::TextAttributes;

mod pages;

use pages::{effective_pages, AllocError, GlyphDirectory, PageAllocator};

/// Format of the glyph coverage atlas.
pub const ATLAS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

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

    fn label(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::BoldItalic => "bold-italic",
        }
    }
}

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasConfig {
    pub width: u32,
    pub height: u32,
    pub padding: u32,
    /// Number of texture-array layers. Clamped to 1..=[`MAX_ATLAS_PAGES`] and
    /// to `device.limits().max_texture_array_layers` when the atlas is created.
    pub pages: u32,
}

impl Default for AtlasConfig {
    fn default() -> Self {
        Self {
            width: DEFAULT_ATLAS_SIZE,
            height: DEFAULT_ATLAS_SIZE,
            padding: DEFAULT_PADDING,
            pages: DEFAULT_ATLAS_PAGES,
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
        }
    }

    /// Sets the requested page count (clamped again at atlas creation).
    pub fn with_pages(mut self, pages: u32) -> Self {
        self.pages = pages;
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
    pub advance: i32,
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
    fallbacks: Vec<FallbackFace>,
}

impl FontFaces {
    fn load_regular(path: &Path) -> Result<Self, AtlasError> {
        let regular = load_font(path)?;
        let bold = try_load_variant(path, FontStyle::Bold);
        let italic = try_load_variant(path, FontStyle::Italic);
        let bold_italic = try_load_variant(path, FontStyle::BoldItalic);
        Ok(Self::with_faces(
            regular,
            bold,
            italic,
            bold_italic,
            path.to_path_buf(),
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
                .and_then(|path| load_font(path).ok())
        };
        Ok(Self::with_faces(
            regular,
            load_optional(bold),
            load_optional(italic),
            load_optional(bold_italic),
            regular_path.to_path_buf(),
            true,
        ))
    }

    fn with_faces(
        regular: Font,
        bold: Option<Font>,
        italic: Option<Font>,
        bold_italic: Option<Font>,
        regular_path: PathBuf,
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

fn try_load_variant(regular: &Path, style: FontStyle) -> Option<Font> {
    for candidate in style_variant_candidates(regular, style) {
        if candidate == regular {
            continue;
        }
        if let Ok(font) = load_font(&candidate) {
            return Some(font);
        }
    }
    None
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

#[derive(Clone, Copy, Debug)]
struct CachedGlyph {
    slot: Option<GlyphSlot>,
    style_fallback: bool,
    glyph_fallback: bool,
    missing: bool,
}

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

/// GPU coverage texture array plus lazy CPU mirrors and the glyph directory.
///
/// The CPU mirrors exist so the validation-only reference compositor can read
/// the exact same coverage bytes the GPU sampled, one mirror per page. They are
/// allocated only when a page receives its first glyph and freed on eviction or
/// reset. The production render path never downloads a framebuffer.
pub struct GlyphAtlas {
    width: u32,
    height: u32,
    padding: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    queue: wgpu::Queue,
    faces: FontFaces,
    allocator: PageAllocator,
    /// One optional mirror per texture-array page; `None` until first use.
    cpu_pages: Vec<Option<Vec<u8>>>,
    directory: GlyphDirectory<(char, u16, FontStyle), CachedGlyph>,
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
        Self::from_faces(device, queue, faces, config)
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
        Self::from_faces(device, queue, faces, config)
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
        let regular = Font::from_bytes(bytes, FontSettings::default()).map_err(|message| {
            AtlasError::FontParse {
                path: source.to_path_buf(),
                message: message.to_string(),
            }
        })?;
        let faces = FontFaces::with_faces(regular, None, None, None, source.to_path_buf(), false);
        Self::from_faces(device, queue, faces, config)
    }

    fn from_faces(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        faces: FontFaces,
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

        Ok(Self {
            width: config.width,
            height: config.height,
            padding: config.padding,
            texture,
            view,
            queue: queue.clone(),
            faces,
            allocator: PageAllocator::new(config.width, config.height, config.padding, capacity),
            cpu_pages: (0..capacity).map(|_| None).collect(),
            directory: GlyphDirectory::new(capacity),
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

    /// The underlying `R8Unorm` texture array.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// GPU memory occupied by the coverage texture array, in bytes.
    ///
    /// This is `pages * width * height` (the capacity), not only the pages that
    /// already contain glyphs.
    pub fn gpu_bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * u64::from(self.pages())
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
        self.stats.lookups += 1;
        let key = (ch, px, style);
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
        let selection = self.faces.select(ch, style);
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
        let (metrics, bitmap) = font.rasterize(ch, f32::from(px));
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
        assert_eq!(ATLAS_FORMAT, wgpu::TextureFormat::R8Unorm);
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
