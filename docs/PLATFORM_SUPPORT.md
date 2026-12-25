# 平台支持与兼容性矩阵

> 适用版本：v0.7.3（2026-12-17 更新）。本文只覆盖 **Linux x86_64**；
> 未列出的平台不在支持范围内。

## 先说结论

- **真实 GUI/IME 验证**：Ubuntu 24.04 KVM guest（GNOME 46 headless Wayland，fcitx5/ibus pinyin）与 Ubuntu 24.04 / Debian 12 KVM（X11 XIM）；Ubuntu 22.04 X11 为宿主实测。
- **仅二进制 smoke**：Fedora 42 KVM 可运行当前 release 的 `--version`；其桌面/IME 未验证。Arch VM 可启动，但本次运行库安装被镜像下载失败阻塞，不作通过声明。
- 细节与原始证据见 [IME 验证矩阵](IME_MATRIX.md)。
- `.github/workflows/ci.yml` 的 `test` job 在 Ubuntu 22.04/24.04 上跑**全量 app 测试**；
  新增的 `linux-matrix` job 在容器里对 Ubuntu 22.04/24.04、Fedora（latest）、Arch 跑
  `cargo build -p xtervo-app --bin xtervo --locked` + `cargo test -p xtervo-core --locked`。
- **CI 矩阵不等于 GUI 验收**：容器里不启动窗口，不测字体回退、IME、GPU、剪贴板、
  托盘、`.deb` 安装；这些仍以 [VERIFICATION.md](VERIFICATION.md) 的手测为准。
- 发布产物由 `release.yml` 在 **Ubuntu 22.04** 上构建，因此 tar.gz 与 .deb 的
  glibc 基线是 **2.35**；目标系统 glibc 低于 2.35 时不能运行。

## 状态口径

| 状态 | 含义 |
|---|---|
| 已在 CI 实测 | 现有 `test` job 跑过全量 app 测试（Ubuntu 22.04/24.04），并有实机手测记录 |
| 仅构建未实测 | 只在容器里编译成功并通过 core 测试，未启动 GUI |
| 未验证 | 没有 CI 或实机记录；下表结论是推断，不是承诺 |

## 兼容性矩阵

| 发行版 | 源码构建 | tar.gz | .deb | 预期运行环境 | 状态 | 备注 |
|---|---|---|---|---|---|---|
| Ubuntu 22.04 | ✅ CI 全量 + matrix | ✅ 官方产物 | ✅ 官方产物 | X11 已验证；Wayland 未验收 | 已在 CI + 宿主实测 | 发布构建机；glibc 2.35 基线 |
| Ubuntu 24.04 | ✅ CI 全量 + matrix | ✅ 预期可用 | ✅ 预期可用 | Wayland（GNOME46+fcitx5/ibus）与 X11 XIM 已在 KVM guest 验证 | 已在 KVM 实测 | 真实 headless Wayland；物理键盘/候选窗见 IME_MATRIX |
| Fedora（latest 容器 / 42 KVM） | ✅ matrix（rolling） | ✅ 预期可用 | ✗ 不建议 | Fedora 42 KVM 二进制 `--version` 通过；GUI/IME 未验收 | 仅二进制 smoke | 固定版本 42 已实测启动二进制；GUI 未验证 |
| Arch Linux | ✅ matrix（rolling） | ✅ 预期可用 | ✗ 不建议 | 仅预期；本次运行库安装被镜像网络失败阻塞 | 未验证 | VM 可启动；不要据此宣称兼容 |
| Debian 12 | ⚠️ 未验证（预期可构建） | ✅ 当前 release 可在 KVM 运行 | ⚠️ 预期可装，未验证 | X11 XIM（fcitx5 5.0.21）已在 KVM 验证 | 已在 KVM 实测 | 运行库安装后运行；.deb 未实际 `dpkg -i` |
| 其他（openSUSE、NixOS、WSL、macOS、Windows…） | 未验证 | 未验证 | ✗ | 未验证 | 未验证 | 仅支持 Linux x86_64；musl 不支持 |

补充：

- `.deb` 是 `amd64` 单架构，`Depends` 包含 `libc6 (>= 2.35)`、`libfontconfig1`、
  `libfreetype6`、`libudev1`、`libx11-6`、`libx11-xcb1`、`libxkbcommon0`、
  `libxkbcommon-x11-0`、`libxcursor1`、`libxrandr2`、`libxi6`。
  Debian 12 的库版本满足，但没有实际 `dpkg -i` 验证。
- Fedora / Arch 用户请用 tar.gz；用 `dpkg` 强行安装 Debian 包不在支持范围内。
- 中文字体不随包分发，需要系统安装 `fonts-noto-cjk` / `google-noto-sans-cjk-fonts` /
  `noto-fonts-cjk` 之一。
- 原生 Wayland 已支持终端、IME text-input-v3、文本剪贴板/PRIMARY、外部
  `text/uri-list` 文件拖放与同进程跨窗口 Tab DnD（2026-12-25 headless e2e 证据）；
  候选窗位置/物理键盘矩阵、完整 Quake 定位（GNOME 46 无 GlobalShortcuts portal/
  layer-shell）、`xdg_toplevel_drag_v1`、运行时窗口图标与图片剪贴板仍是边界；
  X11/XWayland 仍是完整可用的回退路径。

## 新 CI 矩阵证明了什么

证明：

- 各发行版仓库里的 gcc/clang、X11、xkbcommon、fontconfig、freetype、libudev
  依赖足以从源码编译出 `xtervo` 二进制。
- `xtervo-core` 的 VT/PTY 测试在四个发行版上都能通过。

未证明：

- 窗口能正常启动、字体/CJK/emoji 渲染、输入法、GPU、剪贴板、拖放、托盘；
- `.deb` 能安装、desktop 文件能被识别；
- 真实 Wayland 会话下的行为。

## 如何自己验证

```bash
# 1) 源码构建 + 单测（任意发行版）
cargo build --release -p xtervo-app --bin xtervo --locked
cargo test -p xtervo-core --locked

# 2) 全量 app 测试（较慢，800+ 个用例；以 CI 输出为准）
cargo test -p xtervo-app --bin xtervo --locked -- --test-threads=1

# 3) 复现 CI 的容器环境（本机需 docker）
docker run --rm -it -v "$PWD:/src" -w /src ubuntu:22.04 bash
# 容器内按 .github/workflows/ci.yml 的 linux-matrix 步骤装依赖后执行上面两条

# 4) GUI 冒烟 + 完整验收
./target/release/xtervo
SLINT_BACKEND=winit-software ./target/release/xtervo   # 无 GPU / 软件渲染排查
```

完整验收项（含 Xvfb、IME、GPU、soak）见 **[docs/VERIFICATION.md](VERIFICATION.md)**；
内存门禁与 2m/15m soak 也在那里。跑完请把“发行版 + 桌面 + X11/Wayland + 结果”
贴到 Issue，本文档据此更新状态。
