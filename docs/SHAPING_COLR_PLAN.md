# 连字/shaping + COLR/SVG：实现切片

状态：**Slice A（分支 `agent/shaping-ligatures`）与 Slice B（分支
`agent/shaping-cpu`）已实现，均默认关闭**；**Slice C（分支 `agent/color-atlas`）
已实现（COLR v0 + CBDT/CBLC/sbix PNG 彩色字形，CPU/GPU 共用 COLR v0
光栅器；默认开启，`XTERVO_COLOR_EMOJI=0/off/false/no` 可关；独立 lazy RGBA
color atlas，默认非彩色仍为 4 MiB R8）**；**Slice D（分支
`agent/colr-slice-d`）已实现 COLR v1 paint graph 与 OpenType `SVG ` 表彩色
字形（CPU/GPU 共用 `render-wgpu::color` 光栅器，沿用同一 lazy RGBA color
atlas；SVG 为有界子集、COLR v1 有明确边界，见下）**。
这是一次渲染核心
改动，不是单点 bugfix；按 AGENTS 规则应 18:00 后成块做，且需要 CPU/GPU 两条渲染
路径同时验收。

### Slice A 实现记录（2026-12-14）

- 依赖：`harfrust 0.12`（HarfBuzz 纯 Rust port，已在 workspace lockfile），
  不是原方案里的 `swash`。原因：JetBrains Mono 的 `=>`/`!=` 连字由 `calt`
  的 contextual substitution 实现（前导字符变 SPC、末字符变带负 bearing 的
  ligature glyph），swash 0.2.10 没有对这套 GSUB 产生替换；harfrust 正确输出
  了 `equal_greater.liga` / `exclam_equal.liga` 等。
- Atlas：`GlyphKey` 增加 `GlyphId { id, px, style }`（字符 key 保留），新增
  `ensure_glyph_id`；glyph-id 缓存与字符缓存共用同一目录/分页/LRU/CPU mirror，
  eviction/reset 同时清理。着色仍走 fontdue `rasterize_indexed`，atlas 仍是
  R8 mask-only。
- 文本：仅对 **主字体覆盖的单列可打印 ASCII** 按 row + style + foreground
  聚合成 run；CJK/宽字符/组合字符/emoji/fallback/多字符 cell 继续逐字符路径。
  run shaping 结果同时支持两种连字：
  1. conventional multi-cell ligature（一个 glyph 覆盖多个 source cluster）；
  2. contextual substitution（每个 source cluster 一个 glyph，前导格变 SPC，
     末格 glyph 带负 bearing）。
  两种都映射到 cell：只在组首格生成一个 shaped quad，覆盖格 suppression，
  background/selection/underline/cursor 位置不变。
- 默认关闭：`AtlasConfig.ligatures = false`；app 用
  `XTERVO_GPU_LIGATURES=1` 开启。关闭时 build_frame 不分配 shaping plan、
  不调用 shaper，输出与旧逐字符路径一致。
- damage：开启 shaping 时公开合成入口 `GpuImageRenderer::render_scene` 自行把
  命中 shaped 行（当前帧或上一帧的 shaped cluster）的 partial damage 扩成整行
  整宽横带，非 shaped 行仍保持 cell 级 scissor；`=>` 改成 `=a` 只有第二格
  damage 时也与 full redraw 逐像素一致。app 包装层仍保留整行 cell 过滤/横带
  扩展；未开启时仍按 cell damage 过滤。
- 缓存：shaped run 按 `(px, style, text)` 缓存（上限 512 条）；连续相同行不重复
  shaping。字体 bytes 只在开启 shaping 时保留（每 style 一份）。
- 测试：`gpu_text.rs` 新增 no-ligature 字节一致、JBM `=>` 单 glyph 跨两格 +
  选中背景 + GPU/CPU 参考像素、公开 `render_scene` 入口 cell 级 damage（含旧
  连字消失/新连字出现/跨过省略 shaped 行的 partial frame）与 full redraw 逐
  像素一致；`gpu_native.rs` 新增整行 damage 过滤/横带扩展单测。
- 仍未做：CPU path shaping（Slice B）、RGBA color atlas / COLR v0（Slice C）、
  COLR v1 / SVG（Slice D）；`config.toml` 尚无 ligatures 字段，仅 env。

### Slice B 实现记录（2026-12-14，分支 `agent/shaping-cpu`）

- 依赖/算法：`xtervo-app` 增加同一 `harfrust 0.12` 依赖与 features；
  `crates/app/src/glyph.rs` 的 `GlyphCache` 增加主字体 glyph-id 缓存（fontdue
  `rasterize_indexed`，与字符缓存共用 atlas/上限/清理）和 `(px, style, text)`
  shaped run 缓存（上限 512，字体 bytes 仅在真正 shaping 时按 style 惰性读取）。
  `crates/app/src/render.rs` 新增 `build_row_shape_plans`，与 Slice A
  `build_shape_plans` 同构：仅主字体覆盖的单列可打印 ASCII 按 row + style +
  解析后 foreground 聚合 run，支持 conventional 多格连字和 contextual
  substitution（JetBrains Mono `=>`/`!=`），组首格画 shaped glyph、覆盖格抑制
  glyph；CJK/宽字符/组合音标/带 marks cell/回退/emoji 继续逐字符路径。
- 默认关闭：`Renderer::new` 的 `ligatures = false`；app 在 CPU Renderer 创建处
  读取 `XTERVO_CPU_LIGATURES`，truthy 解析与 `XTERVO_GPU_LIGATURES` 一致
  （仅 `1/true/on/yes`，忽略大小写与首尾空白），其余值保持关闭。关闭时走原
  逐字符路径，不分配 shape plan、不调用 shaper、不读取/保留字体 bytes。
- 图层/damage：开启 shaping 时该行选区/搜索覆盖先整行绘制，再画 glyph，
  保证跨格连字不被覆盖格的选区背景盖掉；背景、下划线、strikeout、光标
  overlay 位置/行为不变。CPU 原本按行重绘，局部行 damage 与 full redraw
  像素一致。
- 测试：`render.rs` 新增默认关闭/关闭不调 shaper、DejaVu 无连字字体开启/关闭
  逐像素一致、JBM `=>`/`!=` 两格计划与像素、背景/选区/下划线/光标保留、连字
  行 damage 与 full redraw 一致、CJK/宽字符/组合/回退/emoji 路径不变，以及
  CPU 与 GPU reference geometry/ink 对比（同字体/几何，本机 ink mask IoU=1.0）；
  `glyph.rs` 新增 JBM shape run 单测。
- 仍未做：RGBA color atlas / COLR v0（Slice C）、COLR v1 / SVG（Slice D）；
  `config.toml` 尚无 ligatures 字段，CPU/GPU 仍是两个独立 env 开关。

### Slice C 实现记录（2026-12-14，分支 `agent/color-atlas`）

- Atlas 设计（最小安全路径）：**保留原 `R8Unorm` 单色 mask atlas 不变**（默认
  4 页 1024² = 4 MiB，LRU/pages/CPU mirror/失败行为全部不动），**新增独立、
  惰性创建的 `Rgba8Unorm` color atlas**（默认 1 页 1024² = 4 MiB，`AtlasConfig.color_pages`
  可配，仍用同一 `PageAllocator`/目录/整页 LRU/CPU mirror）。默认非彩色会话
  仍只有 4 MiB R8；第一次真正需要彩色字形时才分配 color atlas（总 GPU 常驻
  8 MiB）并重建一次 bind group（binding 3 指向真实 color view，之前绑 1x1
  placeholder）。`GlyphInstance` 增加 `color_mode: u32`（0=mask 采样 R8 `.r`，
  1=采样 RGBA color atlas 直通 alpha），instance stride 52→56 字节；
  `GlyphSlot.color` 区分 color slot；`FrameStats.color_glyphs` /
  `atlas_color_uploads` / `atlas_color_uploaded_bytes` 与
  `GlyphAtlas::color_gpu_bytes()/color_pages_*/color_page_evictions()` 可观测。
  color atlas 满页时整页 LRU 驱逐未 pin 页；所有页都被当前帧 pin 或字形超出
  color page 时**安全回落单色路径**，不会让整帧失败。
- 彩色字形来源：新增共享模块 `crates/render-wgpu/src/color.rs`，依赖
  `swash 0.2.10`（已在 lockfile；Cargo.lock 仅给 `xtervo-render-wgpu` 增加
  一条依赖边）。
  - **COLR v0**：仅当 `COLR` 表 version 0（`colr.is_simple()`）且 CPAL 存在时，
    用 `ScaleContext` + `scale_color_outline` 取带 `color_index` 的层，按 CPAL
    第一套调色板用 zeno mask 逐层以 straight-alpha source-over 合成 RGBA，
    再等比缩小（不放大）并居中到字符 cell box。COLR v1 paint graph 明确拒绝
    （返回 `None`，走单色/占位兜底），不冒充支持。CPU 与 GPU 共用这一个
    COLR v0 函数，输出尺寸/偏移/像素逐字节一致（已测试）。
  - **彩色位图**：GPU color atlas 用 swash `scale_color_bitmap(LargestSize)`
    解码 CBDT/CBLC/sbix PNG（本机 Noto Color Emoji 为 CBDT/CBLC PNG）后同样
    fit/center；CPU 保留原 `ttf-parser` + `png` 解码/反预乘/box-scale 路径
    不回归。两者在 Noto Color Emoji 上都能画彩色，但不承诺逐字节一致。
  - 触发规则：仅 `prefers_color_emoji`（emoji 码位；几何箭头需 VS16）触发
    彩色探测，ASCII/CJK/私用区图标不碰彩色字体；CPU/GPU 共用同一分类函数。
    CPU 先探测主字体（支持用户直接把 COLR/彩色字体设为主字体），再走
    `XTERVO_FALLBACK_FONTS` → 内置 Noto Color Emoji 路径；GPU 同样顺序（测试用
    内存字体提供主字体 COLR fixture）。
  - 默认：`AtlasConfig.color_emoji = true`；app 读 `XTERVO_COLOR_EMOJI`
    （`0/off/false/no` 关闭，与 CPU 原开关统一）；关闭时完全保留 R8-only 路径、
    不分配 color atlas（测试断言颜色关闭/纯 ASCII 时 `color_gpu_bytes()==0`
    且像素/geometry 与旧路径一致）。
- 测试字体事实：本机只有 `/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf`
  （CBDT/CBLC，**不是 COLR**），系统无 COLR 字体。仓库提交 976 字节合成
  fixture `crates/render-wgpu/tests/fixtures/colr-v0-test.ttf`（COLR v0
  三层：红/蓝/白 + CPAL）用于确定性 CPU/GPU COLR v0 像素测试；CBDT 测试用本机
  Noto Color Emoji，缺失时跳过。
- 测试：`render-wgpu` 单测（`color.rs` COLR v0 红蓝白层/非彩色拒绝/分类）；
  `gpu_text.rs` 新增 5 例：COLR v0 GPU RGBA + CPU reference 逐像素对齐 + 邻格
  不溢出 + 缓存不重复上传、color 关闭 R8-only 且非彩色像素逐字节一致、64×64
  color page 预算与 8×8 超限安全回落、Noto CBDT 彩色、32×32×2 页 color atlas
  LRU 驱逐 + reference 一致；`app` 新增 CPU COLR v0 光栅/与共享实现逐像素一致
  单测和 CPU 渲染像素测试，原有 CBDT/彩色缓存/render 测试均保留通过。
- 仍未做 / 明确缺口：**COLR v1 paint graph 与 SVG 表完全未实现（Slice D）**；
  GPU 彩色位图经 swash 支持 PNG 路径，**未验证/不支持非 PNG 的原始 32-bit
  CBDT/CBLC 及 JPEG/TIFF sbix**；CPU 彩色位图仍用独立解码器（与 GPU 位图非
  逐字节一致）；CPAL 只用 palette 0，`color_index == 0xFFFF` 前景色层用白色；
  `config.toml` 无彩色/字体字段，color atlas 页数暂无 env。
- 2m soak 证据（2026-12-14 20:27–20:30，`DURATION=2m SOAK_DISPLAY=:145
  XTERVO_SINGLE_INSTANCE=0 BIN=$PWD/target/debug/xtervo ./scripts/soak.sh`；
  debug 二进制 sha256 `e9091c32…`，Xvfb + `winit-software`；因沙盒内
  `/run/user/1000` 只读跳过单实例目录，未改 soak 阈值/脚本）：verdict **PASS**，
  实际 122s / 7 cycles / 13 samples；预热后 RSS 421.4 → 460.1 MiB（+38.7 MiB，
  debug 短跑触发脚本增长 WARN）、PSS 412.4 → 451.2 MiB（峰值 462.8）、
  threads 111 → 111、FD 119 → 119、PTY 子进程 25 → 25、fatal=0；每 cycle
  120 行 emoji/宽字符/组合字符覆盖正常；日志 error 1 条为
  `[maximize] ... error=None` 误报，Xvfb error 1 条。证据在 worktree
  `.logs/soak/color-atlas-2m/{report.md,samples.csv,summary.json}`（gitignored）。
  未跑 15m/30m release soak，2m 结论只作当前门禁参考。

### Slice D 实现记录（2026-12-14，分支 `agent/colr-slice-d`）

- 依赖（全部来自离线 registry cache/lockfile，`CARGO_NET_OFFLINE=true`）：
  `render-wgpu` 增加直接依赖 `skrifa 0.44.0`（只启用 `std`）、
  `tiny-skia 0.12.0`、`resvg 0.48.1`（`default-features = false`，禁用
  svgz/text/system-fonts/raster-images；后续 `feat/svg-embedded-images` 启用
  `raster-images` 支持内嵌 data URL 位图，见下方记录）、`flate2 1`（rust_backend，用于有界
  gzip 解压）；Cargo.lock 只给 `xtervo-render-wgpu` 增加依赖边。
- 共享光栅器（`crates/render-wgpu/src/color.rs`）：
  - **COLR v1**：`rasterize_colr_v1` 用 skrifa `ColorGlyph`/`ColorPainter` 遍历
    paint graph（含 CPAL palette 0；要求 CPAL/palette 0 非空），两遍：先
    `BoundsPainter` 在 font units 求几何 bounds，再按 `cell_h/upem` 计算像素
    尺寸（shrink-only fit 到 1/2 格并居中），用 `ColrV1Painter` + tiny-skia 渲染
    straight-alpha RGBA。支持 PaintSolid、PaintLinear/Radial/SweepGradient、
    PaintTransform/Translate/Scale(+AroundCenter/Uniform)/Rotate/Skew、ClipGlyph/
    ClipBox、PaintColrLayers/ColrGlyph、PaintComposite + 全部标准 blend modes。
    `palette_index == 0xFFFF` 与越界索引回落白色前景（沿用 Slice C 语义）。
    资源有界：渲染前用 read-fonts 原始 paint 结构预检展开后的遍历（LayerList/
    ColrGlyph 复用、嵌套 PaintGlyph 双遍历、深度 64、循环、渐变 stop 256），
    总遍历/回调执行单位上限 2048，超限在 skrifa 遍历前直接返回 `None`，避免
    回调计数无法中止 skrifa 继续遍历的问题；渲染阶段另限画布边 2048、2048
    paint 回调、层深 16、clip 32、渐变 stop 256、总层像素 8M、像素工作量 64M；
    畸形/循环/深度超限/非有限值/负半径径向渐变返回 `None` 走单色回退（不冒充
    完整 COLR v1 边缘情况）。
  - **SVG**：`rasterize_svg` 用 `ttf-parser` 读 `SVG ` 表文档记录 →
    `decode_svg_document` 校验 raw ≤256 KiB、可选 gzip 有界解压 ≤512 KiB、
    UTF-8、拒绝 `<!DOCTYPE`/`<!ENTITY` → **原文档 XML 预检**：拒绝
    `<pattern>`/`<filter>`/`<mask>`/`<marker>`/`<text>`/`<tspan>`/
    `<textPath>`/`<script>`/`<foreignObject>`/`<feImage>`，并拒绝
    `clipPathUnits="objectBoundingBox"` 的 `<clipPath>`（usvg 会按路径顶点展开
    marker 子树、对 objectBoundingBox clip 按引用形状重复转换子树，必须在
    `usvg::Tree::from_data` 建树前拒绝；marker fixture 单测断言 XML 预检直接
    拒绝且耗时 ≤1s）；限制元素 ≤4096、深度 ≤128、根 viewBox 分量与边长
    ≤65536，并在 `usvg::Tree::from_data` **建树前**计费路径段工作：用与 usvg
    相同的 `svgtypes::SimplifyingPathParser` 解析 `<path d>` 段数
    （polyline/polygon 按坐标字符保守计费、基本形状按固定上界），沿
    `<use href="#target">`（`href` 优先于 `xlink:href`，IRI 解析）递归乘上
    引用/嵌套展开重数，memo + checked 算术；循环 `<use>` fail-closed、组合
    XML/use 深度 ≤128、展开节点副本 ≤8192、展开段工作总量 ≤65,536，超限在
    usvg 建树前返回 `None` → **在原文档做 `glyph<ID>` 选择**：无显式 glyph
    ID 的旧文档保持整树渲染；含显式 glyph ID 但缺目标 ID 返回 `None`；命中
    目标（含位于 `<defs>` 内）时把原根节点全部子元素包进 `<defs>`，根只保留
    内部注入的 `<use href="#glyph<ID>"/>`，按 OpenType 规范 `<use>` 语义只
    物化目标并保留其引用的 defs/样式，再对改写后的 XML 预检一次（注入的 use
    同样计入展开重数与路径段预算，合法有界共享 defs/use 文档仍可渲染）→
    `usvg::Tree::from_data`（禁用 text/system-fonts；后续启用 `raster-images`
    并仅允许经预检/二次校验的安全 data URL 位图，`resolve_string` 仍恒拒绝）
    → 整棵改写候选树校验（节点/路径段/渐变 stop 上限；嵌套
    clip ≤8；按 resvg 0.48 实际渲染遍历，以累计变换与 layer shift 计算隔离组
    `layer_bounding_box` 的 `IntRect(floor(x)-2, floor(y)-2, ceil(w)+4,
    ceil(h)+4)`，按根画布 `max_bbox` 裁剪并用 checked 算术检查溢出/非有限值，
    用该实际 sub-pixmap 的宽高像素面积扣账；每个 clip 链层级及 clipPath 内嵌
    带 clip 的组也按目标 sub-pixmap 尺寸逐次扣账，不再按最终字形画布宽×高
    低估；单临时面边长 ≤4096、累计表面像素 ≤8M 且用 checked 算术、溢出/
    非有限值 fail-closed；该预算只覆盖 resvg 图层/clip pixmap 表面，不含
    tiny-skia `Mask`、渐变/路径对象等额外内存，不承诺硬 RSS 上限）→ 按 SVG
    文档尺寸等比 shrink-only fit 到 1/2 格（边 ≤2048，文档边长 ≤65536）→
    `resvg::render` 到 tiny-skia Pixmap → `take_demultiplied()` 得到
    straight-alpha RGBA → 共用 `finish_color_image`。缺表/畸形 XML/坏 gzip/
    危险构造/滥用尺寸/无可见像素/超限返回 `None`。
  - 路由：`rasterize_color_glyph` / `rasterize_color_glyph_with_format` 按 COLR
    （v0 或 v1）→ SVG → 彩色位图尝试；`has_color_support` 识别 COLR v0/v1 与
    `SVG ` 表；失败/空结果返回 `None` 保持单色/占位兜底。
- GPU color 候选与证据（修复轮 2）：`render-wgpu` 的
  `color_fallback_candidates()` 读取 `XTERVO_COLOR_FONT` 并放在主字体之后、
  `XTERVO_FALLBACK_FONTS`/内置 Noto 之前；`ColorFontSource` 只对
  `color_font_formats` 探测为彩色能力的字体保留字节，缺失/非彩色候选安全跳过。
  日志新增 atlas 就绪 `color_candidates=[...]`、候选加载
  `[color-font] loaded color_font=<path> index=<i> formats=<...>`、跳过
  `[color-font] skipped non-color candidate=...`、首次命中
  `[color-font] selected color_font=<path> index=<i> format=<format> first_glyph=...`；
  `AtlasStats`/`FrameStats` 增加 `color_colr_v0`/`color_colr_v1`/`color_svg`/
  `color_bitmap` 每格式命中计数（缓存命中计入），`GlyphAtlas::
  color_font_report()` 输出已加载候选 `path#index[formats]:hits=N`，并进入
  `[gpu-native]` 帧日志 `color_fonts=...`。
- CPU 接入（`crates/app/src/glyph.rs`）：`ColorFace` 增加 `has_colr_v1`/
  `has_svg` 探测，`ColorRaster::Shared(ColorGlyphImage)` 复用共享
  `rasterize_colr_v0/v1/svg`；保留原 CPU COLR v0、PNG/预乘 BGRA 位图路径与
  `color_map` 缓存（键仍为 `(char, span)`，忽略样式）。
- 测试 fixture：提交合成 `crates/render-wgpu/tests/fixtures/colr-v1-test.ttf`
  （基于 colr-v0 fixture 的 glyf/CPAL，U+1F600 solid layers、U+1F601 linear
  gradient+clip box、U+1F602 translate+Screen composite、U+1F603 radial
  gradient、U+1F604 sweep gradient）、`colr-v1-oversized-test.ttf`（原始字节
  很小、4 层 LayerList DAG 深 8 展开 87381 节点的超限 paint graph）、
  `svg-test.ttf`（U+1F600 plain SVG 红/蓝/白、U+1F601 plain green（畸形目标，
  有真实轮廓供单色回落）、U+1F602 gzip SVG 黄/洋红）、`svg-shared-test.ttf`
  （一份 SVG 文档共享顶层 `glyph3` 红底白圆 / `glyph4` 绿底蓝三角；U+1F602
  100000×100000 pattern、U+1F603 1000 万单位 viewBox/尺寸滥用回落）与
  `svg-defs-test.ttf`（`glyph3`/`glyph4` 定义在 `<defs>` 内，引用 defs 渐变、
  CSS class 与共享 `<use>` 元素，另有顶层洋红诱饵；U+1F602 为 800 顶点路径 +
  `<marker>` 滥用文档；U+1F603 为 3 层嵌套 clipPath、2048² 文档用于 clip 预算
  边界测试）、`svg-budget-test.ttf`（U+1F600 为 101 段共享路径 ×800 次
  `<use>` 展开共 80,800 段，用于建树前路径工作拒绝；U+1F601 为合法有界的
  4 段路径 ×8 次共享 `<use>`；U+1F602 为 3 层嵌套 clipPath 隔离组，矩形边界
  是最终画布的 2 倍，512px 画布通过、1024px 画布按实际 sub-pixmap 面积超 8M
  回落）与 `svg-image-test.ttf`（U+1F610..U+1F613 分别内嵌 PNG/JPEG/GIF/WebP
  data URL 位图；U+1F614/U+1F615 为共享文档中的 PNG/JPEG 字形；U+1F616..U+1F61F
  对外链/超大像素/超大边长/坏 base64/非法 MIME/`data:image/svg+xml`/超限
  payload/`<text>`/`<image>` 子元素逐一拒绝），生成脚本
  `scripts/gen_color_fixtures.py`（固定 head 时间戳与 gzip OS 字节，重跑不
  改动已有 fixture 字节）。
- 测试：`render-wgpu` `color.rs` 新增 5 个单测（COLR v1 全部 paint 类型/像素、
  palette 0/前景白色语义、SVG plain+gzip 与畸形、`decode_svg_document` 大小/
  DTD/gzip bomb 边界、畸形/截断 COLR v1 不 panic）；`gpu_text.rs` 新增 4 例
  （COLR v1 5 个 paint GPU RGBA + CPU reference 逐像素/tight match + 缓存不重传
  + 邻格不溢出；SVG plain/gzip GPU+reference+畸形回落单色+禁用 color R8-only；
  COLR v1/SVG 关闭 color 与 8×8 atlas 超限回落；32×32×1 页合成 fixture LRU
  驱逐 + reference 一致）；`app` 新增 COLR v1/SVG CPU 共享逐像素一致与缓存、
  CPU 渲染彩色像素/邻格裁剪、畸形 SVG 单色回落测试；修复轮新增共享 SVG 文档
  glyph<ID> 选择（CPU 光栅、CPU 渲染、GPU+reference 三处断言两字形各自颜色
  形状且不互串）、滥用 pattern/超大 viewBox 文档回落（共享光栅、CPU/GPU 单色
  回落与耗时上界）、指数展开 COLR v1 预检在 2048 单位内截断并回退单色（单测
  断言实际访问单位有界且返回 `None`、GPU 无 RGBA 分配）；全量 `gpu_text`
  34 例与 app color/emoji/colr/svg/ligature/shape/damage/selection 定向测试顺序
  通过；`gpu_images` 10 例通过。修复轮 2 新增：`color.rs` 单测
  `svg_defs_document_selects_glyph_inside_defs_and_preserves_resources`、
  `svg_marker_fixture_is_rejected_by_xml_preflight_before_usvg`、
  `svg_clip_pixel_budget_compares_raw_sum_before_rejecting`；`gpu_text.rs`
  `svg_defs_document_glyphs_render_own_colors_and_shapes_on_gpu`、
  `abusive_marker_svg_falls_back_to_monochrome_on_gpu`（GPU+reference 断言 defs
  内两字形各自颜色、无顶层诱饵、`color_svg` 计数与 SVG 来源报告，marker 回落
  单色且不分配 color atlas）；app CPU 新增
  `svg_defs_document_glyphs_rasterize_own_colors_and_marker_rejected`、
  `svg_defs_document_draws_distinct_glyphs_cpu` 并扩展 abusive 回落覆盖
  marker。修复轮 3 新增：`color.rs` 单测
  `svg_shared_path_work_is_rejected_in_preflight_before_usvg`（800 次引用
  101 段共享路径：`preflight_svg_xml` 返回 `None`、线程局部钩子断言
  `usvg::Tree::from_data` 调用数为 0、合法有界共享路径仍渲染且调用 1 次、
  循环与 130 层 `<use>` 链拒绝）与
  `svg_clip_layer_charges_actual_sub_pixmap_surface_not_final_canvas`
  （2 倍画布 3 层嵌套 clip 隔离层：512px 通过、1024px 按实际 sub-pixmap 面积
  超 8M 返回 `None`）；app `glyph.rs` 新增
  `svg_budget_fixture_rejects_preflight_path_abuse_and_oversized_clip_layer`
  验证共享路径滥用无彩色图/负缓存回落、有界共享路径绿色渲染与 clip 图层边界
  预算；新增直接依赖 `svgtypes 0.16`（已在 lockfile，仅是
  `xtervo-render-wgpu` 依赖边变化）；新增独立进程集成测试
  `crates/render-wgpu/tests/gpu_color_font_env.rs` 验证生产 GPU 候选链读取
  `XTERVO_COLOR_FONT`（主字体之后优先于 `XTERVO_FALLBACK_FONTS`/内置 Noto）、
  只保留彩色能力字体、缺失/非彩色安全跳过、COLRv1/SVG 选择日志字段与
  `color_colr_v0/v1/svg/bitmap` 计数/来源报告（缓存命中计数、四格式之和等于
  `color_glyphs`）。
- 2m soak 证据（2026-12-14 21:31–21:33，最终代码二进制；`DURATION=2m
  SOAK_DISPLAY=:146 XTERVO_SINGLE_INSTANCE=0 BIN=$PWD/target/debug/xtervo
  SOAK_OUT=$PWD/.logs/soak/color-slice-d-2m-final ./scripts/soak.sh`；debug
  二进制 sha256 `7997b69f…`，Xvfb + `winit-software`；因沙盒内
  `/run/user/1000` 只读跳过单实例目录，未改 soak 阈值/脚本）：verdict
  **PASS**，实际 122s / 7 cycles / 12 samples；预热后 RSS 423.2 → 450.0
  MiB（+26.8 MiB，debug 短跑触发脚本增长 WARN）、PSS 414.8 → 441.2 MiB
  （峰值 474.2）、threads 111 → 111、FD 119 → 119、PTY 子进程 25 → 25、
  fatal=0；每 cycle emoji/宽字符/组合字符与 Sixel/IIP 覆盖正常；日志 error
  1 条为 `[maximize] ... error=None` 误报，Xvfb error 1 条（非 root 无法创建
  /tmp/.X11-unix）。证据在 worktree
  `.logs/soak/color-slice-d-2m-final/{report.md,samples.csv,summary.json}`
  （gitignored）。未跑 15m/30m release soak，2m 结论只作当前门禁参考。
- 仍未做 / 明确缺口：SVG `<text>`、`<pattern>`/`<filter>`/`<mask>`/`<marker>`、
  `objectBoundingBox` clipPath、外链/非白名单/畸形/超限图片资源与
  `data:image/svg+xml` 不渲染（XML 预检直接拒绝或 resolver 拒绝）；有界
  `data:image/{png,jpeg,jpg,gif,webp};base64` 内嵌位图见下方后续记录；共享文档选择改写会保留原根全部子元素到
  `<defs>` 并再次预检，顶层非 glyph 内容不会渲染（已由 defs fixture 顶层诱饵
  测试证明）；COLR v1 仅默认 variation location，无用户可变轴实例；skrifa
  规范化后 `r0/r1 < 0` 的径向渐变截断插值不实现，返回 `None` 回落单色；COLR
  v1 无 clip 的根级 `fill` 按无界几何忽略（与 usvg 行为一致，无像素则回落）；
  `0xFFFF` 仍用白色而非终端前景色；超出资源上限的复杂大字体会回落单色；未跑
  混合 ligature+CJK+COLR v0/v1+SVG 单帧验收与 15m/30m release soak；`config.toml`
  仍无彩色/字体字段。

### Slice D 修复轮 2 验收记录（2026-12-15，分支 `agent/slice-d-fix2`，基于 `014f945`）

- 修复 1（SVG 资源上限）：XML 预检直接拒绝 `<marker>` 与
  `clipPathUnits="objectBoundingBox"` 的 `<clipPath>`（usvg 在建树阶段会按
  路径顶点/引用形状展开到子树预算之外）；clip/中间层预算先 `checked_add`
  原始累加再与 8M 上限比较（修复前 `.min(cap)` 先截断导致永远不超限）。
  fixture `svg-defs-test.ttf` 含 800 顶点路径 + marker 文档（U+1F602）与
  3 层嵌套 clipPath/2048² 文档（U+1F603）；单测断言 marker 在
  `preflight_svg_xml` 阶段拒绝且耗时 ≤1s，嵌套 clip 在 1024² 画布通过、
  2048² 画布因原始像素和超 8M 返回 `None`；GPU/app 渲染 marker 文档回落单色
  且不分配 color atlas。
- 修复 2（共享文档 `<defs>` 选字）：选择移到原 XML 文档；命中
  `glyph<ID>`（包含 `<defs>` 内定义）时把原根全部子元素包入 `<defs>`，根只
  渲染 `<use href="#glyph<ID>"/>`，保留 defs 渐变/CSS class/共享 `<use>`，
  顶层无关元素不渲染，改写后再次 XML 预检计入 use 展开上限。`svg-defs-test.ttf`
  的 `glyph3`（defs 渐变红→蓝 + defs 共享白点）与 `glyph4`（defs CSS class
  绿底蓝三角）在 `color.rs`、app CPU 光栅/渲染、GPU+reference 测试中均断言
  各自只画自己的内容、不互串、不泄漏顶层洋红诱饵；GPU 同时断言
  `color_svg` 计数与 `svg-defs-test.ttf#0[SVG]:hits=2` 来源报告。
- 修复 3（GPU color 候选覆盖 + 证据）：GPU 候选链读取 `XTERVO_COLOR_FONT`
  （主字体之后优先于 `XTERVO_FALLBACK_FONTS`/内置 Noto），候选只有经
  `color_font_formats` 表探测确认彩色能力才保留，缺失/非彩色安全跳过；新增
  `color_colr_v0`/`color_colr_v1`/`color_svg`/`color_bitmap` 每格式计数
  （缓存命中计入，和等于 `color_glyphs`）、`color_font_report()` 与日志
  `[gpu-native] ... color_candidates=[...]` / `[color-font] loaded|selected|
  skipped ...` / 帧日志 `color_colr_v0=... color_colr_v1=... color_svg=...
  color_bitmap=... color_fonts=...`。独立进程测试
  `gpu_color_font_env.rs` 覆盖 COLRv1/SVG fixture 覆盖优先级、格式命中、
  来源报告、非彩色与缺失路径安全回退。
- 定向测试：`cargo test -p xtervo-render-wgpu --offline -- --test-threads=1`
  全部通过（lib 41、`gpu_color_font_env` 1、`gpu_images` 10 + 1 ignored、
  `gpu_text` 36）；`cargo test -p xtervo-app --bin xtervo --offline -- svg
  --test-threads=1` 8 例通过，`-- color --test-threads=1` 28 例通过，
  `-- colr --test-threads=1` 5 例通过。
- 2m soak（无阈值/脚本修改；最终代码 commit `190fa69` 的 debug 二进制
  sha256 `3f17c7cb…` / 984797192 bytes，Xvfb + `winit-software`，
  `SOAK_NO_SHOTS=1`，helper 工具来自主 checkout 已构建 target）：
  - COLRv1 fixture：`DURATION=2m SOAK_DISPLAY=:149
    XTERVO_COLOR_FONT=.../colr-v1-test.ttf SOAK_OUT=.logs/soak/slice-d-fix2-2m
    ./scripts/soak.sh` → verdict **PASS**，实际 123s / 7 cycles / 13 samples，
    RSS 831.1→854.7 MiB（+23.6 MiB，脚本增长 WARN）、PSS 805.8→829.5 MiB
    （峰值 842.4）、threads 169→169、FD 119→119、fatal=0；日志有
    `selected color_font=.../colr-v1-test.ttf ... format=colr_v1
    first_glyph=U+1F600` 与 Noto `format=bitmap first_glyph=U+1F468`，帧统计
    `color_glyphs=112 color_colr_v1=35 color_bitmap=77`，来源报告
    `colr-v1-test.ttf#0[COLRv1]:hits=420,NotoColorEmoji.ttf#0[CBDT/CBLC/sbix]:hits=924`
    （另有 16/80 帧同样 v1+bitmap 求和等于 color_glyphs）。
  - SVG fixture：`DURATION=2m SOAK_DISPLAY=:150
    XTERVO_COLOR_FONT=.../svg-test.ttf SOAK_OUT=.logs/soak/slice-d-fix2-svg-2m
    ./scripts/soak.sh` → verdict **PASS**，实际 122s / 7 cycles / 13 samples，
    RSS 831.2→854.7 MiB（+23.5 MiB，WARN）、PSS 805.9→829.5 MiB（峰值
    844.6）、threads 169→169、FD 119→119、fatal=0；日志有
    `selected color_font=.../svg-test.ttf ... format=svg first_glyph=U+1F600`
    与 Noto `format=bitmap first_glyph=U+1F603`，帧统计 `color_glyphs=112
    color_svg=21 color_bitmap=91`，来源报告
    `svg-test.ttf#0[SVG]:hits=276,NotoColorEmoji.ttf#0[CBDT/CBLC/sbix]:hits=1196`
    （另有 16/80 帧同样 svg+bitmap 求和等于 color_glyphs）。
  - 证据目录：`.logs/soak/slice-d-fix2-2m/` 与
    `.logs/soak/slice-d-fix2-svg-2m/`（gitignored；报告内
    `commit=190fa69` 与二进制 sha256 如上）。两份 reports 均保留 RSS 增长
    WARN 与 `log errors=1`（`[maximize] ... error=None` 误报）/
    `xvfb_errors=1`（非 root 无法创建 `/tmp/.X11-unix`）。
- 仍未做/剩余缺口：仅 2m debug soak，未跑 15m/30m release soak；SVG
  `<marker>`/`objectBoundingBox` clipPath 等安全拒绝不渲染；GPU color 证据
  在 `[gpu-native]` 帧日志中仍遵循既有 `first || debug()` 打印频率，但
  `[color-font] loaded/selected` 在首次加载/命中时无条件打印；`config.toml`
  仍无彩色/字体字段。

### Slice D 修复轮 3 验收记录（2026-12-15，分支 `agent/slice-d-fix3`，基于 `e76a21b`）

- 修复 1（建树前路径工作预算）：`preflight_svg_xml` 除检查禁用元素、
  `objectBoundingBox` clipPath、元素/深度/use 展开节点数外，新增按与 usvg
  相同的 `svgtypes::SimplifyingPathParser` 统计 `<path d>` 段数（polyline/
  polygon 按坐标字符保守计费、基本图形按固定上界），沿 `<use>` 目标
  （`href` 优先于 `xlink:href`，IRI 解析）递归乘以展开重数并 memo；循环
  `<use>` 直接拒绝、XML/use 组合深度 ≤128、展开节点 ≤8192、展开段工作
  总量 ≤65,536，全部 checked 算术，超限在 `usvg::Tree::from_data` 之前返回
  `None`。内部 `glyph<ID>` 选择注入的 `<use>` 与共享 defs/样式走同一预检，
  合法有界共享文档保持可渲染。
- 修复 2（resvg 实际图层/clip 分配尺寸）：`SvgTreeValidator` 改为按 resvg
  实际渲染遍历（累计变换 + 隔离组 layer shift）计算隔离组
  `layer_bounding_box` 的 `IntRect`、按根画布 `max_bbox` 裁剪并 checked 校验，
  以 sub-pixmap 实际宽高面积扣图层预算；每个 clip 链层级及 clipPath 内嵌带
  clip 的组均按该实际 sub-pixmap 尺寸逐次扣账，单面临时面 ≤4096、累计表面
  像素 ≤8M，溢出/非有限值 fail-closed。该预算只覆盖 resvg 像素表面，不含
  tiny-skia `Mask`/渐变/路径对象等，不夸大为 RSS 硬上限。
- fixture：新增 `svg-budget-test.ttf`（由 `scripts/gen_color_fixtures.py`
  生成）：U+1F600 共享 101 段路径 ×800 use；U+1F601 合法有界共享路径；
  U+1F602 3 层嵌套 clipPath 隔离层边界为最终画布 2 倍。
- 定向测试（顺序执行，全部通过）：
  `cargo test -p xtervo-render-wgpu --offline --lib -- --test-threads=1`
  （43 例，含新增 2 例）；`--test gpu_text -- --test-threads=1`（36 例）；
  `--test gpu_color_font_env -- --test-threads=1`（1 例）；
  `--test gpu_images -- --test-threads=1`（10 例 + 1 ignored）；
  `cargo test -p xtervo-app --bin xtervo --offline -- svg --test-threads=1`
  （9 例，含新增 1 例），`-- color --test-threads=1`（28 例），
  `-- colr --test-threads=1`（5 例）。未跑 2m/15m soak，未改 soak 阈值；
  不声称本分支已完成长测或实测超额峰值。

### SVG 内嵌位图支持记录（2026-12-24，分支 `feat/svg-embedded-images`）

- 依赖：仅把 `resvg 0.48.1` 的 feature 从 `default-features = false` 改为
  `features = ["raster-images"]`（启用 gif/image-webp/zune-jpeg，均已在
  Cargo.lock/离线 registry）；Cargo.lock 无需新增 crate 或依赖边，仍可
  `cargo check --offline --locked`。
- `render-wgpu::color`：
  - XML 预检只允许 `<image>` 的 `href`/`xlink:href` 为
    `data:image/{png,jpeg,jpg,gif,webp};base64,...`（MIME/base64 大小写按
    data-url 兼容，严格校验 canonical base64；拒绝空白、空 payload、外链/
    相对/HTTP/file、`data:image/svg+xml` 与非法 MIME）；`<image>` 的子元素
    直接拒绝，`<text>`/`<tspan>`/`<textPath>`、`<feImage>`、pattern/filter/
    mask/marker/script/foreignObject 等仍拒绝。
  - 建树前预算：单图 decoded ≤64 KiB、data URL 编码 payload ≤88 KiB、展开后
    总 decoded ≤128 KiB、总图片数 ≤64、单边 ≤65536、单图与 `<use>` 展开总
    像素 ≤ `MAX_COLR_TOTAL_PIXELS`（8M）；PNG 解析 IHDR、JPEG 扫描 SOF、
    GIF 解析逻辑屏+首帧尺寸、WebP 解析 VP8/VP8L/VP8X 尺寸并校验 magic 与
    MIME 匹配，全部 checked 算术；`<use>` 展开显式累加图片数/字节/像素。
  - usvg/resvg 解析使用 `raster-images`；`resolve_string` 恒返回 `None`，
    `resolve_data` 对 MIME/解码字节数/头部维度/像素上限做二次校验后返回
    对应 `ImageKind`（永不加载 SVG 子图）。`SvgTreeValidator` 允许
    `Node::Image`（普通树与 clip 子树）并校验变换/绝对边界有限且在 ≤65536
    坐标内、图片数/总字节，按解码像素计入 8M 中间表面预算；`Node::Text`
    仍返回 `None`。共享文档 `<use>` 改写后再次预检仍保留 data URL 位图。
  - fixture：`scripts/gen_color_fixtures.py` 新增 `svg-image-test.ttf`
    （gid 7+，U+1F610..U+1F61F；固定 head 时间戳+gzip OS 字节，重跑不改
    已有 fixture 字节）；`color.rs` 新增 PNG/JPEG/GIF/WebP 像素与共享路径/
    with_format 格式测试、共享文档位图测试、外链/超大维度/坏 base64/非法
    MIME/svg+xml/超限 payload/text/子元素预检拒绝（断言 `usvg_tree_builds()==0`）
    以及 resolver 契约/预算测试。
- 仍未做：SVG `<text>` 仍不支持；不含完整图片解码校验（预检校验头部与
  预算，渲染阶段解码失败按无像素/位图缺失回落），不改变 soak 阈值。

### COLR/SVG 边缘补全记录（2026-12-25，分支 `feat/svg-colr-edges`，基于 `191545b`）

- **COLR v1 负半径径向渐变**（`render-wgpu/src/color.rs`）：
  - 规范化色带后 `r0`/`r1` 可能为负；新增
    `adjust_radial_negative_radii`/`ColrGradientStop`/`sample_colr_color_line`，
    按 COLR 规范“Radial gradients”实现说明处理：负半径圆不绘制；Pad 在半径 0
    处用相邻 stop 插值颜色截断色带（保留正好在 tip 的 stop，尖变颜色留在绘制
    侧）；Repeat 按周期 1、Reflect 按周期 2 生成反射色带并把两个圆按整周期平移
    到半径非负切片；`r0 == r1 < 0` 不绘制（不置 failed，glyph 无像素时正常回落）；
    推导几何非有限/超界（>1e6）或 tiny-skia 无法构造时 fail-closed 返回 `None`。
  - 新 fixture `crates/render-wgpu/tests/fixtures/colr-v1-neg-radial-test.ttf`
    （`scripts/gen_color_fixtures.py` 确定性生成，固定 head.modified，不改已有
    fixture 字节）：U+1F620 投射 r0=-100、U+1F621 r1=-150、U+1F622 双负、
    U+1F623 非同心负 r0（tip 圆）。
  - 测试：`colr_v1_negative_radial_radii_truncate_at_radius_zero` 验证 r0<0 中心
    插值 tip 色 (191,0,64)、边缘蓝；r1<0 中心 (85,0,170)；双负 Pad 仅末 stop
    蓝色；非同心 tip 多色渐变；`adjust_radial_negative_radii_handles_degenerate_and_repeat_modes`
    覆盖等负半径 Nothing、Repeat/Reflect/Pad 几何非负与色带范围。原有正半径/
    径向渐变测试不回归。
- **SVG `<text>/<tspan>`**：
  - `render-wgpu/Cargo.toml` 给 resvg 增加 `text` feature（保留
    `raster-images`、不启用 `system-fonts`/`memmap-fonts`/`svgz`）；所需
    fontdb/harfrust/skrifa/unicode-bidi/unicode-script/unicode-vo/xmlwriter/
    base64 均已在本机离线 registry+lockfile，**Cargo.lock 未改动**，
    `--offline --locked` 通过。
  - 字体源：`SvgFontSource` 仅从 `discover_font_path()`（`XTERVO_WGPU_FONT`/
    `XTERVO_FONT_PATH` 或既有固定候选）解析出的单个终端等宽字体文件读取
    （≤16 MiB），读入内存 `fontdb::Database` 并把 serif/sans/cursive/fantasy/
    monospace generic family 全部映射到该 face；不扫描系统字体、不读 fontconfig、
    不联网、`resolve_string` 恒 None。文档含文本但安全字体不可用/解析失败时在
    `usvg::Tree::from_data` **之前**返回 `None`（fail-closed 回落单色）。
  - 预检/校验：XML 预检只允许 plain `<text>/<tspan>`，拒绝 `<textPath>`/
    `<tref>`/`<altGlyph*>`/`<glyphRef>`、text 内非 tspan 元素、嵌套 text、
    tspan 脱离 text、文本与内嵌 `<image>` 混合文档（保持原有 image fixture
    `<text>` 拒绝测试语义）、任意非 image 外部 `href`/`xlink:href`（只允许
    `#fragment`）、`<?xml-stylesheet?>`、`<style>`/inline style 的 `@import`/
    `@font-face`/非 `#id` `url(...)`。文本预算：总字符 ≤256（按 `<use>` 展开
    重数 checked 累计）、文本元素 ≤64、布局后 glyph 数 ≤512；`x/y/dx/dy`、
    `rotate`、`font-size`、`letter-spacing`/`word-spacing`、`baseline-shift`、
    `textLength` 及其坐标列表必须解析成功、有限且绝对值 ≤65536（含祖先继承
    属性与 inline style 关键长度属性），`textLength` 不允许负值；渲染树校验
    (`SvgTreeValidator::validate_text`) 再次限制文本字符/glyph 总数、文本
    transform/abs bbox 有限且 ≤65536，按 resvg 相同的 flattened group 路径
    校验节点/路径段/图层/clip 预算，并把路径坐标 finite/≤65536 检查加入
    `validate_path`。
  - 新 fixture `svg-text-test.ttf` 确定性生成（含 name ID 6 PostScript name
    供 fontdb 解析）：U+1F620 合法绿色 `<text>M` + 红色 `<tspan>M`、U+1F621
    textPath、U+1F622 300 字符超限、U+1F623 超大 x、U+1F624 CSS @import、
    U+1F625 超大 textLength、U+1F626 外部 use href。
  - 测试：`svg_text_fixture_renders_plain_text_and_tspan_with_discovered_font`
    （host 有字体时验证像素，无字体时验证 fail-closed）、
    `svg_text_provided_font_renders_and_missing_font_fails_closed`（用 fixture
    字体确定性像素/重复一致/无字体时 `usvg_tree_builds()==0`/非文本 SVG 不触碰
    字体/空或超限字体拒绝）、`svg_text_abuse_documents_rejected_before_usvg`
    覆盖 fixture 与 inline 滥用（textPath/超字符/超元素/超坐标/非有限/超大
    attributes/rotate/font-size/letter-spacing/继承属性/inline style 超大
    font-size/外链 CSS url/外部 use href/CSS @font-face/text 内 title/负
    textLength/边界 256↔257/use 展开超限/文本+图片混合）全部在预检拒绝且不建
    usvg 树。
- **COLR v1 可变轴实例**：检查确认 `ColorGlyph::paint(LocationRef::default())`
  的坐标为空/归一化全 0，即字体默认实例；skrifa `var_deltas` 在 coords 为空时
  跳过全部 delta，默认实例语义正确（无需改代码路径）。新增确定性 fixture
  `colr-v1-var-test.ttf`：raw fvar wght 400..700(default 400) +
  PaintVarSolid palette0 alpha 1.0 与 ItemVariationStore delta（wght=700 alpha
  变为 0）。测试 `colr_v1_default_instance_ignores_variation_deltas_and_axes_are_exposed`
  断言 axes/默认 location 全 0、直接 skrifa 非默认 wght=700 确实应用 delta（alpha
  0）、公共 `rasterize_colr_v1` 默认实例渲染红色。**任意非默认轴实例仍不支持**：
  当前无用户级 axis 选择器/config/API，CPU/GPU color 缓存键（字符/span/style）
  不含 variation coordinates；接入需要新增 API/UI 与缓存键/预算验证，文档
  （FONT_FALLBACK §7、README）明确保留为未支持边界，不宣称支持。
- **GPU 非 PNG sbix/JPEG-TIFF 评估**：GPU 经 swash `scale_color_bitmap`；swash
  0.2.10 `BitmapFormat` 只有 Alpha/Packed/Color/Png，无 JPEG/TIFF 解码。CPU 经
  owned_ttf_parser/ttf-parser 0.25.1 `glyph_raster_image`，其 `sbix` 解析器只
  接受 `png `/`dupe`，`jpg `/`tiff` 直接返回 `None`（上游 TODO support JPEG and
  TIFF），CPU 仅额外支持预乘 BGRA32 CBDT/EBDT。没有现成的安全有界 JPEG/TIFF
  sbix 解码路径可低成本接线，因此本次不改代码，FONT_FALLBACK §7 记录精确边界
  （新增需自写 sbix 图片类型解析 + 有界解码器/尺寸像素预算），继续回落单色。
- 本地验证：`cargo test --release --offline --locked -p xtervo-render-wgpu -- --test-threads=1`
  → lib 57 PASS（color 30，含新增 6 例）、`gpu_color_font_env` 1 PASS、
  `gpu_images` 13 PASS + 1 ignored、`gpu_text` 38 PASS；`Cargo.lock` 无 diff；
  generator 重跑已有 7 个 fixture 的 md5 全部保持不变并新增 3 个 fixture。
  `cargo check --release --offline --locked -p xtervo-app --bin xtervo`
  PASS（exit 0，仅既有告警）。未跑 2m/15m soak，不在本记录冒称完成长测。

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

### Slice A — GPU shaping（先主字体/ASCII，不改颜色）✅

- 在 `render-wgpu` 增加 `harfrust` 直接依赖（离线可编译）。
- `GlyphKey` 增加 `(glyph_id, px, style)` 变体；`ensure_glyph` 保留 char→glyph
  兼容入口，新增加 `ensure_glyph_id`。
- 按 **row + 相同 style/foreground + 主字体覆盖** 聚合 cell.text 为 run；用
  harfrust 一次 shape；cluster 的 UTF-8 偏移映射回 cell 列；连字组只在首格
  画 shaped glyph，其余格跳过 glyph（背景/选择照画）。
- 无连字字体行为必须与今天逐字节一致（新增“shape 结果退化”对比测试）。
- 测试：用 JetBrains Mono `=>` 的 shaping 结果，断言一个 glyph 实例、覆盖
  两格、像素与 CPU reference 一致；无连字字体仍每格一个 glyph。

### Slice B — CPU shaping ✅（默认关闭，`XTERVO_CPU_LIGATURES=1`）

- 在 `crates/app/src/glyph.rs` 复用同一套 row run 聚合/映射，按 shaped glyph
  画到 CPU frame；CPU/GPU 像素对比纳入 e2e。
- 保留 fallback：CJK/宽字符/组合字符仍走现有逐字/逐 cluster 路径。

### Slice C — RGBA color atlas ✅（独立 lazy RGBA array + COLR v0 / PNG 彩色位图；COLR v1/SVG 仍属 Slice D）

- `texture_2d_array` 从 `R8Unorm` 扩为 `Rgba8Unorm`（或新增独立 color array）。
  推荐**同一 RGBA array**：单色 glyph 写 RGB=255/alpha=mask，彩色写 RGBA；
  实例增加 `color_mode: u32`，shader 单色采样 `.a`、彩色采样 `.rgba`。
- 先支持 COLR v0：`swash::scale_color_outline` 返回带 color index 的层，
  按 CPAL 取色合成 RGBA；测试用 Noto Color Emoji COLR 字体。
- CBDT/CBLC 位图：`scale_color_bitmap` 直接 RGBA，复用现有 CPU 逻辑做对照。
- 内联 emoji 的内存预算、page LRU、damage 像素测试；默认页数内存从 4 MiB
  变 16 MiB，需要重新门禁。

### Slice D — COLR v1 / SVG ✅（COLR v1 paint graph + 有界 SVG 子集；边界见实现记录）

- COLR v1：skrifa `ColorGlyph` paint graph（solid/gradient/transform/composite），
  或继续用 swash 的新 API；若实现成本过高，单独 feature gate，不能把 v0 当
  “全部 COLR”。（已用 skrifa ColorPainter + tiny-skia 实现上述 paint 类型；
  负半径径向渐变/可变轴实例等边界见上）
- SVG：从 `SVG ` 表取 gzip SVG doc，用 resvg 渲染到 RGBA，再进 atlas；
  需要限制 doc 大小/复杂度，避免恶意字体。（已实现对 raw/gzip 文档的有界
  解析与渲染，禁用 text 与外链图片，内嵌位图仅允许有界 data URL
  PNG/JPEG/GIF/WebP；`SVG ` 表本身按 ttf-parser 读取，文档可为 plain 或
  gzip，遵守 256 KiB raw/512 KiB 解压/输出像素上限）
- 验收：混合文本（ASCII 连字 + CJK + COLR v0/v1 + SVG emoji）在 CPU/GPU
  两条路径的像素差/ink IoU；15m soak RSS 预算。（各来源已分别有合成 fixture
  的 GPU reference + CPU 共享逐字节/渲染测试；**15m GPU-native 门禁已补**
  2026-12-15：`fd1ff29` + `XTERVO_GPU=1 SLINT_WGPU_CPU=1` + fixture
  `XTERVO_COLOR_FONT`，两轮 910/911s、91 采样 PASS：COLRv1 帧
  `color_colr_v1=25 + bitmap=55`，SVG 帧 `color_svg=15 + bitmap=65`，日志
  有 `[color-font] selected ... format=colr_v1/svg`，线程/FD 不涨、PSS 增长
  约 100MiB 为 RSS 斜率 WARN。单帧混合 ligature+CJK+COLR v0/v1+SVG 的联合
  验收仍未跑）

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
