# Flatpak（manifest 骨架 + 已校验 AppStream，未构建/未发布）

`io.github.HeyTycho.Xtervo.yaml` 是 xtervo 的 Flatpak manifest **骨架**：
app id、runtime/SDK、命令入口、构建步骤和 AppStream metainfo 已写好，本地静态
校验通过；但还没有在 CI 或发行流程中启用，也没有做过 Flatpak 构建/运行验证。
当前发布包仍然是 tar.gz / `.deb`，Flatpak 不是受支持的安装方式。

## 已声明

| 项 | 值 |
|---|---|
| app id | `io.github.HeyTycho.Xtervo` |
| runtime | `org.freedesktop.Platform` `25.08`（Flathub 当前分支） |
| SDK | `org.freedesktop.Sdk` + `org.freedesktop.Sdk.Extension.rust-stable` |
| command | `xtervo` |
| desktop/icon | `packaging/flatpak/io.github.HeyTycho.Xtervo.desktop` + 512/64 图标 |
| AppStream | `packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml`（manifest 安装到 `/app/share/metainfo/`） |
| 源码 | `type: git`，tag `v0.6.1`（升级时同步 tag/commit） |

`finish-args` 只给了终端最小集：Wayland/X11 回退、GPU、网络（SSH）、`home`
目录，以及 `org.freedesktop.Flatpak` 会话总线名（为将来 `flatpak-spawn --host`
预留；当前程序不调用它）。

## 本地已校验（2026-12-14，仅静态/元数据，不含 Flatpak 构建）

以下命令不联网、不构建 Flatpak、不发布：

```bash
python3 - <<'PY'
import yaml
m = yaml.safe_load(open("packaging/flatpak/io.github.HeyTycho.Xtervo.yaml"))
assert m["app-id"] == "io.github.HeyTycho.Xtervo" and m["command"] == "xtervo"
PY
desktop-file-validate packaging/flatpak/io.github.HeyTycho.Xtervo.desktop
appstreamcli validate --no-net packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml
./scripts/test_release_local.sh   # 自动包含上述 manifest/metainfo/desktop 交叉校验
```

实测结果：

- YAML 解析与 app-id/runtime `25.08`/SDK/rust-stable extension/command/源码 tag
  `v0.6.1`/metainfo 安装路径交叉校验通过；
- `desktop-file-validate` 通过；
- `appstreamcli validate --no-net` 通过（AppStream `0.15.2`；仅有 pedantic
  `P: cid-contains-uppercase-letter`，源自 app id 大小写，不是 error/warning）；
- 截图的 `raw.githubusercontent.com/HeyTycho/xtervo/main/...` 与主页 URL 探测为
  HTTP 200（仅连通性探测）。

## 当前环境具体缺什么（2026-12-14 实测）

Flatpak 端到端**没有执行**，也没有伪造成功结果。缺失/阻塞项：

1. **`flatpak-builder` 未安装**：`command -v flatpak-builder` 为空（本机只有
   Flatpak 1.18.4 CLI）。
2. **SDK / rust extension 未安装**：`flatpak info org.freedesktop.Platform//25.08`
   存在，但 `flatpak info org.freedesktop.Sdk//25.08` 与
   `org.freedesktop.Sdk.Extension.rust-stable//25.08` 均失败。
3. **没有 `cargo-sources.json` / 生成器**：`packaging/flatpak/cargo-sources.json`
   不存在；`flatpak-cargo-generator.py` 不在本机；当前 Python 环境
   `import aiohttp` 也因缺 `yarl` 失败，生成前需补齐脚本与依赖/网络。
4. **没有 Flatpak CI / 发布流水线**：`release.yml` 只出 tar.gz/.deb/校验和/
   可选签名，不构建 Flatpak；也没有 `.flatpakref`/`.flatpakrepo` 仓库。
5. **没有真实 Flatpak 运行验证**：X11 fallback、Wayland、fcitx5、GPU、SSH
   Agent、Vault 路径都需要在 `flatpak run` 下单独测；现有 e2e 不等价。

## Rust / cargo 源码（必须先生成）

Flatpak 构建沙箱默认没有网络。仓库只 vendor 了 `alacritty_terminal` 补丁
（`.cargo/config.toml`），其它 crates 没有 vendored，因此**不能**直接把
`Cargo.lock` 里的依赖交给在线 cargo。

1. 安装/下载 `flatpak-cargo-generator.py`：
   <https://github.com/flathub/flatpak-builder-tools/tree/master/cargo>
   （并准备其 Python 依赖，本机当前 `aiohttp`/`yarl` 不可用）。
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
4. 构建（需要 `flatpak-builder`、runtime/SDK、rust-stable extension 和网络）：
   ```bash
   flatpak-builder --user --install --force-clean \
       build-dir packaging/flatpak/io.github.HeyTycho.Xtervo.yaml
   flatpak run io.github.HeyTycho.Xtervo
   ```

## 构建/发布阻塞项

1. **工具链缺项导致不能本地构建**：缺 `flatpak-builder`、SDK/rust-stable
   extension 与 `cargo-sources.json`（详见上一节）。
2. **没有 `cargo-sources.json`**：构建会卡在离线 cargo 拉 registry crates；
   需要先跑 `flatpak-cargo-generator.py`。
3. **没有 CI / 发布流水线**：`release.yml` 只出 tar.gz/.deb/校验和/可选签名，
   不构建 Flatpak；也没有 `.flatpakref`/`.flatpakrepo` 仓库。
4. **app id 与 Wayland app_id 不一致**：程序在 `crates/app` 里硬编码
   `xdg_app_id=xtervo`（本次任务不改 Rust 代码），而 Flatpak 的 desktop 文件
   和 Wayland 关联使用 `io.github.HeyTycho.Xtervo`。运行能起来，但 Wayland
   下的任务栏/图标关联可能对不上；需要后续把 app id 改成可配置，或在 Flatpak
   侧接受该限制。AppStream pedantic `cid-contains-uppercase-letter` 也来自同一
   大小写约定。
5. **终端需要“宿主 shell/文件”语义**：Flatpak 沙箱里的 `/bin/sh` 来自
   runtime，不是用户的宿主 shell；Profile 里写 `/bin/bash`、`/usr/bin/fish`
   等宿主路径会失败。要支持宿主命令，需要 `flatpak-spawn --host` 集成或
   `--filesystem=host` 的明确产品决策（当前都没有做）。
6. **AppStream metainfo 仍需真实构建验证**：已提供
   `io.github.HeyTycho.Xtervo.metainfo.xml` 并通过本地校验，但尚未在
   `flatpak-builder` 产物中确认安装路径/截图与 Flathub 审核要求；Flathub 若要求
   全小写 app id 需要统一修改 app id/desktop/`xdg_app_id`。
7. **runtime 版本会漂移**：`25.08` 是当前 Flathub 分支；需要随 runtime 支持
   周期升级并重新验证。

在这些项完成前，Flatpak 只能视为“manifest 设计稿”，不要对外宣称可安装。
