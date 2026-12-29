# Changelog

xtervo 的版本与 tag 规则见 `docs/RELEASING.md`。

## [Unreleased]

## [0.8.0] - 2026-12-29

0.7.3 之后的功能与可靠性版本；GitHub Release 资产首次包含 x86_64 AppImage，
并纳入 `SHA256SUMS`/可选 GPG 签名。

### Added

- GPU-native 非不透明默认背景合成；分数 HiDPI target 对齐与 Sixel/IIP 缩放；
  无效/非显示 GPU 选择回退 CPU/Skia 不 panic。
- SVG `<image>` 受限内嵌 data URL 位图、COLR v1 负半径径向渐变、受限纯文本
  SVG `<text>/<tspan>`；GPU 字形光栅评估（当前不重写）。
- 原生 Wayland `wl_data_device` 文本剪贴板/PRIMARY 与外部 `text/uri-list` 文件拖放；
  GlobalShortcuts portal 探测与可用时 Quake 注册生命周期。
- 会话可选周期 scrollback autosave 与恢复远端 Profile 可选 fail-closed 重连。
- 显式离线安全更新 CLI（`--check-update`/`--update`）与本地脱敏崩溃报告；
  Snap manifest/脚本、APT 仓库生成脚本；Flatpak 本地 manifest/宿主 shell/app_id/bundle；
  AppImage 纳入 release workflow 与校验和/签名。
- 标签拖拽即时预览/插入线/跨窗口移动；配置页/Profiles 操作精简；帮助页启动参数；
  Quake 默认热键 Super+T，运行时启停/换键与退出恢复几何。

### Fixed

- vendored `alacritty_terminal` 鼠标跟踪复位对齐 xterm/kitty 语义（复位任意
  1000/1002/1003 关闭整组跟踪）；应用退出回到 shell 时复位残留鼠标/焦点模式。
- OSC 遇到 CAN/SUB 立即中止（对齐 xterm.js），不再上报半截通知。
- 粘贴 CRLF/空行/UTF-8 归一化、hotkey backquote/tilde、Profile 大分组稳定性测试补齐。

### Tests / Gates

- Release workflow 构建 tar.gz/.deb/AppImage，校验 `SHA256SUMS`（可选签名），
  对打包二进制复跑 GPU e2e、合成器透明与 30m GPU soak 后再发布资产。

## [0.7.3] - 2026-12-17

基于 0.7.2 的显示/GPU 修复，补齐设置图标去重与完整发布门禁；v0.7.2 资产保留不变。

### Changed

- 设置页图标去重：32 张设置卡片全部显式使用语义独立的 Lucide 线性图标
  （延续 24 viewBox / 1.6px 圆头描边风格），补齐此前缺省回退 `gear` 的 13 张
  卡片，以及 `window`/`keys`/`plugins`/`gear` 等重复复用；`bold`/`images`
  统一为线性 Path；新增 `scripts/check_settings_icons.py`（接入 CI）防止卡片
  漏配或重复图标回归。

### Fixed

- 窗口关闭确认：WM/OS 窗口关闭事件（`WindowEvent::CloseRequested`）现在与
  Slint 关闭按钮走同一 `request_close` 路径，不再绕过 `confirm_close`；单 Tab/
  单 pane 在检测到运行中子进程或 OSC 133 `Output` 阶段时也会弹出确认并列出
  会话；`confirm_close = false` 保持直接关闭。
- 发布门禁环境：Ubuntu 24.04 runner 动态解析 lavapipe ICD（`lvp_icd.json`，
  22.04 为 `lvp_icd.x86_64.json`）；`e2e_gpu_native.sh` 为每个模式隔离
  `XDG_RUNTIME_DIR/XDG_STATE_HOME` 并设置 `XTERVO_SINGLE_INSTANCE=0`，应用
  非零退出时打印 app.log 尾部；CI/Release 失败步骤输出 `::error` 摘要便于
  无日志权限时定位；runner 补装 `libxkbcommon-x11-0`（winit X11 启动依赖，
  曾导致干净 runner 上 app panic/exit 101）。
- 新增 `promo/wallpapers/` 4 套 xtervo wordmark 深色壁纸（1080p/2K/4K 16:9）
  与 `scripts/gen_wallpapers.py` 生成脚本/预览图。

### Tests / Gates

- 新增 `docs/TEST_GATES.md`：梳理 L0–L4 门禁嵌套关系、每道门禁测试内容、测试
  原则与已知边界；证据归档 `docs/evidence/gates-v0.7.3/`。
- 生产路径 damage 契约：`filter_scene_text_to_damage_bounds` 从 app 抽到
  `render-wgpu` 共用；新增真实 `Frame → SceneBuilder → 过滤 → 渲染` 8 步
  partial-vs-full 逐字节 GPU 测试（独立 renderer/target oracle、中间静态行保留、
  bbox 外行不重画）。
- 增强 `scripts/e2e_gpu_native.sh`：验证默认 GPU 启动、固定 JetBrains Mono 字体、
  稀疏 TUI 更新、行级静态/动态墨迹、精确图片上传计数、opacity 0/0.54/0.99
  预乘矩阵与背景图混色区间；修复整屏 IoU 掩盖缺行、子串误匹配等假绿路径。
- 新增合成器透明门禁 `scripts/e2e_compositor_alpha.sh`（headless sway + grim，
  两种背板 x opacity 1.0/0.54，真实输出像素；能捕获 Slint 父层/surface 不透明）。
- `scripts/soak.sh`：GPU-native 不再被强制成 winit-software；新增
  `SOAK_EXPECT_BACKEND=gpu-native` 严格断言（adapter/backend 日志 + diagnostics
  snapshot 探针 native_ready/present_ready + native_frames 持续增长 + 禁止 CPU 回退）。
- CI 新增 `render-contracts`（scene/graphics/render/render-wgpu/app integration，
  llvmpipe/Vulkan + 严格字体/GPU 前置校验）、`gpu-xvfb`（增强 GPU e2e + X11
  tear-off + 多窗口 GPU）、`compositor-alpha`（sway+grim）；test job 增加 llvmpipe
  GPU 环境与字体/Vulkan ICD 校验。
- Release workflow 重构为嵌套门禁：`gate-tests + gate-compositor → build →
  package-gate（对打包后的 dist/xtervo-stripped 重跑 GPU e2e/合成器透明/30m
  GPU-native soak 并核对 SHA-256）→ publish`；新增 Nightly workflow
  （render-wgpu 全量 + GPU e2e + 多窗口 + 合成器 + 15m GPU soak）。
- 验证结果（本地候选，llvmpipe）：`cargo test --workspace` 全绿；e2e/tab
  tear-off/多窗口 GPU/合成器透明/2m GPU soak 均 PASS；真实硬件桌面矩阵仍需
  宿主/自托管机验收（详见 `docs/TEST_GATES.md` §5/§7）。

## [0.7.2] - 2026-12-16

### Fixed

- GPU-native 局部重绘：文字筛选与后端 clear/scissor 统一使用 damage 外接矩形，
  修复两个不相邻脏行之间未修改文字被清掉的问题。
- GPU-native 默认背景：非不透明默认背景（`background_opacity < 100%`）的 pane
  改走 CPU 帧路径（并丢弃旧 GPU target），避免 WGPU target 固定 alpha=255
  丢失终端透明度/背景图混合语义；后续再为 GPU-native 增加原生 alpha 支持。
- 修复 `theme_bg_rgb()` 把内存序 RGBA 当 0xRRGGBB 返回导致的 R/B 通道互换
  （GitHub Dark `#0d1117` 被 GPU 画成 `#17110d`），以及 `set_opacity()` 对已
  打包 `theme_bg` 再打包一次的问题。
- 无背景图但 `terminal_transparent=true` 时，Slint 分屏内容区父矩形也透明，
  半透明终端可以真正透出桌面。
- 测试：app 全量 **891 passed / 2 ignored**；GPU e2e CPU/GPU/fallback/opacity
  四路径 **PASS**；新增 disjoint-damage GPU 回归测试、`theme_bg_rgb`/`set_opacity`
  单测与 opacity 截图预乘断言。

## [0.7.1] - 2026-12-15

### Fixed

- Release workflow 的 `Install system dependencies` 补装 `openssh-client`、
  `fonts-dejavu-core`、`fonts-noto-cjk`（与 CI 对齐），修复 Release gate 在干净
  runner 上 app 单测因缺少 `ssh-keygen`/CJK/DejaVu 字体失败的问题。v0.7.0 tag
  的 workflow 因此未产出发布资产；v0.7.1 是 0.7 发布线的首个正式发布。

## [0.7.0] - 2026-12-15

- **0.7.0 发布门禁**：app 全量单测 **888 passed / 2 ignored**；原生 Wayland DnD
  e2e 四家 headless 合成器 **GNOME 42.9 22 PASS、GNOME 46.0 22 PASS、sway 1.7
  21 PASS、KWin 6.6.4 21 PASS**；15m soak **PASS**（909s，fatal=0，线程
  112→112 / FD 120→120；RSS/PSS 增长为 WARN 启发式）。证据见
  `docs/VERIFICATION.md`、`docs/evidence/dnd-matrix-2026-12-15/`。

- 彩色字形 Slice D（分支 `agent/colr-slice-d`）：在共享
  `render-wgpu::color` 光栅器上新增 **COLR v1 paint graph** 与 OpenType
  **`SVG ` 表** 彩色字形；CPU/GPU 共用同一输出并沿用现有惰性 RGBA color
  atlas（无新增 GPU 资源，默认开关保持 `XTERVO_COLOR_EMOJI=0/off/false/no`）。
  - **COLR v1**：`skrifa 0.44` `ColorGlyph`/`ColorPainter` 遍历 paint graph，
    `tiny-skia 0.12` 渲染 solid、linear/radial/sweep 渐变、clip glyph/clip box、
    transform/translate/scale/rotate/skew（含 around-center 形式）、COLR layers、
    composite layers 与全部标准 blend mode。沿用 CPAL palette 0；
    `palette_index == 0xFFFF` 及越界索引仍按 Slice C 语义回落白色前景。
    资源有界：画布边 ≤2048、paint 回调 ≤2048、层深 ≤16、clip ≤32、渐变
    stop ≤256、总层像素 ≤8M、像素工作量 ≤64M；超限、循环、负半径径向渐变或
    畸形表安全返回 `None` 走单色回退。
  - **SVG `SVG ` 表**：`ttf-parser` 取文档 → 有界 gzip 解压（raw ≤256 KiB、
    解压后 ≤512 KiB，拒绝 DTD/ENTITY）→ `usvg`/`resvg 0.48` 以禁用
    text/system-fonts/raster-images 和外链/data URL 图片的配置解析渲染 →
    按 1/2 格等比 fit/center 写入共享 RGBA 路径。缺表、畸形 XML/gzip、超限或
    无可见像素返回 `None`。
  - **能力探测/CPU**：`has_color_support` 识别 COLR v0/v1 与 `SVG ` 表；
    `ColorFace` 支持 COLR v1/SVG 并复用共享光栅器（与 GPU 逐字节一致），
    原 CPU COLR v0 / CBDT/CBLC/sbix 位图路径保留。
  - **测试 fixture**：新增合成 `crates/render-wgpu/tests/fixtures/colr-v1-test.ttf`
    （solid layers、linear/radial/sweep 渐变、translate+Screen composite、clip
    box）与 `svg-test.ttf`（plain + gzip SVG），生成脚本
    `scripts/gen_color_fixtures.py`。`color.rs` 新增 5 个单测；`gpu_text.rs` 新增
    4 个测试（COLR v1 GPU/reference/缓存、SVG GPU/reference/畸形回落、禁用与
    budget、合成 fixture LRU 驱逐）；`app` 新增 CPU 共享逐像素/渲染/畸形回落
    测试；`gpu_text` 32 例与相关 app 测试（color/emoji/colr/svg/ligature/shape/
    damage/selection）顺序通过。
  - **未覆盖/边界**：SVG `<text>` 与内嵌/外链位图不渲染（安全禁用）；COLR v1
    无用户可变轴实例（仅默认 location），规范化后负半径径向渐变不做截断插值
    而回落单色；`0xFFFF` 仍用白色而非终端前景色；完整混合文本的 ligature +
    CJK + COLR v0/v1 + SVG 单帧验收仍拆分在多组定向测试中；15m/30m release
    soak 未跑；2m debug soak PASS（RSS 423.2→450.0 MiB，threads/FD
    111→111/119→119，fatal=0），证据与限制见 `docs/SHAPING_COLR_PLAN.md`。

- 彩色字形（Slice C，分支 `agent/color-atlas`）：新增**独立惰性 RGBA8
  color atlas**（默认 1 页 1024² = 4 MiB，仅第一个彩色字形出现时分配；
  默认 R8 mask atlas 4 页 4 MiB 不变，非彩色/关闭时仍 4 MiB；首次分配后总
  GPU 常驻 8 MiB），`GlyphInstance` 增加 `color_mode`（0=mask/1=RGBA），
  shader 增加 binding 3，color atlas 复用同一分页/LRU/CPU mirror 并在满/超限
  时安全回落单色。支持 **COLR v0 + CPAL**（CPU/GPU 共用 `render-wgpu::color`
  的 swash 0.2.10 分层光栅器，palette 0，straight-alpha，逐像素一致）与
  GPU/CPU **CBDT/CBLC/sbix PNG** 彩色位图（CPU 原 ttf-parser/png 位图管线保留；
  GPU 经 swash）。默认开启，与 CPU 原开关统一：`XTERVO_COLOR_EMOJI=0/off/false/no`
  关闭；颜色关闭/纯 ASCII 时 `color_gpu_bytes()==0` 且非彩色像素逐字节一致。
  本机 Noto Color Emoji 是 CBDT/CBLC 不是 COLR，新增 976 字节合成 COLR v0
  fixture 做 CPU/GPU 红蓝白层像素测试；`gpu_text.rs` +5 例、`color.rs` 单测、
  `app` CPU COLR 像素/共享一致性测试。当时 COLR v1 paint graph 与 SVG 尚未
  实现（已由上方 Slice D 补齐）；GPU 非 PNG 原始 32-bit CBDT/CBLC、sbix
  JPEG/TIFF 未验证；CPU/GPU 位图解码独立不保证逐字节一致；CPAL 仅 palette 0。

- **原生 Wayland 跨窗口 Tab DnD**（默认开启 `wayland_native_tab_drag = true`）：
  通过 vendored `third_party/winit`（winit 0.30.13）最小补丁直接实现
  `wl_data_device` v3 source + destination（**未修改 Slint**；raw wayland-client，
  无 sctk data_offer 引用环）。每进程 nonce + 每拖拽一次性 MIME/token；进入目标
  只匹配同一 device 上的活动本地 source 并绑定 `source_drag_id`，Drop 一次性
  消费；源写强制 `O_NONBLOCK` 有界（1500ms/64KiB）；目标仅在读到的字节与源
  payload 逐字节一致、目标窗口未关闭且源事务存在时才 `finish` 并发 Drop；
  失败/取消/关窗走 `Failed`，不迁移、不误 tear-off。`wayland_tab_drag_out =
  "off" | "single" | "always"` 控制拖出所有窗口释放是否新建窗口（默认 off）。
  四家 headless 合成器实测：GNOME 42.9 / GNOME 46.0 各 22 PASS、sway 1.7 /
  KWin 6.6.4 各 21 PASS（`scripts/e2e_wayland_native_tab_dnd.sh`、
  `e2e_wayland_sway_tab_dnd.sh`、`e2e_wayland_kwin_tab_dnd.sh`）；关闭开关回退
  旧近似路径（`scripts/e2e_wayland_tab_drag_out.sh` 4 PASS）。边界：仅同进程、
  Esc 与窗口外取消共享 `cancelled`、`xdg_toplevel_drag_v1` 跟手未接、物理桌面
  输入未测；详见 `docs/WAYLAND_DND_DECISION.md`。

- GPU-native 文字新增**可选**主字体 ASCII 连字 shaping（默认关闭，
  `XTERVO_GPU_LIGATURES=1` 开启）。用 HarfBuzz port `harfrust` 按
  row/style/foreground 聚合 run，把 conventional 与 contextual（JetBrains Mono
  `=>`/`!=` 等）连字映射回 cell：首格画一个 shaped glyph、覆盖格抑制逐字符
  glyph，背景/选择/下划线/光标位置不变。atlas 增加 glyph-id key（字符 key
  保留），仍复用 R8 mask、分页/LRU/CPU mirror。关闭时逐字符路径逐字节一致；
  开启时公开 `render_scene` 入口按上一帧/当前帧 shaped 行把 partial damage
  扩成整行横带（非 shaped 行保持 cell 级 scissor），app 包装层仍保留整行 cell
  过滤，保证与 full redraw 逐像素一致。CPU 回退路径仍未 shaping，
  当时 COLR/COLRv1/SVG 未实现（后续 Slice C/D 已补齐）。

- CPU 回退文字新增**可选**主字体 ASCII 连字 shaping（默认关闭，
  `XTERVO_CPU_LIGATURES=1` 开启；truthy 解析与 `XTERVO_GPU_LIGATURES` 一致，
  其余值保持关闭）。复用同一 `harfrust 0.12` 与 Slice A 相同的 row run 聚合/
  cluster→cell 映射：仅主字体覆盖的单列可打印 ASCII 参与 shaping；JetBrains
  Mono `=>`/`!=` 等 conventional/contextual 连字跨两格只画一个可见 glyph，
  覆盖格抑制逐字符 glyph，但背景/选区/下划线/光标位置和行级 damage 语义不变。
  CJK/宽字符/组合音标/回退/emoji 保持原逐字符路径；关闭时逐字符路径逐字节
  一致，不调用 shaper、不读/保留字体 bytes。新增 CPU 与 GPU 参考几何/ink
  对比测试。当时 COLR 未实现；COLR v0/位图见上方 Slice C，COLR v1/SVG 见上方
  Slice D。

- 修 P1：多行粘贴确认现在锁定请求时的目标 pane，避免迁移后文本落到新活动
  Tab；私钥口令层纳入 IME 焦点覆盖检查；取消关闭确认会清 pending；迁入 Tab
  会关闭目标窗口已过期的右键菜单；设置搜索的 80ms 布局补偿在搜索框持有焦点
  或设置已关闭时不再重发 focus；atlas 在 prepare 前先递增 serial，驱逐页后
  构建失败时旧 PreparedText 不能继续通过校验。e2e 改为比较迁移前后真实 shell
  PID，而不是仅比较 PaneId/输出子串。

- 设置搜索可定位到具体控件：49 条 catalog 各自带稳定 token，命中后聚焦真实
  TextInput/Stepper/Select/Segmented/Switch/ActionBtn，或高亮并滚到只读行/卡片；
  `SettingsFocus` 全局负责 target/seq/滚动，Tab 焦点链保持不变。新增 token 唯一性、
  Slint 接线完整性和中英文命中测试。

- GPU-native 文字：glyph atlas 从单页 1024²（1 MiB）改为默认 4 页
  `texture_2d_array`（4 MiB）；`AtlasConfig.pages` / `XTERVO_ATLAS_PAGES`
  可配置 1..=8 并按设备 `max_texture_array_layers` 收敛。页满时整页 LRU
  驱逐（保留当前帧引用的页），不再频繁全量 reset；单页 `AtlasConfig::new`
  的溢出测试行为保留。新增 `pages_active` / `pages_capacity` /
  `page_evictions` 统计。

- 打包/发布：新增可选 GPG 分离签名（`package.sh` 的 `XTERVO_SIGNING_KEY` /
  release workflow 的 repo secret）与 `install-release.sh` 固定公钥+指纹验签；
  新增 Flatpak manifest 骨架与离线签名/验签测试。

- 跨窗口迁移不再无条件把键盘焦点切到终端，避免目标窗口的口令框失去输入；
  目标处于关闭确认时拒绝投递；新窗口迁移被拒时立即关闭空窗口，不残留 timer。
  tear-off/drop e2e 增加同一 PaneId 迁移后新输出与源内容保留断言。



### Fixed

- 跨窗口 Tab 迁移改为保留**进程级全局 PaneId**（不再重映射），PTY 唤醒/重绘
  路由保持一致；新窗口使用空初始化，不再先启动默认 shell/Profile 或 SSH 预检。
- 迁移前校验目标窗口仍存在、每个 leaf runtime 存在、目标无同 id pane，并拒绝
  仍在自动重连或有未处理退出通知的 pane；目标已有 Tab 用 `insert_tab` 保持
  pinned 前缀。
- 跨窗口拖拽改用 X11 指针下真实窗口判定，不再用标签内容宽度当窗口边界；
  Pin 菜单仍在原位置，Move 放到最后，避免旧坐标误触。



### Added

- X11 跨窗口拖入已有窗口：拖拽释放时按 X11 指针下窗口映射目标 WindowId，
  复用迁移事务但不清空目标原有 Tab；修复目标 default tab 的 pane id 撞车
  （现按目标现有 pane/tab 分配唯一 id）。新增 `e2e_tab_drop_window.sh`。
  原生 Wayland DnD 仍未实现，命令/右键移动可用。



### Added

- X11 Tab **拖出窗口 tear-off**：拖到标签栏左右边界外松手，复用 Move Tab 的
  迁移事务新建窗口，PTY/runtime 不重启；新增 `scripts/e2e_tab_tearoff.sh`。
  拖入已有窗口/原生 Wayland DnD 仍未实现。



### Added

- Tab 右键/命令面板新增 **Move Tab to New Window**：把 Tab 连同分屏树、PTY、
  PaneRuntime 迁移到新窗口（pane id 重映射，不重启子进程；Wayland 也不依赖
  DnD）。新增 tear-off / drop-existing e2e 验证源 Tab 保留与目标 PTY。



### Fixed

- 旧 `.xtervo-install.toml` 的 `signature = "verified"` 不再显示成正式整包
  验证，改为 `verified · legacy metadata (scope unknown...)`；v2 元数据仍显示
  `verified · payload`。



### Security

- Release workflow 增加发布门禁：tag 必须等于 `v<Cargo.toml version>` 且指向
  当前 `GITHUB_SHA`，并在同一 SHA 上跑 `cargo test --locked`；打包使用
  `cargo build --locked`，任一门禁失败不会上传产物。



### Added

- 设置页自定义控件可聚焦：Segmented / Stepper / ControlSelect 增加 FocusScope
  与 accent 焦点环；Stepper 支持 +/-/上下键，ControlSelect 支持 Enter/Space 打开。
  Tab 焦点链覆盖按钮、开关、分段、步进、下拉与文本输入；搜索跳转仍到卡片。



### Fixed

- 插件确认弹窗期间目录 id 被替换时，`confirm_enable` 在授权前校验
  `manifest.id == key`；同权限的另一个插件不会被旧弹窗批准（新增回归测试）。



### Fixed

- 插件 Enable 确认绑定**发起窗口**展示的权限快照：`confirm_enable` 接收该窗口
  的 permissions 并与实时清单比对；多窗口展示不同权限时不会串批。



### Fixed

- 插件 Restart 不再复用旧 supervisor 配置：停止旧 runtime 后用刚验签的新清单
  重建，避免入口变化后执行未经本次核验的文件。
- Enable 权限确认保存“弹窗打开时”的权限快照；Allow 时实时清单若新增权限则
  拒绝并要求重新确认。
- 收紧 require_signature 时停止**所有**运行中的插件（不再按 id 保留），防止
  同 id 旧实例借新签名包继续运行。



### Fixed

- 插件 Enable/Restart 在启动前重新读盘、验签，并用**新清单**的权限指纹核对
  用户确认；发现后权限变大不能沿用旧确认。
- 收紧 require_signature 时，按“当前运行集合 − 新 supported 集合”停止插件，
  被移走/清单损坏的旧 runtime 也不会漏停。
- Tabby 设置页导入在 Profile 已落盘、Config 保存失败时，把 Profile 磁盘也
  回滚到导入前，避免当前窗口与重启后看到两份不同数据。



### Fixed

- v2 树摘要只跳过根层保留名的**普通文件**；同名目录/符号链接直接拒绝，
  防止把载荷藏进 `.xtervo-install.toml/` 目录。
- 设置页“要求签名”开关热更新会重新发现并停止不再支持的插件；Enable/Restart
  前重新读盘验签，避免沿用发现时的旧 `supported`/旧入口内容。
- 插件“签名”栏只显示实时 `SignatureStatus`，本地 install metadata 不再把
  unsigned 显示成 verified。
- Tabby 设置页导入先快照 Profiles/Config，Profile 或 font/hotkeys 保存失败
  回滚并显示错误；Tabby 导出拒绝加载失败的 Profile 库；CLI 配置保存失败
  退出非零。



### Fixed

- v2 树摘要只排除**根目录**的 `plugin.toml.sig`/`.xtervo-install.toml`，子目录同名
  文件仍参与签名；路径改用 Unix 原始字节，反斜杠不再被编码成 `/`。
- 插件发现传入 `plugin_require_signature`；`Invalid`/`Unverifiable` 一律
  `supported=false`，自动启动/Enable 拒绝；强制签名只接受 v2（v1 显示 manifest only）。
- 用户手动 Restart/关闭分屏/关闭其他标签会取消对应 pane 的待触发自动重连 timer。
- Profile 导出（CLI/设置页）检查 `load_error`；设置页导入先克隆 store，保存失败
  回滚并显示错误；`--import-tabby` 落盘失败退出非零。
- session 备份先复制到唯一临时文件，再对复制字节解析 + fsync，全部成功才原子替换
  `.bak`，消除检查/复制竞态与 fsync 失败污染。
- 安装/校验/回滚的 WASM 入口统一走 `resolve_wasm_entry`，与发现规则一致。



### Security

- 插件签名升级为 **v2 整包树摘要**：签名覆盖安装目录内除 `plugin.toml.sig`
  和 `.xtervo-install.toml` 外的所有文件（路径+内容 SHA-256），安装/校验/
  回滚重新计算 staging 树摘要；新增文件/改文件/删文件都会拒绝。v1 仍兼容，
  但 UI 明确标记 `verified · manifest only`。`plugins sign` 改为签整包。



### Fixed

- 拉帧控制消息投递失败时重新置位 `pull_needs_full`：跳帧后下一次 pull 强制
  全量，不再把 skipped 空帧当作下一帧的增量基底；core 背压测试检查该不变量。



### Fixed

- Profile 库损坏/未来版本/读失败时进入**只读保护**：保留错误状态，`save_checked`
  拒绝覆盖原文件（新增损坏/未来版本单测），避免空库覆盖真实配置。
- session 备份轮换只复制**可解析**的主快照，并先写同目录临时文件再原子替换；
  从 `.bak` 恢复后保存坏主文件不再污染好备份（新增测试）。



### Fixed

- 自动重连状态改为 **per-pane**（attempts/timer/稳定 timer 都以 pane 为键）：
  同一 Profile 的两个 pane 不再互相取消重试；关闭/转后台/重开 pane 会清理
  自己的 timer，避免到点又开新 Tab。
- Labs“持续自动重连”语义收口：把**总上限**提高到 20（含正常次数），
  `reconnect_max_attempts = 0` 仍表示关闭；CHANGELOG/UI 文案与实现一致。
- CLI `--import-profiles` 使用 `save_checked`，落盘失败返回非零并打印原因，
  不再假成功。



### Added

- 设置新增 **实验室（Labs）** 分类：首个实验开关为“持续自动重连”（把总上限提高到 20 次，包含正常次数；
  正常次数为 0 时仍关闭，复用最后一档退避），配置持久化，可热更新；后续
  shaping/滚动恢复/跨窗口标签等实验项都放这里。



### Fixed

- 右键菜单/SFTP/SSH fwd/关闭确认里 16 处硬编码文案改走 `Lang.t`（List、Target、
  Mode、Chmod、Upload、Retry、New Dir、Queue…、Paste…、Always Allow、
  Close xtervo?、L/R/D 等），中文模式不再混英文。



### Added

- 设置页键盘快捷：Alt+↑/↓ 按侧栏顺序切分类、Alt+1..9 直达、Ctrl+F 聚焦搜索
  并全选；分类步进有单测。控件级 Tab 焦点链仍待补。



### Added

- 设置搜索支持键盘导航：↑/↓ 选择结果、Enter 打开选中项；结果行高亮并自动
  滚动到可见位置。跳转目标仍是设置卡片（控件级焦点待补）。



### Added

- Tab 拖拽支持跨 pinned/unpinned 组：pinned 拖到 unpinned 区自动 unpin，
  反向拖进 pinned 区自动 pin，落点 gap 精确插入；新增 Workspace 单测并更新
  `e2e_tab_pin_drag.sh`（跨组不再 blocked）。



### Changed

- Profile 表单的外观覆盖区新增 **跟随全局**：一键清空字号/历史/光标/闪烁/主题
  覆盖，保存后新开 Tab 即继承全局外观。

- 视觉铃跟随系统 **reduced motion**：GNOME/GTK `enable-animations=false` 时
  不再闪烁（`gsettings` 不可用时按正常动画处理）。
- README 已知限制只保留应用内可执行项；Wayland 定位/剪贴板/DnD、进程恢复等
  平台或不可行项不再列入。

- 设置页/侧栏图标最终采用 **Tabler Icons**（MIT，1.6px 圆角描边、20px 渲染、跟随主题），
  粗体用花体 `ℬ`，光标/下拉箭头用 Lucide；卡片标题图标为 85% accent，
  随主题自动变色。归属见 `docs/LICENSING.md`。

- 设置页视觉层级按参考图放大：卡片标题 15px/700 + 20px 线性微图标、
  说明 12px/subtext、padding 24/spacing 18、卡片间距 20；字段标题 14/500、
  说明 12px、标签列 300px、控件 44px 高（Stepper 44/36）；侧栏 244–300px、
  导航 44px、active 3px 竖条 + 8% accent、分组标题 12px/1.2px 字距；
  设置标题 20px、搜索框 40px；Stepper 数值使用 JetBrains Mono。

- 渲染管线收口：glyph atlas 与 GPU instance buffer 已是持久资源；stage0 纹理本就按
  脏行 `write_texture`。本次补上 native 文本的 **damage-aware batch**：只把与脏区
  相交的 cell 送进 prepare，配合已有 scissor 保留其余像素，实例构建/上传量与脏区
  成正比。redraw 已合并到最多 60fps。
  注：`set_rendering_notifier` 是获取 Slint WGPU30 device/queue 的唯一入口，不能移除；
  Skia 的 partial-render 限制不适用于当前 `actual_renderer=wgpu30`。

- 设置 → 终端 → 字体改为**下拉列表**：Default + 本机等宽字体（fc-list），自动去掉
  Light/Bold 等字重变体；文案从“字体族”改为“字体”。新增 `scripts/e2e_font_picker.sh`。

- Profile 表单为 SSH / 串口 / Telnet 增加 **Auto reconnect** 开关；修复自动重连
  计数被 `open_profile_tab_manual` 清空导致退避/上限失效的问题（自动路径不再清零，
  连接真正成功后才清零）。

- 主题跟随系统新增 **xdg-desktop-portal** `org.freedesktop.appearance color-scheme`
  作为首选来源（5s 轮询，覆盖 KDE/sway 等非 GNOME 桌面），GNOME 继续用
  `gsettings monitor` 即时响应；没有 portal 时仍回退 gtk-theme / COLORFGBG。
- 自定义主题支持**热重载**：主题目录变化约 2s 内重新扫描（含插件主题）、刷新
  设置页主题网格并重推当前主题，不再需要重启。

- Tab 重命名框抽成 `TabRenameBox` 组件，按被双击 Tab 的绝对矩形定位（横排/竖排
  通用），不再固定在窗口左上角；新增 `scripts/e2e_tab_rename.sh` 做像素级断言
  （框必须落在 Tab 上、Enter 后标题写回）。

- 新增 4 套内置主题（12 → 16）：**Solarized Dark**、**Gruvbox Light**、**GitHub Dark**、
  **Kanagawa Wave**；补齐 Solarized / Gruvbox 的深浅配对，`theme = "auto"` 的浅色
  默认改为 **Gruvbox Light**。README / 文档站 / 主题画廊同步为 16 套。

- 默认主题改为 **Gruvbox Dark**（深色）/ **Gruvbox Light**（浅色）：`theme = "auto"`
  时按系统深浅选择，`ThemeRegistry::dark_default/light_default` 同步；12 套内置主题
  （含 Tokyo Night / Nord / Yaru / Catppuccin 4 变体）全部保留。配色偏好调研只作
  方向参考（VS Code 安装量/Stars 不等于终端用户偏好），最终以维护者偏好为准。
- 发布素材全部按 Gruvbox 重做：4 支 GIF（综合/拖拽/查找/内联图片）、`demo-poster.png`、
  `assets/social-preview{,-light}.png`；README/文档站用 12 主题画廊
  `docs/images/themes.png` 替换旧的 light/dark 截图（旧截图删除），画廊把 Gruvbox
  标为默认。

- 设置页控件不再拉满整行：`SettingField` 从 `width:100%` 的纵向堆叠改成
  「标签/说明在左、控件右对齐」的行式布局，控件按类型限宽（语言/主题 220、
  Stepper 180、其余默认 260）。「语言」并入「主题」卡片成为「界面」。
  外观/终端/窗口/保险库/帮助/MCP 等所有复用该组件的设置页一起生效。
- 设置行改为「标签定宽 240 + 控件紧跟其后」，不再把控件推到卡片最右、中间留一大块
  空白；开关行也统一到同一控件列。Tab 栏左上角品牌图标与搜索按钮互换（品牌在左、
  搜索在其右）。
- 其余设置页统一：新增 `SettingActions` 紧凑按钮行（保险库/配置/工作区/高级/
  插件安装/帮助/反馈），按钮不再 `horizontal-stretch` 拉满整行；插件安装路径改为
  行式 `SettingField`。
- e2e 同步：`e2e_settings_i18n` 的语言分段坐标、`e2e_settings_help` 的旧快捷键/
  索引数/命中数断言、`e2e_settings_icon` 的右键菜单高度；并修好无 xdg-open 场景
  把 PATH 清空导致 shell 127 退出、弹窗遮住 Help 按钮的问题。

- 终端右键菜单的中文标签加 1px 字距：四字项（向右拆分/重置并清空/保存内容）
  不再逐字贴紧，与设置页分组标题的 0.4px 同一量级；菜单宽度、行高与 Rust 侧
  `menu-content-h` 计算不变。
- 品牌标记扁平化：保留 T + 琥珀光标，去掉渐变/发光；新增
  `assets/icon-light.png`、`assets/wordmark-{dark,light}.png` 与
  `assets/lockup-{dark,light}.png`，由 `scripts/gen_icon.py` /
  `scripts/gen_wordmark.py` 生成。README 头部改用深/浅色自动切换的 T lockup。

### Fixed

- 自动重连复用原 pane：timer 到点优先 `restart_exited_pane`，断网重试不再每次
  新开一列失败 Tab；只有原 pane 已被关闭才回退新开。

- GPU 图片纹理缓存改为保留**所有 pane 的并集**：此前每个 pane 渲染时只保留
  自己的 source，会把其它 pane 正在用的图片淘汰，来回切 pane 反复重传。
  新增并集单测；关闭 pane 时同步清理。

- GPU 启动补帧只执行一次：180/800/1500/2100ms 的 timer 谁先看到 GPU 就绪谁
  `redraw_all()`，其余跳过；不再在首帧后重复整窗重绘。

- Profile 表单保存改为先落盘：`ProfileStore::save_checked` 返回错误时回滚内存、
  保留表单并显示原因，不再出现“界面已保存、重启后消失”或新建重试重复 Profile。
  新增写入失败单测。

- 自动重连计数不再在“首段输出”时清零（SSH 密码提示/错误输出也会触发），改为
  保持连接 5s 后清零；断线未恢复则继续累计退避与上限。

- 自动重连改成 **每个 Profile 独立 timer**（`reconnect_timers: HashMap`），第二个
  连接断线不会再取消第一个的待重连；连接成功/手动打开/耗尽时清理对应 timer。

- 中文模式下搜索界面混入英文：标签搜索占位 “Search tabs”、空态
  “No matching tabs”、查找栏占位 “Search…” 改为 `Lang.t`（搜索标签 /
  没有匹配的标签 / 搜索…）。

- 串口打开后 CPU 暴涨的真正原因：每个数据块都触发一次 redraw，隐藏 Tab 的
  pane 也参与；实测两个串口时 WGPU 渲染到 **389fps**。现在隐藏 pane 在 UI 层
  直接跳过渲染（core actor 仍处理数据，切回时补帧），可见 pane 合并到最多 60fps。

- Tab 重命名框多 Tab 时全部偏到最右：双击处理器改用命中区自身的 `self` 几何，
  不再引用循环里的命名元素 `tab-box`；命令/右键入口在打开时也由目标 Tab 刷新锚点。
  框宽高与 Tab 一致并限制在窗口内；点空白/别的 Tab 立即取消。

- 串口打开后 CPU 暴涨（补充）：有的 CDC/CH340 驱动不遵守 VTIME，`read`
  立刻返回 `TimedOut`，上一版只给 `WouldBlock` 退避仍会忙循环；现在 `TimedOut`
  也退避 5ms。
- 串口打开后 CPU 暴涨：`SerialReader`/`SerialTransport` 在驱动返回 `WouldBlock`
  （非阻塞句柄）时立即 `continue` 形成忙循环；现在给 `WouldBlock` 加 10ms 退避，
  `TimedOut` 仍走 100ms 阻塞路径。
- 自动重连定时器触发时用 `runtime::current_window()`（回调栈已退出，通常为 None）
  导致重连永远不执行；改为捕获创建时的 `window_id`。
- Profile 菜单移到 Settings 之上，`>_` 不再把设置 Tab 切走；新建配置保存后主动
  打开，打开 Profile 时收起设置视图。
- 主机密钥弹窗的 “Once in terminal / Continue (terminal)” 补 Lang.t；
  静态文案测试的右键菜单切片止于 Settings 段头（Profile 菜单移动后不再吞掉整段）。

- GPU 字形图集满（`glyph atlas full`）不再让整个进程永久回退 CPU：`GpuTextRenderer`
  在 `AtlasError::Full` 时清空图集并重试当前帧（只重新栅格化可见字形），
  `AtlasStats` 增加 `resets`，`[gpu-native]` 日志增加 `atlas_resets=` 和一条
  “glyph atlas reset” 事件。新增集成测试
  `full_atlas_resets_and_retries_instead_of_failing_the_frame`：64×64 图集 +
  94 个唯一字符，断言 reset 后帧不失败且画面上有字形像素。
  现场：2026-11-30 18:47 运行中的实例被 CJK/italic/多字号把 1024² 图集填满，
  整进程回退 CPU 并持续 4 天（10.6 MB 日志，0 panic）；重启才能恢复。
- 设置 → 配置页不再被「工作区」卡片压住：Workspaces 卡片此前被写成 Profiles 页
  Flickable 的第二个子元素，和「配置」卡片同一坐标叠放，把配置列表、默认配置提示
  以及「新建配置 / 管理配置… / 导出/导入配置…」整块盖住（用户看到的就是“没有新建
  配置选项”）。现已移进 Profiles 页的 VerticalLayout。新增
  `scripts/e2e_profiles_page.sh`：源码结构断言（Workspaces 必须在 profiles-layout
  内）+ 真实点击「新建配置」并确认表单打开。
- 点击终端内联图片的归属：聚焦 pane 的应用开了鼠标上报（dsh-tui 等 TUI）时，
  普通左键现在按 SGR 上报交还应用，由应用打开自己的大图预览；`Ctrl+左键` /
  `Shift+左键` 才打开 xtervo 灯箱，没开鼠标上报的应用（catimg/chafa 等）行为不变。
  图片命中层同时补齐中键/右键/滚轮：中键本地粘贴、右键按 `right_click` 策略
  弹菜单或转发、滚轮上报时交给应用。新增 `scripts/e2e_image_click_route.sh`
  回归（上报应用收到 `ESC[<0;x;yM`、Ctrl+点击开灯箱、右键弹菜单、滚轮
  `ESC[<64;`、非上报应用普通点击开灯箱）。
- IME 候选框定位改为聚焦 pane 的 **Frame 视口光标**（grid row + `display_offset`，
  clamp 到可见行），不再使用绝对 grid 行；滚动历史时光标点跟着视口走。
- 删除鼠标点击锚点：mouse-reporting TUI 里点击后候选框不会再黏在点击处。
- X11 后端把 spot 放到光标格底边（Alacritty 同款：X11 不支持 cursor area）；
  Wayland 保持左上角完整矩形。
- 只有前台窗口可以更新 IME anchor（kitty 同款），后台窗口的子进程输出不再抢候选窗。
- `content_x`/`content_y`（侧栏/竖排/顶部 TabBar）纳入 spot 去重键；侧栏开合立即重发。
- 新增 `scripts/e2e_ime_cursor.sh`：点击不改变 spot、X11 y 在格底边、侧栏开合
  x 位移 240px，均纳入回归。

### Added

- 发布素材：12 秒演示 GIF（`docs/images/demo.gif`，彩色输出/htop/分屏/命令面板/
  右键菜单）、社交预览图 `docs/images/demo-poster.png`；文档站补 `og:image` /
  `twitter:card` 元信息（中英两站共用主站绝对 URL，不复制 4.4 MB GIF）。
- 发布素材补充：动态操作 GIF（拖拽标签重排 / 左右上下分屏 / 拖分隔条调比例 /
  双击 pane 手柄最大化 / 拖拽手柄换 pane）放入中英 README 与文档站；README 增加
  “性能（2026-12-04 实测）”表：启动 56–81 ms、空闲 RSS 56 MB、滚屏 40 万行后
  66 MB、线程/FD 14/22、PTY 回显 p50 198 µs（软件渲染 Xvfb，GPU 路径未复测）。
  测量方法与复现命令补进 `docs/PERFORMANCE.md`。
- README 增加“四个不一样的地方”亮点块、查找（高亮/逐条跳转）与内联图片
  （Sixel/Kitty/iTerm2 → GPU Scene）两支演示 GIF，以及“与常见终端做法的差异”
  对照表（图片/连接/输入法/自动化/可验证性/运行时）。
- 安装渠道：`scripts/install-release.sh`（`curl | sh`，下载最新 release → 校验
  sha256 → 复用包内 install.sh，支持 `--prefix`/`--version`/`--uninstall`）；
  `packaging/appimage/build-appimage.sh`（AppDir → 单文件 AppImage，本地实测
  23 MB 且 `--version` 通过）；`packaging/aur/{PKGBUILD,.SRCINFO}`（`xtervo-bin`，
  用真实 `makepkg --printsrcinfo` 校验）；`packaging/homebrew/xtervo.rb`。
  AUR/Homebrew 尚未发布，README 只把已验证的一行安装器放进安装段。
- CI：新增 `linux-matrix` job，在 Ubuntu 22.04/24.04、Fedora（latest）、Arch 容器里
  `cargo build -p xtervo-app --locked` + `cargo test -p xtervo-core --locked`；
  新增 `docs/PLATFORM_SUPPORT.md` 兼容性矩阵（明确区分“CI 构建/核心测试”与
  “GUI 实机验收”）。
- README（中/英）与文档站首页改为“20 天 / 780+ 提交 / 800+ 测试”的 AI 端到端叙事，
  首屏放演示 GIF，并加 CI / Release / License / Platform 徽章。

- `>_` Profile 菜单底部新增「＋ 新建配置…」：与「管理配置…」一起固定在分隔线
  下方，键盘 ↑↓ 能选中、Enter/点击直接打开新建表单（省去先绕到设置页）。
  侧栏仍只列 Profile；菜单行数/滚动公式已把两行动作算进去，0 配置时显示
  「还没有配置 + 新建/管理」。
- MkDocs Material 文档站（GitHub Pages）与英文子站 `/en/`：中英两套独立导航/主题语言，
  用户文档逐页语言切换；英文子站覆盖安装、快捷键、终端行为、主题、SSH/SFTP、Vault、
  MCP、诊断、日志、插件与 Plugin API v3。

## [0.6.1] - 2026-11-25

### Fixed

- `scripts/package.sh` 在全新 checkout（`target/` 还不存在）时用 `readlink -f`
  解析 `target/release` 会直接失败，`set -e` 下没有任何输出，导致首次 Release
  workflow 打包秒失败；改用 `readlink -m`，并在缺少 `cargo` 时给出明确错误。
- Release workflow 显式 `export PATH="$HOME/.cargo/bin:/usr/local/cargo/bin:$PATH"`，
  打包前打印 PATH、工具路径、`git status` 与 `git describe`，便于定位环境问题。
- CI 测试补装 `openssh-client`、`fonts-dejavu-core`、`fonts-noto-cjk`：
  `ssh-keygen` 与 CJK 字形单测在干净 runner 上需要它们。
- release job 补装 `ca-certificates`、`curl`、`libudev-dev`、`libfontconfig1`、
  `libfreetype6`，并通过 `MAX_MB=70` 打包。

### Changed

- MSRV 从 1.85 提升到 **1.92**（Slint 1.18 依赖要求）；README/CONTRIBUTING 同步。

## [0.6.0] - 2026-11-24

### Added

- Pane 右上角拖拽手柄支持**双击最大化/还原**：双击把该 pane 折叠为整块内容区，
  再次双击还原；与 `Ctrl+Shift+M` 共用 `zoomed` 视图状态，不改布局树/比例/快照。
  最大化时 pane 模型只剩一个视图，手柄仍保留以便还原。

### Changed

- 默认快捷键按本机 GNOME Terminal 对齐：新 Tab `Ctrl+Shift+T`、关闭 Tab
  `Ctrl+Shift+W`、关闭窗口 `Ctrl+Shift+Q`、查找 `Ctrl+Shift+F`、上一个/下一个
  Tab `Ctrl+PageUp/PageDown`、移动 Tab `Ctrl+Shift+PageUp/PageDown`、
  跳到第 1–10 个 Tab `Alt+1..9/Alt+0`。`Ctrl+T`、`Ctrl+W` 等留给 shell；
  `Ctrl+Tab/Ctrl+Shift+Tab` 保留为等价别名，重开关闭的 Tab 移到
  `Ctrl+Alt+Shift+T`。
- native SSH 不再调用 `ssh -G`/`ssh-keygen -F`：新增纯 Rust ssh_config 与
  known_hosts 解析（hashed host、通配、`!` 否定、`@revoked`）。
- native SSH 支持 ProxyJump（多跳）、本地/动态/远程端口转发、agent
  forwarding；加密私钥 passphrase 走 Vault（Profile 表单可保存）。
- Serial 设置页支持端口枚举/Refresh/1.5s 热插拔刷新，以及 DTR/RTS 开关；
  这些参数在打开串口时应用。
- 连接后端改为进程内库：SSH 默认走 `russh`（password/key/agent + PTY/shell +
  resize；known_hosts 必须已确认），串口默认走 `serialport`（5-8 数据位/
  parity/stop/flow）。ProxyJump/转发/agent-forward/extra_args/加密私钥/
  未保存 Vault 密码/未知主机自动回退系统 `ssh`；串口打不开回退 `socat`。
  可用 `transport = "system"` / `"socat"` 显式选择旧路径。详见
  `docs/CONNECTION_BACKENDS.md`。

### Fixed

- MCP token 读取加固：`O_NOFOLLOW` 打开后对 fd 校验 owner/mode（拒绝 symlink、
  组/其他可读、非当前用户），token 目录过宽时收紧到 0700，共享 sticky 目录直接拒绝。
- 剪贴板图片临时文件：编码失败用 RAII 删除半截 PNG；成功文件保留给 TUI 异步读取，
  24h 后清理。
- Quake 热键：过滤 X11 自动重复产生的 fake release/press 对，按住 F12 不再反复 toggle。
- 右键菜单打开时隐藏右下角状态 pill（“● Connected”/agent forwarding），关闭
  菜单后自动恢复。pill 是窗口级 overlay、菜单画在 pane 内，绘制顺序更晚的 pill
  此前会盖住窄窗口菜单的最后几行（“Reset Zoom”被挡）。`e2e_context_menu.sh`
  新增像素回归：菜单关闭 1436 / 打开 0 / 关闭后 1436 个 pill 底色像素。
- TabBar 多标签布局：Tab 收缩下限从 52px 降到 32px（Chrome 同量级），
  并给 HorizontalLayout 槽位加 min/max 约束，Tab 不会再被压到十几像素、
  标题挤成 “Te…”；放不下后改为横向滚动。`+` / Profile 固定在 TabBar 右侧，
  不再随 Tab 条滚走；新建 Tab 自动滚到最右；窄 Tab 隐藏 close，避免点 Tab 误关。
  关闭大量 Tab 后横向偏移自动夹回 0，剩余 Tab 回到左侧，不再卡在右侧/被裁掉。
  `+`/`>_` 跟随最后一个 Tab，满了才停在最右（Chrome 行为）。
- Tab 改名：打开时全选旧标题，键入是替换而不是拼到旧标题前面（此前会出现
  “zshTerminal 1”）；提交/取消后显式把键盘焦点还给终端。
- 关 Tab / 关闭右侧 Tab / 切 Tab 后恢复隐藏 IME 输入框焦点，修复“界面还在、
  但终端完全打不进字”；窄 Tab 的 active 项 hover 时仍显示 close，避免关不掉。
- `Ctrl+W` 不再被 xtervo 抢去关 Tab，原样发给 PTY（readline 的删除前一个词）；
  关闭 Tab 改为 `Ctrl+Shift+W`，关闭 Pane 改为 `Ctrl+Shift+X`，帮助/README/
  交互矩阵同步。
- 主窗口在 `show()` 前注册 winit 事件：Wayland 首轮 `Ime::Enabled` 不再丢失；
  `focus-terminal()` 先切到辅助 FocusScope 再切回隐藏 TextInput，强制一次
  FocusOut→FocusIn，重新触发 text-input Enable。修复“窗口能看、键盘完全
  没反应/删除撤销都不好使”。
- 多 Tab 横向滚动：在 TabBar 区域滚轮/触控板横滚（竖向滚轮也映射为横滚）
  直接移动 `content-x`，不再只能靠拖拽；滚动范围夹在 0 与内容末端之间。
- IME 组合态改为由 winit `Preedit/Commit/Disabled` 权威维护（`ime-composing`）：
  TextInput 的 `preedit-text` 在焦点切换/输入法异常时可能残留，旧逻辑会把它
  当成“一直组合中”，吞掉之后所有按键；焦点重建时同时清组合态。
- Tab 手动改名后置 `title_locked`，终端 OSC 标题更新不再覆盖（修复 Tab 自己
  改名字）；空白改名/撤销解锁，快照 additive 保存 `title_locked`。
- IME 卡死自愈：`ime-composing` 超过 8s 无新 preedit 即强制清组合态并重建
  焦点；组合中 Ctrl/Alt/Meta 不再被吞；`Ime::Enabled`、点终端、切 Tab 都
  复位组合态。`overlay_owns_ime_focus` 不再把挂起的 Settings Tab 当覆盖层。
- TabBar 滚轮修正：竖向滚轮映射到横向时方向不再反；Bottom TabBar 命中按
  逻辑像素（HiDPI 修复）；首帧/窗口移动/指针离开后失效 cursor，避免在终端
  区域误吞滚轮。
- 鼠标中键（滚轮按键）点 Tab 关闭该 Tab（Chrome 行为），水平/竖排都支持；
  只在按下触发一次，避免关闭重排后抬起误关相邻 Tab。
- 键盘编码：Caps/Num Lock 不再被当成“有修饰键”。此前 Num Lock 打开时
  modifyOtherKeys level 2 会把普通字母/退格编成 `CSI 27;129;…~`，dsh-tui
  等不识别该序列的 TUI 表现为“输入/退格全坏”；锁位仍保留在真正带
  Shift/Ctrl 的转义序列修饰字段里。
- 字体加载：候选字体四套 face 不齐时（例如系统只有 DejaVu、没有 JetBrains
  Mono）继续尝试下一个候选，而不是直接判定“没有等宽字体”。修复只有 DejaVu 的
  机器上像素差分测试全红、以及默认字体链可能加载失败的问题。
- 全仓 review（2026-11-18）后的安全/数据/输入修复：
  - OSC 52：远端 pane 默认禁止查询本机剪贴板（新配置 `osc52_remote_read=false`）；
    `osc52` 未知值按 deny，不再 fail-open。剪贴板复制日志只记长度，不记内容。
  - 原子写：config 备份恢复、录制导出改临时文件 + rename；畸形 Xresources
    颜色不再在 UTF-8 字符中间切片 panic；e2e 拒绝删除已存在的 `E2E_OUT`。
  - 多窗口：WorkspaceStore 移入 `SharedServices` 单例；恢复成功后先写新快照
    再消费旧快照；重开失败把快照放回栈；桌面通知限 4 个在飞 +
    2s 超时；关闭非 primary 窗口最后一个 Tab/pane 只关窗口，不再退出整个进程。
  - 输入：keyboard/OSC 扫描器跳过 UTF-8 续字节（中文/Cyrillic 不再吞掉
    kitty/OSC 序列）；PTY chunk 携带 pgrp，键盘 flags 按 owner pgrp 复位，
    并加 100ms 前台 pgrp 监视线程。
  - GPU：图片 SourceId 按 pane 命名空间；字体切换重建 atlas；Stage 0 的
    dirty cell 行展开为 `cell_h` 像素行；glyph cache 先限额再返回字形。
  - 测试：TabBar/keyboard/pin-drag/single-instance 多窗口 e2e 适配并复跑；
    新增 UTF-8 扫描器、Xresources、shared workspace、最后 Tab 关窗等回归。
- 标题 spinner（Codex 重连、dsh 工作态）期间 Tab 切不动/误关：`tab-box.width`
  依赖 `tab-area.preferred-width`，而后者又受 width 约束，形成循环绑定；标题
  10–20Hz 刷新时宽度会从自然值一级级缩到 52px 下限，close 按钮滑到 Tab 中间，
  点 Tab 就变成关 Tab。现在用独立 `Text` 量标题自然宽度（断开循环）；窄 Tab
  （<84px）inactive 时不再 hover 显示 close，整块都是切换热区，只有 active
  才显示 close；行数不变时 `set_row_data` 原地更新 Tab 模型（避免 Repeater
  反复重建）。新增 e2e：3 Tab + 标题 spinner 下点击 Tab 必须切换
  （`crates/app/ui/main.slint`、`crates/app/src/main.rs`、
  `scripts/e2e_tabbar_plus_profile.sh`）。
- 中间层 TUI 的子进程退出后键盘 flags 未复位：codex 在 dsh 等 TUI 里运行，
  codex 退出/崩溃后前台进程组回到 dsh 而不是 shell；旧逻辑只认
  `pgid == shell_pgid`，残留的 kitty/modifyOtherKeys 会让 dsh 收到
  `9;5:3u`/`7;129u` 并显示成乱码。现在上一个前台 pgrp 已消失（ESRCH）时
  也复位；进入新命令（旧 pgrp 仍活着）保持原行为，避免和新应用首批
  `CSI > flags u` 抢顺序（`crates/core/src/pane.rs`，PTY 回归测试
  `intermediate_tui_child_exit_resets_stale_kitty_flags`）。
- TabBar 恢复旧交互：`+` 直接新建默认 Tab（不再弹 Profile 下拉）；`>_` 只做
  Profile 选择，菜单去掉搜索框，键盘 ↑↓/Enter/Esc 保留；菜单不再抢
  FocusScope，关闭后终端输入立即可用。11-17 的 LOCAL-004 把 `+` 改成下拉、
  20:20 又给菜单加搜索，用户侧表现为“+ 不新建默认 Tab、菜单多出搜索”。
  （`crates/app/ui/main.slint`、`crates/app/src/main.rs`，
  `scripts/e2e_tabbar_plus_profile.sh`）
- 应用崩溃/被 kill 后不会再出现键盘乱码：子命令把 kitty flags 留在 7
  （disambiguate + event types + alternate keys），shell 收到 `CSI-u` 后回显，
  终端吃掉 `ESC[` 只剩 `9;5:3u`/`7;129u` 这类尾巴。现在读线程用
  `tcgetpgrp` 观察前台进程组，回到 shell 时复位 kitty/modifyOtherKeys
  （`crates/core/src/pane.rs`，真实 PTY 回归测试
  `foreground_command_exit_resets_stale_kitty_flags`）。
- 多窗口标题不再把内部 window id 拼进 `WM_NAME`：新建窗口的标题曾是
  `xtervo — 2`，且每个新窗口从“当前活动窗口”克隆 opts，导致继续累积成
  `xtervo — 2 — 3`。现在所有窗口统一为基础标题（默认 `xtervo`），只裁掉纯数字的
  ` — N` 后缀，用户自定义标题不受影响（`crates/app/src/secondary.rs`，
  单测 `window_title_drops_accumulated_id_suffixes`）。

### Added

- Wayland Phase 1：新增 `platform` 能力探测（env hint + winit raw handle 二次确认），
  `--diagnose` 区分“本进程 Wayland 窗口”与 XWayland 数据；新增隔离 headless
  Mutter e2e（`scripts/e2e_wayland_phase1.sh`）。GNOME 46 + fcitx5 下
  text-input-v3 已实测提交中文；Wayland 下 `slint::set_xdg_app_id("xtervo")` 让
  `.desktop`/图标/窗口分组可关联（X11 不设置，WM_CLASS 保持原值）。

### Fixed

- IME 候选锚点（组合期）：拼音组合开始（winit `Ime::Preedit` 非空）时就清掉
  鼠标点击锚点并重发 `set_ime_cursor_area`。此前只在 IME commit 时清，
  组合按键被 Slint 吞掉、走不到 `handle_input`，所以整个组合期间候选窗仍停在
  鼠标点击格；现在候选窗从第一个拼音字母起就贴终端光标。
- IME 候选锚点：鼠标点击 dsh 等 mouse-reporting TUI 后，候选窗会固定在该
  点击格；现在任何键盘输入都会清掉 `ime_override` 并重发 spot，候选窗回到
  真实终端光标位置，不再跟着鼠标箭头。
- xtervo 中文输入（Wayland text-input-v3）：组合期 `key-pressed` 改为 `accept`
  吞掉按键，避免 `reject` 让 Slint TextInput 继续内置编辑、把拼音字母/空格
  写进 PTY；监听 winit `Ime::Enabled` 后才清 `ime_spot_dirty` 并重发
  `set_ime_cursor_area`（此前窗口获焦时 area 在 enable 之前发出被丢弃，且
  dirty 被错误清除、不再重发）；Palette 关闭、窗口重新获焦、新建 Tab 后恢复
  隐藏 TextInput 焦点；隐藏输入框 cursor width 改为非 0。
- GPU-native 终端纹理按窗口 `scale_factor` 用**物理像素**渲染（字号/cell/基线
  一起缩放，逻辑网格不变）。此前 4K + 150% 下纹理按逻辑分辨率生成，再被
  Slint/compositor 放大 1.5×，文字明显发糊；100% 缩放行为不变。CPU/Skia
  兜底路径仍是逻辑分辨率（见 `docs/WAYLAND_ADAPTATION.md`）。
- 安装到 `~/.local` 等用户级 prefix 时，桌面项改写成该 prefix 的绝对
  `Exec/TryExec`。此前 `TryExec=xtervo` 在 GNOME 会话 PATH 不含
  `~/.local/bin` 时会被当成“命令不存在”，Activities 里搜不到 xtervo。
- Wayland 拖边/拖角 resize 后，合成器会吃掉 pointer-up，Slint `ResizeHandle`
  一直保持 pressed，后续鼠标点击被边缘抓手吞掉（典型表现：Ctrl+T 新建 Tab 后
  鼠标不正常）。现在按 resize 方向把补发的 PointerReleased 落到原抓手命中区，
  并在 Wayland 下用 900ms idle watchdog 兜底收尾；新建 Tab 前也会清理未结束的
  resize/hover/drag 状态。
- 原生 Wayland 不再假报 Quake 全局热键已注册；Wayland 下明确禁用 Quake，
  设置页拒绝启用并提示。
- 原生 Wayland 不再尝试 `_NET_WM_ICON`、X11 SHAPE 圆角、X11 最大化状态机、
  X11 `own_windows`/遮挡检测，也不再为自绘 resize 连接 XWayland 指针。
- 剪贴板不可用时打印一次可读原因（GNOME/Mutter 无 data-control、是否有
  XWayland 回退），短行 `[clipboard] 不可用` 保持兼容。
- Wayland 会话快照只保存尺寸（`geometry.position_known=false`），避免 `(0,0)`
  污染共享 session 后下次 X11 恢复到左上角。
- X11/XWayland 路径保持原行为（Quake grab、`_NET_WM_ICON`、XDND、XIM、EWMH
  resize、PRIMARY）。

## [0.5.0] - 2026-11-14

Stable release: single-instance primary + default in-process multi-window, WindowRegistry/SharedServices, multi-window session v2, full shared UI callbacks, plugin/MCP window_id routing, WindowId-scoped GPU state. Clean 30m dual-window soak PASS.

### Added

- 单进程多窗口：单实例 primary + Unix control socket；第二次 `xtervo`/`--window` 转发为
  primary 内新 `MainWindow`，不再启动第二套 xtervo/插件/MCP。`WindowRegistry`/
  `WindowRuntime` 每窗口独立 tabs/panes/focus/models，共享 Config/Theme/PluginHost/
  MCP/Vault/Session。179 个 UI 回调抽成共享注册；插件/MCP 增加 window_id 路由；
  GPU 按 WindowId 引用计数，关闭一个窗口不影响其它窗口。session v2 保存/恢复全部
  窗口的 geometry/maximized/active_tab/tabs，kill -9 可恢复多窗口布局。
- 会话崩溃恢复：`restore_session_on_startup=true` 时每 2s autosave 布局，异常退出
  通过 `session.running` marker 检测并在下次启动恢复；session 写盘 fsync，保留上一代
  `.json.bak` 并在 primary 损坏时回退。仍然只恢复布局/cwd/Profile 关联，不恢复
  scrollback、屏幕内容或正在运行的进程。

## [0.4.0-rc.2] - 2026-11-12

RC candidate: GPU damage scissor, embedded MCP live terminal control, plugin API v3, WASM output-filter hot path, local install/update/rollback/signature, feedback bundle.

### Added

- Plugin API v3 本地安装/更新/原子回滚/签名校验：目录或 zip/tar/tar.gz → staging →
  manifest/host_abi/entry/路径/大小限制校验 → RENAME_EXCHANGE（不支持时两段 rename
  回退）→ `.backup/<id>/<epoch-ms>-<version>`（默认保留 3 个）。可选 Ed25519
  `plugin.toml.sig` + `XTERVO_PLUGIN_PUBKEY`/默认公钥/设置开关；坏签名始终拒绝。
  设置页 Install/Update/Rollback + source/signature 展示，CLI
  `xtervo plugins install|update|rollback|verify|list|backups|keygen|sign`。
  不执行插件代码、不做市场/远程更新/在线 key 分发。文档 `docs/PLUGIN_INSTALL.md`。
- Plugin API v3 完整宿主（`crates/app/src/plugin_v3/`）：只加载 `api = 3` / `host_abi = 3`；
  v1/v2 清单 unsupported 且不执行，无兼容层。独立子进程 + JSON-RPC 2.0 line-delimited
  stdio；initialize/initialized、command.invoke、event.deliver、status.get、ping、
  shutdown；插件->宿主 ui.notify/ui.status/ui.render/context.version/
  context.config_metadata/terminal.read/write/clipboard/credentials（终端/剪贴板走
  capability gate + 每次 Allow/Deny）。每插件 supervisor：握手/命令/status/ping 超时、
  坏 JSON/崩溃退避重启、重启上限、256 KiB 行/16 MiB 输出/stderr 尾部上限；Linux
  PR_SET_PDEATHSIG + process group。设置页 Enable/Disable/Reload/Restart/Open folder
  不重启 xtervo；首次启用展示权限并确认，权限变化要求重新确认。声明式 panel/settings
  最小渲染（text/markdown/list/input/button/select/progress）与 startup/tab-open/
  tab-close/pane-focus 事件。示例 `docs/examples/plugin-v3-echo/`，文档
  `docs/PLUGIN_V3.md`。MCP 仍为宿主内嵌功能，不实现插件 MCP。
- WASM 热路径：`runtime = "wasm"` 的 terminal.output_filter 在 Sixel/IIP/Kitty/vte 之前执行；
  wasmtime 34、无 WASI/import，memory/alloc/filter ABI，16 MiB 内存、fuel/epoch、256 KiB
  输入/输出/行上限；trap/超时/越界/超限原样放行并熔断，绝不丢 PTY 字节。示例
  `docs/examples/plugin-wasm-filter/`，文档 `docs/PLUGIN_V3.md` 第 6 章。
- 默认 GPU-native：不设环境变量即走 Slint WGPU30 + Scene glyph atlas/图片；`XTERVO_CPU=1` 强制 CPU，`XTERVO_GPU_NATIVE=0` 仅兼容 stage 0；无 adapter/失败自动 CPU。
- Sixel/Kitty 图片进入 GPU Scene（source registry、clip、below/above-text z-order）；修复 Sixel `2J` 事件顺序导致刚放置图片被清除。
- `XTERVO_RENDER_HUD=1` / Settings → Images → Render HUD：FPS、frame time、实际 renderer、GPU-native frames/draw calls、atlas/stage0 上传、网格尺寸。
- `xtervo diag doctor [--issue]`：确定性 Doctor 命令入口。
- `xtervo diag serve` MCP 扩展：`xtervo.doctor_check`、`xtervo.issue_draft`、`xtervo.metrics_read`、`resources/list|read`，保留只读边界。
- `xtervo diag serve` live terminal control：list/output/send_text/send_key/run/focus/new_tab/split/scroll；close_pane/close_tab/kill 需 `XTERVO_DIAG_ALLOW_DESTRUCTIVE=1`，写操作需 `XTERVO_DIAG_ALLOW_WRITE=1` 与 token。
- Settings → Help → Feedback：生成脱敏本地 tar.gz，打开配置的 issue 新建页；不自动提交 issue/MR、不 post 凭据。
- 工业级 MaximizeController：desired/observed/pending + PropertyNotify、显式 X11 xid、超时只报错不改 target、无 WM 回退。

### Fixed

- Kitty placement ID 保持在正 i32 范围，避免 Slint presenter 点击命中断裂。
- desktop action id 改为 `new-window`，Ubuntu Dock 不再同时添加默认项和自定义项。
- 无 terminal damage 的 redraw 复用上一帧 GPU target；有 damage 时 text/image pass 走 damage scissor，不再整 target 重绘。
- dsh 等全屏 TUI 中滚轮/滚动条滚动时清除原生选区，避免重绘后高亮粘在错误文本上。
- 图片图层顺序：cell 背景 → 图片 → 选区/搜索 → 字形；TUI 黑色 backing cell 不再把图片盖黑。
- 灯箱按 image id 从原始 RGBA 取图，先设 source 再 open；Fit 允许放大且 >100% pixelated。
- 新增 `scripts/e2e_image_display.sh`：自生成 Sixel，断言图片图层/黑底/滚动/灯箱首次点击/Fit/100%。
- dsh 侧栏 ◀/▶ 按文本几何图形单色渲染；U+2922 ⤢ 增加 DejaVuSerif 符号 fallback。

## [0.3.1] - 2026-11-10

### Fixed

- 窗口 resize 收尾不再在 `with_app` 借用期间同步 dispatch PointerReleased，消除 `with_app 重入` 和松开鼠标后状态卡住。

## [0.3.0] - 2026-11-10

### Added

- 内置 `xtervo diag env/snapshot/replay/trace --json`、MCP stdio、显式 opt-in live control socket（0600/token，只读，`scripts/e2e_diag_live.sh`）；`xtervo.diag.v1` schema；不含 API key/图片 RGBA。
- Settings Help 页面：快捷键、配置/日志路径、诊断复制、版本信息、已知限制。
- Background image Browse 文件选择器；图片/Cwd/Shell/SSH key 支持 `~`。
- 无背景图时终端 opacity 也可用（透明窗口；需要合成器）。
- Sixel/IIP 超大图缩到 pane 内；点击打开灯箱，支持缩放/Fit/Close/Esc。
- dsh-tui 等 TUI 用 ECH/空格擦图时同步清理旧 overlay，避免图片“到处飘”。
- 回应 XTWINOPS `CSI 16t/14t` 并设置 PTY 像素 winsize，修复 dsh 图片按默认 8×16 低清。
- Unicode 块元素（U+2580–259F）按 cell 几何绘制，不再依赖字体半块字形。
- 插件 API v2：v1 清单继续兼容，新 `[contributes.ai]` 声明式 AI 能力，`ai.chat` 走同一 process supervisor；v2 样例 `docs/examples/ai-echo`。
- Settings → Plugins 的 AI Chat 面板：插件选择、prompt、Send/Cancel/Close、错误/空状态；宿主不保存/转发 API Key，不内置网络客户端。
- AI Chat e2e：`scripts/e2e_ai_panel.sh`，离线 echo 插件验证命令路由与日志脱敏。

### Changed

- 内联图片从独立 Slint overlay 改为 framebuffer 内合成：文本覆盖图片、滚动随 cell、灯箱仍用原图。
- `PLUGIN_API_VERSION` 提升到 2，最低兼容 1；新增 `PLUGIN_AI_API_VERSION`。

### Fixed

- 多显示器：Quake 使用当前 monitor 几何 + EWMH workarea，不再按整个 root 居中。
- 鼠标上报 TUI（dsh-tui/vim/tmux）中，`right_click = "menu"` 不再被无条件转发给 TUI。
- GNOME dock/任务栏右键增加 New Window action（`StartupWMClass=xtervo`）。
- 松开左键后仍能 resize 窗口（尤其上边框）。
- 内联图片改为 framebuffer 合成（文本覆盖图片、滚动随 cell），移除独立视觉 overlay。
- XTWINOPS/PTY 像素尺寸、ECH 按光标行清图、块元素几何绘制。

## [0.2.0] - 2026-11-09

### Added

- 图片合成 v2：framebuffer 内合成、ECH 行级清理、XTWIN/PTY 像素尺寸、块元素几何绘制。
- 插件 API v2 + process plugin AI Chat（宿主不存 API Key）、`docs/examples/ai-echo`。
- Settings AI Chat 面板、Help 页面、i18n、Tab pin/拖拽、背景图/灯箱。
- 打包 tar/deb/校验和，30m soak PASS。

### Fixed

- 图片低清/漂移、Settings 齿轮/右键菜单、窗口 resize 松手、内存收敛。

## [0.1.0] - 2026-11-09

### Added

- Rust + Slint 终端：多 Tab、分屏、GPU/软件渲染、自定义窗口缩放。
- Kitty keyboard / modifyOtherKeys、鼠标上报、bracketed paste、OSC52、焦点事件。
- Sixel / iTerm2 IIP 图片、彩色 emoji、字体回退。
- Profile、SSH/SFTP/Vault、会话恢复、外部进程插件 V1。
- Settings Tab、中英文语言选项、主题、右键菜单、搜索、URL/path hover。
- Tab Pin、拖拽 ghost/插入线/让位动画。
- 打包：tar.gz / deb / install / rollback。

### Fixed

- IIP/Sixel 在 scrollback 封顶后永久保留导致的长时内存增长（30m +64MiB，平台）。
- Settings 齿轮退化成太阳、右键菜单装饰图标、Dim/Opacity 滑块悬停跟随。
- 首次启动不读 `default_profile_id`。
