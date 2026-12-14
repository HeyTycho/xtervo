# Flatpak（本地 Docker 构建/运行已验证，未发布 Flathub）

`io.github.HeyTycho.Xtervo.yaml` 是 xtervo 的 Flatpak manifest。2026-12-14 已用
Docker（Fedora 41 容器，不修改宿主系统包、不需要宿主 sudo）完成一次真实的
本地构建、从本地 repo 安装并 `flatpak run` 验证。**尚不是受支持的安装方式**：
未接入 release CI，未上传 Flathub，也未提供 `.flatpakref`/`.flatpakrepo` 仓库；
当前发布包仍然是 tar.gz / `.deb` / AppImage 构建脚本。

## 已声明

| 项 | 值 |
|---|---|
| app id | `io.github.HeyTycho.Xtervo` |
| runtime | `org.freedesktop.Platform` `25.08`（freedesktop-sdk 25.08.20） |
| SDK | `org.freedesktop.Sdk` + `org.freedesktop.Sdk.Extension.rust-stable` `25.08` |
| command | `xtervo` |
| desktop/icon | `packaging/flatpak/io.github.HeyTycho.Xtervo.desktop` + 512/64 图标 |
| AppStream | `packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml`（安装到 `/app/share/metainfo/`） |
| 源码 | `type: git`，pinned commit `3a10cb106cda03f86c4821ac6939208bf5ba9af9`（main；`v0.6.1` tag 早于 Flatpak 打包文件，发版时同步到实际 release commit/tag） |
| cargo 依赖 | `cargo-sources.json`（424 KiB，由 pinned `flatpak-cargo-generator.py` 从 `Cargo.lock` 生成并提交） |
| Skia 依赖 | 预编译 Skia archive 作为 `type: file` source（URL + SHA-256 固定），通过 `SKIA_BINARIES_URL=file:///run/build/xtervo/skia-binaries.tar.gz` 供离线 `skia-bindings` 构建脚本读取 |

`finish-args`：Wayland/X11 回退、GPU、网络（SSH）、`home` 目录，以及
`org.freedesktop.Flatpak` 会话总线名（为将来 `flatpak-spawn --host` 预留；
当前程序不调用它，宿主 shell 问题未解决）。

## 本地复现（Docker，不装宿主包）

```bash
./scripts/test_flatpak_build.sh
```

等价的手动关键步骤（全部在容器内、缓存放在 `target/flatpak-build/`）：

```bash
IMAGE=xtervo-flatpak-builder:41
docker build --network host -t "$IMAGE" \
    -f packaging/docker/Dockerfile.flatpak-builder packaging/docker
# 容器内（--privileged、uid 1000，HOME 挂载到 target/flatpak-build/home）
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user -y --noninteractive flathub \
    org.freedesktop.Platform//25.08 \
    org.freedesktop.Sdk//25.08 \
    org.freedesktop.Sdk.Extension.rust-stable//25.08
flatpak-builder --user --force-clean --disable-rofiles-fuse --keep-build-dirs \
    --repo=/work/target/flatpak-build/repo \
    --state-dir=/work/target/flatpak-build/state \
    /work/target/flatpak-build/build-dir \
    /work/packaging/flatpak/io.github.HeyTycho.Xtervo.yaml
flatpak --user install --reinstall --noninteractive \
    /work/target/flatpak-build/repo io.github.HeyTycho.Xtervo
flatpak run --user --command=xtervo io.github.HeyTycho.Xtervo --version
```

容器细节（脚本已处理）：

- 镜像 `packaging/docker/Dockerfile.flatpak-builder`（Fedora 41）带 `flatpak`
  1.16.1、`flatpak-builder` 1.4.4、git/curl、生成器 Python 依赖、
  `desktop-file-utils`、`appstream`、`dbus-daemon`/`dbus-run-session`、`Xvfb`。
- Flatpak 1.16 安装 app 时会查询 parental controls，容器里没有 system bus 会报
  `Could not connect: No such file or directory`；脚本在容器内起一个 user 可写
  的 D-Bus 并设 `DBUS_SYSTEM_BUS_ADDRESS`，不需要 root。
- 容器内 `rofiles-fuse` 挂载权限受限，`flatpak-builder` 需加
  `--disable-rofiles-fuse`；这只影响容器内只读优化，不改变构建内容。
- SDK/runtime/extension 约 5.8 GiB，首次 `flatpak install` 需要网络；之后复用
  `target/flatpak-build/home/.local/share/flatpak` 缓存。`target/flatpak-build/`
  全部被 `.gitignore` 忽略，不提交任何 SDK/构建产物。

## 本地实测结果（2026-12-14）

环境：宿主 Ubuntu 22.04 + Docker 29.1.3；容器 Fedora 41（`--privileged`）；
Flatpak 1.16.1 / flatpak-builder 1.4.4；`org.freedesktop.Platform//25.08`、
`org.freedesktop.Sdk//25.08`、`org.freedesktop.Sdk.Extension.rust-stable//25.08`
（freedesktop-sdk-25.08.20）。

- **`cargo-sources.json` 可复现**：pinned
  `flatpak-cargo-generator.py`（`flatpak/flatpak-builder-tools` commit
  `9d86d336a39b9af38b86f114b6ce5820fe260f91`，脚本 SHA-256
  `0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380`）在离线
  容器内重新生成，与提交的 424 KiB JSON 逐字节一致（1557 条 source：778 个
  crates.io archive + 778 个 `.cargo-checksum.json` + vendored source config）。
- **`flatpak-builder --repo=...` 构建通过**：第一次完整编译
  `cargo build --locked --release --offline -p xtervo-app --bin xtervo`
  在容器内耗时约 3m12s（release + thin LTO），`skia-bindings` 使用本地
  `file://` Skia archive；构建结束导出本地 OSTree repo，并重新导出 debug info。
  `scripts/test_flatpak_build.sh` 全流程（含重新生成比对 `cargo-sources.json`、
  构建、安装、`--version`/`--help`、desktop/AppStream 校验、Xvfb GUI smoke）
  19 项检查全部 PASS。
- **本地安装与运行通过**：`flatpak --user install --reinstall <repo>
  io.github.HeyTycho.Xtervo` 成功；
  `flatpak run --user --command=xtervo io.github.HeyTycho.Xtervo --version` 输出：

  ```text
  xtervo 0.6.1
  commit:  3a10cb106cda
  built:   2026-12-14T14:39:12Z
  target:  x86_64-unknown-linux-gnu
  ```

  `--help` 正常；沙箱内 `/app/bin/xtervo`、desktop、metainfo、512/64 图标、
  LICENSE 均已安装。
- **元数据校验通过**：构建目录里的 desktop 通过 `desktop-file-validate`；
  metainfo 通过 `appstreamcli validate --no-net`（仅 info/pedantic：developer
  tag 提示与 app id 大写 pedantic）。
- **Xvfb GUI smoke 通过（带字体配置）**：容器内 `Xvfb :99` +
  `dbus-run-session`，`flatpak run --user --env=SLINT_BACKEND=winit-software
  ... --exit-after-first` 首帧后退出码 0，日志含 `READY TIMING`、
  `FIRST_DAMAGE_US`，`actual_renderer=winit-software`（headless 无 `/dev/dri`，
  不验证 GPU）。GUI smoke 预先在用户配置写入
  `font_family = "DejaVu Sans Mono"`；**不配置时默认启动失败**（见下）。

## 已知差距 / 仍阻塞发布项

1. **默认字体链不匹配 freedesktop runtime**：`crates/app/src/glyph.rs` 的
   `FONT_SETS` 硬编码 Debian/Ubuntu 路径
   `/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf`，而
   `org.freedesktop.Platform//25.08` 的字体在
   `/usr/share/fonts/dejavu/DejaVuSansMono.ttf`。未设置 `font_family` 时
   `flatpak run ...` 直接报 `Error: "找不到等宽字体"`；设置
   `font_family = "DejaVu Sans Mono"` 后可启动（GUI smoke 即此路径）。修复需要
   在 Rust 侧补 runtime 字体路径（或改用 fontconfig），本次打包任务未改 Rust
   代码。
2. **终端宿主 shell/文件语义**：沙箱里 `SHELL=/bin/sh`、`/bin/sh` 来自 runtime，
   不是用户的宿主 shell；Profile 里写 `/bin/bash`、`/usr/bin/fish` 等宿主路径
   不会按宿主环境解析。要支持宿主命令需 `flatpak-spawn --host` 集成或明确的
   产品决策；当前 `finish-args` 里的 `--talk-name=org.freedesktop.Flatpak`
   只是预留，程序尚未调用。
3. **app id 与 Wayland app_id 不一致**：程序在 `crates/app` 硬编码
   `xdg_app_id=xtervo`（日志实测 X11 下仅保持 winit 默认 WM_CLASS），而
   Flatpak desktop/AppStream 使用 `io.github.HeyTycho.Xtervo`；后续需要统一或
   接受限制（AppStream 的 `cid-contains-uppercase-letter` pedantic 也来自 app id）。
4. **未发布 / 无 Flatpak CI**：没有 Flathub 提交、`.flatpakref`/`.flatpakrepo`
   仓库或 release workflow；`scripts/test_release_local.sh` 仍只做静态校验，
   真实构建由独立 `scripts/test_flatpak_build.sh` 本地验证。Flathub 审核还需要
   确认 `--filesystem=home` / `--share=network` 等权限是否符合政策。
5. **未做真实桌面环境验收**：Flatpak 下的 Wayland、GPU/Skia/llvmpipe 组合、
   fcitx5 IME、SSH Agent、Vault、Serial/Telnet、插件与自动更新均未在真实 Flatpak
   运行中测试；现有 e2e 不等价。沙箱无宿主 shell 也会影响这些路径。
6. **runtime 版本会漂移**：`25.08` 是当前 Flathub 分支；升级 runtime 或
   `Cargo.lock`（尤其 `skia-bindings` 版本/Slint features）时，需要重新生成
   `cargo-sources.json` 并核对 Skia archive URL/SHA-256，然后重跑
   `./scripts/test_flatpak_build.sh`。

在这些项完成前，Flatpak 只能视为“本地可构建/可启动的 manifest”，不要对外
宣称已发布或受支持。

## 维护 manifest / sources

- `cargo-sources.json`：修改 `Cargo.lock` 后运行
  `REGEN_SOURCES=1 ./scripts/test_flatpak_build.sh`；生成器 commit 与脚本 SHA-256
  写死在 `scripts/test_flatpak_build.sh` 顶部，脚本默认会重新生成并逐字节比对，
  不一致即失败。
- Skia archive：`skia-bindings` build 输出里的 `FROM:` URL 即对应当前 features
  （当前为 `skia-binaries-b7f043e0b1e2a850e702-x86_64-unknown-linux-gnu-ganesh-gl-jpegd-jpege-pdf-vulkan.tar.gz`，
  SHA-256 `9ebe4c448cc9f789bad241cbd11739cdf759e27db5719c23a7635e096d5807b3`）。
  升级 `skia-bindings`/Slint features 时同步更新 manifest 的 `file` source 与
  `SKIA_BINARIES_URL`；可先用宿主已有构建的
  `target/*/build/skia-bindings-*/output` 查看解析出的 URL。
- 构建产物、日志与 repo 都在 `target/flatpak-build/`（`build.log`、
  `install.log`、`run.log`、`gui-smoke.log`、`metadata-validate.log` 等），不提交。
