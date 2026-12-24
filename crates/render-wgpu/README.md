# xtervo-render-wgpu

Standalone WGPU backend and Slint texture-presenter primitive for xtervo's planned
image-engine renderer. This crate deliberately does **not** depend on `xtervo-core`
or `xtervo-app`; it only consumes `xtervo-scene` and implements `xtervo-render`'s
`Renderer` trait.

Status: primitive/spike. [`WgpuRenderer`] owns an offscreen frame texture and
runs only a full-frame clear pass. In addition, the opt-in **text/glyph atlas
prototype** ([`GpuTextRenderer`]) consumes `xtervo_scene::TextBatch` directly and
draws instanced glyph quads into an `Rgba8Unorm` target with no CPU terminal
framebuffer. It is not wired into the app main loop, and the clear-only
`WgpuRenderer` remains the `xtervo_render::Renderer` implementation.

## Features

| feature | effect |
| --- | --- |
| _(default)_ | Backend only. Depends on `wgpu` (pinned to `=30.0.1`) and the backend-independent `xtervo-*` crates. |
| `slint-presenter` | Adds `slint = "=1.18.1"` with `std`, `backend-winit`, `compat-1-18`, `unstable-wgpu-30`, `renderer-femtovg-wgpu` and `renderer-femtovg`, plus `SlintTexturePresenter`. |

`renderer-femtovg` (OpenGL) is enabled only because Slint 1.18.1's winit backend
otherwise fails to compile when `xtervo-app`'s `renderer-skia-opengl` is unified in
the same workspace build (`cargo check --workspace --all-features`). Runtime
renderer selection is unchanged: `require_wgpu_30` selects the WGPU renderer.

The `two_colors` example requires `slint-presenter`:

```text
cargo run -p xtervo-render-wgpu --features slint-presenter --example two_colors
```

## API

```rust
use xtervo_scene::PhysicalSize;
use xtervo_render_wgpu::{SlintTexturePresenter, WgpuRenderer};

// device/queue must be the exact ones Slint renders with (RenderingSetup).
let mut renderer = WgpuRenderer::new(device, queue, PhysicalSize { width: 320, height: 200 })?;

// Import once; the presenter keeps the wgpu::Texture alive.
let presenter = SlintTexturePresenter::new(renderer.texture().clone(), move |image| {
    ui.set_frame(image); // component property, e.g. `in-out property <image> frame`
})?;

// Per frame: backend write first, then present. No CPU pixel copy.
renderer.set_clear_color([255, 0, 0, 255]);
renderer.render(&scene, &damage)?;
presenter.present(ui.window()); // re-sets the image property + request_redraw()
```

`WgpuRenderer::render()` implements `xtervo_render::Renderer` but currently ignores
`Scene`/`DamageRegion` and just clears to `set_clear_color()`. `clear()` is exposed
for tests/examples that only need a solid frame.

`SlintTexturePresenter::replace_texture()` exists for a backend resize/recreation:
call it with the new `renderer.texture().clone()`, then `present()` so the UI
property observes the new image. The current example uses a fixed-size texture.

## Text/glyph atlas prototype

`GpuTextRenderer` is the vertical slice requested by the 2026-11-11 GPU text
task. It lives next to, not inside, `WgpuRenderer`:

```text
TextBatch cells
  -> per-cell background/underline solid instances
  -> per-ASCII-glyph instances (atlas page + page-local UV + fg color)
  -> one render pass: 1 solid draw call + 1 glyph draw call
  -> offscreen Rgba8Unorm texture (Slint-importable, COPY_SRC for validation)
```

- The monochrome atlas is a `texture_2d_array` of `R8Unorm` pages. Defaults:
  four 1024x1024 pages = 4 MiB of GPU memory (the single-page prototype used
  1 MiB); `AtlasConfig::new(w, h)` keeps `pages = 1` for small overflow tests,
  and `AtlasConfig::default()` uses `DEFAULT_ATLAS_PAGES` (4). Requested pages
  are clamped to `1..=8` and to the device's `max_texture_array_layers`.
  Monochrome glyphs are coverage masks and color travels per instance.
- **Color glyphs (Slice C)** use a **separate, lazily created** `Rgba8Unorm`
  `texture_2d_array` (default 1 page 1024x1024 = 4 MiB; `AtlasConfig.color_pages`
  configurable) so sessions without color emoji keep the 4 MiB R8-only budget.
  The first color glyph allocates the color atlas and rebuilds the bind group
  once (binding 3; previously a 1x1 placeholder). `GlyphInstance::color_mode`
  selects R8 mask sampling (`0`) or straight-alpha RGBA sampling (`1`);
  `GlyphSlot::color` marks color slots. Color pages use the same shelf
  allocator, per-frame pinning, whole-page LRU eviction, directory and CPU
  mirror as the monochrome atlas; a full/pinned or oversized color glyph falls
  back to the monochrome path instead of failing the frame. `FrameStats` fields
  `color_glyphs`, per-format `color_colr_v0`/`color_colr_v1`/`color_svg`/
  `color_bitmap` (sum equals `color_glyphs`, cache hits included),
  `atlas_color_uploads` and `atlas_color_uploaded_bytes` report color
  draws/uploads; `GlyphAtlas::gpu_bytes()` includes an allocated color
  atlas and `color_gpu_bytes()` reports just the color atlas.
- Supported color sources: **COLR v0 + CPAL** (shared CPU/GPU rasterizer in
  `color.rs` using swash 0.2.10 layered outlines + zeno masks, palette 0,
  straight-alpha compositing, fit/centered in the cell box), **COLR v1 paint
  graphs** and bounded **OpenType `SVG ` table** documents (shared CPU/GPU
  rasterizer; shared SVG documents render the requested `glyph<ID>` with
  `<use>` semantics), and **CBDT/CBLC/sbix PNG color bitmaps** (GPU via swash
  `scale_color_bitmap`; CPU keeps its ttf-parser/png path). COLR v1 radial
  gradients handle negative normalized `r0`/`r1` per the spec note: Pad
  truncates the color line at radius 0 with an interpolated stop, Repeat/Reflect
  shift the circles by whole periods to the positive side, and equal negative
  radii draw nothing. Variation coordinates use the default instance
  (`LocationRef::default()` normalized zeros); arbitrary non-default axis
  instances are not selectable and remain unsupported (no UI/API/cache key).
  SVG `<image>` supports only bounded embedded
  `data:image/{png,jpeg,jpg,gif,webp};base64,...` payloads (64 KiB decoded per
  image, 128 KiB decoded across `<use>` expansion, 64 images, dimensions ≤65536
  and total image pixels within the existing 8M budget); external/relative/
  file/HTTP hrefs, `data:image/svg+xml`, malformed base64, oversized payloads
  and mixed text+image documents are rejected before usvg builds the tree.
  Plain SVG `<text>`/`<tspan>` is supported with strict XML/render-tree bounds:
  at most 256 text characters (after `<use>` expansion), 64 text elements and
  512 laid-out glyphs; finite coordinates/attributes ≤65536 (including inherited
  text attributes and inline-style length properties); no `<textPath>`, `<tref>`,
  `<altGlyph>`, nested non-tspan elements, external hrefs, CSS `@import`/
  `@font-face` or non-`#id` `url(...)`. Text uses resvg's `text` feature with
  `system-fonts` disabled: only the single terminal mono font resolved by
  `discover_font_path()` (bounded to 16 MiB) is loaded into an in-memory fontdb,
  and a text document fails closed to monochrome before usvg tree building if
  that font is unavailable. Non-PNG sbix JPEG/TIFF bitmaps remain unsupported:
  swash only decodes PNG strikes and ttf-parser 0.25.1 returns `None` for
  non-PNG sbix graphic types, so no bounded JPEG/TIFF decode path exists yet.
  Color candidates
  follow the CPU order: primary face, `XTERVO_COLOR_FONT` override (color-capable
  fonts only; missing/non-color paths skipped safely), `XTERVO_FALLBACK_FONTS`,
  then built-in Noto color emoji paths. `GpuTextRenderer::color_font_candidates()`
  and `color_font_report()` expose the candidate list and loaded source
  formats/hit counts for logs.
  `AtlasConfig.color_emoji` defaults to `true`; disable with
  `AtlasConfig::with_color_emoji(false)` or, in the app, `XTERVO_COLOR_EMOJI=0`
  (`off`/`false`/`no`). Color probes only run for emoji code points (VS16 rules
  match the CPU renderer) and never allocate the color atlas for ASCII/non-color
  text.
- Pages fill sequentially. When every page is full, the least-recently-used
  page that the current frame has not pinned is recycled as a whole: its glyph
  directory entries and CPU mirror are dropped and only that layer is zeroed
  (one page-sized upload, never the whole atlas). Cache hits pin their page so
  an eviction cannot invalidate geometry that is about to be drawn.
- fontdue rasterizes only on an atlas miss. New glyph rectangles are uploaded
  with `queue.write_texture`; there is no per-frame screen upload and no CPU
  framebuffer in the render path.
- Instance buffers are reused and grown only when a frame needs more instances.
  They are not recreated per frame.
- ASCII is the supported range. Non-ASCII characters deterministically fall back
  to `?` and are counted in `FrameStats::unknown_glyphs`. Bold/italic faces are
  loaded from sibling font files when installed, otherwise the regular face is
  used and counted as `style_fallbacks`. Underline and already-resolved selection
  colors are drawn.
- Run shaping for the primary face is **opt-in** via
  `AtlasConfig::with_ligatures(true)`; the app reads
  `XTERVO_GPU_LIGATURES=1`. The default is off and takes the exact
  per-character path. When enabled, contiguous single-column printable ASCII on
  the same row/style/foreground is shaped with `harfrust`; CJK, wide,
  combining, emoji and fallback cells keep the per-character path. Contextual
  (`calt`) and conventional multi-cell ligatures are mapped back to cells:
  `FrameStats::ligature_quads` counts the groups and
  `FrameStats::suppressed_cells` counts covered cells whose glyph was skipped
  (backgrounds/selection/underlines are still drawn).
- A 64x64, single-page atlas (`AtlasConfig::new(64, 64)`) is usable in tests to
  force `AtlasError::Full`/reset; a failed frame returns before a render pass,
  so the target keeps its previous contents. `XTERVO_ATLAS_PAGES` selects the
  page count in the app (default 4, clamped 1..=8).
- `AtlasStats`/`FrameStats` expose `pages_active`, `pages_capacity` and
  `page_evictions`; `atlas_gpu_bytes` is the monochrome capacity (`pages * w * h`)
  plus the allocated color atlas, while `color_gpu_bytes()` is the color part.

```rust
use xtervo_render_wgpu::{GpuTextRenderer, TextLayout, TextSection, TextTarget};

let mut renderer = GpuTextRenderer::new(device, queue)?;
let metrics = renderer.metrics(16);
let layout = TextLayout::from_metrics(metrics, 8.0, 8.0, 16);
let target = TextTarget::new(&device, size)?;
let sections = [TextSection::new(&text_batch, layout)];

let stats = renderer.render(&target, [12, 14, 20, 255], &sections)?;
// target.texture() is importable by slint::Image::try_from; stats reports
// draw calls, atlas hits/misses/uploads, texture bytes and CPU time.
```

Validation commands:

```text
# GPU offscreen vs CPU reference, including failure scenarios and Slice C color
# tests (COLR v0 fixture + host Noto Color Emoji CBDT; needs a headless wgpu
# adapter and DejaVu Sans Mono; XTERVO_WGPU_FONT overrides the font path):
cargo test -p xtervo-render-wgpu --test gpu_text -- --nocapture

# Release perf probe, no window:
XTERVO_WGPU_TEXT_FRAMES=300   cargo run --release -p xtervo-render-wgpu --example wgpu_text_bench

# Slint presentation + take_snapshot (isolated Xvfb, never the user's :1):
Xvfb :79 -screen 0 1400x800x24 -nolisten tcp &
DISPLAY=:79 SLINT_WGPU_CPU=1 env -u SLINT_BACKEND   cargo run -p xtervo-render-wgpu --features slint-presenter --example text_atlas
```

Long-run memory probe (no per-frame benchmark sample storage):

```text
MODE=static FRAMES=60000 cargo run --release -p xtervo-render-wgpu --example memory_probe
MODE=dynamic FRAMES=60000 cargo run --release -p xtervo-render-wgpu --example memory_probe
```

The pixel reference is a validation-only CPU compositor over the same atlas
coverage bytes and the same instance geometry. It isolates the WGPU path (UVs,
blending, geometry) rather than pretending to be the app's terminal renderer.
Measured on the llvmpipe Vulkan CPU adapter at 1280x720, 300 frames: 2 draw
calls/frame, 0 atlas uploads after warmup, CPU frame time avg ~0.99 ms
(p95 1.30 ms), pixel diff vs the CPU reference mean 0.019 / max 1 (no pixel over
2), atlas 1 MiB + target 3.5 MiB. Slint `take_snapshot()` matched the offscreen
target exactly (mean 0, max 0) for all five scenes. These are CPU-adapter numbers,
not hardware GPU throughput.

## Slint texture-import constraints (1.18.1)

Verified against the `slint 1.18.1` crate source:

- `slint::Image::try_from(wgpu::Texture)` requires `TextureFormat::Rgba8Unorm` or
  `Rgba8UnormSrgb`; everything else returns `TextureImportError::InvalidFormat`.
- The texture usage must contain **both** `TEXTURE_BINDING` and
  `RENDER_ATTACHMENT`; otherwise `TextureImportError::InvalidUsage`.
- The texture must be created on the **same** `wgpu::Device`/`wgpu::Queue` that
  Slint uses. `wgpu` types from a second device or a second `wgpu` crate version
  are not interchangeable. This crate pins `wgpu = "=30.0.1"` to match Slint
  1.18.1's `unstable-wgpu-30` re-export.
- The texture must stay alive as long as the imported image is sampled. The
  presenter stores its own `wgpu::Texture` clone in addition to the
  `slint::Image` handle.
- Import does not copy pixels. Subsequent `queue.write_texture`/render-pass
  writes to the same texture are visible to Slint on the next render; call
  `Window::request_redraw()` (the presenter does this) after updating it.
- `Window::take_snapshot()` is the supported way to read pixels back from a GPU
  window. It may re-render the scene, is synchronous/slow, and is only available
  with Slint's `std` feature. `xwd` must not be used for GPU windows: the X
  server does not own the composited pixels and returns black/empty data.

## Headless validation

The example writes red, blue, and red again through the backend, imports the
texture once, presents it continuously, and verifies three successive
`take_snapshot()` results. It fails if the image is still the rectangle
background (`#404040`) or an old color.

```text
Xvfb :99 -screen 0 1280x720x24 -nolisten tcp &
DISPLAY=:99 SLINT_WGPU_CPU=1 \
  cargo run -p xtervo-render-wgpu --features slint-presenter --example two_colors
```

Expected key output:

```text
two_colors: Slint WGPU30 adapter=... device_type=Cpu
two_colors: imported 320x200 Rgba8Unorm texture on Slint's device
snapshot red-1: 320x200 center=[255, 0, 0, 255] -> ...
snapshot blue: 320x200 center=[0, 0, 255, 255] -> ...
snapshot red-2: 320x200 center=[255, 0, 0, 255] -> ...
PASS two_colors: red -> blue -> red snapshots verified with Window::take_snapshot
```

Environment notes:

- On a CPU-only/headless host, `SLINT_WGPU_CPU=1` is required. Without it the
  Slint backend selector aborts with:
  `WGPU 30.x rendering was required but no GPU-backed WGPU adapter is available
  for the requested backends. Set SLINT_WGPU_CPU=1 to allow CPU adapters.`
- If `SLINT_BACKEND` forces a renderer this build does not contain (for example
  `winit-skia`), Slint warns `unrecognized renderer skia, falling back to
  FemtoVG` and then still uses the WGPU-backed FemtoVG renderer. For deterministic
  logs unset it: `env -u SLINT_BACKEND ...`.
- Snapshots are written as binary PPM to `$XTERVO_WGPU_SNAPSHOT_DIR`, default
  `target/render-wgpu-snapshots`. No absolute/user-specific path is baked into the
  example; run from the crate or workspace root so the relative path lands under
  `target/`.
- The validation run in this worktree produced exact `[255, 0, 0, 255]` /
  `[0, 0, 255, 255]` centers at 320x200 with the Vulkan `llvmpipe` CPU adapter
  (`device_type=Cpu`).

## Known limitations

- **Not integrated**: nothing in `xtervo-app` or `xtervo-core` references this
  crate. It is a standalone primitive.
- **Clear pass only (WgpuRenderer)**: `Scene` layers/DrawItems and `DamageRegion`
  are not drawn or tracked. Glyph atlas support is a separate opt-in
  `GpuTextRenderer`; image cache, cursor pass and z-order compositing are absent
  from both.
- **No incremental rendering**: every render clears the full frame; `invalidate`
  is a no-op.
- **No device-loss recovery**: `device_lost()` is an explicit no-op. Recreate the
  device/queue and the renderer/presenter.
- **Resize requires re-import**: `WgpuRenderer::resize()` recreates the texture;
  existing presenters keep the old one until `replace_texture()` is called.
- **One device/queue only**: no cross-adapter sharing or CPU readback.
- **Slint 1.18 unstable API**: `unstable-wgpu-30` / `renderer-femtovg-wgpu` are
  explicitly unstable and may change in future Slint releases. The winit backend
  is needed for `set_rendering_notifier`, and only its `WGPU30` graphics API
  provides a device/queue compatible with the import.
- **MSRV**: the workspace declares Rust 1.85, and the backend-only build needs
  Rust 1.87+ (`wgpu 30`). Enabling `slint-presenter` requires Rust 1.92+ because
  Slint 1.18.1's winit backend and renderer require it. Validation used Rust
  1.99.0.
- **Two GPU stages, not one pass**: the backend renders to its offscreen texture,
  then Slint samples that texture while compositing the window. This is not a
  zero-copy single-render-pass path.
- **Text prototype scope**: ASCII only; optional primary-face shaping/ligatures
  behind `XTERVO_GPU_LIGATURES=1`, no combining marks or color glyphs. See
  [`docs/WGPU_TEXT_ATLAS_PROTOTYPE.md`](../../docs/archive/WGPU_TEXT_ATLAS_PROTOTYPE.md)
  for the full report and evidence.
- **Color glyph edge limits**: SVG `<text>/<tspan>` is bounded plain text only
  (no textPath/tref/altGlyph, no mixed text+image documents, no external/system
  fonts), COLR v1 variation instances are default-instance only, and non-PNG
  sbix JPEG/TIFF bitmaps are unsupported (PNG strikes only; CPU additionally
  handles premultiplied BGRA32 CBDT/EBDT). See
  [`docs/FONT_FALLBACK.md`](../../docs/FONT_FALLBACK.md) §7 for the complete
  resource-bound and fallback contract.
