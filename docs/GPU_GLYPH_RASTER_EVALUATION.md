# GPU glyph rasterization evaluation (2026-12-25)

## Question

The README limitation says terminal glyph rasterization is still CPU-based (fontdue)
with a persistent GPU glyph atlas. Should this batch replace it with a GPU vector
rasterizer?

## Evidence

Real RTX 5080 GPU-native frame logs (`[gpu-native] pane=1 frame=...`) show:

- First frame (`60x16`, fixture text + color glyphs + Sixel):
  `glyphs=178 atlas_uploads=81 atlas_bytes=7984 cpu_us=112001`.
  The first frame pays one-time glyph rasterization/atlas upload and pipeline/font
  setup; it is not a steady-state cost.
- Subsequent damage/cursor frames: `glyphs=0 atlas_uploads=0 atlas_bytes=0`,
  `cpu_us` in the low hundreds of microseconds (e.g. 91–216 µs in the archived
  opacity/fixture logs under `.logs/keep/merged-features-2026-12-24/`).
- Xvfb e2e full-run summary: 64 native frames, 99 atlas uploads / 9818 bytes total;
  uploads occur only as new fixture glyphs appear, not once per frame.
- Unit/integration coverage: `xtervo-render-wgpu` (59 lib + 39 gpu_text + 14
  gpu_images tests) exercises multi-page atlas LRU, fallback reset, color atlas and
  per-frame draw statistics; the scene builder keeps the atlas texture persistent.

## Analysis

- Steady-state terminal output reuses atlas glyphs; the CPU rasterizer only runs on
  cache misses (new glyph, style/px change, or full atlas reset).
- The GPU-native path already keeps the terminal target and glyph/color atlases
  persistent and composites the Scene in one GPU target; there is no per-frame
  `SharedPixelBuffer` copy or full-screen CPU redraw in steady state.
- A full GPU vector rasterizer would need cross-vendor AA parity with the CPU path,
  a GPU glyph cache, new fallback behavior and extensive pixel-diff tests; current
  evidence does not show a per-frame glyph raster bottleneck worth that risk.

## Decision

Do not rewrite monochrome glyph rasterization for this batch. Keep CPU fontdue raster
into the persistent GPU atlas, and revisit only if profiling shows a concrete
bottleneck (for example >5 ms per frame of atlas misses, or rasterization dominating
continuous scroll CPU on a large grid). Any future prototype should be benchmarked on
the same fixture/grid against this baseline and keep the CPU fallback unchanged.
