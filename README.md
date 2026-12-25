<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/lockup-dark.png">
    <img src="assets/lockup-light.png" width="360" alt="xtervo">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/HeyTycho/xtervo/actions/workflows/ci.yml"><img src="https://github.com/HeyTycho/xtervo/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/HeyTycho/xtervo/releases"><img src="https://img.shields.io/github/v/release/HeyTycho/xtervo?display_name=tag" alt="Release"></a>
  <img src="https://img.shields.io/badge/license-GPL--3.0-blue.svg" alt="License">
  <img src="https://img.shields.io/badge/platform-Linux%20x86__64-lightgrey" alt="Platform">
</p>

<p align="center"><b>原生、轻量、GPU 加速的现代终端。</b><br>
<sub>Rust + Slint · 56–81 ms 启动 · 56 MB 空闲 RSS</sub></p>

<p align="center"><sub><a href="README.en.md">English</a> · <b>简体中文</b>
&nbsp;|&nbsp; 文档站：<a href="https://heytycho.github.io/xtervo/">中文</a> ·
<a href="https://heytycho.github.io/xtervo/en/">English</a></sub></p>

<p align="center">
<a href="#安装"><b>安装</b></a> &nbsp;·&nbsp;
<a href="#核心设计"><b>核心设计</b></a> &nbsp;·&nbsp;
<a href="#架构对比"><b>架构对比</b></a> &nbsp;·&nbsp;
<a href="#性能2026-12-04-实测"><b>性能</b></a> &nbsp;·&nbsp;
<a href="#文档"><b>文档</b></a>
</p>

<p align="center"><img src="docs/images/demo.gif" width="860" alt="xtervo 演示：彩色输出、htop、分屏、命令面板、右键菜单"></p>

> **上游与归属说明**：xtervo 的 VT 解析与终端状态核心使用上游 **Alacritty** 的
> `alacritty_terminal` 0.26.1（Apache-2.0），并在 `vendor/alacritty_terminal` 中维护
> 两处小补丁（稳定 RowId、xterm 鼠标模式复位兼容，见
> [`docs/ALACRITTY_ROW_ID.md`](docs/ALACRITTY_ROW_ID.md)）。Slint 界面、渲染与
> 图片管线、PTY/会话管理、工作区、SSH/SFTP/Serial、Profile、插件与 MCP 等为 xtervo
> 独立实现；xtervo 不是 Alacritty GUI 的套壳或 GUI 分支，但终端模拟核心确实建立在
> Alacritty 项目之上，感谢上游及其贡献者。

## 核心设计

- **原生 GPU 图像管线** — Sixel、Kitty 与 iTerm2 协议都进入 **GPU Scene**，与文字同层
  合成；点击打开灯箱，滚轮缩放、拖动，滚动历史不撕裂。
- **开箱即用的远程工作流** — SSH（russh，ProxyJump / 端口转发）、SFTP（覆盖确认 /
  递归删除 / 权限·大小·mtime 列）、Serial（DTR/RTS/CTS）与 Telnet 统一为 Profile，
  不依赖外部 GUI。
- **CJK 与输入法是一等公民** — 中文回退字体、彩色 emoji、fcitx5/ibus；候选窗锚定
  **Frame 视口光标**（X11 XIM spot / Wayland text-input-v3 矩形），滚动历史时跟随视口。
- **为可编程与可观测而生** — 稳定命令 ID、Plugin API v3、MCP live tools；800 项测试、
  四发行版 CI、e2e 与 2m/15m soak 报告、事故复盘全部在仓库里。

## 主题

16 套内置主题，默认 **Gruvbox Dark**（深色）/ **Gruvbox Light**（浅色），`theme = "auto"` 跟随系统自动切换：

![xtervo 内置主题：Gruvbox Dark（默认）、Gruvbox Light、Catppuccin Mocha、One Dark、GitHub Dark、Dracula、Tokyo Night、Nord、Kanagawa Wave、Catppuccin Macchiato/Frappe/Latte、Solarized Light/Dark、Yaru Light/Dark](docs/images/themes.png)

在 设置 → 外观 → 配色方案 切换，或配置文件写 `theme = "catppuccin-mocha"`；也支持自定义 TOML 主题。

## 功能特性

**终端核心**

- VT220 / xterm 兼容：宽字符与 CJK、emoji ZWJ 合并、组合字符、24 位色、备用屏、鼠标上报（1000/1002/1003/1006）
- 内联图片：Sixel、iTerm2 IIP（OSC 1337）、Kitty graphics（含源裁剪与 placement）
- 查找（大小写/正则）、双击选词/三击选行、复制粘贴（bracketed paste）、超链接与文件路径点击
- 滚动历史与滚动条、屏内缩放（`Ctrl+±`）、Shell Integration（OSC 133/7：命令边界、退出码、当前目录）
- 键盘：kitty keyboard protocol、多段快捷键、Caps/Num Lock 状态、IME 候选框跟随真实光标

**工作区**

- 标签页（重命名/撤销、最近使用栈、关闭范围快捷键、会话恢复）+ 分屏（拖拽重排、放大、广播输入的危险命令确认）
- 命名工作区：把当前分屏布局存为条目，之后一键恢复（`workspace.save` / `workspace.open`）
- 侧栏（Profile 常驻入口、状态区 pill）、命令面板（`Ctrl+Shift+P`）、快捷键设置页
- 多窗口：单进程多窗口、关闭前确认、退出恢复布局

**连接与插件**（可选，不装也能当纯本地终端用）

- Profile：本地 shell（多 Profile 同窗混用）、SSH、Serial、Telnet；启动失败/断线可见状态
- SSH：系统 `ssh` 路径 + **官方插件 POC**（`Backend::Plugin` transport seam）；known_hosts、端口转发、ProxyJump
- 插件 API v3：外部进程 + JSON-RPC；命令/快捷键/`when` 上下文、状态栏、声明式面板与设置、右键菜单装饰点
- Vault：加密凭据与 SSH 密码 askpass；MCP：Unix socket 上的实时控制与离线诊断

**可靠性**

- 会话快照（原子写 + `.bak` 回退）、异常退出检测、连续崩溃计数、safe mode（≥3 次异常退出时本次不加载插件）
- 内存门禁：2m/15m soak 基线，RSS/PSS、线程/FD 全程记录；release 打包带校验和

## 交互预览

### 灵活的工作区布局

![动态操作：拖拽标签重排、分屏、拖拽分隔条、双击最大化、拖拽换 pane](docs/images/demo-dynamic.gif)

拖拽标签重排 · 左右/上下分屏 · 拖拽分隔条调比例 · 双击 pane 手柄最大化/还原 · 拖拽手柄交换 pane。

### 查找：全部高亮 + 逐条跳转

![查找：Ctrl+Shift+F 打开，大小写/正则开关，命中高亮，Enter 逐条跳转](docs/images/demo-search.gif)

`Ctrl+Shift+F`：即时高亮全部命中，大小写 / 正则开关，Enter / Shift+Enter 逐条跳转，
计数显示 `第 n / 总数`。

### 内联图片：Sixel / Kitty / iTerm2

![内联图片：Kitty 协议图片在终端内显示，GPU 与文字一起合成](docs/images/demo-image.gif)

上面这张图是 **Kitty 协议**直接写进 PTY 的（`kitty_img.py`），同一套管线也接受
Sixel 与 iTerm2；图片进入 GPU Scene，和文字一起合成，不是叠加窗口。点击图片打开
灯箱（Ctrl+点击，或非鼠标上报程序直接点击），支持缩放与拖动。

## 架构对比

| 能力 | 常见做法 | xtervo |
|---|---|---|
| 内联图片 | 只支持 Sixel，或完全不支持；图片常是独立窗口/叠加层 | Sixel / Kitty / iTerm2 三种协议都进 **GPU Scene**，与文字一起合成；点击灯箱、滚轮缩放 |
| 连接 | SSH/SFTP/串口靠外部工具或插件拼装 | SSH（russh，ProxyJump/转发）、SFTP（覆盖确认/递归删除/元数据列）、Serial（DTR/RTS/CTS）、Telnet **内置为 Profile** |
| 输入法 | 候选窗靠近窗口角落或固定位置 | 锚定 **Frame 视口光标**：X11 XIM spot 在格底边，Wayland 用 text-input-v3 矩形；滚历史时跟着视口 |
| 自动化 | 只能发按键/截屏 | 稳定命令 ID + **Plugin API v3**（进程宿主 + 窄 WASM）+ **MCP live tools**（`mcp.sock`） |
| 可验证性 | 以单元测试为主 | **800 个测试**、四发行版 CI 矩阵、e2e 脚本、2m/15m soak 报告与事故复盘都在仓库里 |
| 运行时 | Electron/WebView，或 C/C++ 大块依赖 | Rust + Slint，单进程；无 GPU 自动回退软件光栅化，启动 56–81 ms（软件渲染实测） |

## AI-native engineering

本项目由 **DeepSeek + DeepSeek Harness** 端到端完成：代码、测试、文档与复盘均由
agent 生成，人类负责目标、验收与发布决策。20 天、780+ 次提交、800+ 项测试、
四发行版 CI、2m/15m soak 与 IME/渲染事故复盘都留在仓库里。[验收手册](docs/VERIFICATION.md)
记录了每条门禁的复现方式，[主线状态](docs/MAINLINE_STATUS.md) 与
[功能矩阵](docs/FEATURE_MATRIX.md) 则明确区分已实现、部分实现与待验证项。

## 性能（2026-12-04 实测）

Ubuntu 22.04 · Intel i7-14700 · **软件渲染（Xvfb / winit-software）** · release 构建：

| 指标 | 数值 | 说明 |
|---|---|---|
| 启动到首帧（ready） | **56–81 ms** | 4 次冷启动，`READY TIMING total_us` |
| 空闲 RSS（1 pane） | **56 MB** | VmRSS；VmHWM 58 MB |
| 滚屏 40 万行后 RSS | **66 MB** | `seq 1 400000`；VmHWM 67 MB |
| 线程 / FD | **14 / 22** | `/proc/<pid>/status`、`/proc/<pid>/fd` |
| PTY 回显管道 | **p50 198 µs / p99 2.0 ms** | 600 samples |
| 按键→上屏探针 | **p50 20.1 ms / p99 20.2 ms** | 软件渲染，含约 20 ms 帧节拍；不宣称端到端光学延迟 |

测量条件与复现命令见 [docs/PERFORMANCE.md](docs/PERFORMANCE.md)；
GPU 路径（wgpu30）的帧统计用 `[gpu-native] cpu_us=` 日志采集，本表不含 GPU 数值。

### 同机初测（2026-12-14，非发布门禁）

同一台机器、Xvfb 1280×800 + 软件渲染（`LIBGL_ALWAYS_SOFTWARE=1`，
xtervo `SLINT_BACKEND=winit-software`）；测“spawn 到窗口首次映射”和窗口出现
2 秒后**终端进程树 PSS**（PSS 不重复计算共享库）。3 次取中位数；测试期间
宿主有 CI/构建负载，绝对值会偏高，只作量级参考。

| 终端 | 启动到窗口映射 | 进程树 PSS |
|---|---:|---:|
| **xtervo** | 157.8 ms | **49.3 MB** |
| kitty | **111.9 ms** | 99.3 MB |
| WezTerm | 188.3 ms | 146.7 MB |
| GNOME Terminal（client + `gnome-terminal-server`） | 169.4 ms | **48.5 MB** |

结论：相对 kitty / WezTerm，xtervo 常驻内存约为 **50% / 34%**；相对
GNOME Terminal/VTE 内存基本持平，启动同量级。GNOME Terminal 有一次冷启动
样本超时（仅 2 个有效样本），本表不是严格 benchmark，后续会补干净基线。

## 安装

### 从 Release 安装

预编译产物发布在 [GitHub Releases](https://github.com/HeyTycho/xtervo/releases)：

| 产物 | 用途 |
|---|---|
| `xtervo-<version>-linux-x86_64.tar.gz` | 解压后运行 `install.sh`；默认装到 `~/.local`，`--prefix` 可改 |
| `xtervo_<version>-1_amd64.deb` | Debian / Ubuntu 安装包；`apt install ./...deb` 会自动处理依赖 |
| `SHA256SUMS` | 下载产物的 SHA-256 校验和 |
| `SHA256SUMS.asc` | 可选：`SHA256SUMS` 的 GPG detached 签名（release 启用签名时才有） |

```bash
# 最快：一键下载最新 release、校验 sha256 并安装到 ~/.local
curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh | sh

# 可选：固定发布公钥（并建议固定 40 位指纹）后强制验签；
# 配置后若该 release 没有 SHA256SUMS.asc 会拒绝安装。
# 注意 env 必须传给管道右侧的 sh，而不是 curl。
curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh |
  env XTERVO_GPG_KEY_FILE=/path/release-signing-key.asc \
      XTERVO_GPG_FINGERPRINT=<40位指纹> sh

# 在下载目录里先校验（只校验已下载的产物）
sha256sum -c --ignore-missing SHA256SUMS
# 如拿到签名：gpg --verify SHA256SUMS.asc SHA256SUMS

# 方式一：tar.gz（默认 prefix ~/.local）
tar xzf xtervo-<version>-linux-x86_64.tar.gz
./xtervo-<version>-linux-x86_64/install.sh

# 方式二：.deb
sudo apt install ./xtervo_<version>-1_amd64.deb
```

Release 产物按构建机架构命名：x86_64 对应 `.deb` 的 `amd64`，aarch64 对应 `arm64`。

### 从源码构建

Ubuntu / Debian 构建依赖：

```bash
sudo apt install build-essential pkg-config cmake ninja-build ca-certificates curl libudev-dev \
  libxkbcommon-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev \
  libgl1-mesa-dev libegl1-mesa-dev libfontconfig1-dev libfreetype6-dev
```

```bash
git clone https://github.com/HeyTycho/xtervo.git
cd xtervo
cargo build --release -p xtervo-app
./target/release/xtervo --cols 120 --rows 32
```

默认使用 `~/.cargo`。沙箱 / CI 里 `~/.cargo` 只读时，可改用仓库内目录：

```bash
export CARGO_HOME=$PWD/.cargo
```

运行环境：Linux（X11；Wayland 通过 XWayland），Rust 1.92+，Slint 1.18。
有 `/dev/dri` 时默认 GPU（Skia），否则自动回退 `winit-software`。

### 打包与安装

```bash
./scripts/package.sh                  # → dist/（二进制 + tar.gz + .deb + SHA256）
./scripts/install.sh                  # 安装到 $PREFIX（默认 ~/.local）
./scripts/install.sh --rollback       # 回滚到上一版
./scripts/test_packaging.sh           # 打包 + 干净 prefix 安装 + 升级/回滚/卸载验证
./scripts/test_release_local.sh       # 本地发布冒烟：AppImage + 离线安装器 + Docker 容器 + Flatpak 元数据
./scripts/test_flatpak_build.sh       # Flatpak 本地 Docker 构建/宿主 shell/运行/Xvfb GUI smoke
./scripts/build_flatpak_bundle.sh     # 导出 dist/xtervo-<version>-x86_64.flatpak
```

发布流程、可复现构建细节见 [`docs/RELEASING.md`](docs/RELEASING.md) 与
[`packaging/README.md`](packaging/README.md)。

## 使用

启动 `xtervo`；配置与 Profile 在 `~/.config/xtervo/`（`config.toml`、`profiles.toml`、
`workspaces.toml`），日志与状态在 `~/.local/state/xtervo/`。

常用快捷键（全部可在 设置 → 快捷键 里改）：

| 操作 | 快捷键 |
|---|---|
| 命令面板 | `Ctrl+Shift+P` |
| 新建 / 关闭标签页 | `Ctrl+Shift+T` / `Ctrl+Shift+W`（`Ctrl+W` 留给 shell 删词） |
| 上 / 下一个标签页 | `Ctrl+PageUp` / `Ctrl+PageDown` |
| 左 / 右移动标签页 | `Ctrl+Shift+PageUp` / `Ctrl+Shift+PageDown` |
| 标签页 1–10 | `Alt+1` … `Alt+9` / `Alt+0` |
| 向右 / 向下分屏 | `Ctrl+Shift+E` / `Ctrl+Shift+D` |
| 复制 / 粘贴 | `Ctrl+Shift+C` / `Ctrl+Shift+V` |
| 查找 | `Ctrl+Shift+F` |
| 侧栏 | `Ctrl+Shift+B` |
| 放大 / 还原窗格 | `Ctrl+Shift+M` |
| 缩放 / 重置 | `Ctrl+=` `Ctrl+-` / `Ctrl+0` |
| 全屏 | `F11` |

其他入口：`xtervo --restore` 恢复上次布局；`xtervo diag env|snapshot|trace` 离线诊断；
MCP 控制见 [`docs/MCP.md`](docs/MCP.md)。

## 文档

详细文档已按主题整理到 **[`docs/README.md`](docs/README.md)**（wiki 式索引）：

- 开始使用：[架构](docs/ARCHITECTURE.md) · [产品原则与路标](docs/PRODUCT_PRINCIPLES.md) · [UI 规范](docs/UI_DESIGN.md)
- 使用指南：[插件安装](docs/PLUGIN_INSTALL.md) · [插件 API v3](docs/PLUGIN_V3.md) · [SSH/SFTP](docs/SSH_SFTP.md) · [Vault](docs/VAULT.md) · [MCP](docs/MCP.md) · [诊断](docs/DIAGNOSTICS.md) · [soak](docs/SOAK.md)
- 设计与内部：[传输插件](docs/PLUGIN_TRANSPORT.md) · [工作区壳](docs/WORKSPACE_SHELL.md) · [图片合成](docs/IMAGE_COMPOSITING.md) · [多窗口](docs/MULTI_WINDOW_ARCHITECTURE.md)
- 权利与证据：[作品保护与免费取证](docs/PROTECTING_WORKS.md)
- 状态与报告：[功能矩阵](docs/FEATURE_MATRIX.md) · [闭环报告](docs/CLOSURE.md) · [范围审视](docs/SCOPE_REVIEW.md) · [性能](docs/PERFORMANCE.md) · [主线状态](docs/MAINLINE_STATUS.md)
- 归档：[docs/archive/](docs/archive/)（历史报告与一次性分析）

## 开发

```bash
cargo test -p xtervo-core                 # core 单测 + VT 契约
cargo test -p xtervo-app --bin xtervo      # app 单测
./scripts/selfcheck.sh                   # 构建 + 单测 + 启动预算（RUN_IME=1 加中文冒烟）
./scripts/soak.sh                        # 2m/15m 内存门禁（DURATION=15m）
python3 scripts/e2e_split_repaint.py      # 像素级分屏重绘 e2e
python3 scripts/check_docs_counts.py     # 文档数字对账（发版前必跑）
python3 scripts/check_doc_links.py       # 文档相对链接检查
```

开发规则见 [`AGENTS.md`](AGENTS.md)（大任务 18:00 后；改动必须有失败测试/证据；
长门禁 2m/15m/30m）。贡献流程见
[CONTRIBUTING.md](CONTRIBUTING.md)，
变更记录见 [`CHANGELOG.md`](CHANGELOG.md)。

- 应用内：标签栏左侧品牌图标、设置面板标题图标（`assets/icon-small.png`）。
- 窗口/任务栏图标：`_NET_WM_ICON` 由 Rust 侧直接写入（`assets/icon-64.rgba`），
  因为 Slint 内置 `Window.icon` 在本环境下会写成空属性。

## 已知限制

> 截至 2026-12-25：原 7 项剩余限制中 **3 项已完成**（设置控件级焦点、多页
> atlas、滚动历史/屏幕恢复 v3）；**3 项仍部分完成**：连字 shaping + COLR/SVG
> （shaping 默认关闭；COLR v0/v1、有界 SVG 子集含内嵌位图与受限 `<text>` 已支持，
> 外部资源、任意可变轴实例与非 PNG sbix 位图仍回落，见 `docs/FONT_FALLBACK.md`）、
> IME 矩阵（Ubuntu KVM Wayland fcitx5 pinyin/RIME/ibus + Debian X11 已验证；2026-12-25
> 宿主机 GNOME 46 Wayland 复测 fcitx5 pinyin 通过，RIME/ibus 因宿主机缺数据包 SKIP，
> 其余未测）、发布分发（本地打包/容器/签名验签、Flatpak 本地 Docker 构建/运行已验证，
> Snap manifest 与 APT 仓库脚本、自动更新 CLI、本地崩溃报告已实现；账号上传/上架与
> 真实签名 key 未做）。
> 2026-12-25 新增完成：原生 Wayland `wl_data_device` 剪贴板/PRIMARY 与外部
> `text/uri-list` 文件拖放、会话恢复可选重连与周期滚动历史 autosave、GPU-native
> 分数 HiDPI/Sixel 缩放与混合 GPU 选择回退、COLR v1 负半径径向渐变与受限 SVG `<text>`、
> `--check-update`/`--update`、本地脱敏崩溃报告、Snap/APT 仓库产物、GlobalShortcuts
> portal 探测。其余条目是平台边界或已实现行为说明，不是待办。

- 终端字形光栅仍是 CPU（按需生成 atlas），但已改为双缓冲持久帧：`Image` 只做 refcount
  clone，不再每帧整屏 `SharedPixelBuffer` 拷贝；默认请求 GPU-native（Skia/WGPU30
  同源 device 合成终端 Scene），有 `/dev/dri` 且 WGPU30 可用时走 GPU；无 DRM、
  GPU 初始化失败或 1s 内确认不到 GPU API 会自动回退 CPU/Skia 或 `winit-software`。
  非不透明默认背景（`background_opacity < 100%`）由 GPU-native 直接合成：默认背景像素按
  直通 RGBA 输出（主题 RGB 不变、仅默认背景带 rounded opacity alpha），文字/抗锯齿边缘、
  内联图片、选区/搜索覆盖、彩色 emoji 与显式彩色 cell 背景保持不透明（alpha=255）；主题或
  opacity 变化强制整帧重绘。透明 pane 额外使用一张离屏 RGBA target 和一次受 damage scissor
  限制的直通 alpha 终合 pass。GPU 字形图集默认 4 页 1024² R8 texture array（4 MiB，
  `XTERVO_ATLAS_PAGES=1..=8` 可调）：先顺序填页，页满后整页 LRU 驱逐当前帧未引用
  的页；只有单帧可见字形把全部页都占用、确实放不下时才清空重建并重试当前帧
  （仍放不下则回退，不静默丢字形）。2026-12-25 评估：字形光栅只在 atlas miss 时
  在 CPU 进行并常驻上传；首帧后光标/局部刷新帧不再光栅化，未发现每帧 CPU 字形
  瓶颈，因此暂不重写 GPU 字形光栅器（见 `docs/GPU_GLYPH_RASTER_EVALUATION.md`）。
  GPU-native 在 150% 等分数缩放下按逻辑 grid 计算真实物理 target（60x16@1.5 →
  810x456，不再 840x464），内联 Sixel/IIP 按 `scale_factor` 缩放（64x6@1.5 →
  96x9）；混合 GPU Wayland 下若 `WGPU_ADAPTER_NAME` 无匹配或选中非显示 GPU，
  预检会记录原因并回退 CPU/Skia 而不是 panic。
- 标签页支持拖拽排序（有落点提示）；分屏支持分隔条拖拽、双击 pane 手柄
  最大化/还原、拖拽手柄交换 pane。X11 支持把 Tab **拖出窗口**松手新建窗口，
  也支持拖到另一个 xtervo 窗口内松手（PTY/runtime 迁移，目标已有 Tab 保留）。
  原生 Wayland 跨窗口 DnD 已实现：`third_party/winit` 最小补丁接入
  `wl_data_device` source/destination（未改 Slint），默认
  `wayland_native_tab_drag = true`，同进程 xtervo 窗口间拖 Tab 直接复用
  Move Tab 事务、PTY 不重启；`wayland_tab_drag_out = "off"（默认）| "single" | "always"`
  控制拖出窗口外释放是否 tear-off。边界与实测见
  `docs/WAYLAND_DND_DECISION.md`（仅同进程；Esc 取消与窗口外取消在协议层
  同源；`xdg_toplevel_drag_v1` 跟手未接）。关闭原生开关回退旧的 Slint
  拖拽/单窗口近似；Wayland 也可用 Tab 右键「移到新窗口」或命令面板
  `Move Tab to New Window`。
- 原生 Wayland 外部文件拖放已支持：`third_party/winit` 的 `wl_data_device` bridge
  只接受 `text/uri-list`，按 64 KiB / 256 项 / 单路径 4096 字节上限 fail-closed
  解析本地 `file://` URI（拒绝 HTTP/远程 host/畸形编码/NUL/query/fragment），
  带窗口局部坐标 hover 并通过现有 `drop_files_into_pane` 插入/忽略只读 pane；
  非 `text/uri-list` 与不合法列表销毁 offer 且不触发 drop。纯 Wayland 剪贴板/
  PRIMARY 走 `wl_data_device` + `zwp_primary_selection_device_manager_v1`（若合成器
  提供）：需要最近输入 serial；原生失败时回退 arboard/XWayland，图片剪贴板仍走
  arboard/XWayland（纯 Wayland 无 `DISPLAY` 时不可用并记录一次限制）。
- 字体可选本机等宽字体（内置 JetBrains Mono / DejaVu 回退），中文自动回退
  WenQuanYi Micro Hei / Droid / Noto CJK，彩色 emoji 默认开启（Noto Color Emoji
  CBDT/CBLC/sbix，`XTERVO_COLOR_EMOJI=0` 可关）。GPU-native 路径可用
  `XTERVO_GPU_LIGATURES=1` 开启主字体 ASCII 连字 shaping（默认关；关闭时与
  逐字符路径逐字节一致）；CPU 回退路径提供同样的可选主字体 shaping（默认关），
  用 `XTERVO_CPU_LIGATURES=1` 开启，truthy 解析与 GPU 开关一致。COLR v0/v1、
  有界 `SVG ` 表子集与 CBDT/CBLC/sbix PNG 彩色 emoji 已支持（GPU 使用独立、
  按需分配的 RGBA color atlas，默认总常驻 8 MiB；`XTERVO_COLOR_EMOJI=0` 可关）；
  SVG `<image>` 内嵌位图已支持受限 data URL（PNG/JPEG/GIF/WebP；单图解码 ≤64 KiB、
  总解码 ≤128 KiB、图数 ≤64、单边 ≤65536、像素总量计入 8M 预算；预检拒绝外链/畸形/超限/
  SVG-in-SVG）。SVG `<text>/<tspan>` 已支持受限纯文本子集（仅使用 `discover_font_path()`
  提供的单一本地等宽字体内存库，不扫系统字体/不联网；≤256 字符、≤64 text 节点、
  ≤512 布局字形，拒绝 textPath/tref/altGlyph/外链/CSS import/混合图文）；COLR v1
  负半径径向渐变按规范在 r=0 截断（Pad 插值/Repeat/Reflect/退化安全），可变轴默认实例
  正确处理但任意非默认轴实例仍不支持；GPU 非 PNG sbix（JPEG/TIFF）仍回落单色。
  外部资源、textPath 等其余 SVG/COLR 边界详见 `docs/FONT_FALLBACK.md`。
- IME：X11 走 winit 的 XIM（fcitx5 / ibus）；原生 Wayland 走 text-input-v3。
  GNOME 46 + fcitx5（pinyin）已在 KVM guest 的真实 Wayland session 中实测提交中文；
  fcitx5 RIME（luna_pinyin）、ibus-libpinyin 与 X11 fcitx5 XIM（pinyin/RIME）也已单独回归，
  Debian 12 headless sway 1.7（wlroots 0.15.1）+ fcitx5 pinyin 也已在 KVM guest 通过
  text-input-v3 提交（仅 wtype 虚拟键盘注入；真实 evdev/uinput/物理键盘与焦点边界等
  SKIP 项见 [`docs/IME_MATRIX.md`](docs/IME_MATRIX.md)）。Fedora 42 上的 KDE/KWin 6.6.4
  headless 尝试只建立到 fcitx5 input-method-v1 上下文，未取得可用输入提交路径，按
  SKIP 记录（上述矩阵第 18 行），不计为通过。2026-12-25 在宿主机 GNOME 46 Wayland
  headless 复测 `e2e_wayland_phase1.sh`（纯 Wayland，无 DISPLAY）：PASS=15 FAIL=0
  SKIP=2（fcitx5 pinyin text-input-v3 提交中文通过）；`e2e_wayland_rime.sh` 因宿主机缺
  `/usr/share/rime-data/luna_pinyin.schema.yaml` SKIP，ibus-libpinyin 宿主机未安装未跑。
  Wayland 候选窗可见性和 Settings 焦点边界等未覆盖项见上述矩阵。其他合成器/输入法仍需矩阵验证。
- 设置页搜索支持 ↑/↓ 选择、Enter 打开；命中后可聚焦到具体控件（输入框/开关/
  步进器/分段选择）或滚动到行/卡片，`Tab` 焦点链已补。动态列表行仍需用 Tab
  进入；只读路径/只读 socket 行会高亮并滚动而不是抢键盘焦点。
- 会话快照恢复布局/几何（含 HiDPI `scale_factor`，按逻辑像素对位网格）/标题/cwd/
  Profile 关联和 Tab pinned。屏幕/滚动历史默认不恢复；设置页开启「恢复滚动历史
  与屏幕内容」（`restore_scrollback=true`）后，正常退出/手动 Restart Session
  时会把每个 pane 的可见屏 + 有界历史（0–2000 行，默认 500；超预算丢最旧、
  保留最新，可见屏始终保留）写入 session v3 的 gzip+base64 字段，恢复在 PTY
  输出之前完成。损坏/缺字段的单个 leaf 历史只丢该 pane，布局与其它窗口继续。
  资源上限：单 leaf 压缩 512 KiB / 解压 8 MiB，整次会话写入 1,000,000 cells /
  恢复解压 32 MiB（跨所有窗口共享），session.json 与 `.bak` 文件 32 MiB；
  手动重启的 actor 导出/编码在后台逐个进行且有界等待，不阻塞 UI；每个 pane
  只占一段有界等待切片，慢 pane 不会饿死后续健康 pane；每次导出前按剩余 leaf
  从会话 cell 预算预留有界额度作为 `max_cells`（成功编码只扣实际消耗并退回
  未用部分，超时/失败保守保留），因此所有在途/迟到未编码快照与已编码 cell
  合计不超过 1,000,000 cells 预算；pane 变宽时 actor 按当前实际尺寸裁剪历史。
  Unix 上 session.json、临时文件与 `.bak` 创建即 0600（仅所有者读写）；内容仍是
  磁盘明文（可能含密码/令牌），且异常崩溃时可能没有最新历史。
  `restore_session_on_startup=true` 时每 2s autosave（默认只存布局，不阻塞 UI）；
  额外开启 `autosave_scrollback=true`（Settings → Terminal → Behavior，仅当
  `restore_scrollback && restore_session_on_startup` 生效）时，后台每 15s 做一次
  有界滚动历史捕获，不与布局写入/导出重叠、复用现有 cell/压缩/32 MiB 预算和原子写；
  SIGKILL 后可由 running marker 恢复最近一次安全快照；保存失败/ENOSPC 有日志且保留
  原 session/.bak。会话加密目前只有方案文档 `docs/SESSION_ENCRYPTION_PROPOSAL.md`，
  产品代码仍未加密。异常退出通过 running marker 检测并恢复。默认恢复远端 Profile 时仍回退普通
  shell（保留标题/布局/cwd）；设置页 Terminal → Behavior 开启 `restore_connect_profiles`
  （仅启动/恢复生效）后，恢复会尝试通过现有启动路径重连 SSH/Serial/Telnet：
  Serial/Telnet 启动失败回退普通 shell；SSH 仅在有效 `StrictHostKeyChecking` 为
  ask/yes/true、known_hosts 有未撤销主机密钥、跳板机主机密钥已知，且凭据（agent/
  密码/加密私钥口令）可非交互取得（Vault 未锁定等）时重连，否则记录原因并回退普通
  shell；启动期不弹 Vault/askpass/known_hosts 对话框。
- 打包/发布：已有 tar.gz/.deb、`scripts/install-release.sh`、AppImage 构建脚本，
  以及 AUR（`xtervo-bin`）/Homebrew 打包文件；发布包支持可选 GPG 分离签名
  （`SHA256SUMS.asc`，默认未启用；安装器可用固定公钥+指纹验签）。Flatpak
  manifest、已提交的 `cargo-sources.json` 与 Skia 预编译 archive 固定在
  `packaging/flatpak/`；2026-12-23 用 `scripts/test_flatpak_build.sh` 在 Docker
  Fedora 41 容器完成本地 `flatpak-builder --repo=...` 构建、从 repo 安装、
  `flatpak run --command=xtervo ... --version`、宿主 shell（`flatpak-spawn
  --host`）、`FLATPAK_ID` app_id 与默认字体的 Xvfb GUI smoke；
  `scripts/build_flatpak_bundle.sh` 可导出 `dist/xtervo-<version>-x86_64.flatpak`。
  Flatpak **未发布到 Flathub**，无 CI/`.flatpakrepo`，真实桌面环境验收仍未完成。
  本地已验证 AppImage
  可复现构建与干净容器运行，以及 tar/.deb 干净容器安装/升级/回滚/卸载、
  `install-release.sh` 离线流程（`scripts/test_release_local.sh`）。但
  **AUR/Homebrew 尚未发布，AppImage 尚未上传 release**。自动更新提供显式 CLI
  `xtervo --check-update` / `--update`（或 `--check-update --install`）：校验
  SHA-256、配置固定公钥时用 `gpgv` 强制验签、解压到私有临时目录后只执行包内
  `install.sh --prefix`，保留 rollback 且不后台静默更新；离线回归
  `scripts/test_update_local.sh`。panic 写入本地脱敏崩溃报告（0600、≤128 KiB、保留 5 份，
  不上传），下次启动提示且 `--diagnose`/`xtervo diag crash` 可读。Snap manifest
  （`packaging/snap/`，静态校验通过，未实际 `snapcraft pack`/未上架）与 APT 仓库
  生成脚本（`scripts/build_apt_repo.sh`，本地 Packages/Release/GPG 验签测试通过，未托管/上传）
  已实现。发布签名已实现但默认未启用；真实 release 上传/下载与签名 key 在线验收仍需
  维护者账号/密钥。平台支持矩阵见 [`docs/PLATFORM_SUPPORT.md`](docs/PLATFORM_SUPPORT.md)。

## 反馈与许愿

- 遇到 bug、想要的功能（Feature request / 许愿）、使用体验建议，都欢迎提
  [Issue](https://github.com/HeyTycho/xtervo/issues)。
- 安全问题不要公开提 Issue，请按
  [SECURITY.md](SECURITY.md) 里的方式私下报告。
- 提问题时请附：`xtervo --version`、发行版与桌面（X11 / Wayland）、复现步骤、相关日志
  （`~/.local/state/xtervo/logs/`）。能稳定复现的问题优先修。
- 本项目目前只在 Ubuntu 22.04 / 24.04 实测；其他系统的报告同样欢迎，修复会按可复现性排期。
- 如果你愿意帮忙验证，最有用的反馈是：真实物理 Wayland 会话（含候选窗）下的
  fcitx5/RIME 等输入法、非 GNOME 桌面、不同 GPU/驱动下的渲染与内存数据。

## 许可证

GPL-3.0-only，见 [`LICENSE`](LICENSE)；第三方组件与商标声明见
[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) 与 [`docs/LICENSING.md`](docs/LICENSING.md)。

## 致谢与商标

- **Alacritty**：终端模拟核心使用其 [`alacritty_terminal`](https://github.com/alacritty/alacritty) 库（Apache-2.0），
  版权与许可证全文见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) 和
  [`vendor/alacritty_terminal/LICENSE-APACHE`](vendor/alacritty_terminal/LICENSE-APACHE)；
  感谢 Alacritty 项目及贡献者。
- **Tabby / Terminus**：交互和产品取舍参考过 Tabby 等现代终端；xtervo 不追求替代、像素级复刻或插件兼容。
xtervo 与 Tabby / Terminus 的作者及项目无隶属、赞助或背书关系。“Tabby”是其权利人
的商标，本项目仅在功能参考与互操作说明中提及；不含 Tabby 的代码或美术资源。
