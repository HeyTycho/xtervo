# Flatpak（本地 Docker 构建/宿主 shell/GUI smoke 已验证，可产出 `.flatpak`，待提交 Flathub）

`io.github.HeyTycho.Xtervo.yaml` 是 xtervo 的 Flatpak manifest。2026-12-23 用
Docker（Fedora 41 容器，不修改宿主系统包、不需要宿主 sudo）完成了当前版本
`0.7.3` 的本地构建、宿主 shell 验证、从本地 repo 安装并 `flatpak run` 验证，
并可通过 `scripts/build_flatpak_bundle.sh` 导出单文件 `.flatpak` bundle（2026-12-23 实测 21 项检查通过；bundle 约 18 MB，已从 bundle 重新安装并验证 `--version`）。

**发布状态**：本地构建/安装/运行可用；**尚未提交到 Flathub**，也未接入 release
CI。`packaging/flatpak/README.md` 下方给出 bundle、自托管 repo 与 Flathub 的
具体发布步骤。

## 已声明与实现

| 项 | 值 |
|---|---|
| app id | `io.github.HeyTycho.Xtervo` |
| runtime | `org.freedesktop.Platform` `25.08`（freedesktop-sdk 25.08） |
| SDK | `org.freedesktop.Sdk` + `org.freedesktop.Sdk.Extension.rust-stable` `25.08` |
| command | `xtervo` |
| desktop/icon | `packaging/flatpak/io.github.HeyTycho.Xtervo.desktop` + 512/64 图标 |
| AppStream | `packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml`（安装到 `/app/share/metainfo/`） |
| 源码 | `type: git`，pinned release commit（修完 Flatpak 适配后的 commit） |
| cargo 依赖 | `cargo-sources.json`（由 pinned `flatpak-cargo-generator.py` 从 `Cargo.lock` 生成并提交） |
| Skia 依赖 | 预编译 Skia archive 作为 `type: file` source（URL + SHA-256 固定），通过 `SKIA_BINARIES_URL=file:///run/build/xtervo/skia-binaries.tar.gz` 供离线 `skia-bindings` 构建脚本读取 |
| 宿主 shell | Flatpak 内本地 PTY pane 默认通过 `flatpak-spawn --host --watch-bus` 启动宿主 shell；`XTERVO_FLATPAK_SANDBOX_SHELL=1` 可回退沙箱内 shell |
| Wayland app_id | Flatpak 内读取 `FLATPAK_ID` 作为 `xdg_app_id`（`io.github.HeyTycho.Xtervo`）；非 Flatpak 安装保持 `xtervo` |
| 权限 | Wayland/X11 回退、GPU（`dri`）、网络、SSH agent、`home` 目录、`org.freedesktop.Flatpak` 会话总线名 |

说明：宿主 shell 集成只在 Flatpak 沙箱内生效；普通安装的行为不变。本地 pane 的
shell/cwd/env 会经 `flatpak-spawn --host` 透传；宿主 shell 退出或窗口关闭时
`--watch-bus` 会让宿主进程退出。SSH/Telnet/Serial 后端走各自传输实现，不经过
该包装。

## 本地复现（Docker，不装宿主包）

```bash
./scripts/test_flatpak_build.sh
```

脚本会：
1. 构建/复用带 flatpak + flatpak-builder 的 Fedora 41 Docker 镜像；
2. 用 pinned `flatpak-cargo-generator.py` 从 `Cargo.lock` 重新生成
   `cargo-sources.json` 并逐字节比对；
3. 在容器 user 安装 `org.freedesktop.Platform//25.08`、`Sdk//25.08` 与
   `org.freedesktop.Sdk.Extension.rust-stable//25.08`（`--no-related` 跳过 GPU
   扩展；缓存在 `target/flatpak-build/home`）；
4. 运行 `flatpak-builder --repo=...` 构建 manifest（离线 cargo 构建）；
5. 从本地 repo 安装，验证 `--version`/`--help`/`/app` 安装树；
6. 在容器 Xvfb 下验证本地 pane 默认运行在宿主（`/.flatpak-info` 不存在）、
   `XTERVO_FLATPAK_SANDBOX_SHELL=1` 回退沙箱 shell；
7. 校验 desktop/AppStream 并跑 Xvfb 默认字体首帧 GUI smoke。

常用参数：

```bash
REGEN_SOURCES=1 ./scripts/test_flatpak_build.sh   # 重新生成并覆盖 cargo-sources.json
USE_BUILDER_CACHE=1 ./scripts/test_flatpak_build.sh # 复用 flatpak-builder state
SKIP_GUI=1 ./scripts/test_flatpak_build.sh        # 跳过 Xvfb GUI smoke
REBUILD_IMAGE=1 ./scripts/test_flatpak_build.sh   # 重建 Docker 镜像
```

## 生成并安装 `.flatpak` bundle

```bash
./scripts/build_flatpak_bundle.sh
# → dist/xtervo-0.7.3-x86_64.flatpak（带 SHA-256 输出）

flatpak install --user ./dist/xtervo-0.7.3-x86_64.flatpak
flatpak run io.github.HeyTycho.Xtervo
```

bundle 带 `--runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo`，
安装时会提示从 Flathub 获取 `org.freedesktop.Platform//25.08` runtime。
卸载：`flatpak uninstall io.github.HeyTycho.Xtervo`。

也可以直接用脚本产出的本地 repo（`target/flatpak-build/repo`）：
`flatpak --user install ./target/flatpak-build/repo io.github.HeyTycho.Xtervo`。

## 发布选项

### A. GitHub Releases（最省事）

1. `./scripts/test_flatpak_build.sh && ./scripts/build_flatpak_bundle.sh`
2. 把 `dist/xtervo-<version>-x86_64.flatpak` 和对应 SHA-256 上传到 GitHub Release；
3. 用户下载后 `flatpak install --user ./xtervo-<version>-x86_64.flatpak`。

缺点：没有自动更新；每次 release 需要重新运行构建并上传。

### B. 自建 OSTree repo（可自动更新）

需要 GPG key 和 HTTPS 静态托管（GitHub Pages / 对象存储 / 服务器）：

```bash
KEYID=<gpg-key-id>

flatpak-builder --user --force-clean \
  --gpg-sign="$KEYID" \
  --repo=repo \
  build-dir \
  packaging/flatpak/io.github.HeyTycho.Xtervo.yaml

flatpak build-update-repo --gpg-sign="$KEYID" --generate-static-deltas repo
```

上传 `repo/` 到静态站点，并提供 `xtervo.flatpakrepo`：

```ini
[Flatpak Repo]
Title=xtervo
Url=https://<your-host>/flatpak/repo/
GPGKey=<公钥内容或 URL>
```

用户：

```bash
flatpak remote-add --if-not-exists xtervo https://<your-host>/xtervo.flatpakrepo
flatpak install xtervo io.github.HeyTycho.Xtervo
```

### C. Flathub 正式发布（推荐给普通用户）

当前 manifest、`cargo-sources.json`、metainfo 与 desktop 已按 Flathub 要求准备；
尚未提交（需要维护者 GitHub 账号提交并等待人工 review）。流程：

1. 确认 manifest 的 git source `commit:` 指向包含 Flatpak 适配的 release
   commit，并已 `git push`；`Cargo.lock` 变化时先
   `REGEN_SOURCES=1 ./scripts/test_flatpak_build.sh` 更新 `cargo-sources.json`。
2. 本地跑通 `./scripts/test_flatpak_build.sh`（含宿主 shell、metadata 校验、
   Xvfb GUI smoke）并 `./scripts/build_flatpak_bundle.sh` 验证 bundle 安装。
3. 在 GitHub fork `flathub/flathub`（不要勾选 Copy the master branch only），
   从 `new-pr` 建分支，把 `io.github.HeyTycho.Xtervo.yaml`、
   `cargo-sources.json`、`flathub.json`（当前仅 `x86_64`，因为 Skia archive
   只有 x86_64）复制到提交仓库根目录；向 `flathub/flathub` 的 `new-pr` 分支提
   PR（不要提到 `master`），按 `flatpak-builder-lint`/review 意见修正。Flathub
   要求阅读并遵守其 Generative AI policy：AI 工具不得代开/自动提交 PR 或生成
   PR 文案/回复，manifest 也不能包含 AI 生成/辅助内容，提交前请本人审阅并按
   政策披露应用中的 AI 生成内容。
   - App id：`io.github.HeyTycho.Xtervo`
   - 需要向 reviewer 说明的权限：`--filesystem=home`（终端需访问用户文件）、
     `--share=network`（SSH/网络 profile）、`--socket=ssh-auth`（SSH agent）、
     `--talk-name=org.freedesktop.Flatpak`（本地 shell 经
     `flatpak-spawn --host` 在宿主运行）；如被要求可进一步拆分或放宽说明。
   - Skia 预编译 archive 固定了上游 URL + SHA-256；如 review 质疑预编译二进制，
     需改从源码构建 Skia 或提供来源/许可证说明。
4. 通过后用户安装：
   ```bash
   flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
   flatpak install flathub io.github.HeyTycho.Xtervo
   flatpak run io.github.HeyTycho.Xtervo
   ```
5. 后续发版更新 manifest 的 source commit、metainfo `<releases>` 与
   `cargo-sources.json`（如有变化），再按 Flathub 仓库流程更新。

## 已知限制 / 待验收项

- 真实桌面环境（GNOME/KDE Wayland、GPU/Skia/llvmpipe、fcitx5 IME、SSH agent、
  Vault、插件命令、Serial/Telnet）下的 Flatpak 行为未做完整验收；容器内只验证
  Xvfb + software renderer 首帧与宿主 shell。
- 终端内运行宿主命令依赖 `flatpak-spawn --host` 与 `org.freedesktop.Flatpak`
  权限；沙箱内直接访问 `/dev/ttyUSB*` 等串口设备未授权，Serial profile 在
  Flatpak 下受限；插件若依赖宿主二进制也可能找不到，需要在宿主 shell 中运行。
- 未接入 release workflow 自动构建/上传 `.flatpak`；`test_flatpak_build.sh` 是
  本地/CI 可调用的脚本。
- runtime 升级（`25.08`）或 `Cargo.lock`/`skia-bindings` 变化时，需要重新生成
  `cargo-sources.json` 并核对 Skia archive URL/SHA-256，再重跑本地构建。

## 维护 manifest / sources

- `cargo-sources.json`：修改 `Cargo.lock` 后运行
  `REGEN_SOURCES=1 ./scripts/test_flatpak_build.sh`；生成器 commit 与脚本 SHA-256
  写死在 `scripts/test_flatpak_build.sh` 顶部，脚本默认会重新生成并逐字节比对，
  不一致即失败。
- Skia archive：`skia-bindings` build 输出里的 `FROM:` URL 即对应当前 features；
  当前 pinned URL/SHA-256 见 manifest；升级 `skia-bindings`/Slint features 时同步
  更新 manifest 的 `file` source 与 `SKIA_BINARIES_URL`。
- 默认字体：运行时优先使用 freedesktop runtime 的
  `/usr/share/fonts/dejavu/...` 等路径（无 `font_family` 的 GUI smoke 已验证）。
- 构建产物、日志与本地 repo 都在 `target/flatpak-build/`（`build.log`、
  `install.log`、`run.log`、`host-shell-check.log`、`gui-smoke.log`、
  `metadata-validate.log` 等），不提交。
