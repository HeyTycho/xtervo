# 字体回退、彩色 emoji 与宽字符渲染

> 状态（2026-12-25，含 COLR/SVG 边缘补全）：主等宽字体缺字时按系统字体链回退；
> 中文、emoji、Nerd Font 图标、组合音标都有明确行为；字体链全部按需解析，纯 ASCII
> 会话不增加启动/RSS。**彩色 emoji 默认开启**：Noto Color Emoji 等 CBDT/CBLC/sbix
> 位图字体由 `ttf-parser` 读位图、`png` 解码，缩放后缓存为 RGBA，绘制在 emoji 原有的
> 1/2 格网格内；**COLR v0 + CPAL 分层、COLR v1 paint graph 与 OpenType `SVG `
> 表子集也已支持（CPU/GPU 共用 `render-wgpu::color` 光栅器，GPU 另有独立惰性
> RGBA color atlas）**。SVG 现在支持有界 plain `<text>/<tspan>`（仅使用已解析的
> 同一终端等宽字体，不扫描系统字体/不联网，缺字体时 fail-closed 回落单色），
> COLR v1 支持规范要求的负半径径向渐变处理（Pad 在 r=0 截断并插值，Repeat/Reflect
> 按整周期平移），但可变轴仅默认实例（见第 7 节）；内嵌 PNG/JPEG/GIF/WebP data URL
> 位图已支持（见 3b）。找不到彩色字体、字形不受支持或解码失败时，保持单色回退与
> 明确占位框，不崩溃、不画 tofu。

## 1. 字体链

内置候选（按用途分组；只有相关组会被真正解析）：

| 组 | 候选（按顺序尝试） | 用途 |
|---|---|---|
| CJK | WQY Micro Hei → Droid Sans Fallback → Noto Sans CJK SC(face 7) → WQY Zen Hei Mono | 中文/日文/韩文/全角 |
| SYMBOL | Noto Sans Symbols 2 → DejaVu Sans | 数学/箭头/框线/单色 emoji（😀 ❤ ✔ 等） |
| EMOJI | Symbola（Ubuntu fonts-symbola）→ Noto Emoji（单色） | 覆盖更全的单色 emoji（有则用） |
| ICON | `SymbolsNerdFontMono-Regular.ttf` 常见系统路径 | Nerd Font / Powerline 私用区图标 |
| COLOR | Noto Color Emoji（Debian/Ubuntu/Fedora 等常见路径） | 彩色位图 emoji，独立管线；不参与 fontdue 轮廓链 |

不同字符只走相关组：

- emoji：**COLOR 彩色位图 → SYMBOL → EMOJI 单色**；彩色字体缺失/不覆盖时自动
  回落单色。彩色管线只探测 COLOR 组与 `XTERVO_FALLBACK_FONTS`，**不会**为了 emoji
  解析 18 MB 的 Noto CJK；
- 中文：CJK → SYMBOL → EMOJI（不碰 ICON/COLOR）；
- Nerd/私用区图标：ICON → SYMBOL；没有 Nerd 字体时直接占位，不去解析 CJK；
- 其它缺字：SYMBOL → CJK → EMOJI。

所有候选都是**惰性**的：`FontSet::load` 只解析主字体；回退链的列表在第一次缺字时
建立（不解析）；每个字体在第一次被这个字符需要时才读文件/解析。解析失败结果也会
缓存，后续同字符不会反复重试。彩色位图字体的文件只读一次、`ttf-parser` 表只解析
一次，失败（文件不存在/不是彩色字体）同样缓存。

### 环境变量

| 变量 | 作用 |
|---|---|
| `XTERVO_FALLBACK_FONTS` | `:` 分隔的额外字体路径（可写 `/path/font.ttc#7`），优先于内置 SYMBOL 组。典型用途：指向用户目录里的 Nerd Font 或自带彩色 emoji 字体 |
| `XTERVO_COLOR_EMOJI=0` | 关闭彩色 emoji（`0`/`off`/`false`/`no`），退回本轮之前的单色回退/占位行为；默认开启 |
| `XTERVO_FONTLOG=1` | 打印每个回退字体的解析耗时/失败，以及彩色字体探测/解码信息 |

示例：

```bash
XTERVO_FALLBACK_FONTS=$HOME/.local/share/fonts/SymbolsNerdFontMono-Regular.ttf \
XTERVO_FONTLOG=1 xtervo

# 指定用户目录里的彩色 emoji 字体（会被当作彩色候选探测）
XTERVO_FALLBACK_FONTS=$HOME/.local/share/fonts/NotoColorEmoji.ttf \
  scripts/font_glyph_shot.sh .logs/font-emoji/custom-color
```

> 静态路径只覆盖 Debian/Ubuntu/Fedora 常见位置；其它发行版直接用环境变量指定。
> 没有做 fontconfig 查询（`fc-match`），避免渲染线程启动子进程。

## 2. 网格宽度规则（重要）

宽度由终端核心（alacritty 0.26 + `unicode-width`）统一决定，渲染层**不能**改网格：

- 宽字符 / emoji 按 **2 格**：首格 `WIDE_CHAR`，第二格 `WIDE_CHAR_SPACER`；
- 组合音标、ZWJ（U+200D）、变体选择符（VS15/16）宽度为 0，挂在**前一个格子**的
  `Cell::zerowidth()` 上，不额外占格；它们不产生 alacritty damage，因此
  `pane.rs` 检测到零宽码位时会强制下一帧整屏重取并扫描零宽表；
- `e + U+0301` 只占 1 格；`❤ + VS16` 只占 1 格（`❤` 本身是窄字符）；
- `👨‍👩‍👧` 在 alacritty 的网格里是 **3 个宽字符 = 6 格**（每个 emoji 2 格，两个 ZWJ
  零宽挂在各自前一个 emoji 上）。彩色渲染按码位逐个组件绘制，不合并成单簇。

### 渲染侧保证“不撑破网格”

- 彩色位图先等比缩放到**该字符占的格子**内：宽 emoji 最大 `2*cell_w`，窄 emoji
  （`❤+VS16`）最大 `1*cell_w`，高度不超过 `cell_h`；水平/垂直居中；
- `blit_color_buf` 横向严格裁剪到 `[格左, 格左 + span*cell_w)`，纵向裁剪到本行；
  即使字体位图异常、DPR/尺寸变化或帧数据损坏，也不会画进相邻格/相邻行；
- 单色字形步进超过 `span * cell_w` 时按比例缩小字号重新栅格化；`blit` 同样横向
  裁剪到 `[格左, 格左 + span*cell_w)`；
- 组合音标没有 GPOS mark attachment：fontdue 不提供锚点，渲染层把标记位图的
  水平中心对齐基字形的墨迹中心；ZWJ/VS 等控制符跳过不画。

## 3. 彩色 emoji 管线

1. 仅对 emoji 码位（`placeholder_kind == Emoji`）调用 `GlyphCache::get_color`；
   ASCII/中文/私用区图标完全不触碰彩色候选；
2. 先探测主字体是否支持彩色表（惰性、缓存含失败），再按
   “`XTERVO_COLOR_FONT` 显式覆盖 → `XTERVO_FALLBACK_FONTS` 追加字体 →
   内置 COLOR 组”顺序探测彩色候选；GPU color atlas 使用同序候选链；
3. **COLR v0 + CPAL**：`render-wgpu::color::rasterize_colr_v0`（swash 0.2.10
   `scale_color_outline` 分层 + zeno mask + CPAL palette 0）按 straight-alpha
   合成 RGBA，缩小并居中到 1/2 格内；
3a. **COLR v1 paint graph**：`render-wgpu::color::rasterize_colr_v1` 先用
   read-fonts 原始 paint 结构预检整张 paint graph，再交给 skrifa 0.44
   `ColorGlyph`/`ColorPainter` 遍历，tiny-skia 0.12 渲染 solid、
   linear/radial/sweep gradient、clip glyph/clip box、transform/translate/
   scale/rotate/skew、COLR layers、composite layers 与标准 blend mode；palette
   0，`palette_index==0xFFFF`/越界索引回落白色前景。预检按展开后的实际遍历
   计费（LayerList/ColrGlyph `use` 复用与嵌套 PaintGlyph 双遍历、深度 64、
   循环、渐变 stop 数 ≤256）并限制在 2048 单位内，因此在 skrifa 开始遍历前就
   拒绝指数展开/超大图，而不是仅在 painter 回调里提前返回；渲染另有画布 2048、
   2048 paint/回调、16 层、32 clip、256 stops、8M 总层像素、64M 像素工作量上限，
   畸形/超限/循环/非有限值返回 `None` 走单色。规范化后径向渐变的 `r0`/`r1` 可能
   为负：按 COLR 规范实现说明，负半径圆不绘制，只绘制半径为正的一侧；Pad 在半径
   0 处用插值颜色截断色带（保留正好位于 tip 的 stop，保证尖变颜色落在绘制侧），
   Repeat/Reflect 将两个圆按整周期（Reflect 周期 2）平移到半径非负的切片并重排
   色带；`r0 == r1 < 0` 不绘制任何像素；推导出的中心/半径非有限或超界（>1e6
   字体单位）返回 `None` 走单色。覆盖 fixture `colr-v1-neg-radial-test.ttf`
   （r0<0、r1<0、双负、非同心 tip）与单测/像素测试；
3b. **OpenType `SVG ` 表**：`render-wgpu::color::rasterize_svg` 用 ttf-parser
   取文档，有界 gzip 解压（raw ≤256 KiB、解压 ≤512 KiB、拒绝 DTD/ENTITY），
   渲染前 XML 预检拒绝 `<pattern>`/`<filter>`/`<mask>`/`<marker>`/`<textPath>`/
   `<tref>`/`<altGlyph>`/`<script>`/`<foreignObject>`/`<feImage>`、外部
   `href`/`xlink:href`、`<?xml-stylesheet?>`、CSS `@import`/`@font-face`/非
   `#id` `url(...)`（含 inline `style`）以及 `clipPathUnits="objectBoundingBox"`
   的 `<clipPath>`（usvg 会按路径顶点展开 marker、按引用形状重复转换
   objectBoundingBox clip 子树，必须在建树前拒绝）；`<image>` 仅允许
   `href`/`xlink:href` 为
   `data:image/{png,jpeg,jpg,gif,webp};base64,...` 的嵌入位图，拒绝外链/
   相对/HTTP/file URL、`data:image/svg+xml`、非白名单 MIME、畸形/空白
   base64、空/超限 payload 以及 `<image>` 内子元素；单图 decoded ≤64 KiB、
   展开后总 decoded ≤128 KiB、≤64 张、单边 ≤65536、单图与展开总像素不超过
   `MAX_COLR_TOTAL_PIXELS`（8M），编码后的 data URL ≤88 KiB+头，均在建树前
   由 PNG IHDR / JPEG SOF / GIF 逻辑屏+首帧 / WebP VP8/VP8L/VP8X 头部解析并
   用 checked 算术计入 `<use>` 展开预算，截断/错配 magic/超限头部 fail-closed；
   同时限制元素 ≤4096、深度 ≤128、根 viewBox 分量与边长 ≤65536，并在
   `usvg::Tree::from_data` **建树前**按与 usvg 相同的 `svgtypes`
   `SimplifyingPathParser` 统计 `<path d>` 段数（polyline/polygon 按坐标字符
   保守计费、基本形状按固定上界计费），沿 `<use href="#target">` 目标解析
   （`href` 优先于 `xlink:href`，支持 IRI）递归乘上引用/嵌套展开重数；工作值
   带 memo、循环 `<use>` 直接拒绝、组合 XML/use 深度 ≤128、展开节点副本
   ≤8192、展开后的路径段工作总量 ≤65,536，全部用 checked 算术，超限在调用
   usvg 前返回 `None`（不会先让 usvg 建 `PathBuilder` 解析共享路径再回落）。
   共享文档的 `glyph<ID>` 选择在**原文档**完成：无显式 glyph ID 的旧式
   单字形文档整树渲染，含显式 glyph ID 但缺目标 ID 返回 `None`；命中目标时
   把原根节点全部子元素（含 `<defs>`、样式、目标元素本身）包进 `<defs>`，
   根只保留内部注入的 `<use href="#glyph<ID>"/>`，按 OpenType 规范的 `<use>`
   语义只物化目标字形并保留其引用的 defs/样式；改写后的 XML 会再次预检，
   注入的 `<use>` 同样计入展开重数与路径段预算（共享 defs 与合法有界
   `<use>` 文档保持可渲染；原地 `<defs>` 内定义的字形 fixture 已验证渐变、
   CSS class 与共享 `<use>` 保留且顶层无关元素不渲染）。usvg/resvg 0.48
   启用 `raster-images` feature（PNG 由 tiny-skia、JPEG 由 zune-jpeg、GIF 由
   gif、WebP 由 image-webp 解码）与 `text` feature（仅离线已有 fontdb/
   harfrust/unicode-*；仍禁用 `system-fonts`/`memmap-fonts`/`svgz`，Cargo.lock
   未改），`resolve_string` 恒返回 `None`（不读本地/外链文件），`resolve_data`
   只接受预检通过并再次校验 MIME/解码字节数/头部维度/像素上限的安全位图，
   `image/svg+xml` 永不加载。**有界 SVG `<text>/<tspan>`**：仅允许 plain
   `<text>/<tspan>`（拒绝 `<textPath>`/`<tref>`/`<altGlyph>`/text 内其它元素、
   嵌套 text、文本与内嵌 `<image>` 混合文档）；文本字符总数 ≤256、文本元素
   ≤64（沿 `<use>` 展开重数 checked 累计）、布局后 glyph 数 ≤512；所有文本
   坐标/长度属性（`x/y/dx/dy/rotate/font-size/letter-spacing/word-spacing/
   baseline-shift/textLength`，含祖先继承属性及 inline `style` 关键长度属性）
   必须有限且绝对值 ≤65536；文本 bbox/变换/展开路径坐标也须有限且 ≤65536，
   路径段/节点仍计入既有预算。字体源只读取 `discover_font_path()` 解析出的
   单个终端等宽字体文件（`XTERVO_WGPU_FONT`/`XTERVO_FONT_PATH` 或固定候选，
   文件 ≤16 MiB），读入内存 fontdb 并把所有 generic family 映射到该 face，
   不扫描系统字体目录、不读 fontconfig、不联网；文档含文本但解析不到安全字体
   时在建树前 fail-closed 返回 `None` 走单色。渲染树校验限制节点/路径段/渐变
   stop、嵌套 clip ≤8 层、`<image>` 节点数 ≤64/总字节 ≤128 KiB/变换与边界
   有限且落在 ≤65536 坐标内，并把每张图片的解码像素与隔离组图层/clip 一起
   计入 8M 像素预算，再按 resvg 0.48
   的实际渲染
   遍历计算隔离组图层/clip 临时 pixmap 尺寸：用累计变换与 layer shift 求隔离
   组 `layer_bounding_box` 的 `IntRect(floor(x)-2, floor(y)-2, ceil(w)+4,
   ceil(h)+4)`，再按根画布 `max_bbox` 裁剪并用 checked 算术检查溢出/非有限值，
   该 sub-pixmap 的宽高**实际像素面积**计入预算；每个 clip 链层级及 clipPath
   内嵌带 clip 的组也按该目标 sub-pixmap 尺寸逐次扣账（不再按最终字形画布
   宽×高低估），单临时面边长 ≤4096、累计表面像素 ≤8M（8,388,608），超限在
   `resvg::render` 前拒绝；该预算只覆盖 resvg 申请的图层/clip pixmap 表面，
   不含 tiny-skia `Mask`（1 字节/像素）、渐变/路径对象等额外内存，不是进程
   RSS 硬上限。测试覆盖 3 层嵌套 clip 在 1024² 画布通过、2048² 画布超限回落，
   以及隔离 clip 图层边界大于最终画布（`svg-budget-test.ttf`：512px 画布通过、
   1024px 画布按实际 sub-pixmap 面积超 8M 回落）。最后按文档尺寸等比
   shrink-only fit 到 1/2 格后渲染。缺表/畸形/超限/无像素返回 `None` 走单色；
4. **位图**：CPU 用 `owned_ttf_parser`（内部 `ttf-parser`）查 cmap 与
   `glyph_raster_image`，支持 CBDT/CBLC、EBDT/EBLC、sbix 的 PNG 位图及
   CBDT/EBDT 预乘 BGRA32；PNG 由 `png` 解码，预乘 BGRA 反预乘为直通 alpha；
   按面积平均缩小到网格内（预乘 alpha 累加）；COLR v1/SVG 走共享光栅器
   `ColorRaster::Shared`；
5. 结果按 `(字符, 样式, 占格数)` 缓存在 `GlyphCache.color_map`，`Rc<Vec<u32>>`
   让缓存命中只复制指针；命中不读字体、不解析字体、不重复解 PNG/缩放；
6. 绘制用独立 RGBA 混合（不套文字 coverage 的 gamma，不乘终端前景色）。
7. **GPU-native 路径**（`XTERVO_GPU_NATIVE`/默认 GPU）使用独立、惰性创建的
   `Rgba8Unorm` color atlas（默认 1 页 1024² = 4 MiB；单色 R8 atlas 仍是
   4 页 4 MiB，纯 ASCII/未出现彩色字形时不分配 color atlas）；COLR v0/v1、
   SVG 与 CPU 共用同一光栅器（输出逐字节一致），位图经 swash
   `scale_color_bitmap` 解码 PNG strike；`color_mode=1` 实例采样 RGBA atlas，
   color atlas 满/超限回落单色，不失败整帧。GPU 彩色候选链同样读取
   `XTERVO_COLOR_FONT`（主字体之后优先于 `XTERVO_FALLBACK_FONTS`/内置 Noto），
   候选只有在表探测确认含 COLR/CPAL、`SVG ` 或位图彩色表后才保留；缺失/非彩色
   覆盖安全跳过并继续后续候选。证据日志：atlas 就绪时打印
   `color_candidates=[...]`；首次加载彩色候选打印
   `[color-font] loaded color_font=<path> index=<i> formats=<...>`；首次命中打印
   `[color-font] selected color_font=<path> index=<i> format=<colr_v0|colr_v1|svg|bitmap>`；
   每帧 `[gpu-native]` 统计含 `color_colr_v0/color_colr_v1/color_svg/color_bitmap`
   及带每候选命中数的 `color_fonts=<report>`（缓存命中计入，四者之和等于
   `color_glyphs`）。集成测试以 `XTERVO_COLOR_FONT` 指向 COLRv1/SVG fixture、
   非彩色字体与不存在路径验证选择优先级、格式计数、报告与安全跳过。

彩色 emoji 保留字体自带颜色，**忽略终端前景色与 INVERSE**（和主流终端一致）；
块状光标下彩色 emoji 仍按彩色绘制，不会被压成占位框。

## 4. 缺字与占位

| 情况 | 行为 |
|---|---|
| 主字体缺字、回退链有轮廓 | 正常绘制（如中文、组合音标、单色符号） |
| emoji 有彩色位图 | 彩色绘制（😀🚀❤👨‍👩‍👧 等）；宽 emoji 占两格，窄 emoji 缩进一格 |
| emoji 是 COLR v0（CPU/GPU） | 彩色分层绘制（CPAL palette 0）；GPU 也走独立 RGBA color atlas |
| emoji 是 COLR v1（CPU/GPU） | 彩色 paint graph 绘制（solid/渐变/变换/clip/合成层，CPAL palette 0）；共享光栅器写入 CPU 缓存/GPU RGBA atlas |
| emoji 是 `SVG ` 表（CPU/GPU） | 有界 plain/gzip SVG 经 resvg 渲染进 shared RGBA（内嵌 PNG/JPEG/GIF/WebP data URL 位图；有界 plain `<text>/<tspan>` 使用同一终端等宽字体；无外链/系统字体扫描；图片与文本受字节/尺寸/像素/字符/字形预算约束）；共享光栅器写入 CPU 缓存/GPU RGBA atlas |
| emoji 只有 JPEG/TIFF sbix / SVG `<textPath>`/text+image 混合/外链或 `data:image/svg+xml` 图片/畸形或超限内嵌位图/`<pattern>`/`<filter>`/`<mask>`/`<marker>`/`objectBoundingBox` clipPath/超大 viewBox / 畸形/超限 COLR v1·SVG（含嵌套 clip 超预算）或含文本但无安全字体 | 回落 SYMBOL/EMOJI 单色轮廓；仍没有则占位框 |
| 彩色字体存在但不覆盖该码位 | 回落单色轮廓；仍没有则占位框 |
| Nerd/私用区图标完全缺失 | 明确占位框：1px 空框 + 中心竖条 |
| 普通缺字（生僻 CJK、未分配码位） | 保持留空（避免满屏空框） |
| 组合标记缺字 | 跳过该标记，不影响基字形 |

占位框是**主动标记**，与字体 `.notdef` tofu 不同：它严格画在字符自己的格子里，
可以通过“空框/中心标记”一眼看出是后端不支持而不是字体没装。彩色字体命中后
会停止继续找单色轮廓，不会为了一个 emoji 去解析整条 CJK 链。

## 5. 测试与验收

```bash
# 单元测试（宽字符/组合/emoji 的 cell 宽度、截断、占位、彩色解码/缓存/裁剪）
cargo test -p xtervo-core
cargo test -p xtervo-app --bin xtervo

# GUI 截图（Xvfb :121，脚本只 kill 自己启动的进程；不碰 :1/Xephyr）
cargo build -p xtervo-app --bin xtervo
FONT_SHOT_DISPLAY=:121 scripts/font_glyph_shot.sh .logs/font-emoji/color-after
XTERVO_COLOR_EMOJI=0 FONT_SHOT_DISPLAY=:121 \
  scripts/font_glyph_shot.sh .logs/font-emoji/color-off
```

已验收截图（本机 2026-11-06，Xvfb :121，font-size 16）：

- `color-after.png`：默认开启——😀🚀❤️✔️👍⚡🎉 为彩色，👨‍👩‍👧 / 👩‍💻 / 🏳️‍🌈
  按 3 个/2 个组件分别彩色绘制，仍占 6/4 格；CJK、组合音标、框线不受影响；
- `color-off.png`：`XTERVO_COLOR_EMOJI=0`——退回单色轮廓/占位框，用于对照与排障；
- 旧一轮字体回退截图 `before.png` / `after-default.png` / `after-nerd.png` 仍在
  `.logs/font-emoji/`，记录彩色 emoji 之前的占位行为。

测试覆盖（本轮新增）：

- `colr_v0_color_emoji_rasterizes_and_matches_shared_image`：合成 COLR v0
  字体（红/蓝/白三层）CPU 光栅、与共享光栅器逐像素一致、缓存命中；
- `colr_v0_color_emoji_draws_rgb_inside_wide_cell`：CPU 实际渲染 COLR v0
  彩色像素与邻格裁剪；
- `colr_v1_color_emoji_rasterizes_and_matches_shared_image` /
  `svg_color_emoji_rasterizes_matches_shared_and_falls_back_on_malformed`：
 合成 COLR v1（solid layers、linear/radial/sweep 渐变、translate+Screen
  composite、clip box）与 SVG（plain/gzip）CPU 光栅与共享 `rasterize_colr_v1`/
  `rasterize_svg` 逐像素一致、缓存命中、畸形 SVG 返回 `None`；
- `svg_shared_document_glyphs_rasterize_own_colors_and_reject_abusive_docs` /
  `svg_shared_document_draws_distinct_glyphs_cpu` /
  `abusive_svg_fixture_falls_back_without_color_pixels`：`svg-shared-test.ttf`
  一份文档两个 `glyph3`/`glyph4` 分别只画出红底白圆/绿底蓝三角，CPU 光栅与
  CPU 实际渲染验证各自颜色；大 pattern 与超大 viewBox 文档不产生彩色像素；
  同一测试确认指数展开 `colr-v1-oversized-test.ttf` 返回 `None`；
- 修复轮新增 `svg_defs_document_glyphs_rasterize_own_colors_and_marker_rejected` /
  `svg_defs_document_draws_distinct_glyphs_cpu`：`svg-defs-test.ttf` 的
  `glyph3`/`glyph4` 定义位于 `<defs>` 内并使用 defs 渐变、CSS class 与共享
  `<use>` 元素，CPU 光栅与 CPU 渲染逐一验证两字形只画自己的红蓝渐变+白点 /
  绿底蓝三角，不泄漏顶层洋红诱饵；同 fixture 的 `<marker>` 文档在 XML 预检
  被直接拒绝（`color.rs` 单测断言 `preflight_svg_xml` 返回 `None` 且光栅耗时
  有界），CPU 渲染回落无彩色像素；`svg_clip_pixel_budget_compares_raw_sum_before_rejecting`
  验证 3 层嵌套 clip 在 1024² 画布通过、2048² 画布因原始像素和超 8M 被拒；
- `colr_v1_and_svg_color_emoji_draw_rgb_inside_wide_cell` /
  `malformed_svg_fixture_falls_back_without_color_pixels`：CPU 实际渲染 COLR v1
  与 SVG 彩色像素、邻格不溢出、畸形 SVG 不画彩色；
- `render-wgpu` `color.rs` 单测覆盖 COLR v1 各 paint 类型、palette 0/前景白色、
  SVG plain/gzip 与畸形、共享 SVG 文档 glyph<ID> 选择与滥用文档回落、
  指数展开 COLR v1 预检在 2048 单位处截断（未交给 skrifa 遍历）、
  `decode_svg_document` 大小/DTD/gzip bomb、畸形/截断 COLR v1 不 panic；
  新增 `colr-v1-neg-radial-test.ttf` 像素测试（r0<0、r1<0、双负、非同心 tip 截断/
  插值颜色）与 `adjust_radial_negative_radii_handles_degenerate_and_repeat_modes`
  （等负半径不绘制、Repeat/Reflect 周期平移）；`colr-v1-var-test.ttf` 验证默认
  实例忽略 wght 变化 delta 且暴露默认轴语义；`svg-text-test.ttf` + 单测覆盖
  plain text/tspan 像素渲染、fixture 字体确定性、无字体 fail-closed 不建 usvg 树、
  textPath/超字符/超坐标/非有限/超大 textLength/CSS @import/@font-face/外链/
  继承属性与 inline style 超限/文本+图片混合/循环 use 展开逐项预检拒绝；
  `svg_shared_path_work_is_rejected_in_preflight_before_usvg` 用
  `svg-budget-test.ttf` 断言 800 次引用 101 段共享路径在预检返回 `None`、
  线程局部钩子确认 `usvg::Tree::from_data` 调用次数为 0（合法有界共享路径仍
  渲染）、循环与 130 层 `<use>` 链 fail-closed；
  `svg_clip_layer_charges_actual_sub_pixmap_surface_not_final_canvas` 断言
  边界为 2 倍画布的 3 层嵌套 clip 隔离层在 512px 画布通过（实际 sub-pixmap
  1,028² × 4 面 ≤8M）、在 1024px 画布按 2,052² × 4 面超 8M 回落；
  `gpu_text.rs` 新增 6 例（COLR v1 GPU+reference+缓存、SVG plain/gzip
  GPU+reference+畸形/禁用、关闭与 budget、合成 LRU 驱逐、共享 SVG 文档两字形
  GPU+reference/邻格/颜色互斥、滥用 SVG 与指数 COLR v1 单色回落）；修复轮新增
  `svg_defs_document_glyphs_render_own_colors_and_shapes_on_gpu`（defs 内两
  字形 GPU+reference/邻格/颜色互斥/无顶层诱饵/`color_svg` 计数/SVG 来源报告）、
  `abusive_marker_svg_falls_back_to_monochrome_on_gpu`，以及独立进程
  `gpu_color_font_env.rs`（`XTERVO_COLOR_FONT` 覆盖 COLRv1/SVG fixture 的
  优先级、格式命中与来源报告，非彩色/缺失字体的安全回退）；
- `color_emoji_decodes_cbdt_and_caches_after_first_time`：CBDT 解码、彩色像素、
  两格/行高尺寸、缓存命中不重复解码（`Rc::ptr_eq`）、emoji 不解析 CJK 字体；
- `color_emoji_narrow_heart_fits_one_cell`：`❤` 单格缩放；
- `color_emoji_is_not_probed_for_ascii_or_cjk`：ASCII/中文不建立彩色链；
- `color_font_loader_rejects_non_color_and_missing_files`：非彩色/缺失字体安全跳过；
- `color_raster_decode_handles_premultiplied_bgra`：预乘 BGRA 反预乘、损坏 PNG；
- `color_scaling_fits_grid_and_keeps_color`：缩放尺寸/颜色、0 尺寸/全透明不 panic；
- `color_emoji_draws_rgb_inside_wide_cell`、`vs16_heart_color_stays_in_one_cell`、
  `zwj_family_color_components_stay_inside_grid`：真实渲染的彩色像素与网格裁剪。

## 6. 性能

- ASCII：主字体命中，不建立/解析回退链；
- 中文：第一次缺字只解析 CJK 组第一个可用字体（本机 wqy-microhei）；
- emoji：彩色字体文件读取 + `ttf-parser` 解析一次（本机 NotoColorEmoji 约 4.8ms
  debug），每个新 emoji 首次出现时解 PNG + 面积缩放一次；COLR v1/SVG 仅对
  emoji 码位首次栅格化一次并写入 `color_map`/color atlas，失败进入负缓存；
  **不会**为 emoji 解析 18 MB 的 Noto CJK；`XTERVO_FONTLOG=1`
  的日志里可看到彩色候选探测与 CJK 加载相互独立；
- 单色 emoji 仍走原轮廓链；整屏 pull 默认保持无分支热路径；只有“帧里已有零宽
  记录”或“本批输入含零宽码位”时才逐格读 `Cell::zerowidth()`。旧一轮 A/B（debug
  bench，波动较大）：dirty 单行约 21µs → 18µs，整屏约 101µs → 85µs；解析
  10MB 约 49–51ms，与基线持平。

## 7. 限制

- **COLR v0 + CPAL、COLR v1 paint graph 与 `SVG ` 表子集已绘制（CPU 与 GPU
  共用 `render-wgpu::color` 光栅器）**。COLR v1 支持 solid、linear/radial/
  sweep 渐变、clip glyph/clip box、transform 系列、COLR layers、composite
  layers 与标准 blend mode；规范化后 `r0`/`r1` 为负的径向渐变按规范说明处理：
  Pad 在半径 0 处插值截断色带，Repeat/Reflect 按整周期平移圆（保留重复/镜像
  色带），`r0 == r1 < 0` 不绘制，非有限/超界推导 fail-closed 回落单色。可变轴
  实例仅支持**默认实例**：`ColorGlyph::paint(LocationRef::default())` 的归一化
  坐标全 0，skrifa 在 coords 为空时跳过全部 variation delta，默认实例语义正确
  并有 `colr-v1-var-test.ttf`（fvar wght 400..700 + VarSolid alpha delta）单测
  覆盖；**不支持任意非默认轴实例**——当前没有用户级 axis 选择器/config/API，
  CPU/GPU 彩色缓存键（字符/span/style）也不含 variation coordinates，接入任意
  轴需要新增 UI/API 和缓存键并做预算验证，故明确保留为未支持边界，不假装支持。
  无 clip 的根级 fill 按无界几何忽略；渲染前 read-fonts 预检把展开后的遍历/
  回调限制在 2048 单位内（深度 64、循环、渐变 stop 256），另有 2048 画布/
  16 层/32 clip/8M 总层像素/64M 像素工作量上限，超限回落单色。SVG 支持有界
  plain/gzip 文档（raw ≤256 KiB、解压 ≤512 KiB，无 DTD/ENTITY），XML 预检拒绝
  `<pattern>`/`<filter>`/`<mask>`/`<marker>`/`<textPath>`/`<tref>`/`<altGlyph>`/
  `<script>`/`<foreignObject>`、外部 href、XML stylesheet PI、CSS `@import`/
  `@font-face`/非 `#id` `url(...)`、`objectBoundingBox` clipPath 与非白名单图片
  （外链/相对/HTTP/file URL、`data:image/svg+xml`、畸形 base64、错配 magic、
  超限字节/维度）；内嵌位图仅允许有界 `data:image/{png,jpeg,jpg,gif,webp};
  base64,...`（单图 decoded ≤64 KiB、展开总 decoded ≤128 KiB、≤64 张、单边
  ≤65536、总像素 ≤8M，预检解析 PNG IHDR/JPEG SOF/GIF 首帧/WebP 头并在渲染树
  再次校验）；usvg/resvg 启用 `raster-images` 与 `text` feature，仍禁用
  `system-fonts`/`memmap-fonts`/`svgz`，`resolve_string` 恒拒绝，`resolve_data`
  二次校验 MIME/字节/头部维度/像素；**SVG `<text>`** 仅支持 plain
  `<text>/<tspan>`（拒绝 textPath/tref/altGlyph、text 内非 tspan 元素、嵌套
  text、文本+内嵌图片混合文档、外部/CSS 引用），总字符 ≤256、文本元素 ≤64、
  布局 glyph ≤512，文本坐标/长度属性（含祖先继承与 inline style 长度属性）必须
  有限且 ≤65536，文本 bbox/路径坐标也须有限且 ≤65536；字体源仅从
  `discover_font_path()` 的单个终端等宽字体路径按 ≤16 MiB 读取进内存 fontdb，
  把所有 generic family 映射到该 face，不扫描系统字体/不联网，字体缺失或解析
  失败时在建 usvg 树前 fail-closed 回落单色。共享文档按 OpenType `<use>` 语义
  只物化原文档（含 `<defs>` 内）的 `glyph<ID>` 元素并保留需引用的 defs/样式
  （已测试 defs 渐变、CSS class、共享 `<use>`），顶层无关内容不渲染；XML 预检
  限制元素/深度/viewBox 边长，并在建树前按 `<use>` 展开重数累计路径段/文本
  工作（`svgtypes` 解析 `<path d>`、展开节点 ≤8192、段工作 ≤65,536、展开文本
  字符/元素受同样上限、循环 `<use>` 与深度 >128 拒绝），共享路径滥用不会进入
  usvg 建树；渲染树校验限制节点/路径段/渐变 stop、嵌套 clip ≤8，并按实际隔离组
  sub-pixmap/边界尺寸逐个扣除图层与 clip 临时表面像素（单面边长 ≤4096、累计
  ≤8M，checked 算术、溢出/非有限值 fail-closed；只计 resvg 表面像素，不含
  Mask/路径对象等额外内存，不承诺硬 RSS 上限）；畸形/超限/无可见像素回落单色。
  CPAL 只取 palette 0，`color_index=0xFFFF` 用白色而非终端前景色。
  CPU 侧位图支持 CBDT/CBLC、EBDT/EBLC、sbix 的 **PNG** 与 CBDT/EBDT 预乘
  BGRA32；GPU color atlas 位图经 swash 仅支持 PNG strike（swash 0.2.10 的
  BitmapFormat 只有 Alpha/Packed/Color/Png，没有 JPEG/TIFF 解码），非 PNG 原始
  32-bit CBDT/CBLC 与 sbix JPEG/TIFF 未验证/不支持；CPU 的 owned_ttf_parser/
  ttf-parser 0.25.1 在 sbix 解析器中遇到 `jpg `/`tiff` 直接返回 `None`
  （上游 TODO support JPEG and TIFF），因此当前没有已存在的安全有界 JPEG/TIFF
  sbix 解码路径，新增需另写 sbix 解析 + 解码器 + 尺寸/像素预算，本次明确保留为
  未支持边界并回落单色。GPU 位图与 CPU 位图解码/缩放实现独立，不保证逐字节
  一致；COLR v0/v1 与 SVG 两条路径共享同一实现（逐字节一致）。
- ZWJ 家族 emoji 不会像 kitty/wezterm 那样合并成单个 2 格字形：alacritty 0.26
  的网格按码位计宽，本仓库只做渲染层逐码位彩色绘制，不修改终端宽度语义。若两个
  组件共用同一 ZWJ 序列的单字形（如家庭/彩虹旗），当前不会使用该合字位图，而是
  分别绘制各组件并顺序覆盖；肤色/旗帜等由网格决定是独立码位还是零宽标记。
- 彩色位图按**逻辑字号**解码/缩放，不按 DPR 超采样；HiDPI 下由 Slint/合成器放大，
  与现有文字光栅化策略一致。
- 彩色 emoji 忽略终端前景色/INVERSE，这是有意的显示行为；如需要主题化，只能关闭
  彩色 emoji。
- 组合音标用“居中到基字形墨迹中心”的近似，没有 GPOS 锚点；极端字体/多标记叠加
  可能与排版引擎有 1–2px 差异。
- 内置路径是 Debian/Ubuntu/Fedora 常见位置；其它发行版请用 `XTERVO_FALLBACK_FONTS`。
- 回退字体按需解析仍可能占用较大 RSS（wqy-microhei 约 170 MB、Noto CJK 更大）；
  只在真正遇到缺字时发生。彩色 emoji 位图缓存在内存（约几十字节/像素），
  大量不同 emoji 会线性增长。
