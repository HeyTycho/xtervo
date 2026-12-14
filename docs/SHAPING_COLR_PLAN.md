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
  svgz/text/system-fonts/raster-images）、`flate2 1`（rust_backend，用于有界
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
    UTF-8、拒绝 `<!DOCTYPE`/`<!ENTITY` → XML 预检（拒绝 `<pattern>`、`<filter>`、
    `<mask>`、`<image>`、`<text>`、`<script>`、`<foreignObject>`；限制元素
    ≤4096、深度 ≤128、`<use>` 展开 ≤8192、根 viewBox 分量与边长 ≤65536）→
    `usvg::Tree::from_data`（禁用 text/system-fonts/raster-images，并将
    `ImageHrefResolver` 的 data/string resolver 都设为拒绝，避免读本地文件或
    解码内嵌位图）→ 按 `glyph<ID>` 选择：共享文档只渲染目标元素（用节点
    abs/relative transform 还原文档坐标系并调用 `resvg::render_node`），无显式
    glyph ID 的旧文档保持整树渲染，含 glyph ID 但缺目标 ID 返回 `None` →
    选中子树校验（节点/路径段/渐变 stop 上限；隔离组临时图层按画布像素与 8M
    中间像素预算约束；嵌套 clip ≤8）→ 按 SVG 文档尺寸等比 shrink-only fit 到
    1/2 格（边 ≤2048，文档边长 ≤65536）→ `resvg::render`/`render_node` 到
    tiny-skia Pixmap → `take_demultiplied()` 得到 straight-alpha RGBA → 共用
    `finish_color_image`。缺表/畸形 XML/坏 gzip/危险构造/滥用尺寸/无可见像素/
    超限返回 `None`。
  - 路由：`rasterize_color_glyph` 按 COLR（v0 或 v1）→ SVG → 彩色位图尝试；
    `has_color_support` 识别 COLR v0/v1 与 `SVG ` 表；失败/空结果返回 `None`
    保持单色/占位兜底。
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
  有真实轮廓供单色回落）、U+1F602 gzip SVG 黄/洋红）与 `svg-shared-test.ttf`
  （一份 SVG 文档共享 `glyph3` 红底白圆 / `glyph4` 绿底蓝三角；U+1F602
  100000×100000 pattern、U+1F603 1000 万单位 viewBox/尺寸滥用回落），生成脚本
  `scripts/gen_color_fixtures.py`。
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
  通过；`gpu_images` 10 例通过。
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
- 仍未做 / 明确缺口：SVG `<text>`、内嵌位图（data URL）与外链/图片资源不渲染
  （安全禁用）；COLR v1 仅默认 variation location，无用户可变轴实例；skrifa
  规范化后 `r0/r1 < 0` 的径向渐变截断插值不实现，返回 `None` 回落单色；COLR
  v1 无 clip 的根级 `fill` 按无界几何忽略（与 usvg 行为一致，无像素则回落）；
  `0xFFFF` 仍用白色而非终端前景色；超出资源上限的复杂大字体会回落单色；未跑
  混合 ligature+CJK+COLR v0/v1+SVG 单帧验收与 15m/30m release soak；`config.toml`
  仍无彩色/字体字段。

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
  解析与渲染，禁用 text/内嵌与外链图片；`SVG ` 表本身按 ttf-parser 读取，
  文档可为 plain 或 gzip，遵守 256 KiB raw/512 KiB 解压/输出像素上限）
- 验收：混合文本（ASCII 连字 + CJK + COLR v0/v1 + SVG emoji）在 CPU/GPU
  两条路径的像素差/ink IoU；15m soak RSS 预算。（各来源已分别有合成 fixture
  的 GPU reference + CPU 共享逐字节/渲染测试；单帧混合 ligature+CJK+COLR v0/v1
  +SVG 验收与 15m release soak 仍未跑）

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
