# Flatpak（骨架，未构建/未发布）

`io.github.HeyTycho.Xtervo.yaml` 是 xtervo 的 Flatpak manifest **骨架**：
app id、runtime/SDK、命令入口和构建步骤已写好，但还没有在 CI 或发行流程中
启用，也没有做端到端构建验证。当前发布包仍然是 tar.gz / `.deb`，Flatpak 不是
受支持的安装方式。

## 已声明

| 项 | 值 |
|---|---|
| app id | `io.github.HeyTycho.Xtervo` |
| runtime | `org.freedesktop.Platform` `25.08`（Flathub 当前分支） |
| SDK | `org.freedesktop.Sdk` + `org.freedesktop.Sdk.Extension.rust-stable` |
| command | `xtervo` |
| desktop/icon | `packaging/flatpak/io.github.HeyTycho.Xtervo.desktop` + 512/64 图标 |
| 源码 | `type: git`，tag `v0.6.1`（升级时同步 tag/commit） |

`finish-args` 只给了终端最小集：Wayland/X11 回退、GPU、网络（SSH）、`home`
目录，以及 `org.freedesktop.Flatpak` 会话总线名（为将来 `flatpak-spawn --host`
预留；当前程序不调用它）。

## Rust / cargo 源码（必须先生成）

Flatpak 构建沙箱默认没有网络。仓库只 vendor 了 `alacritty_terminal` 补丁
（`.cargo/config.toml`），其它 crates 没有 vendored，因此**不能**直接把
`Cargo.lock` 里的依赖交给在线 cargo。

1. 安装/下载 `flatpak-cargo-generator.py`：
   <https://github.com/flathub/flatpak-builder-tools/tree/master/cargo>
2. 生成 source list：
   ```bash
   python3 flatpak-cargo-generator.py Cargo.lock \
       -o packaging/flatpak/cargo-sources.json
   ```
   生成物可能很大，默认不提交；发布 Flatpak 时需要随 manifest 一起提供
   （提交到仓库或作为构建输入）。
3. 在 manifest 的 `sources:` 下取消注释：
   ```yaml
   - cargo-sources.json
   ```
4. 构建（需要 flatpak-builder、runtime/SDK、rust-stable extension 和网络）：
   ```bash
   flatpak-builder --user --install --force-clean \
       build-dir packaging/flatpak/io.github.HeyTycho.Xtervo.yaml
   flatpak run io.github.HeyTycho.Xtervo
   ```

本机当前只有 `flatpak` CLI，没有 `flatpak-builder`；本 worktree 也没有执行过
上述构建。manifest 只做了 YAML 解析校验。

## 构建/发布阻塞项

1. **没有 `cargo-sources.json`**：构建会卡在离线 cargo 拉 registry crates；
   需要先跑 `flatpak-cargo-generator.py`。
2. **没有 CI / 发布流水线**：`release.yml` 只出 tar.gz/.deb/校验和/可选签名，
   不构建 Flatpak；也没有 `.flatpakref`/`.flatpakrepo` 仓库。
3. **app id 与 Wayland app_id 不一致**：程序在 `crates/app` 里硬编码
   `xdg_app_id=xtervo`（本次任务不改 Rust 代码），而 Flatpak 的 desktop 文件
   和 Wayland 关联使用 `io.github.HeyTycho.Xtervo`。运行能起来，但 Wayland
   下的任务栏/图标关联可能对不上；需要后续把 app id 改成可配置，或在 Flatpak
   侧接受该限制。
4. **终端需要“宿主 shell/文件”语义**：Flatpak 沙箱里的 `/bin/sh` 来自
   runtime，不是用户的宿主 shell；Profile 里写 `/bin/bash`、`/usr/bin/fish`
   等宿主路径会失败。要支持宿主命令，需要 `flatpak-spawn --host` 集成或
   `--filesystem=host` 的明确产品决策（当前都没有做）。
5. **AppStream metainfo 缺失**：Flathub 提交需要
   `io.github.HeyTycho.Xtervo.metainfo.xml`（截图、发布说明、许可证等）；
   目前没有。
6. **runtime 版本会漂移**：`25.08` 是当前 Flathub 分支；需要随 runtime 支持
   周期升级并重新验证。
7. **没有真实 Flatpak 环境验证**：X11 fallback、Wayland、fcitx5、GPU、SSH
   Agent、Vault 路径都需要在 `flatpak run` 下单独测；现有 e2e 不等价。

在这些项完成前，Flatpak 只能视为“manifest 设计稿”，不要对外宣称可安装。
