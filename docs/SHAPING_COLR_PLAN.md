# 连字/shaping + COLR/SVG：实现切片

状态：**方案完成，未开工**。这是一次渲染核心改动，不是单点 bugfix；按 AGENTS
规则应 18:00 后成块做，且需要 CPU/GPU 两条渲染路径同时验收。

## 1. 今天的真实边界

现有 GPU 文字路径（`crates/render-wgpu/src/text.rs`）按 **cell.text 逐字符**：

- 没有 run shaping；`=>`、`!=`、`->` 等连字不会出现；
- glyph key 是 `(char, px, FontStyle)`，不是 glyph id；
- atlas 是单通道 R8，只存 alpha mask；
- COLR/COLRv1/SVG 彩色字形没有 RGBA 通道可放；
- CPU 路径（`crates/app/src/glyph.rs`）有 CBDT/CBLC 位图 emoji，但没有
  shaping，也没有 COLR v0/v1/SVG。

所以“做完第二项”至少包含：

1. 用 shaping 替换/包住逐字符路径；
2. 把 atlas 从 mask-only 扩成 mask+color；
3. CPU 与 GPU 两条路径一致；
4. 连字、组合字符、宽字符、fallback、选择/光标/damage 都不回归；
5. 像素级测试 + 15m soak。

## 2. 依赖/API 调研

- `swash 0.2.10` 已在 Cargo.lock（Slint 传递依赖），本地 registry 有源码：
  - `shape::ShapeContext` + `ShaperBuilder` 可做 run shaping，输出 glyph id /
    cluster / advance；
  - `scale::ScaleContext` 有 `scale_color_outline`（COLR v0 层）与
    `scale_color_bitmap`（CBDT/sbix 位图），`Image::content == Color` 为 RGBA；
  - 不直接提供 SVG 表渲染；SVG 需要 `resvg`（已在 lock）解析 `SVG ` 表。
- `fontdue 0.9` 有 `rasterize_indexed(glyph_id, px)`，可继续画单色 glyph id；
  shaping 后不必换掉现有光栅器。
- `skrifa` 已在 lock，可作为 COLR v1 paint graph 的后备；首版可先 COLR v0 +
  CBDT/sbix，再 COLR v1/SVG。

## 3. 切片与验收

### Slice A — GPU shaping（先主字体/ASCII，不改颜色）

- 在 `render-wgpu` 增加 `swash` 直接依赖（离线可编译）。
- 把 `GlyphKey` 改为 `(FontFaceId, glyph_id: u16, px, style)`；`ensure_glyph`
  保留 char→glyph 兼容入口，新增加 `ensure_glyph_id`。
- 按 **row + 相同 style + 主字体覆盖** 聚合 cell.text 为 run；用 swash 一次
  shape；cluster 的 UTF-8 偏移映射回 cell 列；一个 cluster 覆盖多格时只在首格
  画 glyph，其余格跳过 glyph（背景/选择照画）。
- 无连字字体行为必须与今天逐字节一致（新增“shape 结果退化”对比测试）。
- 测试：用 JetBrains Mono `=>`/`!=` 的 shaping 结果，断言一个 glyph 实例、
  覆盖两格、像素与 CPU reference 一致；无连字字体仍每格一个 glyph。

### Slice B — CPU shaping

- 在 `crates/app/src/glyph.rs` 复用同一套 row run 聚合/映射，按 shaped glyph
  画到 CPU frame；CPU/GPU 像素对比纳入 e2e。
- 保留 fallback：CJK/宽字符/组合字符仍走现有逐字/逐 cluster 路径。

### Slice C — RGBA color atlas

- `texture_2d_array` 从 `R8Unorm` 扩为 `Rgba8Unorm`（或新增独立 color array）。
  推荐**同一 RGBA array**：单色 glyph 写 RGB=255/alpha=mask，彩色写 RGBA；
  实例增加 `color_mode: u32`，shader 单色采样 `.a`、彩色采样 `.rgba`。
- 先支持 COLR v0：`swash::scale_color_outline` 返回带 color index 的层，
  按 CPAL 取色合成 RGBA；测试用 Noto Color Emoji COLR 字体。
- CBDT/CBLC 位图：`scale_color_bitmap` 直接 RGBA，复用现有 CPU 逻辑做对照。
- 内联 emoji 的内存预算、page LRU、damage 像素测试；默认页数内存从 4 MiB
  变 16 MiB，需要重新门禁。

### Slice D — COLR v1 / SVG

- COLR v1：skrifa `ColorGlyph` paint graph（solid/gradient/transform/composite），
  或继续用 swash 的新 API；若实现成本过高，单独 feature gate，不能把 v0 当
  “全部 COLR”。
- SVG：从 `SVG ` 表取 gzip SVG doc，用 resvg 渲染到 RGBA，再进 atlas；
  需要限制 doc 大小/复杂度，避免恶意字体。
- 验收：混合文本（ASCII 连字 + CJK + COLR v0/v1 + SVG emoji）在 CPU/GPU
  两条路径的像素差/ink IoU；15m soak RSS 预算。

## 4. 风险与顺序

- 最高风险是 **cluster→cell 映射**：连字/组合字符/宽字符/选择切割会改变
  damage 重绘；必须先有无连字字体退化测试，再开连字。
- 色彩 atlas 会把 GPU 常驻从 4 MiB 提到 16 MiB（4×RGBA），需要 `XTERVO_ATLAS_PAGES`
  预算/文档；R8 旧路径是否保留需决策。
- 字体集合/COLR v1/SVG 的解析可能 panic；所有字体表读取都要边界检查并有
  损坏字体测试。
- CPU/GPU 双路径意味着至少两套像素测试；只做 GPU 不能算完成。

## 5. 时间估计

- Slice A：~0.5–1 天
- Slice B：~0.5 天
- Slice C（COLR v0 + bitmap）：~1 天
- Slice D（COLR v1/SVG）：~1–2 天
- 测试/像素对照/15m soak/文档：~0.5–1 天

**结论**：这是一个 3–5 天的渲染核心任务；单轮白天无法诚实“做完”。建议
18:00 后按 A→B→C→D 连续做，每片都保留可运行状态和像素证据。
