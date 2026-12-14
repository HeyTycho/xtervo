//! Isolated process test for the production GPU color candidate chain:
//! `XTERVO_COLOR_FONT` must override the system color emoji fallback (like the
//! CPU chain), be restricted to color-capable fonts, and expose per-format hit
//! counters / source report so soak logs prove which fixture was used.
//!
//! This lives in its own integration-test binary so mutating the process-wide
//! environment variable cannot race other GPU text tests.

use std::path::PathBuf;

use xtervo_render_wgpu::{
    discover_font_path, request_headless_gpu, AtlasConfig, FrameStats, GpuTextRenderer, TextLayout,
    TextSection, TextTarget,
};
use xtervo_scene::{PhysicalSize, TextAttributes, TextBatch, TextCell};

const CLEAR: [u8; 4] = [16, 18, 24, 255];
const CLEAR_RGB: u32 = 0x0010_1218;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn render_char(renderer: &mut GpuTextRenderer, target: &TextTarget, ch: char) -> FrameStats {
    let layout = TextLayout::from_metrics(renderer.metrics(24), 0.0, 0.0, 24);
    let mut batch = TextBatch::new(1);
    batch.push(TextCell {
        row: 0,
        col: 0,
        text: ch.to_string(),
        foreground: 0x00ff_ffff,
        background: CLEAR_RGB,
        attributes: TextAttributes {
            wide: true,
            ..TextAttributes::default()
        },
    });
    batch.push(TextCell {
        row: 0,
        col: 1,
        text: String::new(),
        foreground: 0x00ff_ffff,
        background: CLEAR_RGB,
        attributes: TextAttributes {
            wide_spacer: true,
            ..TextAttributes::default()
        },
    });
    let section = TextSection::new(&batch, layout);
    renderer
        .render(target, CLEAR, &[section])
        .expect("render color glyph frame")
}

fn assert_format_sum(stats: &FrameStats, label: &str) {
    assert_eq!(
        stats.color_colr_v0 + stats.color_colr_v1 + stats.color_svg + stats.color_bitmap,
        stats.color_glyphs,
        "{label}: per-format hits must sum to color_glyphs"
    );
}

#[test]
fn gpu_color_candidate_chain_honors_color_font_and_reports_evidence() {
    let gpu = request_headless_gpu().expect("headless wgpu adapter required");
    let regular = discover_font_path().expect("system monospace font");
    let colr_v1 = fixture_path("colr-v1-test.ttf");
    let svg = fixture_path("svg-test.ttf");
    for path in [&colr_v1, &svg] {
        assert!(path.is_file(), "missing fixture {}", path.display());
    }
    let target = TextTarget::new(
        &gpu.device,
        PhysicalSize {
            width: 128,
            height: 64,
        },
    )
    .expect("create text target");

    // 1) COLRv1 override wins over host Noto CBDT and records format hits.
    std::env::set_var("XTERVO_COLOR_FONT", &colr_v1);
    let mut renderer = GpuTextRenderer::with_font_path(
        gpu.device.clone(),
        gpu.queue.clone(),
        &regular,
        AtlasConfig::default(),
    )
    .expect("create COLRv1 override renderer");
    let candidates = renderer.color_font_candidates();
    assert!(
        candidates
            .get(1)
            .is_some_and(|candidate| candidate == &format!("{}#0", colr_v1.display())),
        "XTERVO_COLOR_FONT must be the first color fallback candidate: {candidates:?}"
    );
    let first = render_char(&mut renderer, &target, '\u{1F600}');
    assert_eq!(first.color_glyphs, 1, "COLRv1 fixture glyph rendered");
    assert_eq!(first.color_colr_v1, 1, "COLRv1 format hit");
    assert_eq!(
        (first.color_colr_v0, first.color_svg, first.color_bitmap),
        (0, 0, 0),
        "override must not fall through to system bitmap emoji"
    );
    assert_eq!(first.atlas_color_uploads, 1);
    assert_format_sum(&first, "COLRv1 first frame");
    let report = renderer.color_font_report();
    assert!(
        report.contains(&format!("{}#0[COLRv1]:hits=1", colr_v1.display())),
        "report must identify selected COLRv1 path/format/hits: {report}"
    );
    let second = render_char(&mut renderer, &target, '\u{1F600}');
    assert_eq!(second.color_glyphs, 1);
    assert_eq!(second.color_colr_v1, 1, "cached glyph keeps format detail");
    assert_eq!(
        second.atlas_color_uploads, 0,
        "cache hit must not re-upload"
    );
    assert_format_sum(&second, "COLRv1 cached frame");
    assert!(
        renderer.color_font_report().contains("[COLRv1]:hits=2"),
        "report hit count should advance on cache hits: {}",
        renderer.color_font_report()
    );

    // 2) SVG override (trimmed env value) selects SVG format detail.
    std::env::set_var("XTERVO_COLOR_FONT", format!("  {}  ", svg.display()));
    let mut renderer = GpuTextRenderer::with_font_path(
        gpu.device.clone(),
        gpu.queue.clone(),
        &regular,
        AtlasConfig::default(),
    )
    .expect("create SVG override renderer");
    let svg_stats = render_char(&mut renderer, &target, '\u{1F600}');
    assert_eq!(svg_stats.color_glyphs, 1);
    assert_eq!(svg_stats.color_svg, 1, "SVG format hit");
    assert_eq!(
        (
            svg_stats.color_colr_v0,
            svg_stats.color_colr_v1,
            svg_stats.color_bitmap
        ),
        (0, 0, 0)
    );
    assert_format_sum(&svg_stats, "SVG frame");
    let report = renderer.color_font_report();
    assert!(
        report.contains(&format!("{}#0[SVG]:hits=1", svg.display())),
        "report must identify selected SVG path/format/hits: {report}"
    );

    // 3) Non-color override is skipped safely; any color glyph must come from
    // other candidates, never from treating the non-color font as a fixture.
    std::env::set_var("XTERVO_COLOR_FONT", &regular);
    let mut renderer = GpuTextRenderer::with_font_path(
        gpu.device.clone(),
        gpu.queue.clone(),
        &regular,
        AtlasConfig::default(),
    )
    .expect("create non-color override renderer");
    let fallback_stats = render_char(&mut renderer, &target, '\u{1F600}');
    assert_format_sum(&fallback_stats, "non-color override fallback");
    assert_eq!(
        fallback_stats.color_colr_v0 + fallback_stats.color_colr_v1 + fallback_stats.color_svg,
        0,
        "non-color override must not be classified as COLR/SVG"
    );
    let report = renderer.color_font_report();
    assert!(
        !report.contains(&format!("{}#0[", regular.display())),
        "non-color override must not appear in loaded color report: {report}"
    );

    // 4) Missing override path falls back without panic.
    std::env::set_var(
        "XTERVO_COLOR_FONT",
        "/nonexistent/xtervo-missing-color-font.ttf",
    );
    let mut renderer = GpuTextRenderer::with_font_path(
        gpu.device.clone(),
        gpu.queue.clone(),
        &regular,
        AtlasConfig::default(),
    )
    .expect("create missing override renderer");
    let missing_stats = render_char(&mut renderer, &target, '\u{1F600}');
    assert_format_sum(&missing_stats, "missing override fallback");
    assert!(
        !renderer
            .color_font_report()
            .contains("/nonexistent/xtervo-missing-color-font.ttf"),
        "missing override must not be loaded: {}",
        renderer.color_font_report()
    );
    std::env::remove_var("XTERVO_COLOR_FONT");
}
