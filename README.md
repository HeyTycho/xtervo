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

这里只列当前仍存在的限制与平台边界；详细实现边界、验证矩阵和历史进展见
[`docs/KNOWN_LIMITATIONS.md`](docs/KNOWN_LIMITATIONS.md)、
[`docs/FEATURE_MATRIX.md`](docs/FEATURE_MATRIX.md) 和
[`docs/REMAINING_LIMITS_PLAN.md`](docs/REMAINING_LIMITS_PLAN.md)。

- **渲染 / GPU**：字形光栅仍在 CPU 侧按 atlas miss 按需生成（当前评估未发现每帧
  CPU 字形瓶颈，见 `docs/GPU_GLYPH_RASTER_EVALUATION.md`）；无 `/dev/dri`、GPU
  初始化失败或 1s 内无法确认 WGPU 时回退 CPU/Skia/`winit-software`；真机
  NVIDIA/多 GPU 帧率与延迟数据仍待补充。
- **字体 / emoji / SVG / COLR**：连字 shaping 默认关闭；COLR v1 非默认可变轴实例、
  GPU 非 PNG sbix、SVG 外链/`textPath`/任意 SVG 文本特性仍按边界回落或拒绝；详见
  [`docs/FONT_FALLBACK.md`](docs/FONT_FALLBACK.md)。
- **Wayland / 窗口**：原生 Wayland 不允许客户端设置全局位置/置顶/下拉，因此
  Quake 依赖 `org.freedesktop.portal.GlobalShortcuts`（GNOME/Mutter 46 无该
  portal 时明确不可用，不伪造热键）；剪贴板/PRIMARY/外部文件拖放依赖合成器
  协议与最近输入 serial，纯 Wayland 无 `DISPLAY` 时图片剪贴板不可用；Tab 跨窗口
  拖拽仅同进程且在 Wayland 下未接 `xdg_toplevel_drag_v1`/layer-shell；详见
  [`docs/WAYLAND_ADAPTATION.md`](docs/WAYLAND_ADAPTATION.md) 与
  [`docs/WAYLAND_DND_DECISION.md`](docs/WAYLAND_DND_DECISION.md)。
- **IME**：X11 XIM 与 Wayland text-input-v3 已覆盖 pinyin/RIME/ibus 的部分
  矩阵；真实物理键盘、部分合成器、候选窗可见性与焦点边界仍未全覆盖，详见
  [`docs/IME_MATRIX.md`](docs/IME_MATRIX.md)。
- **会话恢复**：正在运行的进程不恢复；滚动历史/屏幕恢复、周期 scrollback
  autosave 与远端 Profile 重连均为显式 opt-in；恢复 SSH 仅 fail-closed 非交互
  重连，失败回退普通 shell；session.json 与 `.bak` 明文落盘（加密目前只有方案
  文档 [`docs/SESSION_ENCRYPTION_PROPOSAL.md`](docs/SESSION_ENCRYPTION_PROPOSAL.md)）。
- **交互语义**：Tab pin 表示固定到左侧 pinned 区（非总在最前）；Profile 的外观
  覆盖为 pane 级 pin，清除后新 Tab 才继承全局设置；只读路径/socket 行在设置搜索
  中只高亮滚动、不抢焦点。
- **发布分发**：Flatpak 本地 Docker 构建/宿主 shell/GUI smoke 与 `.flatpak`
  bundle 已验证，但**未提交 Flathub**、无 release CI/自托管仓库；AppImage 尚未
  上传 release；AUR/Homebrew/Snap/APT 仓库未上架；发布 GPG 签名默认未启用；
  自动更新只有显式 CLI（无后台静默更新/更新 UI）；崩溃报告仅本地脱敏保存、不上传。
  详见 [`packaging/README.md`](packaging/README.md)、
  [`packaging/flatpak/README.md`](packaging/flatpak/README.md) 与
  [`docs/PLATFORM_SUPPORT.md`](docs/PLATFORM_SUPPORT.md)。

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
