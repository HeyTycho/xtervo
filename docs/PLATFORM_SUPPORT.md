# 平台支持与兼容性矩阵

> 适用版本：v0.6.1（2026-12-04 更新）。本文只覆盖 **Linux x86_64**；
> 未列出的平台不在支持范围内。

## 先说结论

- **实机手测只有 Ubuntu 22.04 / 24.04（X11）**，与 README 的“测试范围”一致。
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
| Ubuntu 22.04 | ✅ CI 全量 + matrix | ✅ 官方产物 | ✅ 官方产物 | X11 已验证；Wayland 未验收 | 已在 CI 实测 | 发布构建机；glibc 2.35 基线 |
| Ubuntu 24.04 | ✅ CI 全量 + matrix | ✅ 预期可用 | ✅ 预期可用 | X11 已验证；Wayland 未验收 | 已在 CI 实测 | 与 22.04 共用同一套依赖 |
| Fedora（latest 容器） | ✅ matrix（rolling） | ✅ 预期可用 | ✗ 不建议 | X11 预期可用；Wayland 未验收 | 仅构建未实测 | 固定旧版本（40/41）未验证；CI 只 build + core，未跑 GUI |
| Arch Linux | ✅ matrix（rolling） | ✅ 预期可用 | ✗ 不建议 | X11 预期可用；Wayland 未验收 | 仅构建未实测 | 滚动更新，依赖版本随时漂移 |
| Debian 12 | ⚠️ 未验证（预期可构建） | ✅ 预期可用（glibc 2.36） | ⚠️ 预期可装，未验证 | X11 预期可用；Wayland 未验收 | 未验证 | .deb 依赖均为 Debian 12 已有包 |
| 其他（openSUSE、NixOS、WSL、macOS、Windows…） | 未验证 | 未验证 | ✗ | 未验证 | 未验证 | 仅支持 Linux x86_64；musl 不支持 |

补充：

- `.deb` 是 `amd64` 单架构，`Depends` 包含 `libc6 (>= 2.35)`、`libfontconfig1`、
  `libfreetype6`、`libudev1`、`libx11-6`、`libx11-xcb1`、`libxkbcommon0`、
  `libxkbcommon-x11-0`、`libxcursor1`、`libxrandr2`、`libxi6`。
  Debian 12 的库版本满足，但没有实际 `dpkg -i` 验证。
- Fedora / Arch 用户请用 tar.gz；用 `dpkg` 强行安装 Debian 包不在支持范围内。
- 中文字体不随包分发，需要系统安装 `fonts-noto-cjk` / `google-noto-sans-cjk-fonts` /
  `noto-fonts-cjk` 之一。
- 原生 Wayland 的输入法、候选窗位置、Caps/Num Lock、Quake 热键仍未完成实机验收；
  日常请优先 X11 或 XWayland（与 README “运行环境”一致）。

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
