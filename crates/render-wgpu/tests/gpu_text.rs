//! End-to-end validation for the WGPU text/glyph atlas prototype.
//!
//! These tests need a working headless wgpu adapter (Vulkan/GLES, hardware or
//! lavapipe) and a system monospace font. On this development machine the
//! adapter is llvmpipe/lavapipe under Xvfb-free headless Vulkan; the selected
//! adapter is printed by every test run.
//!
//! Artifacts (GPU, CPU reference, diff, scroll frames) are written as PPM to
//! `$XTERVO_WGPU_TEXT_OUT` or `target/wgpu-text-atlas/`.

use std::path::PathBuf;
use std::sync::OnceLock;

use xtervo_render_wgpu::{
    compare_rgba, diff_rgba, discover_font_path, rasterize_reference, read_target_rgba8,
    request_headless_gpu, write_ppm, AtlasConfig, AtlasError, FontStyle, GlyphAtlas,
    GpuImageRenderer, GpuTextRenderer, HeadlessGpu, TextLayout, TextRenderError, TextSection,
    TextTarget,
};
use xtervo_scene::{
    BackgroundInstance, CursorState, DamageRect, DamageRegion, DrawItem, PhysicalSize, Scene,
    SceneLayer, TextAttributes, TextBatch, TextCell, Viewport, BACKGROUND_LAYER_Z, TEXT_LAYER_Z,
};

const CLEAR: [u8; 4] = [16, 18, 24, 255];

struct Fixture {
    gpu: &'static HeadlessGpu,
    renderer: GpuTextRenderer,
    target: TextTarget,
}

/// One process-wide device avoids repeatedly creating/destroying lavapipe
/// devices (which is both slow and has been a source of teardown crashes).
fn test_gpu() -> &'static HeadlessGpu {
    static GPU: OnceLock<HeadlessGpu> = OnceLock::new();
    GPU.get_or_init(|| {
        let gpu = request_headless_gpu().unwrap_or_else(|error| {
            panic!("headless wgpu adapter required for the glyph-atlas tests: {error}")
        });
        eprintln!(
            "adapter: {} backend={:?} device_type={:?} driver={}",
            gpu.info.name, gpu.info.backend, gpu.info.device_type, gpu.info.driver
        );
        gpu
    })
}

fn fixture(width: u32, height: u32) -> Fixture {
    fixture_with_atlas(width, height, AtlasConfig::default())
}

/// Fixture with **no** system fallback chain: used by tests that need a
/// guaranteed-missing glyph, independent of which CJK/emoji fonts are installed.
fn fixture_without_fallbacks(width: u32, height: u32) -> Fixture {
    let gpu = test_gpu();
    let font = discover_font_path().expect("system font");
    let bytes = std::fs::read(&font).expect("read system font");
    let renderer = GpuTextRenderer::with_font_bytes(
        gpu.device.clone(),
        gpu.queue.clone(),
        bytes,
        &font,
        AtlasConfig::default(),
    )
    .expect("create no-fallback atlas renderer");
    let target =
        TextTarget::new(&gpu.device, PhysicalSize { width, height }).expect("create text target");
    Fixture {
        gpu,
        renderer,
        target,
    }
}

fn fixture_with_atlas(width: u32, height: u32, atlas_config: AtlasConfig) -> Fixture {
    let gpu = test_gpu();
    let font = discover_font_path().unwrap_or_else(|error| {
        panic!("monospace font required for the glyph-atlas tests: {error}")
    });
    eprintln!("font: {}", font.display());
    let renderer =
        GpuTextRenderer::with_font_path(gpu.device.clone(), gpu.queue.clone(), font, atlas_config)
            .expect("create atlas renderer");
    let target =
        TextTarget::new(&gpu.device, PhysicalSize { width, height }).expect("create text target");
    Fixture {
        gpu,
        renderer,
        target,
    }
}

/// First existing explicit font path from `candidates`.
fn explicit_font(candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

fn fixture_with_font(
    width: u32,
    height: u32,
    font: &std::path::Path,
    config: AtlasConfig,
) -> Fixture {
    let gpu = test_gpu();
    let renderer =
        GpuTextRenderer::with_font_path(gpu.device.clone(), gpu.queue.clone(), font, config)
            .expect("create explicit-font atlas renderer");
    let target =
        TextTarget::new(&gpu.device, PhysicalSize { width, height }).expect("create text target");
    Fixture {
        gpu,
        renderer,
        target,
    }
}

fn output_dir(test: &str) -> PathBuf {
    let root = std::env::var_os("XTERVO_WGPU_TEXT_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("target/wgpu-text-atlas")
        });
    root.join(test)
}

fn cell(row: u16, col: u16, text: &str, fg: u32, bg: u32, attrs: TextAttributes) -> TextCell {
    TextCell {
        row,
        col,
        text: text.to_string(),
        foreground: fg,
        background: bg,
        attributes: attrs,
    }
}

fn push_line(batch: &mut TextBatch, row: u16, text: &str, fg: u32, bg: u32, attrs: TextAttributes) {
    for (index, ch) in text.chars().enumerate() {
        batch.push(cell(row, index as u16, &ch.to_string(), fg, bg, attrs));
    }
}

fn layout(renderer: &GpuTextRenderer, px: u16, x: f32, y: f32) -> TextLayout {
    TextLayout::from_metrics(renderer.metrics(px), x, y, px)
}

fn write_artifacts(
    test: &str,
    label: &str,
    width: u32,
    height: u32,
    gpu: &[u8],
    reference: &[u8],
    diff: &[u8],
) {
    let dir = output_dir(test);
    for (name, pixels) in [
        ("gpu", gpu),
        ("cpu-reference", reference),
        ("diff-x8", diff),
    ] {
        let path = dir.join(format!("{label}-{name}.ppm"));
        write_ppm(&path, width, height, pixels).expect("write PPM artifact");
        eprintln!("wrote {}", path.display());
    }
}

fn render_and_compare(
    fixture: &mut Fixture,
    test: &str,
    label: &str,
    sections: &[TextSection<'_>],
) -> xtervo_render_wgpu::PixelDiff {
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(&fixture.target, CLEAR, sections)
        .expect("render text frame");
    let size = fixture.target.size();
    let gpu = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read back offscreen text target");
    let reference = rasterize_reference(
        size.width,
        size.height,
        CLEAR,
        &geometry,
        fixture.renderer.atlas(),
    );
    let diff = compare_rgba(size.width, size.height, &reference.rgba, &gpu)
        .expect("compare GPU and CPU reference");
    let amplification = diff_rgba(size.width, size.height, &reference.rgba, &gpu);
    eprintln!(
        "{test}/{label}: {}x{} cells={} glyphs={} solids={} draw_calls={} \
         atlas(hits={} misses={} uploads={} bytes={}) cpu={:?} \
         diff(mean={:.6} max={} pixels={} >1={} >2={})",
        size.width,
        size.height,
        stats.cells,
        stats.glyph_quads,
        stats.solid_quads,
        stats.draw_calls,
        stats.atlas_hits,
        stats.atlas_misses,
        stats.atlas_uploads,
        stats.atlas_uploaded_bytes,
        stats.cpu_time,
        diff.mean_abs,
        diff.max_abs,
        diff.differing_pixels,
        diff.pixels_over_1,
        diff.pixels_over_2,
    );
    write_artifacts(
        test,
        label,
        size.width,
        size.height,
        &gpu,
        &reference.rgba,
        &amplification,
    );
    diff
}

fn assert_tight_match(diff: &xtervo_render_wgpu::PixelDiff, label: &str) {
    assert!(
        diff.mean_abs <= 0.25,
        "{label}: GPU/CPU mean abs diff {:.6} exceeds 0.25",
        diff.mean_abs
    );
    assert!(
        diff.max_abs <= 2,
        "{label}: GPU/CPU max abs diff {} exceeds 2",
        diff.max_abs
    );
    assert_eq!(
        diff.pixels_over_2, 0,
        "{label}: {} pixels differ by more than 2",
        diff.pixels_over_2
    );
}

fn sample_scene() -> (TextBatch, TextBatch, TextBatch, TextBatch) {
    let mut main = TextBatch::new(1);
    push_line(
        &mut main,
        0,
        "XTERVO WGPU TEXT ATLAS",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    );
    push_line(
        &mut main,
        1,
        "abc DEF 012 !@#$%^&*()",
        0x007e_e787,
        CLEAR_RGB,
        TextAttributes::default(),
    );
    push_line(
        &mut main,
        2,
        "colored cells and underline",
        0x00ff_d33d,
        0x001f_2937,
        TextAttributes {
            underline: true,
            ..TextAttributes::default()
        },
    );
    push_line(
        &mut main,
        3,
        "bold italic and selected",
        0x00ff_79c6,
        CLEAR_RGB,
        TextAttributes {
            bold: true,
            italic: true,
            ..TextAttributes::default()
        },
    );
    if let Some(first) = main.cells.first_mut() {
        first.attributes.selected = true;
    }

    let mut big = TextBatch::new(1);
    push_line(
        &mut big,
        0,
        "BIG 28px glyphs",
        0x0067_e8f9,
        CLEAR_RGB,
        TextAttributes::default(),
    );

    let mut small = TextBatch::new(1);
    for (row, line) in [
        "small 13px line one",
        "line two: 0123456789",
        "line three: ~!@#$%",
    ]
    .iter()
    .enumerate()
    {
        push_line(
            &mut small,
            row as u16,
            line,
            0x00d1_d5db,
            CLEAR_RGB,
            TextAttributes::default(),
        );
    }

    let mut scroll = TextBatch::new(1);
    for row in 0..3u16 {
        let text = format!("scroll row {row}: XTERVO-GPU-ATLAS");
        push_line(
            &mut scroll,
            row,
            &text,
            0x00f0_abfc,
            CLEAR_RGB,
            TextAttributes::default(),
        );
    }

    (main, big, small, scroll)
}

const CLEAR_RGB: u32 = 0x0010_1218;

#[test]
fn gpu_text_matches_cpu_reference_for_multiline_multisize_scene() {
    let mut fixture = fixture(640, 360);
    let (main, big, small, _) = sample_scene();

    let main_layout = layout(&fixture.renderer, 18, 12.0, 12.0);
    let big_layout = layout(&fixture.renderer, 28, 12.0, 130.0);
    let small_layout = layout(&fixture.renderer, 13, 12.0, 180.0);
    let sections = [
        TextSection::new(&main, main_layout),
        TextSection::new(&big, big_layout),
        TextSection::new(&small, small_layout),
    ];

    let stats = fixture
        .renderer
        .render(&fixture.target, CLEAR, &sections)
        .expect("render sample scene");
    assert_eq!(stats.render_passes, 1);
    assert_eq!(stats.draw_calls, 2);
    assert!(stats.glyph_quads > 50);
    assert!(stats.atlas_uploads > 0);
    // Default atlas: 4 pages x 1024x1024 R8 = 4 MiB (single-page default was
    // 1 MiB). The capacity is charged even before every page contains glyphs.
    assert_eq!(stats.atlas_gpu_bytes, 4 * 1024 * 1024);
    assert_eq!(stats.atlas_pages_capacity, 4);
    assert_eq!(stats.atlas_page_evictions, 0);
    assert_eq!(
        stats.target_gpu_bytes,
        u64::from(fixture.target.size().width) * u64::from(fixture.target.size().height) * 4
    );
    assert!(stats.vertex_uploaded_bytes > 0);
    // The offscreen target receives no full-frame CPU upload: only glyph
    // rectangles (atlas misses) and instance data are written from the CPU.
    let full_screen_bytes =
        u64::from(fixture.target.size().width) * u64::from(fixture.target.size().height) * 4;
    assert!(
        stats.atlas_uploaded_bytes + stats.vertex_uploaded_bytes < full_screen_bytes,
        "CPU uploads {} exceeded one full-screen RGBA image ({full_screen_bytes}); \
         this would indicate a CPU framebuffer upload path",
        stats.atlas_uploaded_bytes + stats.vertex_uploaded_bytes
    );

    let diff = render_and_compare(&mut fixture, "multiline", "sample", &sections);
    assert_tight_match(&diff, "multiline/multisize");
}

#[test]
fn scroll_frames_match_reference_and_do_not_reupload_atlas() {
    let mut fixture = fixture(520, 180);
    let mut previous: Option<Vec<u8>> = None;
    let mut cpu_times = Vec::new();

    for offset in 0..5u16 {
        let mut batch = TextBatch::new(u64::from(offset) + 1);
        for row in 0..7u16 {
            let letter = char::from(b'A' + ((row + offset) % 7) as u8);
            let text = format!("scroll line {letter} XTERVO");
            push_line(
                &mut batch,
                row,
                &text,
                0x00e5_e7eb,
                CLEAR_RGB,
                TextAttributes::default(),
            );
        }
        let text_layout = layout(&fixture.renderer, 16, 10.0, 10.0);
        let sections = [TextSection::new(&batch, text_layout)];

        let (stats, geometry) = fixture
            .renderer
            .render_with_geometry(&fixture.target, CLEAR, &sections)
            .expect("render scroll frame");
        let size = fixture.target.size();
        let gpu = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("scroll readback");
        let reference = rasterize_reference(
            size.width,
            size.height,
            CLEAR,
            &geometry,
            fixture.renderer.atlas(),
        );
        let diff =
            compare_rgba(size.width, size.height, &reference.rgba, &gpu).expect("scroll compare");
        assert_tight_match(&diff, &format!("scroll offset {offset}"));

        if offset > 0 {
            assert_eq!(
                stats.atlas_uploads, 0,
                "scroll frame {offset} re-uploaded {} atlas glyphs; cached glyphs must not upload again",
                stats.atlas_uploads
            );
            assert_eq!(stats.atlas_misses, 0);
            assert_eq!(stats.buffer_reallocations, 0);
            let previous = previous.as_ref().expect("previous frame");
            assert_ne!(
                previous,
                &gpu,
                "scroll frame {offset} is identical to frame {}",
                offset - 1
            );
        }
        assert_eq!(stats.draw_calls, 2);
        previous = Some(gpu);
        cpu_times.push(stats.cpu_time);
        eprintln!(
            "scroll offset={offset} cpu={:?} glyphs={} uploads={}",
            stats.cpu_time, stats.glyph_quads, stats.atlas_uploads
        );
    }

    let total: std::time::Duration = cpu_times.iter().sum();
    let average = total / cpu_times.len() as u32;
    eprintln!("scroll average CPU frame time: {average:?}");
    assert!(
        average < std::time::Duration::from_millis(50),
        "scroll average CPU frame time {average:?} is unexpectedly high"
    );
}

#[test]
fn empty_scene_clears_without_draw_calls_or_uploads() {
    let mut fixture = fixture(320, 200);
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(&fixture.target, [10, 20, 30, 255], &[])
        .expect("render empty scene");
    assert_eq!(stats.cells, 0);
    assert_eq!(stats.glyph_quads, 0);
    assert_eq!(stats.solid_quads, 0);
    assert_eq!(stats.draw_calls, 0);
    assert_eq!(stats.render_passes, 1);
    assert_eq!(stats.atlas_uploads, 0);
    let gpu = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("empty readback");
    assert!(
        gpu.chunks_exact(4).all(|pixel| pixel == [10, 20, 30, 255]),
        "empty scene must be a pure clear of the target"
    );
    let reference = rasterize_reference(
        fixture.target.size().width,
        fixture.target.size().height,
        [10, 20, 30, 255],
        &geometry,
        fixture.renderer.atlas(),
    );
    let diff = compare_rgba(
        fixture.target.size().width,
        fixture.target.size().height,
        &reference.rgba,
        &gpu,
    )
    .expect("empty compare");
    assert_eq!(diff.max_abs, 0);

    // A batch with backgrounds but no text still issues one solid draw call.
    let mut background_only = TextBatch::new(2);
    background_only.push(cell(
        0,
        0,
        "",
        0x00ff_ffff,
        0x0033_4455,
        TextAttributes::default(),
    ));
    let text_layout = layout(&fixture.renderer, 16, 4.0, 4.0);
    let stats = fixture
        .renderer
        .render(
            &fixture.target,
            [10, 20, 30, 255],
            &[TextSection::new(&background_only, text_layout)],
        )
        .expect("background-only render");
    assert_eq!(stats.glyph_quads, 0);
    assert_eq!(stats.solid_quads, 1);
    assert_eq!(stats.draw_calls, 1);
}

#[test]
fn resize_recreates_target_and_preserves_pixel_geometry() {
    let mut fixture = fixture(320, 200);
    let (main, _, _, _) = sample_scene();
    let mut batch = TextBatch::new(7);
    for source in &main.cells {
        if source.row == 0 {
            batch.push(source.clone());
        }
    }
    let text_layout = layout(&fixture.renderer, 18, 8.0, 8.0);
    let sections = [TextSection::new(&batch, text_layout)];
    let stats = fixture
        .renderer
        .render(&fixture.target, CLEAR, &sections)
        .expect("render before resize");
    assert!(stats.glyph_quads > 0);
    let old = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("readback before resize");

    let resized = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 640,
            height: 400,
        },
    )
    .expect("resize target");
    let stats = fixture
        .renderer
        .render(&resized, CLEAR, &sections)
        .expect("render after resize");
    assert_eq!(stats.width, 640);
    assert_eq!(stats.height, 400);
    assert!(
        stats.atlas_uploads == 0,
        "same glyphs must stay cached across resize"
    );
    let new = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &resized)
        .expect("readback after resize");
    let mut cropped = Vec::with_capacity(old.len());
    for row in 0..200 {
        let start = (row * 640) * 4;
        cropped.extend_from_slice(&new[start..start + 320 * 4]);
    }
    let diff = compare_rgba(320, 200, &old, &cropped).expect("resize crop compare");
    assert_eq!(
        diff.max_abs, 0,
        "top-left content changed after target recreation"
    );

    let zero = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 0,
            height: 10,
        },
    );
    assert!(zero.is_err(), "zero-width target must be rejected");
    let too_wide = fixture.gpu.device.limits().max_texture_dimension_2d + 1;
    let oversized = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: too_wide,
            height: 10,
        },
    );
    assert!(oversized.is_err(), "oversized target must be rejected");
}

#[test]
fn atlas_overflow_is_reported_and_leaves_target_untouched() {
    let mut fixture = fixture_with_atlas(200, 120, AtlasConfig::new(64, 64));
    // Establish a known target state.
    fixture
        .renderer
        .render(&fixture.target, [1, 2, 3, 255], &[])
        .expect("clear baseline");
    let before = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read baseline");

    let mut batch = TextBatch::new(9);
    push_line(
        &mut batch,
        0,
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        0x00ff_ffff,
        0x0000_0000,
        TextAttributes::default(),
    );
    let text_layout = layout(&fixture.renderer, 32, 4.0, 4.0);
    let error = fixture
        .renderer
        .render(
            &fixture.target,
            [200, 0, 0, 255],
            &[TextSection::new(&batch, text_layout)],
        )
        .expect_err("64x64 atlas must overflow at 32px");
    match &error {
        TextRenderError::Atlas(AtlasError::Full {
            atlas_width,
            atlas_height,
            ..
        }) => {
            assert_eq!((*atlas_width, *atlas_height), (64, 64));
        }
        other => panic!("expected AtlasError::Full, got {other}"),
    }
    eprintln!("atlas overflow error: {error}");
    let after = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read after overflow");
    let diff = compare_rgba(200, 120, &before, &after).expect("overflow target compare");
    assert_eq!(
        diff.max_abs, 0,
        "failed frame must not partially modify the target"
    );
    assert!(fixture.renderer.atlas_stats().full_errors >= 1);

    // A single glyph larger than the atlas is a distinct error.
    let mut tiny = fixture_with_atlas(80, 80, AtlasConfig::new(16, 16));
    let mut huge = TextBatch::new(10);
    push_line(
        &mut huge,
        0,
        "M",
        0x00ff_ffff,
        0x0000_0000,
        TextAttributes::default(),
    );
    let huge_layout = layout(&tiny.renderer, 64, 0.0, 0.0);
    let error = tiny
        .renderer
        .render(&tiny.target, CLEAR, &[TextSection::new(&huge, huge_layout)])
        .expect_err("64px glyph must not fit a 16x16 atlas");
    assert!(
        matches!(
            error,
            TextRenderError::Atlas(AtlasError::GlyphTooLarge { .. })
        ),
        "expected GlyphTooLarge, got {error}"
    );

    // Invalid atlas dimensions are rejected up front.
    let invalid = GpuTextRenderer::with_font_path(
        tiny.gpu.device.clone(),
        tiny.gpu.queue.clone(),
        discover_font_path().expect("font"),
        AtlasConfig::new(0, 64),
    );
    assert!(matches!(
        invalid,
        Err(AtlasError::InvalidConfig { width: 0, .. })
    ));
    let bad_padding = GpuTextRenderer::with_font_path(
        tiny.gpu.device.clone(),
        tiny.gpu.queue.clone(),
        discover_font_path().expect("font"),
        AtlasConfig {
            width: 64,
            height: 64,
            padding: 64,
            ..AtlasConfig::new(64, 64)
        },
    );
    assert!(matches!(bad_padding, Err(AtlasError::InvalidConfig { .. })));

    // A failed frame must not poison the renderer: after the overflow, a small
    // batch still renders and replaces the target contents.
    let mut small = TextBatch::new(19);
    push_line(
        &mut small,
        0,
        "ok",
        0x00ff_ffff,
        0x0000_0000,
        TextAttributes::default(),
    );
    let small_layout = layout(&fixture.renderer, 16, 0.0, 0.0);
    let stats = fixture
        .renderer
        .render(
            &fixture.target,
            [0, 50, 0, 255],
            &[TextSection::new(&small, small_layout)],
        )
        .expect("renderer recovers after atlas overflow");
    assert!(stats.glyph_quads > 0);
}

#[test]
fn unknown_glyphs_fall_back_to_question_mark_and_are_counted() {
    // No fallback chain: U+10FFFF can never be covered, so the substituted `?`
    // is observable independent of installed fonts.
    let mut fixture = fixture_without_fallbacks(240, 80);
    let mut unknown = TextBatch::new(11);
    unknown.push(cell(
        0,
        0,
        "\u{10FFFF}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    ));
    let text_layout = layout(&fixture.renderer, 20, 4.0, 4.0);
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&unknown, text_layout)],
        )
        .expect("render unknown glyph");
    assert_eq!(stats.unknown_glyphs, 1);
    assert_eq!(stats.missing_glyphs, 1);
    assert_eq!(stats.placeholder_quads, 0);
    assert_eq!(geometry.glyphs.len(), 1);
    let unknown_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("unknown readback");

    // The same cell containing ASCII '?' must render identically: the fallback
    // is deterministic, not a dropped or random glyph.
    let mut replacement = TextBatch::new(12);
    replacement.push(cell(
        0,
        0,
        "?",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    ));
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&replacement, text_layout)],
        )
        .expect("render question mark");
    assert_eq!(stats.unknown_glyphs, 0);
    assert_eq!(geometry.glyphs.len(), 1);
    let replacement_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("replacement readback");
    assert_eq!(
        unknown_pixels, replacement_pixels,
        "a missing glyph must render exactly like its deterministic '?' marker"
    );

    // Controls are skipped, whitespace draws background but no glyph.
    let mut controls = TextBatch::new(13);
    controls.push(cell(
        0,
        0,
        "a\tb",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    ));
    controls.push(cell(
        1,
        0,
        " ",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    ));
    let stats = fixture
        .renderer
        .render(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&controls, text_layout)],
        )
        .expect("render controls");
    assert_eq!(stats.skipped_control, 1);
    assert_eq!(stats.missing_outlines, 0);
    assert_eq!(stats.glyph_quads, 2);
}

#[test]
fn cjk_fallback_is_explicit_and_wide_cells_span_two_columns() {
    let mut fixture = fixture(320, 120);
    let text_layout = layout(&fixture.renderer, 22, 0.0, 0.0);

    // Wide cell paints red across both columns; the spacer would paint blue if
    // it were (incorrectly) drawn as an independent cell.
    let mut wide = TextBatch::new(20);
    wide.push(cell(
        0,
        0,
        "你",
        0x00ff_ffff,
        0x00ff_0000,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    wide.push(cell(
        0,
        1,
        " ",
        0x00ff_ffff,
        0x0000_00ff,
        TextAttributes {
            wide_spacer: true,
            ..TextAttributes::default()
        },
    ));
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&wide, text_layout)],
        )
        .expect("render wide cell");
    assert_eq!(stats.cells, 2);
    assert_eq!(stats.wide_cells, 1);
    assert_eq!(stats.wide_spacer_cells, 1);
    // One span-wide background quad for the wide cell; spacer contributes none.
    assert_eq!(stats.solid_quads, 1);
    assert!(
        stats.glyph_quads >= 1,
        "wide glyph or explicit '?' marker missing"
    );
    // CJK coverage is host-dependent, but either a fallback glyph or the
    // counted '?' marker is acceptable; silently drawing nothing is not.
    assert!(stats.fallback_glyphs >= 1 || stats.unknown_glyphs == 1);
    assert_eq!(stats.missing_glyphs, stats.unknown_glyphs);
    eprintln!(
        "cjk fallback: glyphs={} fallback={} missing={} font={}",
        stats.glyph_quads,
        stats.fallback_glyphs,
        stats.missing_glyphs,
        fixture.renderer.font_path().display()
    );

    let pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("wide readback");
    let cw = text_layout.cell_width as u32;
    let ch = text_layout.cell_height as u32;
    let pixel = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * 320 + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    // Both columns are the wide cell's red background, not the spacer blue.
    // Sample the bottom padding so the glyph ink itself is not in the way.
    for x in [1, cw + 1] {
        assert_eq!(
            pixel(x, ch - 2),
            [255, 0, 0, 255],
            "wide background did not span/protect column x={x}"
        );
    }
    assert_eq!(geometry.solids.len(), 1);
}

#[test]
fn hidden_dim_underline_and_selection_semantics_are_applied() {
    let mut fixture = fixture(360, 160);
    let text_layout = layout(&fixture.renderer, 22, 0.0, 0.0);

    // Hidden: background painted, no glyph, no underline.
    let mut hidden = TextBatch::new(21);
    hidden.push(cell(
        0,
        0,
        "H",
        0x00ff_ffff,
        0x0012_3456,
        TextAttributes {
            hidden: true,
            underline: true,
            ..TextAttributes::default()
        },
    ));
    let (hidden_stats, hidden_geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&hidden, text_layout)],
        )
        .expect("hidden");
    assert_eq!(hidden_stats.hidden_cells, 1);
    assert_eq!(hidden_stats.glyph_quads, 0);
    assert_eq!(
        hidden_stats.solid_quads, 1,
        "hidden must paint only its background"
    );
    assert_eq!(hidden_geometry.solids.len(), 1);

    // Dim resolves to the bold face, exactly like the CPU renderer.
    let mut dim = TextBatch::new(22);
    dim.push(cell(
        0,
        0,
        "A",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            dim: true,
            ..TextAttributes::default()
        },
    ));
    let mut bold = TextBatch::new(23);
    bold.push(cell(
        0,
        0,
        "A",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            bold: true,
            ..TextAttributes::default()
        },
    ));
    let (dim_stats, _) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&dim, text_layout)],
        )
        .expect("dim");
    let dim_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("dim readback");
    let (bold_stats, _) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&bold, text_layout)],
        )
        .expect("bold");
    let bold_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("bold readback");
    assert_eq!(dim_stats.dim_cells, 1);
    assert_eq!(dim_stats.style_fallbacks, bold_stats.style_fallbacks);
    assert_eq!(
        dim_pixels, bold_pixels,
        "dim must map to the same face as bold"
    );

    // Underline + double underline + strikethrough are cell geometry solids.
    let mut decorated = TextBatch::new(24);
    decorated.push(cell(
        0,
        0,
        "U",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            underline: true,
            double_underline: true,
            strikethrough: true,
            ..TextAttributes::default()
        },
    ));
    let (decorated_stats, _) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&decorated, text_layout)],
        )
        .expect("decorated");
    // background + underline + double underline + strikeout
    assert_eq!(decorated_stats.solid_quads, 4);

    // Selection/search colors are already resolved by the Scene builder; the
    // renderer must count them and paint the resolved background.
    let mut highlighted = TextBatch::new(25);
    highlighted.push(cell(
        0,
        0,
        "S",
        0x0011_111b,
        0x00f9_e2af,
        TextAttributes {
            selected: true,
            searched: true,
            ..TextAttributes::default()
        },
    ));
    let (highlighted_stats, _) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&highlighted, text_layout)],
        )
        .expect("highlighted");
    assert_eq!(highlighted_stats.selected_cells, 1);
    assert_eq!(highlighted_stats.searched_cells, 1);
    let pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("highlight readback");
    let corner = 3usize * 4;
    assert_eq!(&pixels[corner..corner + 3], &[0xf9, 0xe2, 0xaf]);
}

#[test]
fn render_scene_uses_background_layer_and_reports_skipped_overlays() {
    let mut fixture = fixture(200, 80);
    let text_layout = layout(&fixture.renderer, 20, 0.0, 0.0);

    let mut batch = TextBatch::new(31);
    batch.push(cell(
        0,
        0,
        "S",
        0x00ff_ffff,
        0x0011_2233,
        TextAttributes::default(),
    ));
    let scene = Scene {
        viewport: Viewport {
            cell_w: text_layout.cell_width,
            cell_h: text_layout.cell_height,
            cols: 10,
            rows: 4,
        },
        revision: 77,
        damage: Default::default(),
        selection: None,
        search: None,
        cursor: Some(CursorState {
            row: 0,
            col: 0,
            shape: Default::default(),
            visible: true,
        }),
        layers: vec![
            SceneLayer {
                z_index: BACKGROUND_LAYER_Z,
                items: vec![DrawItem::Background(BackgroundInstance {
                    color: 0x0011_2233,
                })],
            },
            SceneLayer {
                z_index: TEXT_LAYER_Z,
                items: vec![DrawItem::Text(batch.clone())],
            },
        ],
    };
    let mut images = GpuImageRenderer::new(fixture.gpu.device.clone(), fixture.gpu.queue.clone());
    let section = TextSection::new(&batch, text_layout);
    let stats = images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            [0x11, 0x22, 0x33, 255],
            &[section],
            &scene,
        )
        .expect("render scene");
    let text = stats.text.as_ref().expect("text stage stats");
    assert_eq!(text.cells, 1);
    assert_eq!(stats.below.images + stats.above.images, 0);
    let pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("scene readback");
    // A far corner keeps the caller's Scene background clear color.
    let offset = (79 * 200 + 199) * 4;
    assert_eq!(&pixels[offset..offset + 3], &[0x11, 0x22, 0x33]);
}

/// Fractional HiDPI layout (150%: 9x19 logical -> 13.5x28.5 physical).
/// Cell backgrounds must tile the 54x57 target with no uncovered seam pixels,
/// and a partial damage repaint must equal a fresh full repaint byte-for-byte.
#[test]
fn fractional_hidpi_cell_grid_has_no_seams_and_partial_matches_full() {
    let mut fixture = fixture(54, 57);
    let mut images = GpuImageRenderer::new(fixture.gpu.device.clone(), fixture.gpu.queue.clone());
    let layout = TextLayout {
        origin_x: 0.0,
        origin_y: 0.0,
        cell_width: 13.5,
        cell_height: 28.5,
        font_size_px: 23,
        baseline: 23.0,
        default_background: None,
    };
    let viewport = Viewport {
        cell_w: 13.5,
        cell_h: 28.5,
        cols: 4,
        rows: 2,
    };
    const RED: u32 = 0x00e0_2020;
    const BLUE: u32 = 0x0020_20e0;
    const GREEN: u32 = 0x0020_e020;
    let make_batch = |changed: Option<(u16, u16, u32)>| {
        let mut batch = TextBatch::new(1);
        for row in 0..2u16 {
            for col in 0..4u16 {
                let mut background = if (row + col) % 2 == 0 { RED } else { BLUE };
                if let Some((changed_row, changed_col, color)) = changed {
                    if (changed_row, changed_col) == (row, col) {
                        background = color;
                    }
                }
                batch.push(cell(
                    row,
                    col,
                    " ",
                    0x00ff_ffff,
                    background,
                    TextAttributes::default(),
                ));
            }
        }
        batch
    };
    let scene_for = |batch: &TextBatch, damage: DamageRegion| Scene {
        viewport,
        revision: 1,
        damage,
        selection: None,
        search: None,
        cursor: None,
        layers: vec![SceneLayer {
            z_index: TEXT_LAYER_Z,
            items: vec![DrawItem::Text(batch.clone())],
        }],
    };

    let first = make_batch(None);
    let first_scene = scene_for(&first, DamageRegion::empty());
    images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            CLEAR,
            &[TextSection::new(&first, layout)],
            &first_scene,
        )
        .expect("full fractional render");
    let rgba_at = |rgba: &[u8], x: u32, y: u32| -> [u8; 4] {
        let offset = ((y * 54 + x) * 4) as usize;
        [
            rgba[offset],
            rgba[offset + 1],
            rgba[offset + 2],
            rgba[offset + 3],
        ]
    };
    let old_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read old fractional target");
    let rgb = |color: u32| {
        [
            ((color >> 16) & 0xff) as u8,
            ((color >> 8) & 0xff) as u8,
            (color & 0xff) as u8,
            255,
        ]
    };
    let (red, blue) = (rgb(RED), rgb(BLUE));
    for y in 0..57 {
        for x in 0..54 {
            let pixel = rgba_at(&old_pixels, x, y);
            assert!(
                pixel == red || pixel == blue,
                "fractional cell grid has a seam/uncovered pixel at ({x},{y}): {pixel:?}"
            );
        }
    }

    // Change one cell and partially repaint only its snapped pixel rectangle:
    // col 1 = [14,27), row 1 = [29,57).
    let second = make_batch(Some((1, 1, GREEN)));
    let damage = DamageRegion {
        rects: vec![DamageRect::new(14, 29, 13, 28)],
        full: false,
    };
    let second_scene = scene_for(&second, damage);
    images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            CLEAR,
            &[TextSection::new(&second, layout)],
            &second_scene,
        )
        .expect("partial fractional render");
    let partial = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read partial fractional target");
    assert_eq!(
        rgba_at(&partial, 20, 40),
        rgb(GREEN),
        "damaged cell must be repainted"
    );
    assert_eq!(
        rgba_at(&partial, 13, 28),
        rgba_at(&old_pixels, 13, 28),
        "undamaged neighbor pixels must stay intact"
    );

    // Fresh full render of the same second frame must match the partial one
    // byte-for-byte (no stale glyph/background seams from fractional edges).
    let fresh_target = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 54,
            height: 57,
        },
    )
    .expect("fresh target");
    let full_scene = scene_for(&second, DamageRegion::full());
    images
        .render_scene(
            &mut fixture.renderer,
            &fresh_target,
            CLEAR,
            &[TextSection::new(&second, layout)],
            &full_scene,
        )
        .expect("fresh full fractional render");
    let fresh = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fresh_target)
        .expect("read fresh target");
    assert_eq!(partial, fresh, "partial damage must equal a full repaint");
}

#[test]
fn bold_italic_faces_and_underline_are_observable() {
    let mut fixture = fixture(320, 120);
    let text_layout = layout(&fixture.renderer, 22, 6.0, 6.0);

    let mut regular = TextBatch::new(14);
    regular.push(cell(
        0,
        0,
        "A",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    ));
    let mut bold = TextBatch::new(15);
    bold.push(cell(
        0,
        0,
        "A",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            bold: true,
            ..TextAttributes::default()
        },
    ));
    let mut italic = TextBatch::new(16);
    italic.push(cell(
        0,
        0,
        "A",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            italic: true,
            ..TextAttributes::default()
        },
    ));

    let bold_available = fixture.renderer.atlas().style_available(FontStyle::Bold);
    let italic_available = fixture.renderer.atlas().style_available(FontStyle::Italic);
    eprintln!("bold face available={bold_available} italic face available={italic_available}");

    let (regular_stats, _) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&regular, text_layout)],
        )
        .expect("regular");
    let regular_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("regular readback");
    let (bold_stats, _) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&bold, text_layout)],
        )
        .expect("bold");
    let bold_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("bold readback");
    let (italic_stats, _) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&italic, text_layout)],
        )
        .expect("italic");
    let italic_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("italic readback");

    if bold_available {
        assert_ne!(
            regular_pixels, bold_pixels,
            "bold face did not change pixels"
        );
        assert_eq!(bold_stats.style_fallbacks, 0);
    } else {
        assert_eq!(bold_pixels, regular_pixels);
        assert_eq!(bold_stats.style_fallbacks, 1);
    }
    if italic_available {
        assert_ne!(
            regular_pixels, italic_pixels,
            "italic face did not change pixels"
        );
        assert_eq!(italic_stats.style_fallbacks, 0);
    } else {
        assert_eq!(italic_pixels, regular_pixels);
        assert_eq!(italic_stats.style_fallbacks, 1);
    }

    let mut underlined = TextBatch::new(17);
    underlined.push(cell(
        0,
        0,
        "A",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            underline: true,
            ..TextAttributes::default()
        },
    ));
    let (underline_stats, underline_geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&underlined, text_layout)],
        )
        .expect("underline");
    assert_eq!(underline_stats.solid_quads, 2);
    assert_eq!(underline_geometry.solids.len(), 2);
    let underline_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("underline readback");
    assert_ne!(regular_pixels, underline_pixels);
    assert_eq!(regular_stats.glyph_quads, 1);
}

#[test]
fn invalid_layout_is_rejected_before_rendering() {
    let mut fixture = fixture(120, 60);
    let mut batch = TextBatch::new(18);
    batch.push(cell(
        0,
        0,
        "A",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    ));
    let mut bad = layout(&fixture.renderer, 16, 0.0, 0.0);
    bad.cell_width = 0.0;
    let error = fixture
        .renderer
        .render(&fixture.target, CLEAR, &[TextSection::new(&batch, bad)])
        .expect_err("zero cell width must be rejected");
    assert!(
        matches!(
            error,
            TextRenderError::InvalidLayout {
                section: 0,
                reason: "cell_width must be positive"
            }
        ),
        "unexpected error: {error}"
    );
    let mut bad_font = layout(&fixture.renderer, 16, 0.0, 0.0);
    bad_font.font_size_px = 0;
    let error = fixture
        .renderer
        .render(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&batch, bad_font)],
        )
        .expect_err("zero font size must be rejected");
    assert!(matches!(error, TextRenderError::InvalidLayout { .. }));
}

#[test]
fn damage_scissor_matches_full_redraw_and_preserves_untouched_rows() {
    use xtervo_scene::{DamageRect, DamageRegion};
    let mut fixture = fixture(240, 80);
    let text_layout = layout(&fixture.renderer, 20, 0.0, 0.0);
    let cell_h = text_layout.cell_height;
    let cell_w = text_layout.cell_width;
    let viewport = Viewport {
        cell_w,
        cell_h,
        cols: 12,
        rows: 4,
    };

    let make_scene = |row0: &str, damage: DamageRegion| {
        let mut batch = TextBatch::new(1);
        push_line(
            &mut batch,
            0,
            row0,
            0x00ff_ffff,
            0x0011_2233,
            TextAttributes::default(),
        );
        push_line(
            &mut batch,
            1,
            "BBBB",
            0x00ff_ffff,
            0x0011_2233,
            TextAttributes::default(),
        );
        let section_batch = batch.clone();
        let scene = Scene {
            viewport,
            revision: 2,
            damage,
            selection: None,
            search: None,
            cursor: None,
            layers: vec![SceneLayer {
                z_index: TEXT_LAYER_Z,
                items: vec![DrawItem::Text(batch)],
            }],
        };
        (scene, section_batch)
    };

    let mut images = GpuImageRenderer::new(fixture.gpu.device.clone(), fixture.gpu.queue.clone());
    let (initial, initial_batch) = make_scene("AAAA", DamageRegion::default());
    let initial_section = TextSection::new(&initial_batch, text_layout);
    images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            CLEAR,
            &[initial_section],
            &initial,
        )
        .expect("initial full render");

    let (partial, partial_batch) = make_scene(
        "CCCC",
        DamageRegion {
            rects: vec![DamageRect::new(
                0,
                0,
                (cell_w * 4.0).ceil() as u32,
                cell_h.ceil() as u32,
            )],
            full: false,
        },
    );
    let partial_section = TextSection::new(&partial_batch, text_layout);
    images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            CLEAR,
            &[partial_section],
            &partial,
        )
        .expect("partial render");

    let fresh = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 240,
            height: 80,
        },
    )
    .expect("fresh target");
    let (full, full_batch) = make_scene("CCCC", DamageRegion::full());
    let full_section = TextSection::new(&full_batch, text_layout);
    images
        .render_scene(&mut fixture.renderer, &fresh, CLEAR, &[full_section], &full)
        .expect("full final render");

    let partial_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("partial readback");
    let full_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fresh).expect("full readback");
    assert_eq!(
        partial_pixels, full_pixels,
        "partial damage must match full redraw"
    );
}

#[test]
fn disjoint_damage_with_bbox_filtered_text_matches_full_redraw() {
    use xtervo_scene::{DamageRect, DamageRegion};
    let mut fixture = fixture(240, 80);
    let text_layout = layout(&fixture.renderer, 20, 0.0, 0.0);
    let cell_h = text_layout.cell_height;
    let cell_w = text_layout.cell_width;
    let viewport = Viewport {
        cell_w,
        cell_h,
        cols: 12,
        rows: 3,
    };

    let make_batch = |row0: &str, row1: &str, row2: &str| {
        let mut batch = TextBatch::new(1);
        for (row, text) in [(0u16, row0), (1, row1), (2, row2)] {
            push_line(
                &mut batch,
                row,
                text,
                0x00ff_ffff,
                0x0011_2233,
                TextAttributes::default(),
            );
        }
        batch
    };
    let make_scene = |batch: TextBatch, damage: DamageRegion| {
        let section_batch = batch.clone();
        let scene = Scene {
            viewport,
            revision: 2,
            damage,
            selection: None,
            search: None,
            cursor: None,
            layers: vec![SceneLayer {
                z_index: TEXT_LAYER_Z,
                items: vec![DrawItem::Text(batch)],
            }],
        };
        (scene, section_batch)
    };
    let mut images = GpuImageRenderer::new(fixture.gpu.device.clone(), fixture.gpu.queue.clone());
    let (initial, initial_batch) = make_scene(
        make_batch("AAAAAAAAAAAA", "BBBBBBBBBBBB", "CCCCCCCCCCCC"),
        DamageRegion::full(),
    );
    images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            CLEAR,
            &[TextSection::new(&initial_batch, text_layout)],
            &initial,
        )
        .expect("initial full render");

    // 两个不相邻脏格（第 0 行第 0 格、第 2 行第 11 格），中间行/格未修改。
    let damage = DamageRegion {
        rects: vec![
            DamageRect::new(0, 0, cell_w.ceil() as u32, cell_h.ceil() as u32),
            DamageRect::new(
                (cell_w * 11.0).floor() as u32,
                (cell_h * 2.0).floor() as u32,
                cell_w.ceil() as u32,
                cell_h.ceil() as u32,
            ),
        ],
        full: false,
    };
    // 模拟 app `retain_text_cells_in_damage` 的修复：按 damage 外接矩形保留
    // 文字（而不是逐个 rect 过滤，否则中间行会被清掉且不重画）。
    let bounds = damage.bounds().expect("non-empty damage bounds");
    let mut partial_batch = make_batch("AAAAAAAAAAAA", "BBBBBBBBBBBB", "CCCCCCCCCCCC");
    partial_batch.cells.retain(|cell| {
        let x = f32::from(cell.col) * cell_w;
        let y = f32::from(cell.row) * cell_h;
        let w = if cell.attributes.wide {
            cell_w * 2.0
        } else {
            cell_w
        };
        x + w > bounds.x as f32
            && x < (bounds.x + bounds.w) as f32
            && y + cell_h > bounds.y as f32
            && y < (bounds.y + bounds.h) as f32
    });
    let (partial, partial_batch) = make_scene(partial_batch, damage);
    images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            CLEAR,
            &[TextSection::new(&partial_batch, text_layout)],
            &partial,
        )
        .expect("partial render");

    let fresh = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 240,
            height: 80,
        },
    )
    .expect("fresh target");
    let (full, full_batch) = make_scene(
        make_batch("AAAAAAAAAAAA", "BBBBBBBBBBBB", "CCCCCCCCCCCC"),
        DamageRegion::full(),
    );
    images
        .render_scene(
            &mut fixture.renderer,
            &fresh,
            CLEAR,
            &[TextSection::new(&full_batch, text_layout)],
            &full,
        )
        .expect("full final render");

    let partial_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("partial readback");
    let full_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fresh).expect("full readback");
    assert_eq!(
        partial_pixels, full_pixels,
        "disjoint damage with bbox-filtered text must match full redraw"
    );
}

#[test]
fn production_scene_builder_multi_step_partial_matches_full() {
    use xtervo_core::{CellData, Frame, LineDamage};
    use xtervo_render_wgpu::filter_scene_text_to_damage_bounds;
    use xtervo_scene::{BackgroundInstance, SceneBuilder};

    const BG_RGB: u32 = 0x0011_2233;
    const BG_PIXEL: [u8; 4] = [0x11, 0x22, 0x33, 0xff];
    let gpu = test_gpu();
    let font = discover_font_path().unwrap_or_else(|error| {
        panic!("monospace font required for production damage test: {error}")
    });
    let mut partial_renderer = GpuTextRenderer::with_font_path(
        gpu.device.clone(),
        gpu.queue.clone(),
        font.clone(),
        AtlasConfig::default(),
    )
    .expect("partial renderer");
    let mut full_renderer = GpuTextRenderer::with_font_path(
        gpu.device.clone(),
        gpu.queue.clone(),
        font,
        AtlasConfig::default(),
    )
    .expect("full oracle renderer");
    let text_layout = layout(&partial_renderer, 18, 0.0, 0.0);
    let cols: usize = 16;
    let rows: usize = 5;
    let width = (cols as f32 * text_layout.cell_width) as u32;
    let height = (rows as f32 * text_layout.cell_height) as u32;
    let viewport = Viewport {
        cell_w: text_layout.cell_width,
        cell_h: text_layout.cell_height,
        cols,
        rows,
    };
    let target_size = PhysicalSize { width, height };
    let partial_target = TextTarget::new(&gpu.device, target_size).expect("partial target");
    let full_target = TextTarget::new(&gpu.device, target_size).expect("full target");
    let mut partial_images = GpuImageRenderer::new(gpu.device.clone(), gpu.queue.clone());
    let mut full_images = GpuImageRenderer::new(gpu.device.clone(), gpu.queue.clone());

    let put_row = |frame: &mut Frame, row: usize, text: &str| {
        for col in 0..cols {
            let ch = text.as_bytes().get(col).copied().unwrap_or(b' ') as u32;
            frame.cells[row * cols + col] = CellData {
                ch,
                fg: 0x00f0_f6fc,
                bg: BG_RGB,
                flags: 0,
                link: 0,
            };
        }
    };
    let build_scene = |frame: &Frame, _layout: TextLayout| {
        SceneBuilder::from_frame(frame, viewport)
            .source_namespace(1)
            .background(BackgroundInstance { color: BG_RGB })
            .build()
    };
    let render = |renderer: &mut GpuTextRenderer,
                  images: &mut GpuImageRenderer,
                  target: &TextTarget,
                  scene: &Scene,
                  layout: TextLayout| {
        let section;
        let sections = match scene.text_batch() {
            Some(batch) => {
                section = TextSection::new(batch, layout);
                std::slice::from_ref(&section)
            }
            None => &[],
        };
        images
            .render_scene(
                renderer,
                target,
                [BG_PIXEL[0], BG_PIXEL[1], BG_PIXEL[2], BG_PIXEL[3]],
                sections,
                scene,
            )
            .expect("render scene");
    };

    let mut frame = Frame::new(cols, rows);
    frame.generation = 1;
    frame.full = true;
    put_row(&mut frame, 0, "TOP0000000000000");
    put_row(&mut frame, 1, "STATIC-MIDDLE-ROW");
    put_row(&mut frame, 2, "BOTTOM000000000");
    put_row(&mut frame, 3, "OUTSIDE-ONE");
    put_row(&mut frame, 4, "OUTSIDE-TWO");
    let initial_scene = build_scene(&frame, text_layout);
    render(
        &mut partial_renderer,
        &mut partial_images,
        &partial_target,
        &initial_scene,
        text_layout,
    );

    for step in 0..8u32 {
        frame.generation += 1;
        frame.full = false;
        frame.damage = vec![
            LineDamage {
                line: 0,
                left: 0,
                right: (cols - 1) as u16,
            },
            LineDamage {
                line: 2,
                left: 0,
                right: (cols - 1) as u16,
            },
        ];
        put_row(&mut frame, 0, &format!("TOP{:02}--------", step));
        put_row(&mut frame, 2, &format!("BOT{:02}---------", step));
        let mut partial_scene = build_scene(&frame, text_layout);
        assert!(
            !partial_scene.damage.full,
            "step {step}: expected partial damage"
        );
        assert_eq!(
            partial_scene.damage.rects.len(),
            2,
            "step {step}: expected two disjoint damage rects, got {:?}",
            partial_scene.damage.rects
        );
        let damage_before = partial_scene.damage.clone();
        filter_scene_text_to_damage_bounds(&mut partial_scene, &text_layout, false);
        let batch = partial_scene.text_batch().expect("text batch");
        let retained_rows: std::collections::BTreeSet<u16> =
            batch.cells.iter().map(|cell| cell.row).collect();
        assert_eq!(
            retained_rows,
            [0u16, 1, 2].into_iter().collect(),
            "step {step}: bbox rows 0..=2 (incl. static middle row) must be retained; damage={damage_before:?}"
        );
        let partial_pixels_before = read_target_rgba8(&gpu.device, &gpu.queue, &partial_target)
            .expect("read previous partial target");
        render(
            &mut partial_renderer,
            &mut partial_images,
            &partial_target,
            &partial_scene,
            text_layout,
        );
        let partial_pixels = read_target_rgba8(&gpu.device, &gpu.queue, &partial_target)
            .expect("read partial target");
        assert_ne!(
            partial_pixels, partial_pixels_before,
            "step {step}: partial update must change pixels"
        );
        // Independent full oracle uses a fresh renderer/target and full damage.
        frame.full = true;
        frame.damage.clear();
        let full_scene = build_scene(&frame, text_layout);
        render(
            &mut full_renderer,
            &mut full_images,
            &full_target,
            &full_scene,
            text_layout,
        );
        let full_pixels =
            read_target_rgba8(&gpu.device, &gpu.queue, &full_target).expect("read full target");
        assert_eq!(
            partial_pixels, full_pixels,
            "step {step}: partial render diverged from full oracle (damage={damage_before:?})"
        );
        // The static middle row must keep visible ink (not be wiped by bbox clear).
        let y0 = (text_layout.cell_height).floor() as u32;
        let y1 = ((y0 as f32) + text_layout.cell_height).ceil() as u32;
        let mut ink = 0usize;
        for y in y0..y1.min(height) {
            for x in 0..width {
                let off = ((y * width + x) * 4) as usize;
                if partial_pixels[off..off + 3] != BG_PIXEL[..3] {
                    ink += 1;
                }
            }
        }
        assert!(ink > 0, "step {step}: static middle row lost all ink");
    }
}

/// R4 helper: a glyph bitmap may overhang its cell (italic faces, fallback
/// advances that differ from the grid, combining marks). The damage path only
/// clears/scissors the damaged cell rect, so an unclipped quad leaves ink in
/// the neighbour cell and that residue survives a later partial repaint.
///
/// The base-glyph case overrides the cell width to 6px while rasterizing at
/// 32px: the bitmap is wider than 6px by construction, so the quad overhangs
/// unless `push_glyph_quad` clips it. The combining-mark case keeps the normal
/// 32px grid, where the centered mark bitmap still crosses the cell edge. The
/// partial frame then replaces that cell with a blank one and reports damage
/// for that single cell only, exactly what a terminal line damage for one
/// changed column produces. The result must be byte-identical to a full redraw
/// of the same frame.
fn assert_overhanging_glyph_damage_matches_full(
    text: &str,
    cell_width_override: Option<f32>,
    min_glyphs: usize,
    label: &str,
) {
    use xtervo_scene::{DamageRect, DamageRegion};

    let mut fixture = fixture(160, 120);
    let mut text_layout = layout(&fixture.renderer, 32, 0.0, 0.0);
    if let Some(cell_width) = cell_width_override {
        text_layout.cell_width = cell_width;
    }
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;
    let viewport = Viewport {
        cell_w,
        cell_h,
        cols: 16,
        rows: 3,
    };

    let make_scene = |text: &str, damage: DamageRegion| {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            text,
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                italic: true,
                ..TextAttributes::default()
            },
        ));
        let section_batch = batch.clone();
        let scene = Scene {
            viewport,
            revision: 2,
            damage,
            selection: None,
            search: None,
            cursor: None,
            layers: vec![SceneLayer {
                z_index: TEXT_LAYER_Z,
                items: vec![DrawItem::Text(batch)],
            }],
        };
        (scene, section_batch)
    };

    let mut images = GpuImageRenderer::new(fixture.gpu.device.clone(), fixture.gpu.queue.clone());

    // Full frame with the overhanging glyph.
    let (_initial, initial_batch) = make_scene(text, DamageRegion::full());
    let (_, initial_geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&initial_batch, text_layout)],
        )
        .expect("initial overhanging glyph render");
    assert!(
        initial_geometry.glyphs.len() >= min_glyphs,
        "{label}: expected at least {min_glyphs} glyph quads, got {}; \
         test glyph rasterized to nothing, cannot exercise overhang",
        initial_geometry.glyphs.len()
    );

    // Partial frame: same cell becomes blank, damage is that cell only.
    let damage = DamageRegion {
        rects: vec![DamageRect::new(
            0,
            0,
            cell_w.ceil() as u32,
            cell_h.ceil() as u32,
        )],
        full: false,
    };
    let (partial, partial_batch) = make_scene(" ", damage);
    images
        .render_scene(
            &mut fixture.renderer,
            &fixture.target,
            CLEAR,
            &[TextSection::new(&partial_batch, text_layout)],
            &partial,
        )
        .expect("partial blank-cell render");

    // Reference: full redraw of the same blank frame on a fresh target.
    let fresh = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 160,
            height: 120,
        },
    )
    .expect("fresh target");
    let (full, full_batch) = make_scene(" ", DamageRegion::full());
    images
        .render_scene(
            &mut fixture.renderer,
            &fresh,
            CLEAR,
            &[TextSection::new(&full_batch, text_layout)],
            &full,
        )
        .expect("full blank-frame render");

    let partial_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("partial readback");
    let full_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fresh).expect("full readback");
    if let Some(index) = partial_pixels
        .iter()
        .zip(&full_pixels)
        .position(|(a, b)| a != b)
    {
        let pixel = index / 4;
        let width = 160usize;
        panic!(
            "{label}: cell damage left glyph overhang outside the damaged cell: \
             first diff at x={} y={} partial={:?} full={:?} (cell {}x{})",
            pixel % width,
            pixel / width,
            &partial_pixels[index - index % 4..][..4],
            &full_pixels[index - index % 4..][..4],
            cell_w,
            cell_h,
        );
    }

    // Direct geometry contract: every quad must stay inside its own cell, like
    // the CPU renderer's blit clip. This catches an overhang even when the
    // overhang happens to land on identical background pixels.
    for glyph in &initial_geometry.glyphs {
        let [x, y, w, h] = glyph.rect;
        assert!(
            x >= 0.0 && y >= 0.0 && x + w <= cell_w + 0.01 && y + h <= cell_h + 0.01,
            "{label}: glyph quad {:?} must be clipped to its {}x{} cell",
            glyph.rect,
            cell_w,
            cell_h
        );
    }
}

#[test]
fn overhanging_glyph_does_not_survive_cell_damage() {
    assert_overhanging_glyph_damage_matches_full("M", Some(6.0), 1, "overhanging base glyph");
}

#[test]
fn overhanging_combining_mark_is_clipped_to_base_cell_damage() {
    // The mark is zero-width and centered on the base glyph's ink, so its
    // bitmap is the one most likely to cross the cell edge in normal layouts.
    // Normal 32px grid: the base `M` fits its cell, but the centered mark's
    // bitmap extends past the cell's right edge, which is exactly the residue
    // this regression must keep from surviving a single-cell damage pass.
    assert_overhanging_glyph_damage_matches_full("M\u{0301}", None, 2, "combining mark");
}

/// Multi-page rollover: the atlas must open page 1 instead of resetting when
/// the first page fills. `AtlasConfig::new` keeps one page for the overflow
/// tests; this test opts into four pages explicitly.
#[test]
fn multi_page_atlas_rolls_pages_without_reset_or_eviction() {
    let mut fixture = fixture_with_atlas(200, 120, AtlasConfig::new(64, 64).with_pages(4));
    let mut saw_second_page = false;

    for byte in 0x21u8..=0x7e {
        let ch = char::from(byte);
        let mut batch = TextBatch::new(1);
        push_line(
            &mut batch,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes::default(),
        );
        let stats = fixture
            .renderer
            .render(
                &fixture.target,
                CLEAR,
                &[TextSection::new(
                    &batch,
                    layout(&fixture.renderer, 15, 0.0, 0.0),
                )],
            )
            .unwrap_or_else(|error| {
                panic!("frame with {ch:?} failed while rolling atlas pages: {error}")
            });
        assert_eq!(
            stats.atlas_page_evictions, 0,
            "four 64x64 pages must not evict while rolling to the second page"
        );
        assert_eq!(stats.atlas_resets, 0);
        assert_eq!(stats.atlas_pages_capacity, 4);
        assert_eq!(stats.atlas_gpu_bytes, 4 * 64 * 64);
        if stats.atlas_pages_active >= 2 {
            saw_second_page = true;
            break;
        }
    }

    assert!(
        saw_second_page,
        "the 64x64 first page never filled; the test is not exercising rollover"
    );
    assert_eq!(fixture.renderer.atlas_stats().pages_capacity, 4);
    assert_eq!(fixture.renderer.atlas_stats().full_errors, 0);
}

/// Once every page is full, a new glyph must recycle the least-recently-used
/// page as a whole, drop its directory entries, and keep sampling the right
/// layer/UVs. GPU output is compared against the CPU reference, which reads the
/// same per-page mirrors.
#[test]
fn atlas_evicts_lru_page_and_reference_stays_consistent() {
    // 48x48 pages fill quickly at 15px, so the 94-character ASCII sweep forces
    // eviction with only two layers.
    let mut fixture = fixture_with_atlas(240, 120, AtlasConfig::new(48, 48).with_pages(2));
    let mut evicted = false;

    for byte in 0x21u8..=0x7e {
        let ch = char::from(byte);
        let mut batch = TextBatch::new(1);
        push_line(
            &mut batch,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes::default(),
        );
        fixture
            .renderer
            .render(
                &fixture.target,
                CLEAR,
                &[TextSection::new(
                    &batch,
                    layout(&fixture.renderer, 15, 0.0, 0.0),
                )],
            )
            .unwrap_or_else(|error| panic!("frame with {ch:?} failed after eviction: {error}"));
        if fixture.renderer.atlas_stats().page_evictions > 0 {
            evicted = true;
            break;
        }
    }

    assert!(
        evicted,
        "two 48x48 pages never evicted; the test is not exercising whole-page LRU"
    );
    let stats = fixture.renderer.atlas_stats();
    assert_eq!(stats.pages_capacity, 2);
    assert_eq!(stats.pages_active, 2);
    assert_eq!(stats.resets, 0, "eviction should avoid a full reset");
    assert!(stats.full_errors == 0);

    // Mix cached glyphs (possibly on either page) with new ones and compare GPU
    // output against the CPU reference compositor, which now samples per page.
    let mut batch = TextBatch::new(1);
    push_line(
        &mut batch,
        0,
        "abcXYZ019 ~!?",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    );
    let text_layout = layout(&fixture.renderer, 15, 4.0, 4.0);
    let diff = render_and_compare(
        &mut fixture,
        "atlas-eviction",
        "after-eviction",
        &[TextSection::new(&batch, text_layout)],
    );
    assert_tight_match(&diff, "atlas eviction");
}

/// The damage path must keep working after a whole-page eviction: a stale UV /
/// wrong-layer instance would leave residue in the partial target and differ
/// from a fresh full redraw.
#[test]
fn damaged_redraw_after_eviction_matches_full_redraw() {
    let mut fixture = fixture_with_atlas(240, 80, AtlasConfig::new(48, 48).with_pages(2));
    // Force at least one eviction before the damage comparison.
    for byte in 0x21u8..=0x7e {
        let ch = char::from(byte);
        let mut batch = TextBatch::new(1);
        push_line(
            &mut batch,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes::default(),
        );
        fixture
            .renderer
            .render(
                &fixture.target,
                CLEAR,
                &[TextSection::new(
                    &batch,
                    layout(&fixture.renderer, 15, 0.0, 0.0),
                )],
            )
            .expect("render before eviction");
        if fixture.renderer.atlas_stats().page_evictions > 0 {
            break;
        }
    }
    assert!(
        fixture.renderer.atlas_stats().page_evictions > 0,
        "expected a whole-page eviction before the damage check"
    );

    let text_layout = layout(&fixture.renderer, 15, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;
    let make_batch = |row0: &str| {
        let mut batch = TextBatch::new(1);
        push_line(
            &mut batch,
            0,
            row0,
            0x00ff_ffff,
            0x0011_2233,
            TextAttributes::default(),
        );
        push_line(
            &mut batch,
            1,
            "BBBB",
            0x00ff_ffff,
            0x0011_2233,
            TextAttributes::default(),
        );
        batch
    };
    let initial = make_batch("AAAA");
    let partial = make_batch("CCCC");
    let fresh = make_batch("CCCC");

    // Establish the baseline full frame.
    fixture
        .renderer
        .render(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&initial, text_layout)],
        )
        .expect("initial full frame");

    // Repaint only row 0 (the changed cells) through the damage path.
    let prepared = fixture
        .renderer
        .prepare(&fixture.target, &[TextSection::new(&partial, text_layout)])
        .expect("prepare partial frame");
    let rect = [0, 0, (cell_w * 4.0).ceil() as u32, cell_h.ceil() as u32];
    let mut calls = fixture
        .renderer
        .draw_backgrounds_damaged(&fixture.target, CLEAR, &prepared, rect)
        .expect("damaged backgrounds");
    calls += fixture
        .renderer
        .draw_glyphs_damaged(&fixture.target, &prepared, rect)
        .expect("damaged glyphs");
    fixture.renderer.finish(prepared, calls, 1);

    // Same content, full redraw into a fresh target.
    let full_target = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 240,
            height: 80,
        },
    )
    .expect("fresh target");
    fixture
        .renderer
        .render(
            &full_target,
            CLEAR,
            &[TextSection::new(&fresh, text_layout)],
        )
        .expect("fresh full frame");

    let partial_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("read damaged target");
    let full_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &full_target)
        .expect("read full target");
    assert_eq!(
        partial_pixels, full_pixels,
        "damaged redraw after atlas eviction must match a full redraw"
    );
}

/// A long-lived process can exhaust a single-page atlas (CJK + italic +
/// several px sizes + fallback faces). With whole-page LRU eviction the atlas
/// now recycles that page instead of failing: rendering must stay alive across
/// the whole ASCII sweep, with no reset/error and no stale UVs.
#[test]
fn single_page_atlas_evicts_instead_of_disabling_the_renderer() {
    // Deliberately tiny atlas: AtlasConfig::new keeps pages = 1.
    let mut fixture = fixture_with_atlas(64, 64, AtlasConfig::new(64, 64));
    let mut saw_eviction = false;

    for byte in 0x21u8..=0x7e {
        let ch = char::from(byte);
        let mut batch = TextBatch::new(1);
        push_line(
            &mut batch,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes::default(),
        );
        let section = TextSection::new(&batch, layout(&fixture.renderer, 15, 0.0, 0.0));
        fixture
            .renderer
            .render(&fixture.target, CLEAR, &[section])
            .unwrap_or_else(|error| {
                panic!("frame with {ch:?} failed after the atlas page filled: {error}")
            });
        if fixture.renderer.atlas_stats().page_evictions > 0 {
            saw_eviction = true;
        }
    }

    assert!(
        saw_eviction,
        "the single 64x64 page never filled; the test is not exercising eviction"
    );
    let atlas_stats = fixture.renderer.atlas_stats();
    assert_eq!(
        atlas_stats.pages_capacity, 1,
        "AtlasConfig::new must keep the single-page behavior"
    );
    assert_eq!(
        atlas_stats.resets, 0,
        "LRU eviction must handle ordinary single-page growth without resetting"
    );
    assert_eq!(atlas_stats.full_errors, 0);

    // The recycled page must still paint ink, not a blank target or stale UVs.
    let pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read back the target after page eviction");
    let clear = [
        CLEAR[0] as i32,
        CLEAR[1] as i32,
        CLEAR[2] as i32,
        CLEAR[3] as i32,
    ];
    let inked = pixels
        .chunks_exact(4)
        .filter(|p| {
            let p = [p[0] as i32, p[1] as i32, p[2] as i32, p[3] as i32];
            p != clear
        })
        .count();
    assert!(
        inked > 0,
        "the frame after an atlas reset painted no glyph pixels (atlas reset left a blank atlas)"
    );
}

/// Single-page reset fallback: when the page is pinned by a cache hit, a new
/// glyph cannot be evicted and `GlyphAtlas::ensure` returns `Full`. The renderer
/// resets and retries the frame; the retried frame only contains the visible
/// glyphs, so it fits an empty page. This exercises the reset path end-to-end at
/// the atlas API level (the renderer-level overflow test above covers the
/// failure case where even an empty page cannot fit the frame).
#[test]
fn single_page_pinned_overflow_resets_and_retries_successfully() {
    let gpu = test_gpu();
    let font = discover_font_path().expect("system font");
    let mut atlas = GlyphAtlas::from_path(&gpu.device, &gpu.queue, &font, AtlasConfig::new(64, 64))
        .expect("create single-page atlas");
    let px = 15u16;
    let style = FontStyle::Regular;

    // Pin the page through one cached glyph, then allocate new glyphs until the
    // page cannot fit another one. Because the cached glyph pins the page, the
    // allocator cannot evict; the next allocation must surface `Full`.
    let pinned = 'A';
    let mut failed = None;
    for byte in 0x21u8..=0x7e {
        let ch = char::from(byte);
        atlas.begin_frame();
        atlas.ensure(pinned, px, style).expect("pin cached glyph");
        match atlas.ensure(ch, px, style) {
            Ok(_) => {}
            Err(AtlasError::Full { .. }) => {
                failed = Some(ch);
                break;
            }
            Err(error) => panic!("unexpected atlas error: {error}"),
        }
    }
    let failed = failed.expect("a pinned 64x64 page must eventually overflow");

    // Renderer behavior: drop the cache, retry the same visible glyphs once.
    atlas.reset();
    atlas.begin_frame();
    atlas
        .ensure(pinned, px, style)
        .expect("pinned glyph after reset");
    atlas
        .ensure(failed, px, style)
        .expect("failed glyph after reset");
    let stats = atlas.stats();
    assert_eq!(stats.resets, 1);
    assert_eq!(stats.pages_active, 1);
    assert_eq!(stats.pages_capacity, 1);
}

/// DejaVu Sans Mono has no substitutions for the code punctuation used here,
/// so enabling shaping must leave the exact per-character geometry and pixels.
#[test]
fn shaping_disabled_matches_per_char_for_no_ligature_font() {
    let Some(font) = explicit_font(&[
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
        "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
    ]) else {
        eprintln!("skip: no DejaVu Sans Mono installed");
        return;
    };
    let mut disabled = fixture_with_font(240, 100, &font, AtlasConfig::default());
    let mut enabled =
        fixture_with_font(240, 100, &font, AtlasConfig::default().with_ligatures(true));
    assert!(!disabled.renderer.ligatures_enabled());
    assert!(enabled.renderer.ligatures_enabled());

    let mut batch = TextBatch::new(1);
    push_line(
        &mut batch,
        0,
        "=> != -> == === <=> [a] (b)",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    );
    let disabled_layout = layout(&disabled.renderer, 22, 0.0, 0.0);
    let enabled_layout = layout(&enabled.renderer, 22, 0.0, 0.0);
    assert_eq!(disabled_layout, enabled_layout);

    let (disabled_stats, disabled_geometry) = disabled
        .renderer
        .render_with_geometry(
            &disabled.target,
            CLEAR,
            &[TextSection::new(&batch, disabled_layout)],
        )
        .expect("render shaping-disabled frame");
    let (enabled_stats, enabled_geometry) = enabled
        .renderer
        .render_with_geometry(
            &enabled.target,
            CLEAR,
            &[TextSection::new(&batch, enabled_layout)],
        )
        .expect("render shaping-enabled frame");

    assert_eq!(disabled_stats.ligature_quads, 0);
    assert_eq!(disabled_stats.suppressed_cells, 0);
    assert_eq!(
        enabled_stats.ligature_quads, 0,
        "DejaVu has no substitutions for this text"
    );
    assert_eq!(enabled_stats.suppressed_cells, 0);
    assert_eq!(disabled_stats.glyph_quads, enabled_stats.glyph_quads);
    assert_eq!(
        disabled_geometry.glyphs, enabled_geometry.glyphs,
        "enabled shaping must degrade to the per-character instances"
    );

    let disabled_pixels =
        read_target_rgba8(&disabled.gpu.device, &disabled.gpu.queue, &disabled.target)
            .expect("read disabled frame");
    let enabled_pixels =
        read_target_rgba8(&enabled.gpu.device, &enabled.gpu.queue, &enabled.target)
            .expect("read enabled frame");
    assert_eq!(
        disabled_pixels, enabled_pixels,
        "no-ligature font must be byte-identical with shaping enabled"
    );
}

/// JetBrains Mono implements `=>` as a contextual substitution: `=` becomes an
/// empty glyph and `>` becomes a ligature glyph whose ink has a negative bearing
/// into the previous cell. The renderer must draw exactly one visible quad
/// spanning both cells, keep the second cell's selection background, and leave
/// the per-character path when shaping is disabled.
#[test]
fn jetbrains_mono_contextual_ligature_spans_two_cells() {
    let Some(font) = explicit_font(&[
        "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
        "/usr/share/fonts/truetype/fira-code/FiraCode-Regular.ttf",
        "/usr/share/fonts/truetype/cascadia-code/CascadiaCode.ttf",
    ]) else {
        eprintln!("skip: no programming-ligature monospace font installed");
        return;
    };
    let mut fixture =
        fixture_with_font(160, 80, &font, AtlasConfig::default().with_ligatures(true));
    let text_layout = layout(&fixture.renderer, 22, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;

    let normal_bg = 0x0010_1218;
    let selection_bg = 0x00cc_2222;
    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "=",
        0x00ff_ffff,
        normal_bg,
        TextAttributes::default(),
    ));
    batch.push(cell(
        0,
        1,
        ">",
        0x00ff_ffff,
        selection_bg,
        TextAttributes {
            selected: true,
            ..TextAttributes::default()
        },
    ));

    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&batch, text_layout)],
        )
        .expect("render ligature frame");
    assert_eq!(stats.cells, 2);
    assert_eq!(stats.ligature_quads, 1, "one shaped ligature group");
    assert_eq!(stats.suppressed_cells, 1, "second cell's glyph is covered");
    assert_eq!(stats.selected_cells, 1);
    assert_eq!(stats.glyph_quads, 1, "exactly one visible shaped glyph");
    assert_eq!(geometry.glyphs.len(), 1);

    let rect = geometry.glyphs[0].rect;
    let second_cell_x = (text_layout.origin_x + cell_w).round();
    assert!(
        rect[0] < second_cell_x && rect[0] + rect[2] > second_cell_x,
        "ligature quad {:?} must cross the cell boundary at x={second_cell_x}",
        rect
    );
    assert!(
        rect[2] > cell_w,
        "ligature quad width {} must exceed one cell ({cell_w})",
        rect[2]
    );

    let pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read ligature frame");
    let pixel = |x: u32, y: u32| -> [u8; 4] {
        let index = ((y * fixture.target.size().width + x) * 4) as usize;
        [
            pixels[index],
            pixels[index + 1],
            pixels[index + 2],
            pixels[index + 3],
        ]
    };
    // Backgrounds stay per cell, including the selection background under the
    // half of the ligature that covers the second column.
    assert_eq!(pixel(1, cell_h as u32 - 2), [16, 18, 24, 255]);
    assert_eq!(
        pixel(cell_w as u32 + 1, cell_h as u32 - 2),
        [204, 34, 34, 255]
    );

    let normal = [16u8, 18, 24, 255];
    let selection = [204u8, 34, 34, 255];
    let mut ink_left = 0u32;
    let mut ink_right = 0u32;
    for y in 0..cell_h as u32 {
        for x in 0..(cell_w as u32 * 2) {
            let background = if x < cell_w as u32 { normal } else { selection };
            if pixel(x, y) != background {
                if x < cell_w as u32 {
                    ink_left += 1;
                } else {
                    ink_right += 1;
                }
            }
        }
    }
    assert!(
        ink_left > 0 && ink_right > 0,
        "ligature ink must be visible in both cells (left={ink_left}, right={ink_right})"
    );

    // GPU matches the CPU reference compositor for the exact shaped geometry.
    let reference = rasterize_reference(
        fixture.target.size().width,
        fixture.target.size().height,
        CLEAR,
        &geometry,
        fixture.renderer.atlas(),
    );
    let diff = compare_rgba(
        fixture.target.size().width,
        fixture.target.size().height,
        &reference.rgba,
        &pixels,
    )
    .expect("compare ligature GPU/CPU");
    assert_tight_match(&diff, "ligature");
    let amplification = diff_rgba(
        fixture.target.size().width,
        fixture.target.size().height,
        &reference.rgba,
        &pixels,
    );
    write_artifacts(
        "ligature",
        "arrow",
        fixture.target.size().width,
        fixture.target.size().height,
        &pixels,
        &reference.rgba,
        &amplification,
    );

    // Disabled shaping keeps two per-character glyphs and visibly differs.
    let mut per_char = fixture_with_font(160, 80, &font, AtlasConfig::default());
    let (per_char_stats, per_char_geometry) = per_char
        .renderer
        .render_with_geometry(
            &per_char.target,
            CLEAR,
            &[TextSection::new(
                &batch,
                layout(&per_char.renderer, 22, 0.0, 0.0),
            )],
        )
        .expect("render per-character frame");
    assert_eq!(per_char_stats.ligature_quads, 0);
    assert_eq!(per_char_geometry.glyphs.len(), 2);
    let per_char_pixels =
        read_target_rgba8(&per_char.gpu.device, &per_char.gpu.queue, &per_char.target)
            .expect("read per-character frame");
    let difference = compare_rgba(
        fixture.target.size().width,
        fixture.target.size().height,
        &per_char_pixels,
        &pixels,
    )
    .expect("compare ligature/per-character");
    assert!(
        difference.differing_pixels > 0,
        "enabling ligatures must change the rendered pixels"
    );

    // A ligature late in a long token must stay anchored to its source cells.
    // The shaper advances by the font's fractional advance (13.2px) while the
    // grid rounds to 13px; accumulating that delta would shift the glyph right
    // by ~2px at column 10.
    let mut long_run = TextBatch::new(2);
    for (col, ch) in "abcdefghij=>".chars().enumerate() {
        long_run.push(cell(
            0,
            col as u16,
            &ch.to_string(),
            0x00ff_ffff,
            normal_bg,
            if ch == '>' {
                TextAttributes {
                    selected: true,
                    ..TextAttributes::default()
                }
            } else {
                TextAttributes::default()
            },
        ));
    }
    // Selection above only changes background; keep foreground identical.
    let (long_stats, long_geometry) = fixture
        .renderer
        .render_with_geometry(
            &fixture.target,
            CLEAR,
            &[TextSection::new(&long_run, text_layout)],
        )
        .expect("render long ligature run");
    assert_eq!(long_stats.ligature_quads, 1);
    let group_x = (text_layout.origin_x + 10.0 * cell_w).round();
    let shifted: Vec<_> = long_geometry
        .glyphs
        .iter()
        .filter(|glyph| glyph.rect[0] + glyph.rect[2] > group_x)
        .collect();
    assert_eq!(
        shifted.len(),
        1,
        "exactly one shaped quad should cover columns 10..12"
    );
    let expected_relative = rect[0] - text_layout.origin_x;
    let actual_relative = shifted[0].rect[0] - group_x;
    assert!(
        (actual_relative - expected_relative).abs() <= 0.01,
        "ligature at column 10 shifted by {}px (expected anchor {}, actual {})",
        actual_relative - expected_relative,
        expected_relative,
        actual_relative
    );
}

/// Shaping makes a ligature's ink span neighbouring cells and may leave ink
/// behind when a later partial repaint damages only one of those cells. The
/// public `GpuImageRenderer::render_scene` entry must expand damaged shaped
/// rows (including previously shaped rows) on its own, so second-cell damage
/// after `=>` becomes `=a` is pixel-identical to a full redraw.
#[test]
fn shaped_ligature_cell_damage_matches_full_redraw() {
    use xtervo_scene::{DamageRect, DamageRegion, DrawItem, Scene, SceneLayer, TEXT_LAYER_Z};

    let Some(font) = explicit_font(&[
        "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
        "/usr/share/fonts/truetype/fira-code/FiraCode-Regular.ttf",
        "/usr/share/fonts/truetype/cascadia-code/CascadiaCode.ttf",
    ]) else {
        eprintln!("skip: no programming-ligature monospace font installed");
        return;
    };
    let mut fixture =
        fixture_with_font(200, 100, &font, AtlasConfig::default().with_ligatures(true));
    let text_layout = layout(&fixture.renderer, 22, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;
    let viewport = Viewport {
        cell_w,
        cell_h,
        cols: 4,
        rows: 2,
    };
    let scene_for = |second: &str, damage: DamageRegion| {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            "=",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes::default(),
        ));
        batch.push(cell(
            0,
            1,
            second,
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes::default(),
        ));
        let section = batch.clone();
        let scene = Scene {
            viewport,
            revision: 2,
            damage,
            selection: None,
            search: None,
            cursor: None,
            layers: vec![SceneLayer {
                z_index: TEXT_LAYER_Z,
                items: vec![DrawItem::Text(batch)],
            }],
        };
        (scene, section)
    };
    let mut images = GpuImageRenderer::new(fixture.gpu.device.clone(), fixture.gpu.queue.clone());
    let render = |renderer: &mut GpuTextRenderer,
                  images: &mut GpuImageRenderer,
                  target: &TextTarget,
                  scene: &Scene,
                  batch: &TextBatch| {
        images
            .render_scene(
                renderer,
                target,
                CLEAR,
                &[TextSection::new(batch, text_layout)],
                scene,
            )
            .expect("render ligature scene");
    };

    let Fixture {
        gpu,
        renderer,
        target,
    } = &mut fixture;
    let mut assert_partial_matches_full =
        |old_second: &str, new_second: &str, damage: DamageRect, label: &str| {
            let (seed_scene, seed_batch) = scene_for(old_second, DamageRegion::full());
            render(renderer, &mut images, target, &seed_scene, &seed_batch);

            let cell_damage = DamageRegion {
                rects: vec![damage],
                full: false,
            };
            let (partial_scene, partial_batch) = scene_for(new_second, cell_damage);
            render(
                renderer,
                &mut images,
                target,
                &partial_scene,
                &partial_batch,
            );

            let fresh = TextTarget::new(
                &gpu.device,
                PhysicalSize {
                    width: 200,
                    height: 100,
                },
            )
            .expect("fresh target");
            let (full_scene, full_batch) = scene_for(new_second, DamageRegion::full());
            render(renderer, &mut images, &fresh, &full_scene, &full_batch);

            let partial_pixels = read_target_rgba8(&gpu.device, &gpu.queue, target)
                .expect("read partial shaped frame");
            let full_pixels =
                read_target_rgba8(&gpu.device, &gpu.queue, &fresh).expect("read full frame");
            let difference = compare_rgba(200, 100, &partial_pixels, &full_pixels)
                .expect("compare partial and full shaped frames");
            assert_eq!(difference.differing_pixels, 0, "{label}");
            assert_eq!(partial_pixels, full_pixels, "{label}");
        };

    let second_cell = DamageRect::new(
        cell_w.ceil() as u32,
        0,
        cell_w.ceil() as u32,
        cell_h.ceil() as u32,
    );
    let first_cell = DamageRect::new(0, 0, cell_w.ceil() as u32, cell_h.ceil() as u32);

    // The ligature disappears (`=>` -> `=a`): damage on the changed cell must
    // also repaint the stale half of the old ligature in its neighbour.
    assert_partial_matches_full(
        ">",
        "a",
        second_cell,
        "second-cell damage after a ligature disappears must match full redraw",
    );
    assert_partial_matches_full(
        ">",
        "a",
        first_cell,
        "first-cell damage after a ligature disappears must match full redraw",
    );
    // A ligature appears (`=a` -> `=>`): the new multi-cell glyph must not be
    // clipped to the damaged cell.
    assert_partial_matches_full(
        "a",
        ">",
        second_cell,
        "second-cell damage when a ligature appears must match full redraw",
    );

    shaped_ligature_previous_ink_survives_partial_frames_without_that_row();
}

/// The app filters `TextBatch` cells to damaged rows before calling
/// `render_scene`. A partial frame that omits an undamaged shaped row must not
/// erase that row's tracked ligature footprint: a later cell-sized damage on
/// the row must still invalidate the old ligature ink. Runs inside
/// `shaped_ligature_cell_damage_matches_full_redraw` so shaping tests do not
/// add another concurrent llvmpipe client to the timing-sensitive suite.
fn shaped_ligature_previous_ink_survives_partial_frames_without_that_row() {
    use xtervo_scene::{DamageRect, DamageRegion, DrawItem, Scene, SceneLayer, TEXT_LAYER_Z};

    let Some(font) = explicit_font(&[
        "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
        "/usr/share/fonts/truetype/fira-code/FiraCode-Regular.ttf",
        "/usr/share/fonts/truetype/cascadia-code/CascadiaCode.ttf",
    ]) else {
        eprintln!("skip: no programming-ligature monospace font installed");
        return;
    };
    let mut fixture =
        fixture_with_font(200, 100, &font, AtlasConfig::default().with_ligatures(true));
    let text_layout = layout(&fixture.renderer, 22, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;
    let viewport = Viewport {
        cell_w,
        cell_h,
        cols: 4,
        rows: 2,
    };
    let scene_for = |row0_second: Option<&str>, row1: Option<&str>, damage: DamageRegion| {
        let mut batch = TextBatch::new(1);
        if let Some(second) = row0_second {
            batch.push(cell(
                0,
                0,
                "=",
                0x00ff_ffff,
                CLEAR_RGB,
                TextAttributes::default(),
            ));
            batch.push(cell(
                0,
                1,
                second,
                0x00ff_ffff,
                CLEAR_RGB,
                TextAttributes::default(),
            ));
        }
        if let Some(row1) = row1 {
            push_line(
                &mut batch,
                1,
                row1,
                0x00ff_ffff,
                CLEAR_RGB,
                TextAttributes::default(),
            );
        }
        let section = batch.clone();
        let scene = Scene {
            viewport,
            revision: 3,
            damage,
            selection: None,
            search: None,
            cursor: None,
            layers: vec![SceneLayer {
                z_index: TEXT_LAYER_Z,
                items: vec![DrawItem::Text(batch)],
            }],
        };
        (scene, section)
    };
    let mut images = GpuImageRenderer::new(fixture.gpu.device.clone(), fixture.gpu.queue.clone());
    let render = |renderer: &mut GpuTextRenderer,
                  images: &mut GpuImageRenderer,
                  target: &TextTarget,
                  scene: &Scene,
                  batch: &TextBatch| {
        images
            .render_scene(
                renderer,
                target,
                CLEAR,
                &[TextSection::new(batch, text_layout)],
                scene,
            )
            .expect("render ligature scene");
    };

    // Initial full frame: row 0 has the `=>` ligature, row 1 has `x`.
    let (initial_scene, initial_batch) = scene_for(Some(">"), Some("x"), DamageRegion::full());
    render(
        &mut fixture.renderer,
        &mut images,
        &fixture.target,
        &initial_scene,
        &initial_batch,
    );

    // App-style partial frame touching only row 1 (`x` -> `y`); the batch
    // contains row 1 cells only.
    let row1_damage = DamageRegion {
        rects: vec![DamageRect::new(
            0,
            cell_h.ceil() as u32,
            cell_w.ceil() as u32,
            cell_h.ceil() as u32,
        )],
        full: false,
    };
    let (row1_scene, row1_batch) = scene_for(None, Some("y"), row1_damage);
    render(
        &mut fixture.renderer,
        &mut images,
        &fixture.target,
        &row1_scene,
        &row1_batch,
    );

    // Later partial frame changes row 0 `=>` -> `=a` with second-cell damage,
    // again passing only the damaged row's cells.
    let row0_damage = DamageRegion {
        rects: vec![DamageRect::new(
            cell_w.ceil() as u32,
            0,
            cell_w.ceil() as u32,
            cell_h.ceil() as u32,
        )],
        full: false,
    };
    let (row0_scene, row0_batch) = scene_for(Some("a"), None, row0_damage);
    render(
        &mut fixture.renderer,
        &mut images,
        &fixture.target,
        &row0_scene,
        &row0_batch,
    );

    let fresh = TextTarget::new(
        &fixture.gpu.device,
        PhysicalSize {
            width: 200,
            height: 100,
        },
    )
    .expect("fresh target");
    let (full_scene, full_batch) = scene_for(Some("a"), Some("y"), DamageRegion::full());
    render(
        &mut fixture.renderer,
        &mut images,
        &fresh,
        &full_scene,
        &full_batch,
    );

    let partial_pixels =
        read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
            .expect("read partial shaped frame");
    let full_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fresh)
        .expect("read full frame");
    assert_eq!(
        partial_pixels, full_pixels,
        "cell damage after an intervening partial frame must match full redraw"
    );
}

/// Enabling shaping must not touch wide/CJK, combining, fallback or spacer
/// cells: they keep the exact per-character path and pixels of the default
/// renderer.
#[test]
fn shaping_keeps_wide_cjk_combining_and_fallback_cells_unchanged() {
    let Some(font) = explicit_font(&[
        "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
        "/usr/share/fonts/truetype/fira-code/FiraCode-Regular.ttf",
        "/usr/share/fonts/truetype/cascadia-code/CascadiaCode.ttf",
    ]) else {
        eprintln!("skip: no programming-ligature monospace font installed");
        return;
    };
    let mut enabled =
        fixture_with_font(260, 100, &font, AtlasConfig::default().with_ligatures(true));
    let mut disabled = fixture_with_font(260, 100, &font, AtlasConfig::default());
    let enabled_layout = layout(&enabled.renderer, 22, 0.0, 0.0);
    let disabled_layout = layout(&disabled.renderer, 22, 0.0, 0.0);
    assert_eq!(enabled_layout, disabled_layout);

    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "你",
        0x00ff_ffff,
        0x0010_1218,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    batch.push(cell(
        0,
        1,
        " ",
        0x00ff_ffff,
        0x0010_1218,
        TextAttributes {
            wide_spacer: true,
            ..TextAttributes::default()
        },
    ));
    batch.push(cell(
        0,
        2,
        "e\u{0301}",
        0x00ff_ffff,
        0x0010_1218,
        TextAttributes::default(),
    ));
    batch.push(cell(
        0,
        3,
        "→",
        0x00ff_ffff,
        0x0010_1218,
        TextAttributes::default(),
    ));

    let (enabled_stats, enabled_geometry) = enabled
        .renderer
        .render_with_geometry(
            &enabled.target,
            CLEAR,
            &[TextSection::new(&batch, enabled_layout)],
        )
        .expect("render enabled fallback cells");
    let (disabled_stats, disabled_geometry) = disabled
        .renderer
        .render_with_geometry(
            &disabled.target,
            CLEAR,
            &[TextSection::new(&batch, disabled_layout)],
        )
        .expect("render disabled fallback cells");
    assert_eq!(enabled_stats.ligature_quads, 0);
    assert_eq!(enabled_stats.suppressed_cells, 0);
    assert_eq!(enabled_stats.cells, disabled_stats.cells);
    assert_eq!(enabled_stats.wide_cells, disabled_stats.wide_cells);
    assert_eq!(
        enabled_stats.wide_spacer_cells,
        disabled_stats.wide_spacer_cells
    );
    assert_eq!(
        enabled_stats.fallback_glyphs,
        disabled_stats.fallback_glyphs
    );
    assert_eq!(enabled_stats.missing_glyphs, disabled_stats.missing_glyphs);
    assert_eq!(
        enabled_geometry.glyphs, disabled_geometry.glyphs,
        "non-ASCII/wide/combining cells must take the per-character path"
    );
    let enabled_pixels =
        read_target_rgba8(&enabled.gpu.device, &enabled.gpu.queue, &enabled.target)
            .expect("read enabled fallback frame");
    let disabled_pixels =
        read_target_rgba8(&disabled.gpu.device, &disabled.gpu.queue, &disabled.target)
            .expect("read disabled fallback frame");
    assert_eq!(enabled_pixels, disabled_pixels);
}

const COLR_V0_FIXTURE: &[u8] = include_bytes!("fixtures/colr-v0-test.ttf");
const COLR_V1_FIXTURE: &[u8] = include_bytes!("fixtures/colr-v1-test.ttf");
const COLR_V1_OVERSIZED_FIXTURE: &[u8] = include_bytes!("fixtures/colr-v1-oversized-test.ttf");
const SVG_FIXTURE: &[u8] = include_bytes!("fixtures/svg-test.ttf");
const SVG_SHARED_FIXTURE: &[u8] = include_bytes!("fixtures/svg-shared-test.ttf");
const SVG_DEFS_FIXTURE: &[u8] = include_bytes!("fixtures/svg-defs-test.ttf");

#[derive(Default, Debug)]
struct ColorPixelCounts {
    red: usize,
    blue: usize,
    white: usize,
    magenta: usize,
    green: usize,
    yellow: usize,
    colored: usize,
}

fn color_pixel_counts(pixels: &[u8]) -> ColorPixelCounts {
    let mut counts = ColorPixelCounts::default();
    for px in pixels.chunks_exact(4) {
        if px[3] == 0 {
            continue;
        }
        let (r, g, b) = (px[0], px[1], px[2]);
        if r > 180 && g < 70 && b < 70 {
            counts.red += 1;
        }
        if b > 180 && r < 70 && g < 70 {
            counts.blue += 1;
        }
        if r > 200 && g > 200 && b > 200 {
            counts.white += 1;
        }
        if r > 180 && b > 180 && g < 80 {
            counts.magenta += 1;
        }
        if g > 180 && r < 70 && b < 70 {
            counts.green += 1;
        }
        if r > 180 && g > 180 && b < 80 {
            counts.yellow += 1;
        }
        if r.abs_diff(g) > 16 || g.abs_diff(b) > 16 || r.abs_diff(b) > 16 {
            counts.colored += 1;
        }
    }
    counts
}

fn fixture_with_font_bytes(
    width: u32,
    height: u32,
    bytes: Vec<u8>,
    source: &str,
    atlas_config: AtlasConfig,
) -> Fixture {
    let gpu = test_gpu();
    let renderer = GpuTextRenderer::with_font_bytes(
        gpu.device.clone(),
        gpu.queue.clone(),
        bytes,
        source,
        atlas_config,
    )
    .expect("create in-memory-color-font renderer");
    let target =
        TextTarget::new(&gpu.device, PhysicalSize { width, height }).expect("create text target");
    Fixture {
        gpu,
        renderer,
        target,
    }
}

fn color_counts(pixels: &[u8]) -> (usize, usize, usize, usize) {
    let (mut red, mut blue, mut white, mut colored) = (0, 0, 0, 0);
    for px in pixels.chunks_exact(4) {
        if px[3] == 0 {
            continue;
        }
        if px[0] > 200 && px[1] < 60 && px[2] < 60 {
            red += 1;
        }
        if px[2] > 200 && px[0] < 60 && px[1] < 60 {
            blue += 1;
        }
        if px[0] > 200 && px[1] > 200 && px[2] > 200 {
            white += 1;
        }
        if px[0].abs_diff(px[1]) > 16 || px[1].abs_diff(px[2]) > 16 || px[0].abs_diff(px[2]) > 16 {
            colored += 1;
        }
    }
    (red, blue, white, colored)
}

/// Slice C: a COLR v0 layered glyph must render RGBA color on the GPU from
/// the lazily created separate color atlas, match the CPU reference, and be
/// cached across frames without re-uploading.
#[test]
fn colr_v0_glyph_renders_rgba_color_on_gpu_and_matches_reference() {
    let mut fixture = fixture_with_font_bytes(
        96,
        64,
        COLR_V0_FIXTURE.to_vec(),
        "colr-v0-test.ttf",
        AtlasConfig::default(),
    );
    assert!(fixture.renderer.atlas().color_enabled());
    assert_eq!(
        fixture.renderer.atlas().color_gpu_bytes(),
        0,
        "lazy before first color glyph"
    );
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;

    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "\u{1F600}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    batch.push(cell(
        0,
        1,
        "",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide_spacer: true,
            ..TextAttributes::default()
        },
    ));
    let section = TextSection::new(&batch, text_layout);
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(&fixture.target, CLEAR, &[section])
        .expect("render COLR v0 frame");
    assert_eq!(stats.color_glyphs, 1);
    assert_eq!(
        stats.glyph_quads, 1,
        "one RGBA color quad, no mono outline quad"
    );
    assert_eq!(stats.atlas_color_uploads, 1);
    assert_eq!(
        stats.atlas_color_uploaded_bytes,
        u64::from(geometry.glyphs[0].rect[2] as u32)
            * u64::from(geometry.glyphs[0].rect[3] as u32)
            * 4,
        "upload is the glyph rectangle, never the atlas/framebuffer"
    );
    assert_eq!(geometry.glyphs[0].color_mode, 1);
    assert!(geometry.glyphs[0].page == 0);
    assert_eq!(fixture.renderer.atlas().color_gpu_bytes(), 4 * 1024 * 1024);
    assert_eq!(fixture.renderer.atlas().color_pages_capacity(), 1);
    assert_eq!(fixture.renderer.atlas().color_pages_active(), 1);
    assert_eq!(fixture.renderer.atlas().color_cached_glyph_count(), 1);
    // Default R8 mono atlas (4 MiB) + lazy RGBA color atlas (4 MiB).
    assert_eq!(stats.atlas_gpu_bytes, 8 * 1024 * 1024);

    let gpu_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read COLR frame");
    let (red, blue, white, colored) = color_counts(&gpu_pixels);
    assert!(red > 10, "COLR red layer missing: {red}");
    assert!(blue > 10, "COLR blue layer missing: {blue}");
    assert!(white > 0, "COLR white overlay missing: {white}");
    assert!(colored > 20);
    // Color stays inside the two-cell wide glyph box.
    let gx = (2.0 * cell_w).ceil() as usize;
    for y in 0..gpu_pixels.len() / (96 * 4) {
        for x in gx..96 {
            let offset = (y * 96 + x) * 4;
            assert_eq!(
                &gpu_pixels[offset..offset + 3],
                &CLEAR[..3],
                "color glyph leaked into neighbor cell at ({x},{y})"
            );
        }
    }
    // Cell height bound too.
    let gy = (cell_h.ceil() as usize).min(64);
    for y in gy..64 {
        for x in 0..96 {
            let offset = (y * 96 + x) * 4;
            assert_eq!(
                &gpu_pixels[offset..offset + 3],
                &CLEAR[..3],
                "color glyph leaked below its row at ({x},{y})"
            );
        }
    }

    let reference = rasterize_reference(
        fixture.target.size().width,
        fixture.target.size().height,
        CLEAR,
        &geometry,
        fixture.renderer.atlas(),
    );
    let diff = compare_rgba(96, 64, &reference.rgba, &gpu_pixels).expect("color reference compare");
    assert_tight_match(&diff, "colr-v0 color glyph");
    assert!(
        reference.glyph_pixels > 50,
        "CPU reference touched no color pixels"
    );

    // Second frame reuses the cached RGBA slot: no upload, identical pixels.
    let stats2 = fixture
        .renderer
        .render(&fixture.target, CLEAR, &[section])
        .expect("second COLR frame");
    assert_eq!(stats2.color_glyphs, 1);
    assert_eq!(stats2.atlas_color_uploads, 0);
    assert_eq!(stats2.atlas_color_uploaded_bytes, 0);
    let again = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read second COLR frame");
    assert_eq!(gpu_pixels, again);
}

/// Disabling color glyphs keeps the exact R8-only path: no color atlas
/// allocation, no color_mode=1 instances, and identical monochrome output for
/// non-color text compared with the default renderer.
#[test]
fn color_disabled_keeps_r8_path_and_non_color_pixels_unchanged() {
    let mut enabled = fixture_with_font_bytes(
        96,
        64,
        COLR_V0_FIXTURE.to_vec(),
        "colr-v0-test.ttf",
        AtlasConfig::default(),
    );
    let mut disabled = fixture_with_font_bytes(
        96,
        64,
        COLR_V0_FIXTURE.to_vec(),
        "colr-v0-test.ttf",
        AtlasConfig::default().with_color_emoji(false),
    );
    assert!(!disabled.renderer.atlas().color_enabled());

    let text_layout = layout(&enabled.renderer, 24, 0.0, 0.0);
    let mut ascii = TextBatch::new(2);
    ascii.push(cell(
        0,
        0,
        "M",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes::default(),
    ));
    let ascii_section = TextSection::new(&ascii, text_layout);
    let (stats_e, geom_e) = enabled
        .renderer
        .render_with_geometry(&enabled.target, CLEAR, &[ascii_section])
        .expect("render ascii color-enabled");
    let (stats_d, geom_d) = disabled
        .renderer
        .render_with_geometry(&disabled.target, CLEAR, &[ascii_section])
        .expect("render ascii color-disabled");
    assert_eq!(stats_e.color_glyphs, 0);
    assert_eq!(stats_d.color_glyphs, 0);
    assert_eq!(geom_e.glyphs, geom_d.glyphs);
    assert!(geom_e.glyphs.iter().all(|g| g.color_mode == 0));
    assert_eq!(
        enabled.renderer.atlas().color_gpu_bytes(),
        0,
        "ASCII-only frame must not allocate the color atlas"
    );
    assert_eq!(stats_e.atlas_gpu_bytes, 4 * 1024 * 1024);
    assert_eq!(stats_d.atlas_gpu_bytes, 4 * 1024 * 1024);
    let pixels_e = read_target_rgba8(&enabled.gpu.device, &enabled.gpu.queue, &enabled.target)
        .expect("read ascii enabled");
    let pixels_d = read_target_rgba8(&disabled.gpu.device, &disabled.gpu.queue, &disabled.target)
        .expect("read ascii disabled");
    assert_eq!(
        pixels_e, pixels_d,
        "non-color path must stay byte-identical"
    );

    // Emoji with color disabled: no RGBA color atlas, no color quads, no
    // red/blue fixture colors. The empty outline (or placeholder) falls back.
    let mut emoji = TextBatch::new(1);
    emoji.push(cell(
        0,
        0,
        "\u{1F600}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    let emoji_section = TextSection::new(&emoji, text_layout);
    let (stats, geom) = disabled
        .renderer
        .render_with_geometry(&disabled.target, CLEAR, &[emoji_section])
        .expect("render disabled color emoji");
    assert_eq!(stats.color_glyphs, 0);
    assert_eq!(disabled.renderer.atlas().color_gpu_bytes(), 0);
    assert!(geom.glyphs.iter().all(|g| g.color_mode == 0));
    let pixels = read_target_rgba8(&disabled.gpu.device, &disabled.gpu.queue, &disabled.target)
        .expect("read disabled emoji");
    let (red, blue, _white, colored) = color_counts(&pixels);
    assert_eq!(red, 0);
    assert_eq!(blue, 0);
    assert_eq!(colored, 0, "color-disabled emoji must stay monochrome");
}

/// The color atlas follows the configured atlas page size; an oversized or
/// impossible color glyph falls back to mono without failing the whole frame
/// or allocating a color atlas.
#[test]
fn color_atlas_budget_and_oversized_glyph_fallback() {
    let mut small = fixture_with_font_bytes(
        64,
        48,
        COLR_V0_FIXTURE.to_vec(),
        "colr-v0-test.ttf",
        AtlasConfig::new(64, 64),
    );
    let text_layout = layout(&small.renderer, 24, 0.0, 0.0);
    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "\u{1F600}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    let stats = small
        .renderer
        .render(
            &small.target,
            CLEAR,
            &[TextSection::new(&batch, text_layout)],
        )
        .expect("render small color atlas");
    assert_eq!(stats.color_glyphs, 1);
    assert_eq!(small.renderer.atlas().color_pages_capacity(), 1);
    assert_eq!(small.renderer.atlas().color_gpu_bytes(), 64 * 64 * 4);
    assert_eq!(stats.atlas_gpu_bytes, 64 * 64 + 64 * 64 * 4);

    let mut too_small = fixture_with_font_bytes(
        64,
        48,
        COLR_V0_FIXTURE.to_vec(),
        "colr-v0-test.ttf",
        AtlasConfig::new(8, 8),
    );
    let stats = too_small
        .renderer
        .render(
            &too_small.target,
            CLEAR,
            &[TextSection::new(&batch, text_layout)],
        )
        .expect("oversized color glyph must not fail the frame");
    assert_eq!(stats.color_glyphs, 0);
    assert_eq!(too_small.renderer.atlas().color_gpu_bytes(), 0);
}

/// Host bitmap color emoji (Noto Color Emoji CBDT/CBLC) render through the GPU
/// color atlas when available; skipped on hosts without that font.
#[test]
fn cbdt_color_emoji_renders_through_gpu_color_atlas() {
    let Some(color_font) = explicit_font(&[
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/opentype/noto/NotoColorEmoji.ttf",
    ]) else {
        eprintln!("skip: no Noto Color Emoji CBDT/CBLC font installed");
        return;
    };
    let Some(font) = explicit_font(&[
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    ]) else {
        eprintln!("skip: no DejaVu Sans Mono installed");
        return;
    };
    let _ = color_font;
    let mut fixture = fixture_with_font(160, 80, &font, AtlasConfig::default());
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "\u{1F600}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    let section = TextSection::new(&batch, text_layout);
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(&fixture.target, CLEAR, &[section])
        .expect("render CBDT emoji");
    assert_eq!(stats.color_glyphs, 1);
    assert_eq!(stats.glyph_quads, 1);
    assert_eq!(geometry.glyphs[0].color_mode, 1);
    let gpu_pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read CBDT emoji");
    let (_red, _blue, _white, colored) = color_counts(&gpu_pixels);
    assert!(colored > 20, "CBDT emoji rendered without color pixels");
    let reference = rasterize_reference(
        fixture.target.size().width,
        fixture.target.size().height,
        CLEAR,
        &geometry,
        fixture.renderer.atlas(),
    );
    let diff = compare_rgba(160, 80, &reference.rgba, &gpu_pixels).expect("CBDT compare");
    assert_tight_match(&diff, "cbdt color emoji");
}

/// Small multi-page color atlas: filling both pages and allocating a third
/// color glyph recycles the least-recently-used unpinned page and drops its
/// directory entries/CPU mirror, while the reference stays consistent.
#[test]
fn color_atlas_evicts_lru_page_and_reference_stays_consistent() {
    let Some(_color_font) = explicit_font(&[
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/opentype/noto/NotoColorEmoji.ttf",
    ]) else {
        eprintln!("skip: no Noto Color Emoji CBDT/CBLC font installed");
        return;
    };
    let Some(font) = explicit_font(&[
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    ]) else {
        eprintln!("skip: no DejaVu Sans Mono installed");
        return;
    };
    let mut fixture =
        fixture_with_font(96, 64, &font, AtlasConfig::new(32, 32).with_color_pages(2));
    // 24px DejaVu cell box fits 28x26 bitmaps inside 32x32 => one per page.
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    for ch in ['\u{1F600}', '\u{1F601}', '\u{1F602}'] {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide: true,
                ..TextAttributes::default()
            },
        ));
        batch.push(cell(
            0,
            1,
            "",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide_spacer: true,
                ..TextAttributes::default()
            },
        ));
        let section = TextSection::new(&batch, text_layout);
        let (stats, geometry) = fixture
            .renderer
            .render_with_geometry(&fixture.target, CLEAR, &[section])
            .expect("render color atlas eviction frame");
        assert_eq!(stats.color_glyphs, 1, "color glyph {ch:?} rendered");
        let gpu_pixels =
            read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
                .expect("read eviction frame");
        let reference = rasterize_reference(
            fixture.target.size().width,
            fixture.target.size().height,
            CLEAR,
            &geometry,
            fixture.renderer.atlas(),
        );
        let diff =
            compare_rgba(96, 64, &reference.rgba, &gpu_pixels).expect("eviction reference compare");
        assert_tight_match(&diff, &format!("color eviction {ch:?}"));
    }
    assert_eq!(fixture.renderer.atlas().color_pages_capacity(), 2);
    assert_eq!(fixture.renderer.atlas().color_pages_active(), 2);
    assert_eq!(fixture.renderer.atlas().color_gpu_bytes(), 2 * 32 * 32 * 4);
    assert!(
        fixture.renderer.atlas().color_page_evictions() >= 1,
        "third color glyph should recycle an unpinned color page"
    );
    assert!(
        fixture.renderer.atlas().color_cached_glyph_count() <= 2,
        "evicted color page entries must be dropped from the directory"
    );
}

/// Slice D: COLR v1 paint graphs (solid layers, linear/radial/sweep
/// gradients, translate transform, Screen composite) render RGBA on the GPU
/// from the shared color atlas, match the CPU reference, stay inside the cell
/// box, cache across frames, and never leak into neighboring cells.
#[test]
fn colr_v1_paints_render_rgba_on_gpu_and_match_reference() {
    let mut fixture = fixture_with_font_bytes(
        96,
        64,
        COLR_V1_FIXTURE.to_vec(),
        "colr-v1-test.ttf",
        AtlasConfig::default(),
    );
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;
    assert_eq!(fixture.renderer.atlas().color_gpu_bytes(), 0);

    for (ch, label) in [
        ('\u{1F600}', "solid-layers"),
        ('\u{1F601}', "linear-gradient-clip"),
        ('\u{1F602}', "translate-screen-composite"),
        ('\u{1F603}', "radial-gradient"),
        ('\u{1F604}', "sweep-gradient"),
    ] {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide: true,
                ..TextAttributes::default()
            },
        ));
        batch.push(cell(
            0,
            1,
            "",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide_spacer: true,
                ..TextAttributes::default()
            },
        ));
        let section = TextSection::new(&batch, text_layout);
        let (stats, geometry) = fixture
            .renderer
            .render_with_geometry(&fixture.target, CLEAR, &[section])
            .expect("render COLR v1 frame");
        assert_eq!(stats.color_glyphs, 1, "{label}: color glyph row");
        assert_eq!(stats.glyph_quads, 1, "{label}: one RGBA color quad");
        assert_eq!(stats.atlas_color_uploads, 1, "{label}: initial upload");
        assert!(
            geometry.glyphs.iter().all(|g| g.color_mode == 1),
            "{label}: instances must sample the color atlas"
        );
        assert_eq!(fixture.renderer.atlas().color_gpu_bytes(), 4 * 1024 * 1024);

        let gpu_pixels =
            read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
                .expect("read COLR v1 frame");
        let counts = color_pixel_counts(&gpu_pixels);
        match ch {
            '\u{1F600}' => {
                assert!(counts.red > 10, "{label}: red layer missing: {counts:?}");
                assert!(counts.blue > 10, "{label}: blue layer missing: {counts:?}");
                assert!(
                    counts.white > 0,
                    "{label}: white overlay missing: {counts:?}"
                );
            }
            '\u{1F601}' => {
                assert!(
                    counts.red > 0 && counts.blue > 0,
                    "{label}: gradient ends missing: {counts:?}"
                );
                assert!(
                    counts.colored > 10,
                    "{label}: gradient interpolation missing: {counts:?}"
                );
            }
            '\u{1F602}' => {
                assert!(counts.red > 0, "{label}: backdrop missing: {counts:?}");
                assert!(
                    counts.magenta > 0,
                    "{label}: Screen overlap magenta missing: {counts:?}"
                );
            }
            '\u{1F603}' => {
                assert!(
                    counts.red > 0 && counts.blue > 0,
                    "{label}: radial gradient missing: {counts:?}"
                );
            }
            '\u{1F604}' => {
                assert!(
                    counts.red > 0 && counts.blue > 0,
                    "{label}: sweep gradient missing: {counts:?}"
                );
            }
            _ => unreachable!(),
        }

        // Stay inside the two-cell glyph box (no leak right or below).
        let gx = (2.0 * cell_w).ceil() as usize;
        let gy = (cell_h.ceil() as usize).min(64);
        for y in 0..64usize {
            for x in 0..96usize {
                if x < gx && y < gy {
                    continue;
                }
                let off = (y * 96 + x) * 4;
                assert_eq!(
                    &gpu_pixels[off..off + 3],
                    &CLEAR[..3],
                    "{label}: color glyph leaked at ({x},{y})"
                );
            }
        }

        let reference = rasterize_reference(
            fixture.target.size().width,
            fixture.target.size().height,
            CLEAR,
            &geometry,
            fixture.renderer.atlas(),
        );
        let diff =
            compare_rgba(96, 64, &reference.rgba, &gpu_pixels).expect("COLR v1 reference compare");
        assert_tight_match(&diff, label);
        assert!(
            reference.glyph_pixels > 5,
            "{label}: CPU reference touched no color pixels"
        );

        if label == "solid-layers" {
            let (stats2, _) = fixture
                .renderer
                .render_with_geometry(&fixture.target, CLEAR, &[section])
                .expect("second COLR v1 frame");
            assert_eq!(stats2.color_glyphs, 1);
            assert_eq!(
                stats2.atlas_color_uploads, 0,
                "cached glyph must not re-upload"
            );
            let again = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
                .expect("read second COLR v1 frame");
            assert_eq!(gpu_pixels, again);
        }
    }
    assert_eq!(fixture.renderer.atlas().color_cached_glyph_count(), 5);
}

/// Slice D: OpenType `SVG ` documents (plain and gzip) render through resvg
/// into the shared RGBA color atlas, match the CPU reference, stay inside the
/// cell box, and malformed docs/disabled color fall back safely.
#[test]
fn svg_glyphs_render_rgba_on_gpu_and_malformed_or_disabled_fall_back() {
    let mut fixture = fixture_with_font_bytes(
        96,
        64,
        SVG_FIXTURE.to_vec(),
        "svg-test.ttf",
        AtlasConfig::default(),
    );
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;
    assert_eq!(fixture.renderer.atlas().color_gpu_bytes(), 0);

    for (ch, label) in [('\u{1F600}', "plain"), ('\u{1F602}', "gzip")] {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide: true,
                ..TextAttributes::default()
            },
        ));
        batch.push(cell(
            0,
            1,
            "",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide_spacer: true,
                ..TextAttributes::default()
            },
        ));
        let section = TextSection::new(&batch, text_layout);
        let (stats, geometry) = fixture
            .renderer
            .render_with_geometry(&fixture.target, CLEAR, &[section])
            .expect("render SVG frame");
        assert_eq!(stats.color_glyphs, 1, "{label}: color glyph row");
        assert_eq!(stats.glyph_quads, 1);
        assert_eq!(stats.atlas_color_uploads, 1);
        assert!(geometry.glyphs.iter().all(|g| g.color_mode == 1));
        let gpu_pixels =
            read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
                .expect("read SVG frame");
        let counts = color_pixel_counts(&gpu_pixels);
        if ch == '\u{1F600}' {
            assert!(counts.red > 50, "{label}: SVG red half missing: {counts:?}");
            assert!(
                counts.blue > 50,
                "{label}: SVG blue half missing: {counts:?}"
            );
            assert!(
                counts.white > 0,
                "{label}: SVG white circle missing: {counts:?}"
            );
        } else {
            assert!(
                counts.yellow > 50,
                "{label}: SVGZ yellow missing: {counts:?}"
            );
            assert!(
                counts.magenta > 10,
                "{label}: SVGZ magenta missing: {counts:?}"
            );
        }
        let gx = (2.0 * cell_w).ceil() as usize;
        let gy = (cell_h.ceil() as usize).min(64);
        for y in 0..64usize {
            for x in 0..96usize {
                if x < gx && y < gy {
                    continue;
                }
                let off = (y * 96 + x) * 4;
                assert_eq!(
                    &gpu_pixels[off..off + 3],
                    &CLEAR[..3],
                    "{label}: SVG glyph leaked at ({x},{y})"
                );
            }
        }
        let reference = rasterize_reference(
            fixture.target.size().width,
            fixture.target.size().height,
            CLEAR,
            &geometry,
            fixture.renderer.atlas(),
        );
        let diff =
            compare_rgba(96, 64, &reference.rgba, &gpu_pixels).expect("SVG reference compare");
        assert_tight_match(&diff, label);
        assert!(reference.glyph_pixels > 5);
    }
    assert_eq!(fixture.renderer.atlas().color_cached_glyph_count(), 2);

    // Malformed SVG document: no color quad/atlas allocation; U+1F601 has a
    // real outline in the fixture (gid 4) so the monochrome fallback draws it.
    // Corrupt the second SVG document (gid 4 / U+1F601) while leaving the
    // first document (gid 3) intact.
    let mut broken = SVG_FIXTURE.to_vec();
    let mut positions = broken
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"<svg")
        .map(|(i, _)| i);
    positions.next();
    let pos = positions.next().expect("fixture contains second <svg");
    broken[pos + 1] = b'x';
    let mut malformed =
        fixture_with_font_bytes(96, 64, broken, "broken-svg.ttf", AtlasConfig::default());
    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "\u{1F601}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    batch.push(cell(
        0,
        1,
        "",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide_spacer: true,
            ..TextAttributes::default()
        },
    ));
    let section = TextSection::new(&batch, text_layout);
    let (stats, geometry) = malformed
        .renderer
        .render_with_geometry(&malformed.target, CLEAR, &[section])
        .expect("render malformed SVG fallback");
    assert_eq!(stats.color_glyphs, 0);
    assert_eq!(malformed.renderer.atlas().color_gpu_bytes(), 0);
    assert!(geometry.glyphs.iter().all(|g| g.color_mode == 0));
    let pixels = read_target_rgba8(
        &malformed.gpu.device,
        &malformed.gpu.queue,
        &malformed.target,
    )
    .expect("read malformed SVG fallback");
    let counts = color_pixel_counts(&pixels);
    assert_eq!(
        counts.colored, 0,
        "malformed SVG fallback must stay monochrome"
    );
    let cell_box_non_clear = pixels
        .chunks_exact(4)
        .enumerate()
        .filter(|(i, px)| {
            let x = (i % 96) as usize;
            let y = (i / 96) as usize;
            x < (2.0 * cell_w).ceil() as usize
                && y < (cell_h.ceil() as usize).min(64)
                && px[..3] != CLEAR[..3]
        })
        .count();
    assert!(
        cell_box_non_clear > 0,
        "malformed SVG font should still draw its monochrome outline fallback"
    );
}

/// Slice D fix: one shared SVG document with `glyph3` (red + white circle)
/// and `glyph4` (green + blue triangle) must render only the requested
/// glyph<ID> element on the GPU, match the CPU reference, and keep each shape
/// inside its cell box.
#[test]
fn svg_shared_document_glyphs_render_own_colors_and_shapes_on_gpu() {
    let mut fixture = fixture_with_font_bytes(
        96,
        64,
        SVG_SHARED_FIXTURE.to_vec(),
        "svg-shared-test.ttf",
        AtlasConfig::default(),
    );
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;

    for (ch, label) in [
        ('\u{1F600}', "shared-glyph3"),
        ('\u{1F601}', "shared-glyph4"),
    ] {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide: true,
                ..TextAttributes::default()
            },
        ));
        batch.push(cell(
            0,
            1,
            "",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide_spacer: true,
                ..TextAttributes::default()
            },
        ));
        let section = TextSection::new(&batch, text_layout);
        let (stats, geometry) = fixture
            .renderer
            .render_with_geometry(&fixture.target, CLEAR, &[section])
            .expect("render shared SVG glyph frame");
        assert_eq!(stats.color_glyphs, 1, "{label}: color glyph row");
        assert_eq!(stats.glyph_quads, 1);
        assert_eq!(stats.atlas_color_uploads, 1);
        assert!(geometry.glyphs.iter().all(|g| g.color_mode == 1));

        let gpu_pixels =
            read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
                .expect("read shared SVG frame");
        let counts = color_pixel_counts(&gpu_pixels);
        if ch == '\u{1F600}' {
            assert!(counts.red > 50, "{label}: red field missing: {counts:?}");
            assert!(
                counts.white > 0,
                "{label}: white circle missing: {counts:?}"
            );
            assert_eq!(counts.green, 0, "{label}: leaked glyph4 green: {counts:?}");
            assert_eq!(counts.blue, 0, "{label}: leaked glyph4 blue: {counts:?}");
        } else {
            assert!(
                counts.green > 50,
                "{label}: green field missing: {counts:?}"
            );
            assert!(
                counts.blue > 10,
                "{label}: blue triangle missing: {counts:?}"
            );
            assert_eq!(counts.red, 0, "{label}: leaked glyph3 red: {counts:?}");
            assert_eq!(counts.white, 0, "{label}: leaked glyph3 white: {counts:?}");
        }

        let gx = (2.0 * cell_w).ceil() as usize;
        let gy = (cell_h.ceil() as usize).min(64);
        for y in 0..64usize {
            for x in 0..96usize {
                if x < gx && y < gy {
                    continue;
                }
                let off = (y * 96 + x) * 4;
                assert_eq!(
                    &gpu_pixels[off..off + 3],
                    &CLEAR[..3],
                    "{label}: shared SVG glyph leaked at ({x},{y})"
                );
            }
        }

        let reference = rasterize_reference(
            fixture.target.size().width,
            fixture.target.size().height,
            CLEAR,
            &geometry,
            fixture.renderer.atlas(),
        );
        let diff = compare_rgba(96, 64, &reference.rgba, &gpu_pixels)
            .expect("shared SVG reference compare");
        assert_tight_match(&diff, label);
        assert!(reference.glyph_pixels > 5);
    }
    assert_eq!(fixture.renderer.atlas().color_cached_glyph_count(), 2);
}

/// Slice D fix: shared SVG document whose `glyph3`/`glyph4` live inside
/// `<defs>` (gradient/CSS styles/shared `<use>` in defs + top-level decoy) must
/// render only the requested glyph via OpenType `<use>` semantics on GPU,
/// match the CPU reference, and keep the top-level decoy out of both cells.
#[test]
fn svg_defs_document_glyphs_render_own_colors_and_shapes_on_gpu() {
    let mut fixture = fixture_with_font_bytes(
        128,
        64,
        SVG_DEFS_FIXTURE.to_vec(),
        "svg-defs-test.ttf",
        AtlasConfig::default(),
    );
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    let cell_w = text_layout.cell_width;
    let cell_h = text_layout.cell_height;

    for (ch, label) in [('\u{1F600}', "defs-glyph3"), ('\u{1F601}', "defs-glyph4")] {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide: true,
                ..TextAttributes::default()
            },
        ));
        batch.push(cell(
            0,
            1,
            "",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide_spacer: true,
                ..TextAttributes::default()
            },
        ));
        let section = TextSection::new(&batch, text_layout);
        let (stats, geometry) = fixture
            .renderer
            .render_with_geometry(&fixture.target, CLEAR, &[section])
            .expect("render defs SVG glyph frame");
        assert_eq!(stats.color_glyphs, 1, "{label}: color glyph row");
        assert_eq!(stats.color_svg, 1, "{label}: SVG format hit counted");
        assert_eq!(
            stats.color_colr_v0 + stats.color_colr_v1 + stats.color_svg + stats.color_bitmap,
            stats.color_glyphs,
            "{label}: per-format counters must sum to color_glyphs"
        );
        assert_eq!(stats.glyph_quads, 1);
        assert_eq!(stats.atlas_color_uploads, 1);
        assert!(geometry.glyphs.iter().all(|g| g.color_mode == 1));

        let gpu_pixels =
            read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
                .expect("read defs SVG frame");
        let counts = color_pixel_counts(&gpu_pixels);
        assert_eq!(
            counts.magenta, 0,
            "{label}: leaked top-level decoy: {counts:?}"
        );
        if ch == '\u{1F600}' {
            assert!(counts.red > 40, "{label}: gradient red missing: {counts:?}");
            assert!(
                counts.blue > 40,
                "{label}: gradient blue missing: {counts:?}"
            );
            assert!(
                counts.white > 0,
                "{label}: shared <use> dot missing: {counts:?}"
            );
            assert_eq!(counts.green, 0, "{label}: leaked glyph4 green: {counts:?}");
        } else {
            assert!(counts.green > 50, "{label}: CSS green missing: {counts:?}");
            assert!(
                counts.blue > 10,
                "{label}: CSS blue triangle missing: {counts:?}"
            );
            assert_eq!(counts.red, 0, "{label}: leaked glyph3 red: {counts:?}");
            assert_eq!(counts.white, 0, "{label}: leaked glyph3 white: {counts:?}");
        }

        let gx = (2.0 * cell_w).ceil() as usize;
        let gy = (cell_h.ceil() as usize).min(64);
        for y in 0..64usize {
            for x in 0..128usize {
                if x < gx && y < gy {
                    continue;
                }
                let off = (y * 128 + x) * 4;
                assert_eq!(
                    &gpu_pixels[off..off + 3],
                    &CLEAR[..3],
                    "{label}: defs SVG glyph leaked at ({x},{y})"
                );
            }
        }

        let reference = rasterize_reference(
            fixture.target.size().width,
            fixture.target.size().height,
            CLEAR,
            &geometry,
            fixture.renderer.atlas(),
        );
        let diff = compare_rgba(128, 64, &reference.rgba, &gpu_pixels)
            .expect("defs SVG reference compare");
        assert_tight_match(&diff, label);
        assert!(reference.glyph_pixels > 5);
    }
    assert_eq!(fixture.renderer.atlas().color_cached_glyph_count(), 2);
    let report = fixture.renderer.color_font_report();
    assert!(
        report.contains("svg-defs-test.ttf#0[SVG]:hits=2"),
        "color font evidence should report SVG source hits: {report}"
    );
}

/// Abusive `<marker>` document is rejected in XML preflight before usvg can
/// expand marker subtrees per path vertex, falling back to monochrome with no
/// color atlas allocation.
#[test]
fn abusive_marker_svg_falls_back_to_monochrome_on_gpu() {
    let mut fixture = fixture_with_font_bytes(
        96,
        64,
        SVG_DEFS_FIXTURE.to_vec(),
        "svg-defs-test.ttf",
        AtlasConfig::default(),
    );
    let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "\u{1F602}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    batch.push(cell(
        0,
        1,
        "",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide_spacer: true,
            ..TextAttributes::default()
        },
    ));
    let section = TextSection::new(&batch, text_layout);
    let (stats, geometry) = fixture
        .renderer
        .render_with_geometry(&fixture.target, CLEAR, &[section])
        .expect("render marker SVG fallback");
    assert_eq!(stats.color_glyphs, 0);
    assert_eq!(stats.color_svg, 0);
    assert_eq!(fixture.renderer.atlas().color_gpu_bytes(), 0);
    assert!(geometry.glyphs.iter().all(|g| g.color_mode == 0));
    let pixels = read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
        .expect("read marker SVG fallback");
    assert_eq!(color_pixel_counts(&pixels).colored, 0);
}

/// Abusive SVG documents (large pattern tile, oversized absolute dimensions)
/// and the exponentially-shaped COLR v1 graph must fall back to monochrome
/// with no color atlas allocation.
#[test]
fn abusive_svg_and_oversized_colr_v1_fall_back_to_monochrome() {
    let mut svg_fixture = fixture_with_font_bytes(
        96,
        64,
        SVG_SHARED_FIXTURE.to_vec(),
        "svg-shared-test.ttf",
        AtlasConfig::default(),
    );
    let text_layout = layout(&svg_fixture.renderer, 24, 0.0, 0.0);
    for (ch, label) in [('\u{1F602}', "pattern"), ('\u{1F603}', "huge-dim")] {
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide: true,
                ..TextAttributes::default()
            },
        ));
        batch.push(cell(
            0,
            1,
            "",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide_spacer: true,
                ..TextAttributes::default()
            },
        ));
        let section = TextSection::new(&batch, text_layout);
        let (stats, geometry) = svg_fixture
            .renderer
            .render_with_geometry(&svg_fixture.target, CLEAR, &[section])
            .expect("render abusive SVG fallback");
        assert_eq!(stats.color_glyphs, 0, "{label}: no color glyph");
        assert_eq!(svg_fixture.renderer.atlas().color_gpu_bytes(), 0);
        assert!(geometry.glyphs.iter().all(|g| g.color_mode == 0));
        let pixels = read_target_rgba8(
            &svg_fixture.gpu.device,
            &svg_fixture.gpu.queue,
            &svg_fixture.target,
        )
        .expect("read abusive SVG fallback");
        assert_eq!(color_pixel_counts(&pixels).colored, 0);
    }

    let mut colr_fixture = fixture_with_font_bytes(
        96,
        64,
        COLR_V1_OVERSIZED_FIXTURE.to_vec(),
        "colr-v1-oversized-test.ttf",
        AtlasConfig::default(),
    );
    let colr_layout = layout(&colr_fixture.renderer, 24, 0.0, 0.0);
    let mut batch = TextBatch::new(1);
    batch.push(cell(
        0,
        0,
        "\u{1F600}",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    ));
    batch.push(cell(
        0,
        1,
        "",
        0x00ff_ffff,
        CLEAR_RGB,
        TextAttributes {
            wide_spacer: true,
            ..TextAttributes::default()
        },
    ));
    let section = TextSection::new(&batch, colr_layout);
    let (stats, geometry) = colr_fixture
        .renderer
        .render_with_geometry(&colr_fixture.target, CLEAR, &[section])
        .expect("render oversized COLR v1 fallback");
    assert_eq!(stats.color_glyphs, 0);
    assert_eq!(colr_fixture.renderer.atlas().color_gpu_bytes(), 0);
    assert!(geometry.glyphs.iter().all(|g| g.color_mode == 0));
    let pixels = read_target_rgba8(
        &colr_fixture.gpu.device,
        &colr_fixture.gpu.queue,
        &colr_fixture.target,
    )
    .expect("read oversized COLR v1 fallback");
    assert_eq!(color_pixel_counts(&pixels).colored, 0);
}

/// Disabled color and tiny color-atlas budgets behave the same for the new
/// COLR v1 and SVG fixtures: no RGBA allocation and safe monochrome fallback.
#[test]
fn colr_v1_and_svg_respect_color_disabled_and_atlas_budget() {
    for (bytes, name, ch) in [
        (COLR_V1_FIXTURE, "colr-v1-test.ttf", '\u{1F600}'),
        (SVG_FIXTURE, "svg-test.ttf", '\u{1F600}'),
    ] {
        let mut disabled = fixture_with_font_bytes(
            96,
            64,
            bytes.to_vec(),
            name,
            AtlasConfig::default().with_color_emoji(false),
        );
        let text_layout = layout(&disabled.renderer, 24, 0.0, 0.0);
        let mut batch = TextBatch::new(1);
        batch.push(cell(
            0,
            0,
            &ch.to_string(),
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide: true,
                ..TextAttributes::default()
            },
        ));
        batch.push(cell(
            0,
            1,
            "",
            0x00ff_ffff,
            CLEAR_RGB,
            TextAttributes {
                wide_spacer: true,
                ..TextAttributes::default()
            },
        ));
        let section = TextSection::new(&batch, text_layout);
        let (stats, geometry) = disabled
            .renderer
            .render_with_geometry(&disabled.target, CLEAR, &[section])
            .expect("render disabled color fixture");
        assert_eq!(stats.color_glyphs, 0, "{name}: disabled color");
        assert_eq!(
            disabled.renderer.atlas().color_gpu_bytes(),
            0,
            "{name}: no RGBA atlas"
        );
        assert!(geometry.glyphs.iter().all(|g| g.color_mode == 0));
        let pixels = read_target_rgba8(&disabled.gpu.device, &disabled.gpu.queue, &disabled.target)
            .expect("read disabled color fixture");
        let counts = color_pixel_counts(&pixels);
        assert_eq!(
            counts.colored, 0,
            "{name}: disabled color stayed monochrome"
        );

        let mut tiny =
            fixture_with_font_bytes(96, 64, bytes.to_vec(), name, AtlasConfig::new(8, 8));
        let text_layout = layout(&tiny.renderer, 24, 0.0, 0.0);
        let section = TextSection::new(&batch, text_layout);
        let stats = tiny
            .renderer
            .render(&tiny.target, CLEAR, &[section])
            .expect("render oversized color glyph");
        assert_eq!(stats.color_glyphs, 0, "{name}: oversized glyph falls back");
        assert_eq!(
            tiny.renderer.atlas().color_gpu_bytes(),
            0,
            "{name}: no atlas allocated"
        );
    }
}

/// Synthetic Slice D fixtures exercise the shared color-atlas whole-page LRU
/// eviction (no dependency on host Noto Color Emoji): one 32x32 color page
/// holds one rendered glyph, so the second glyph recycles the unpinned page.
#[test]
fn colr_v1_and_svg_color_atlas_evicts_lru_synthetic_pages() {
    for (bytes, name) in [
        (COLR_V1_FIXTURE, "colr-v1-test.ttf"),
        (SVG_FIXTURE, "svg-test.ttf"),
    ] {
        let mut fixture = fixture_with_font_bytes(
            96,
            64,
            bytes.to_vec(),
            name,
            AtlasConfig::new(32, 32).with_color_pages(1),
        );
        let text_layout = layout(&fixture.renderer, 24, 0.0, 0.0);
        for ch in ['\u{1F600}', '\u{1F601}'] {
            let mut batch = TextBatch::new(1);
            batch.push(cell(
                0,
                0,
                &ch.to_string(),
                0x00ff_ffff,
                CLEAR_RGB,
                TextAttributes {
                    wide: true,
                    ..TextAttributes::default()
                },
            ));
            batch.push(cell(
                0,
                1,
                "",
                0x00ff_ffff,
                CLEAR_RGB,
                TextAttributes {
                    wide_spacer: true,
                    ..TextAttributes::default()
                },
            ));
            let section = TextSection::new(&batch, text_layout);
            let (stats, geometry) = fixture
                .renderer
                .render_with_geometry(&fixture.target, CLEAR, &[section])
                .expect("render synthetic LRU frame");
            assert_eq!(stats.color_glyphs, 1, "{name}/{ch:?}: rendered color glyph");
            assert!(geometry.glyphs.iter().all(|g| g.color_mode == 1));
            let gpu_pixels =
                read_target_rgba8(&fixture.gpu.device, &fixture.gpu.queue, &fixture.target)
                    .expect("read synthetic LRU frame");
            let reference = rasterize_reference(
                fixture.target.size().width,
                fixture.target.size().height,
                CLEAR,
                &geometry,
                fixture.renderer.atlas(),
            );
            let diff = compare_rgba(96, 64, &reference.rgba, &gpu_pixels)
                .expect("synthetic LRU reference compare");
            assert_tight_match(&diff, &format!("{name} eviction {ch:?}"));
        }
        let atlas = fixture.renderer.atlas();
        assert_eq!(atlas.color_pages_capacity(), 1);
        assert_eq!(atlas.color_pages_active(), 1);
        assert_eq!(atlas.color_gpu_bytes(), 32 * 32 * 4);
        assert!(
            atlas.color_page_evictions() >= 1,
            "{name}: second glyph should evict the unpinned color page"
        );
        assert!(
            atlas.color_cached_glyph_count() <= 1,
            "{name}: evicted color page entries must be dropped"
        );
    }
}
