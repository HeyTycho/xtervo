# Snap（manifest 与本地静态校验已就绪；未构建/未发布）

**发布状态**：`packaging/snap/snapcraft.yaml` 是 xtervo 的 Snap manifest（core24、
`classic` confinement、`amd64`）。当前环境没有 `snapcraft`，因此**没有用
snapcraft 实际构建过 `.snap`，也没有上传/发布到 Snap Store**。`snap` CLI 在本机
存在，但测试脚本不会调用 `snap install`/`upload`/`publish`，需要 sudo 的真实安装
也不由自动化测试执行。

## manifest 内容

| 项 | 值 |
|---|---|
| snap/app 名 | `xtervo`（`snap run xtervo`） |
| command | `bin/xtervo`（二进制安装到 snap 内 `bin/xtervo`；app 键名即命令 `xtervo`） |
| base | `core24`（`build-base: core24`，Ubuntu 24.04 构建环境） |
| 架构 | `platforms: amd64`（只声明 x86_64 Linux） |
| confinement | `classic`（理由见下；不是 `devmode`） |
| 版本 | `adopt-info: xtervo`，构建时从 `Cargo.toml` 的 `workspace.package.version` 写入 |
| Rust | `plugin: rust`，`rust-channel: "1.92"` 与 `Cargo.toml` 的 `rust-version` 同步（静态测试会检查） |
| desktop | 复用 `packaging/flatpak/io.github.HeyTycho.Xtervo.desktop`，安装到 `usr/share/applications/`；app 声明 `desktop:` 与 `common-id: io.github.HeyTycho.Xtervo` |
| 图标 | 复用 `assets/icon.png`（512，顶层 store `icon:` 和 hicolor 512）与 `assets/icon-small.png`（64 hicolor） |
| AppStream | 复用 `packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml`，安装到 `usr/share/metainfo/`（与 desktop 共用 reverse-DNS id） |
| 文档 | `LICENSE`、`THIRD_PARTY_NOTICES.md`、`docs/LICENSING.md` 安装到 `usr/share/doc/xtervo/` |
| Skia | 未在仓库保存预编译 archive；构建时由 `skia-bindings` 按锁定的版本/features 获取（与 Flatpak 固定的 0.153.3 archive 同源），因此构建需要网络或预热构建缓存 |

### 为什么用 classic confinement

xtervo 是终端模拟器：本地 pane 必须启动**宿主**的真实登录 shell（不是 core24
base 里的 shell），读写用户任意文件与 dotfile（`~/.ssh`、`~/.config` 等），访问
串口/TTY 设备，加载用户插件；还通过宿主 X11/Wayland/GPU 驱动显示。strict
confinement 无法在不破坏核心终端行为的前提下覆盖这些需求，所以选择 classic；
这不是把 strict 的问题掩盖掉。**上架 Snap Store 的 classic snap 需要维护者向
Store 提交 classic confinement 审核/请求**（见下）。

### 运行时依赖 / 插件说明

- `build-packages`：`build-essential`、`cmake`、`ninja-build`、`pkg-config`、
  `python3`、`perl`、`libudev-dev`、`libxkbcommon-dev`、`libxkbcommon-x11-dev`、
  `libx11-dev`、`libxcursor-dev`、`libxrandr-dev`、`libxi-dev`、
  `libgl1-mesa-dev`、`libegl1-mesa-dev`、`libfontconfig1-dev`、
  `libfreetype6-dev`、`libwayland-dev`、`ca-certificates`、`curl`（构建 Rust/Skia/
  aws-lc 等依赖）。
- `stage-packages`：`fonts-dejavu-core`、`libfontconfig1`、`libfreetype6`、
  `libgl1`、`libegl1`、`libwayland-client0`、`libx11-6`、`libx11-xcb1`、`libxcb1`、
  `libxkbcommon0`、`libxkbcommon-x11-0`、`libxcursor1`、`libxrandr2`、`libxi6`、
  `libudev1`。GPU 驱动（Mesa/NVIDIA）仍来自宿主；没有可用 OpenGL 时使用
  `winit-software` 软件渲染回退。
- 插件：classic snap 可访问用户配置目录与宿主文件，插件路径/行为与普通安装一致；
  Flatpak 的宿主 shell/`flatpak-spawn` 逻辑在 Snap 中不适用（Snap 直接启动宿主
  shell）。Serial 设备通过 classic 访问 `/dev/tty*`，依赖宿主权限/`dialout` 组。

## 本地校验（离线，不需要 snapcraft/sudo）

```bash
./scripts/test_snap_manifest.sh
```

校验内容：

1. `bash -n` 检查 `packaging/snap/build-snap.sh` 与本脚本；
2. 用 PyYAML 解析 manifest，检查字段（`name: xtervo`、`base: core24`、
   `confinement: classic`、`grade: stable`、`platforms: amd64`、`adopt-info`）；
3. 检查 app `xtervo`、`command: bin/xtervo`、`common-id`/`desktop` 路径；
4. 检查 `plugin: rust`、`rust-channel` 与 `Cargo.toml` 的 `rust-version` 一致、
   build/stage packages 覆盖所需库、`override-build` 安装目标和 `craftctl set
   version`；
5. 检查 manifest 提到的所有仓库相对路径存在；desktop/icon/AppStream 与现有
   `packaging/flatpak`、`assets` 一致且交叉校验（XML/PNG/版本/launchable）；
6. 若 `desktop-file-validate`、`xmllint`、`appstreamcli` 可用则运行相应校验
   （`appstreamcli` 只对既有 warning 不判失败，有 error 仍失败）；
7. `snapcraft` 未安装时明确 `SKIP` 真实构建，不伪造通过；`snap` 只打印版本，不
   install/upload。

本仓库环境实测：`test_snap_manifest.sh` 10 项通过、0 失败（`snapcraft` 缺失项
明确 SKIP）。

## 构建与本地安装（需要 snapcraft/网络/root，未在本仓库环境执行）

前置条件：Linux x86_64、Snapcraft 8+（core24）、可用的 LXD/Multipass 或
`--destructive-mode` 构建环境；首次构建需要网络下载 build-packages、Rust 1.92
工具链、Cargo crates 与 Skia archive。

Snapcraft 只从项目根目录的 `snapcraft.yaml` / `snap/snapcraft.yaml` 发现工程，
而本仓库 manifest 位于 `packaging/snap/snapcraft.yaml`。`packaging/snap/build-snap.sh`
会复制仓库到被忽略的 `target/snap-build/project/`，把 manifest 放到
`project/snap/snapcraft.yaml`，然后运行 `snapcraft pack`（**不会** login/upload）：

```bash
# 输出到 dist/xtervo_<version>_amd64.snap；不发布
./packaging/snap/build-snap.sh
# 无 LXD 环境可显式用 destructive build（可能安装宿主构建依赖，需谨慎）
./packaging/snap/build-snap.sh -- --destructive-mode
# 自定义输出目录
./packaging/snap/build-snap.sh --out /tmp/snap-out
```

本地安装/卸载（**需要 sudo/root；测试不执行**）：

```bash
sudo snap install --dangerous --classic ./dist/xtervo_<version>_amd64.snap
snap run xtervo --version
snap run xtervo

sudo snap remove xtervo
```

## 仍需外部步骤（本分支不执行、不宣称已发布）

1. 维护者准备可用的 Snapcraft/构建环境，按上文真实执行 `snapcraft pack`；当前
   仓库只验证了 manifest 静态结构与元数据，未把真实构建说成通过。
2. 确认 Snap Store 名称 `xtervo` 可用并登录维护者账号：`snapcraft login`（凭据
   不要进仓库/日志）。
3. 因为使用 `classic` confinement，需按 Snap Store 流程提交 classic confinement
   请求/审核并等待批准；未获批准前不能面向普通用户发布。
4. 审核通过后由维护者上传到指定 channel（例如
   `snapcraft upload --release=stable dist/xtervo_<version>_amd64.snap`），补充
   Store 页面/截图/发布说明；如需 CI 自动上传，需配置仅维护者可访问的
   `SNAPCRAFT_STORE_CREDENTIALS` secret（当前未接 release workflow）。
5. 在真实桌面（X11/Wayland、GPU/软件回退、IME、SSH/Vault/Serial/插件）上做
   Snap 安装后的验收；这些属于外部环境验收，尚未完成。
