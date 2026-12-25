# 打包、安装与升级

本文覆盖 W-05 的交付：可复现的 tar.gz / `.deb` / `xtervo-stripped`、安装/升级/
回滚/卸载、版本信息与配置迁移，以及明确列出的未完成项。本地发布/分发冒烟见
[`scripts/test_release_local.sh`](#本地发布验证状态2026-12-14)：覆盖 AppImage、
离线 `install-release.sh`、Docker 干净容器 tar/.deb 生命周期与 Flatpak 元数据校验；
Flatpak 本地 Docker 构建/运行冒烟另见 `scripts/test_flatpak_build.sh`（见
[`packaging/flatpak/README.md`](flatpak/README.md)）。Snap manifest 与本地静态校验
见 [`packaging/snap/README.md`](snap/README.md)；APT 仓库生成器只生成本地目录，
不发布/不托管（见下文 APT 仓库）。

## 产物

`scripts/package.sh` 一次生成：

| 产物 | 内容 |
|---|---|
| `dist/xtervo-stripped` | strip 后的发布二进制；`dist/xtervo` 是指向它的兼容软链 |
| `dist/xtervo-stripped.sha256` | 单文件 SHA-256 |
| `dist/SHA256SUMS` | 二进制 + tar.gz + .deb 的 SHA-256 |
| `dist/SHA256SUMS.asc` | **可选** GPG detached 签名（仅当设置 `XTERVO_SIGNING_KEY`） |
| `dist/xtervo-<version>-linux-<arch>.tar.gz` | `xtervo`、`install.sh`、`LICENSE`、`README.md`、`THIRD_PARTY_NOTICES.md`、`LICENSING.md`、`BUILD-INFO`、`share/applications/xtervo.desktop`、512/64 图标 |
| `dist/xtervo_<version>-1_<arch>.deb` | `/usr/bin/xtervo`、desktop、512/64 图标、`/usr/share/doc/xtervo/*`；含 `Depends`/`Installed-Size`，`dpkg-deb -x` 无需 root 即可解包 |

`target/release/xtervo` 仍是开发/性能分析二进制（`debug = 1`，保留符号），打包只
strip 复制出来的一份；`dist/`、`*.stripped` 已在 `.gitignore`。

`packaging/appimage/build-appimage.sh` 另外生成
`dist/xtervo-<version>-x86_64.AppImage`（不属于 `package.sh` 产物，也**不在**
`package.sh` 生成的 `SHA256SUMS` 中；见下文 AppImage）。

### 可复现

同 commit、同工具链、clean worktree 下重复执行 `package.sh`，`xtervo-stripped`、
tar.gz、`.deb` 和 `SHA256SUMS` 逐字节一致（`scripts/test_packaging.sh` 会实测）。
默认把 `HEAD` 的提交时间设为 `SOURCE_DATE_EPOCH`：

- 二进制里 `--version` 的 `built` 时间；
- tar/deb 内所有文件 mtime；
- gzip 时间戳与 ar/deb 时间戳（`dpkg-deb` 支持 `SOURCE_DATE_EPOCH`）。

可用 `SOURCE_DATE_EPOCH=<unix 秒>` 覆盖。默认拒绝 dirty worktree（产物里的
commit 会与内容不符）；临时开发包用 `ALLOW_DIRTY=1`，`--version` 会标 `(dirty)`。

### 用法

```bash
./scripts/package.sh                            # → dist/
XTERVO_DIST=/tmp/dist ./scripts/package.sh       # 自定义输出目录（相对仓库根）
./scripts/package.sh /tmp/dist                  # 同上，位置参数
SKIP_BUILD=1 ./scripts/package.sh               # 复用 target/release/xtervo
SKIP_DEB=1 ./scripts/package.sh                 # 只出 tar.gz/二进制
SKIP_TAR=1 ./scripts/package.sh                 # 只出 .deb/二进制
MAX_MB=70 ./scripts/package.sh                  # 二进制体积门禁（默认 70 MiB）
ALLOW_DIRTY=1 ./scripts/package.sh              # 未提交修改也打包（产物会标 dirty）
DEB_VERSION=0.1.0-2 ./scripts/package.sh        # 覆盖 .deb 版本
```

环境变量全表见脚本头部注释与 `-h`。

### 发布签名（可选）

`package.sh` 只在传入 `XTERVO_SIGNING_KEY` 时签名 `SHA256SUMS`，产出
`dist/SHA256SUMS.asc`；不传时行为与旧版完全一致（只出 SHA-256），产物字节不变。
私钥不进仓库。

```bash
# key 已在默认 keyring
XTERVO_SIGNING_KEY=<指纹/邮箱> ./scripts/package.sh
gpg --verify dist/SHA256SUMS.asc dist/SHA256SUMS

# 指定 GNUPGHOME / 口令保护 key（口令经 stdin，不进 argv）
XTERVO_SIGNING_KEY=<指纹> XTERVO_GPG_HOMEDIR=/path/to/gnupg \
XTERVO_GPG_PASSPHRASE='...' ./scripts/package.sh
```

release workflow 只在仓库 secret `XTERVO_GPG_PRIVATE_KEY` 存在时启用签名，
并只上传实际生成的 `.asc`；需要哪些 secret/权限、如何发布公钥、安装器如何
固定公钥与指纹验签，见 [`docs/RELEASING.md` §4.6](../docs/RELEASING.md#46-可选发布签名gpg-detached)。

`scripts/install-release.sh` 的新环境变量：

| 变量 | 行为 |
|---|---|
| `XTERVO_GPG_KEY_FILE` | 固定 ASCII-armored 公钥文件；设置后强制验签 |
| `XTERVO_GPG_KEY` | 固定公钥内容（内联 armored）；设置后强制验签 |
| `XTERVO_GPG_FINGERPRINT` | 可选，期望的 40 位签名指纹；不匹配拒绝安装 |

未配置公钥时仍走原来的 checksum-only 路径，并明确打印“不验证发布者身份”；
配置后缺 `.asc`、坏签名、指纹不符都会 fail closed。

### `.deb`

```bash
dpkg-deb -I dist/xtervo_0.1.0-1_amd64.deb        # 查看控制字段
dpkg-deb -x dist/xtervo_0.1.0-1_amd64.deb /tmp/root   # 无需 root 解包
sudo apt install ./dist/xtervo_0.1.0-1_amd64.deb      # 真机安装（需 sudo）
```

`Depends` 由 `dpkg-shlibdeps` 从 ELF 的 `NEEDED` 生成，再补 Slint/winit 运行时
dlopen 的 X11/XKB 库。`libgl1`、`fonts-dejavu-core` 放在 `Recommends`：没有 GPU
时程序会回退 `winit-software`，缺 GL 不影响基本使用。`DEB_DEPENDS` 可整体覆盖。

## 安装 / 升级 / 回滚 / 卸载

仓库内或 tar 解压后都使用同一个 `install.sh`：

```bash
./scripts/install.sh                            # ~/.local（仓库内按需构建 release）
PREFIX=/tmp/prefix ./scripts/install.sh          # 自定义 prefix
./install.sh --prefix /tmp/prefix                # tar 解压目录内
./scripts/install.sh --no-strip                  # 调试时保留符号
```

安装路径（`$PREFIX` 默认 `~/.local`）：

| 路径 | 用途 |
|---|---|
| `$PREFIX/bin/xtervo` | 当前二进制 |
| `$PREFIX/lib/xtervo/previous/xtervo` | **上一版二进制**（`--rollback` 的明确路径） |
| `$PREFIX/lib/xtervo/previous/BUILD-INFO` | 上一版版本/commit/构建时间 |
| `$PREFIX/lib/xtervo/versions/<version>-<commit>/xtervo` | 历史版本归档（同一版本只保留首次副本） |
| `$PREFIX/lib/xtervo/manifest` | 安装清单（卸载按此删除） |
| `$PREFIX/lib/xtervo/install.sh` | 生命周期脚本（从安装后的位置回滚/卸载） |
| `$PREFIX/share/applications/xtervo.desktop` | 桌面项（安装时 `Exec/TryExec` 改写为本 prefix 的绝对路径，用户级安装不依赖登录 PATH） |
| `$PREFIX/share/icons/hicolor/{512x512,64x64}/apps/xtervo.png` | 图标 |
| `$PREFIX/share/doc/xtervo/` | LICENSE/README/THIRD_PARTY_NOTICES/LICENSING/BUILD-INFO |

### 原子替换

新二进制先写到 `$PREFIX/bin/.xtervo.new.XXXXXX`（同一文件系统），strip、冒烟、
`--version` 探测都通过后才 `mv -f` 覆盖 `$PREFIX/bin/xtervo`。Linux 的 rename
不会破坏正在运行的旧进程：它继续持有旧 inode。e2e 会在旧进程运行时升级并检查
旧 pid 仍存活。桌面项/图标/文档也用同目录临时文件 + rename，不产生半截文件。

### 升级

```bash
# 用新 tar 包覆盖安装；旧二进制自动进入 previous/ 与 versions/
./xtervo-0.1.1-linux-x86_64/install.sh --prefix /tmp/prefix
```

安装器只替换程序文件，**不碰** `~/.config/xtervo`（或用 `XTERVO_CONFIG`/
`XTERVO_PROFILES` 指定的路径）。升级前后配置/Profile 校验和不变；迁移逻辑只在
程序启动读配置时发生，且迁移前会写 `.v<旧版本>.bak`：

- `config.toml` → `config.toml.v0.bak`（v0→v1）
- `profiles.toml` → `profiles.toml.v1.bak`（v1→v2）

### 回滚

```bash
$PREFIX/lib/xtervo/install.sh --rollback --prefix $PREFIX
```

回滚把 `previous/xtervo` 原子换回 `bin/xtervo`，同时把被替换的当前版存回
`previous/`，所以再执行一次 `--rollback` 可以切回去。配置/Profile/迁移备份
完全不动。没有上一版时以非 0 退出并打印缺失路径。

### 卸载

```bash
$PREFIX/lib/xtervo/install.sh --uninstall --prefix $PREFIX
# 或 tar 包内：./install.sh --uninstall --prefix $PREFIX
```

只删除 manifest 列出的程序文件与 `$PREFIX/lib/xtervo` 状态目录，随后
`rmdir --ignore-fail-on-non-empty` 清空目录；不递归删除用户可能放进 prefix 的
其它文件。`~/.config/xtervo` 的配置、Profile、主题与迁移备份全部保留。重复执行
幂等（退出码 0，打印“未发现已安装的 xtervo”）。

## 版本信息

```text
$ xtervo --version
xtervo 0.1.0
commit:  4ae1886e8c39
built:   2026-11-06T14:07:47Z
target:  x86_64-unknown-linux-gnu
```

- `commit` 来自构建时的 git HEAD（工作区有未提交修改时加 `(dirty)`）；
- `built` 优先取 `SOURCE_DATE_EPOCH`（发布包＝提交时间），本地构建取当前 UTC；
- `--version`/`-V` 在 logging、Slint 后端、窗口初始化之前返回，无 DISPLAY 也可用，
  不写配置/日志。

设置页与 `--help` 仍显示 `CARGO_PKG_VERSION`；`--version` 是打包/升级脚本判断
版本的唯一入口。

## 测试

```bash
# 默认构建 + 打包 + 全套安装/升级/回滚/卸载；临时目录结束即清理
./scripts/test_packaging.sh

# 复用 release 二进制、保留临时目录排查
SKIP_BUILD=1 KEEP_TEST=1 ./scripts/test_packaging.sh

# 跳过二次打包字节对比（快速迭代）
SKIP_REPRO=1 ./scripts/test_packaging.sh

# 发布签名/验签的离线测试（临时 key，不联网、不构建 Rust）
./scripts/test_release_signing.sh

# 本地发布/分发冒烟：AppImage + 离线 install-release + Docker 干净容器 + Flatpak 元数据
./scripts/test_release_local.sh
SKIP_CONTAINER=1 ./scripts/test_release_local.sh   # 无 Docker 时只跑本机/静态项

# Flatpak 本地构建/运行冒烟（Docker，不修改宿主系统；首次需网络下载镜像/SDK）
./scripts/test_flatpak_build.sh
SKIP_GUI=1 ./scripts/test_flatpak_build.sh         # 跳过 Xvfb GUI smoke
./scripts/build_flatpak_bundle.sh                  # 导出 dist/xtervo-<version>-x86_64.flatpak

# Snap manifest 静态校验（YAML/引用文件/现有 desktop/icon/metainfo；不发布）
./scripts/test_snap_manifest.sh

# APT 仓库生成器离线测试（fixture .deb + 临时 GPG key；不联网、不上传）
./scripts/test_apt_repo.sh
```

`test_packaging.sh` 覆盖（断言数随 Xvfb/shellcheck 等可选环境项变化，以运行输出为准）：

1. `package.sh` 产物存在、校验和自检；
2. 同 commit 二次打包，二进制/tar/deb/校验和逐字节一致；
3. tar 解压 + 干净 prefix 安装：bin/desktop/图标/文档/清单/生命周期脚本；
4. Xvfb :141 启动 smoke（`--exit-after-first`；找不到 Xvfb 时明确 SKIP）；
5. 配置 v0 / Profile v1 通过安装后的二进制迁移，旧值保留、`.bak` 存在；
6. 升级到伪造的 9.9.9 包：previous/、versions/ 生成；旧进程在 rename 后仍存活；
   配置/Profile 校验和不变；
7. 回滚到 0.1.0、再回滚到 9.9.9；每步配置/Profile/备份校验和不变；
8. `.deb` 用 `dpkg-deb -x` 解包，检查 Depends/desktop/图标/copyright，解包二进制
   `--version`/`--help`；
9. 卸载后程序文件与状态目录移除，配置/Profile/迁移备份保留；重复卸载幂等；
10. `bash -n`；有 `shellcheck` 时按 warning 级别检查（当前环境未安装，SKIP）。

发布签名/验签另有 `scripts/test_release_signing.sh`：临时 GNUPGHOME、一次性
key、`bash -n` 全部脚本，以及 `install-release.sh` 的好签名/坏签名/缺签名/
指纹不符/checksum-only 路径。CI job `packaging-signing` 会跑同一脚本。

`scripts/test_snap_manifest.sh` 离线校验 `packaging/snap/snapcraft.yaml`：PyYAML
结构、`name/base/confinement/grade/platforms/adopt-info`、app `xtervo` 与
`command: bin/xtervo`/`common-id`/`desktop`、`plugin: rust` 与 `rust-channel`
对齐 `Cargo.toml` 的 `rust-version`（1.92）、build/stage packages、引用的
desktop/icon/AppStream/Cargo/LICENSE 等文件存在且与现有 `packaging/flatpak` 元数据
交叉一致；`snapcraft` 缺失时明确 SKIP 真实构建（不伪造），不调用
`snap install/upload/publish`。

`scripts/test_apt_repo.sh` 离线测试 `scripts/build_apt_repo.sh`：用 `dpkg-deb`
构造两个小 fixture `.deb`，校验 `pool/`、`Packages[.gz]` 字段/哈希、
`Release` 的 MD5Sum/SHA1/SHA256/SHA512 与大小、`gzip -n` 确定性及固定
`SOURCE_DATE_EPOCH` 下二次生成逐字节一致；覆盖空目录/伪造 .deb/空文件/错架构/
重复坐标/危险 `--out` 拒绝，以及 `gpg` 可用时用临时 key 的 Release.gpg/InRelease
验签、指纹固定、错误指纹/不存在 key fail-closed 和口令（stdin）路径。

`scripts/test_release_local.sh` 是本地可复现的发布/分发冒烟（不发布、不联网下载
release 产物、不需要账号或私钥）：

- 校验 `dist/` 二进制/tar.gz/.deb/`SHA256SUMS`、tar 内容、`.deb` 字段与 `Depends`，
  并检查 `dist/`、`target/`、AppImage、`.deb`、`.tar.gz` 没有被 git 跟踪；
- AppImage：固定 `appimagetool` 1.9.1（SHA-256
  `ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0`）和
  type2 runtime 20251108（SHA-256
  `2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d`），按
  tarball 的 `SOURCE_DATE_EPOCH` 固定 AppDir mtime；二次构建逐字节比较，并解包
  核对 AppRun/desktop/图标/文档和内嵌二进制；
- `install-release.sh` 离线端到端：用 fake curl 把 GitHub release URL 映射到本地
  release 目录，真实当前 tar 包安装 → 升级到 9.9.9 测试夹具 → `--rollback` →
  二次回滚 → `--uninstall`（纯系统 PATH、无 fake curl）→ 第二个 prefix
  （`XTERVO_PREFIX` 环境变量与 `--prefix`）→ 篡改 `SHA256SUMS` 拒绝安装；全程
  配置校验和不变；
- Docker 干净容器（`packaging/docker/Dockerfile.packaging-smoke`，Ubuntu 22.04，
  `docker run --network none`）：`.deb` `dpkg -i` 安装 → 升级 9.9.9 fixture →
  `dpkg --force-downgrade -i` 回滚 → `dpkg -r` 卸载；tar 默认 `~/.local` 安装 →
  Xvfb 首帧退出 GUI smoke → 升级 → 回滚 → 卸载 + 自定义 prefix；容器内
  `install-release.sh` 离线生命周期；AppImage `--appimage-extract-and-run`（无
  FUSE）+ Xvfb GUI smoke；
- Flatpak：YAML/`cargo-sources.json`/Skia source 交叉校验、`desktop-file-validate`、
  `appstreamcli validate --no-net`；本机缺 `flatpak-builder`/SDK/rust extension 时只
  明确打印 SKIP 与缺失项，**不伪造构建**（真实构建由 `test_flatpak_build.sh` 在
  Docker 容器里执行，见 `packaging/flatpak/README.md`）。

9.9.9 只是只响应 `--version`/`--help` 的测试 wrapper，不是发布产物。容器镜像在
首次运行（或 `REBUILD_SMOKE_IMAGE=1`）时 `docker build` 通过 apt 装运行库与 Xvfb；
之后测试运行本身完全离线。`KEEP_TEST=1` 保留临时目录与容器日志。

## 自动更新 CLI 与本地崩溃报告

- **自动更新（显式 CLI，无 UI 静默更新）**：`xtervo --check-update` 只检查最新
  release（GitHub API，可用 `XTERVO_UPDATE_API_URL` / `XTERVO_RELEASE_BASE_URL`
  覆盖用于离线测试）；`xtervo --update`（或 `--check-update --install`）下载
  tar.gz + `SHA256SUMS`，配置固定公钥（`XTERVO_GPG_KEY_FILE`/`XTERVO_GPG_KEY` +
  可选 `XTERVO_GPG_FINGERPRINT`）时用 `gpgv` 强制验签，始终校验 SHA-256，解压到
  私有临时目录后只执行包内 `install.sh --prefix`（默认 `$XTERVO_PREFIX` 或
  `~/.local`），保留安装器上一版/`--rollback`；无 sudo/后台服务/账号发布。
  版本相等或远端更旧时不更新；网络/验签/校验和失败非零退出。
  离线回归：`./scripts/test_update_local.sh`（不联网，详见 `docs/RELEASING.md` §4.7）。
- **本地崩溃报告（不上传）**：panic 时除日志外，在 `~/.local/state/xtervo/crash/`
  （或 `XTERVO_LOG_DIR` 兄弟目录/`XTERVO_CRASH_DIR`）写脱敏 `crash-*.txt`
  （版本/commit/时间/OS/backtrace/最近日志；0600、≤128 KiB、保留 5 份）；
  下次启动日志提示 `[crash] <path>`，`--diagnose` 与 `xtervo diag crash` 可查看。
  不联网、不自动上传，也没有“发送报告”按钮。详见 `docs/LOGGING.md`。

## 未完成 / 明确不做

以下能力**没有**实现，也没有对应的假按钮或占位 UI：

- **崩溃上传 / 自动发送**：没有上传或发送按钮；本地脱敏报告见上，panic 仍写
  stderr 与日志（`XTERVO_LOG_DIR`，默认 `~/.local/state/xtervo/logs`）。
- **静默自动更新 / 更新 UI**：仅提供显式 CLI（`--check-update`/`--update`），
  不后台检查、不静默替换；`.deb` 升级仍走 apt/手动安装，回滚走 `--rollback`。
- **Flatpak / Snap**：Flatpak manifest、`cargo-sources.json`（pinned generator
  生成并已提交）、AppStream metainfo 已就绪；2026-12-23 在 Docker Fedora 41
  容器完成本地 `flatpak-builder --repo=...` 构建、宿主 shell
  （`flatpak-spawn --host`）验证、从 repo 安装、`flatpak run --command=xtervo
  ... --version` 与默认字体的 Xvfb GUI smoke，并可用
  `scripts/build_flatpak_bundle.sh` 导出 `.flatpak` bundle。仍**未发布到
  Flathub**、未接 release CI/自托管 `.flatpakrepo`，真实桌面/GPU/IME/Serial
  等待验收。Snap manifest（`packaging/snap/snapcraft.yaml`，core24/classic/amd64）
  与本地静态校验已就绪，但**未用 snapcraft 实际构建、未上传/发布 Snap Store**
  （需维护者账号与 classic confinement 审核，见下）。AppImage 构建脚本已固定
  工具/runtime 并在干净容器验证，但尚未上传 release（见下）。
- **AUR / Homebrew**：仓库内已带 `PKGBUILD`/formula，但**尚未发布**到 AUR 或
  Homebrew tap（需要维护者账号；发布前不要对外宣称可安装）。
- **发布签名 / 仓库元数据**：GPG detached 签名（`SHA256SUMS.asc`）和
  `install-release.sh` 固定公钥验签**已实现但默认未启用**——需要有真实的
  release signing key 并配置 GitHub secret/发布公钥，见 `docs/RELEASING.md`
  §4.6。`.deb` 本身未用 GPG 签名；`scripts/build_apt_repo.sh` 可在本地生成
  `pool/`、`Packages[.gz]`、`Release` 及可选 `Release.gpg`/`InRelease`（临时 key
  已离线验证），但**未用真实 key 签署、未托管/上传到任何公开 APT 仓库**；未启用
  或未验证签名时 SHA-256 只能校验完整性，不能证明来源。
- **自包含运行时**：发布二进制仍动态链接系统库（fontconfig/freetype/X11/XKB），
  不能直接拷到缺少这些库的机器；`Depends` 只覆盖 Debian/Ubuntu 系包名。
- **跨架构**：默认按本机 `rustc` host 生成（当前 x86_64）；交叉编译需自行设置
  `STRIP`/`SKIP_SMOKE=1`，`.deb` 架构名映射只覆盖 x86_64/aarch64 加本机
  `dpkg --print-architecture` 回退。
- **`.deb` 不含 install.sh/previous**：`.deb` 只装程序文件，升级/卸载交给
  `apt`/`dpkg`；需要“保留上一版 + `--rollback`”时用 tar 包里的 `install.sh`。

## 兼容性注意

- `install.sh` 现在会解析 `--prefix` / `--no-strip` / `--rollback` / `--uninstall` /
  `-h`；未知参数退出码 2（旧版会静默忽略）。
- 发布包内 `install.sh` 已 strip，重复安装不会再次 strip，保证与 `.sha256` 一致；
  仓库内安装默认 strip 复制出的副本，开发二进制不变。
- 旧版安装（只有 `bin/xtervo`、没有 manifest）可被升级/卸载：升级会把它归档到
  `previous/`，卸载会按已知路径删除。
- 运行中的二进制可安全覆盖；但如果正在运行的是**更老、不支持 `--version`** 的
  版本，安装器不会去执行它探测版本（避免拉起 UI），该版在 `versions/` 里以
  `unknown` 标记。

## 其它分发渠道

`scripts/package.sh` 之外，仓库还带 Flatpak、AppImage、AUR、Homebrew、Snap、APT
仓库生成器六条分发/仓库通道。Flatpak 本地 Docker 构建/运行已验证并可产出
`.flatpak` bundle；AppImage 本地固定工具构建已验证；AUR/Homebrew 交付可发布文件；
Snap 交付 manifest 与静态校验；APT 交付本地仓库生成器。**所有公开上架/上传/真实
签名仍由维护者完成，当前均未发布。**

### 一键安装（curl | sh）

```bash
curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh | sh
# 指定版本/前缀
curl -fsSL .../install-release.sh | sh -s -- --version 0.6.1 --prefix ~/.local
# 固定公钥验签（env 必须传给管道右侧的 sh，而不是 curl）
curl -fsSL .../install-release.sh |
  env XTERVO_GPG_KEY_FILE=/path/release-signing-key.asc \
      XTERVO_GPG_FINGERPRINT=<40位指纹> sh
# 卸载（不联网）
curl -fsSL .../install-release.sh | sh -s -- --uninstall
```

脚本只下载 release tarball + `SHA256SUMS`，**校验 sha256 后**才执行包内 `install.sh`；
不执行 API 响应或其它网络内容。GitHub API 限流时回退到 `releases/latest` 的 302 跳转。
默认只校验 SHA-256（不验证来源）；设置 `XTERVO_GPG_KEY_FILE` / `XTERVO_GPG_KEY`
后强制验签 `SHA256SUMS.asc`，缺签名/坏签名/指纹不符都会拒绝安装。
（2026-12-04 实测：`ebd589ea…` 校验通过、安装到临时 prefix、`--version` 正常、
`--uninstall` 只删程序文件；当时的实测是 checksum-only。2026-12-14
`scripts/test_release_local.sh` 用本地 release 目录 + fake curl 离线验证了
安装/升级/回滚/二次回滚/卸载/第二 prefix/坏校验和拒绝；未联网重测真实 GitHub
下载。）

### AppImage

```bash
./packaging/appimage/build-appimage.sh          # → dist/xtervo-<ver>-x86_64.AppImage
APPIMAGETOOL=/path/to/appimagetool ./packaging/appimage/build-appimage.sh
```

从发布 tarball 组装 AppDir（`usr/bin/xtervo`、图标、desktop、`usr/share/xtervo`），
无 FUSE 时用 `APPIMAGE_EXTRACT_AND_RUN=1`。工具链已固定并校验 SHA-256：

- `appimagetool` 1.9.1，SHA-256 `ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0`；
- type2 runtime `20251108`，SHA-256 `2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d`；
- 默认缓存到 `target/appimage-cache/`（首次需网络下载，之后离线）；可用
  `APPIMAGETOOL=/path`、`APPIMAGE_RUNTIME_FILE=/path` 显式指定本地可信文件；
  自定义 URL 必须同时提供对应的 `*_SHA256`。

AppDir 内文件 mtime 固定为 tarball `BUILD-INFO` 的 `SOURCE_DATE_EPOCH`，同
tarball + 同工具/runtime 下重复构建逐字节一致（2026-12-14 实测；Ubuntu 22.04
干净容器 `--network none` 下无 FUSE `--version`/解包/Xvfb GUI smoke 通过）。
appimagetool 仍会打印缺少 AppImage 内 `usr/share/metainfo/xtervo.appdata.xml`
的非致命警告：AppImage 的 desktop id 是 `xtervo`，与 Flatpak 的
`io.github.HeyTycho.Xtervo` 尚未统一，当前没有放入 id 不匹配的 metainfo。
**release 尚未上传 AppImage**，它也不在 `package.sh` 生成的 `SHA256SUMS` /
可选签名里。仍缺的外部步骤（未执行、需要 tag/Release 写权限）：

1. 把 AppImage 构建加到 release workflow 的 `SHA256SUMS` 生成/签名之前，或单独
   生成并上传 `xtervo-<ver>-x86_64.AppImage.sha256`；
2. 把 `.AppImage` 与对应校验和上传到 GitHub Release（需要维护者 tag push /
   Actions `contents: write`；当前本分支不 push、不发布）；
3. 若要去掉 appimagetool 的 metainfo 警告，先统一 desktop id（`xtervo` 与
   `io.github.HeyTycho.Xtervo`）并放入匹配 id 的 metainfo；现有 AppImage desktop
   与通用 `packaging/xtervo.desktop` 的差异是未写 `TryExec`，`Exec`/`Icon` 等已由
   `desktop-file-validate` 校验；本分支未改 AppImage 代码/未上传。

### AUR（`xtervo-bin`，未发布）

`packaging/aur/{PKGBUILD,.SRCINFO}` 安装官方 release tarball（`options=('!strip' '!debug')`
保证 ELF 与发布包逐字节一致；当前固定的是已发布 0.6.1 的 URL 与 SHA-256）。
以下外部步骤尚未执行（需要 AUR 账号、Arch/makepkg 环境）：

1. 新版本发布后，从该 release 的 `SHA256SUMS` 取
   `xtervo-<version>-linux-x86_64.tar.gz` 的 sha256（不要猜），更新 `PKGBUILD`
   的 `pkgver` 与 `sha256sums`，把 `Maintainer` 换成真实 AUR 身份；
2. 在 Arch 上 `makepkg --printsrcinfo > .SRCINFO` 重新生成 `.SRCINFO`，并跑
   `namcap PKGBUILD`、`makepkg -si` 验证；
3. 配置 AUR 账号 SSH key 后 `git clone ssh://aur@aur.archlinux.org/xtervo-bin.git`
   并 push `PKGBUILD` + `.SRCINFO`（发布前在 AUR 确认名称可用；未在 Arch 上构建）。

### Homebrew（未发布 tap）

`packaging/homebrew/xtervo.rb` 是 Linux-only formula（release 是 ELF；当前固定
0.6.1）。以下外部步骤尚未执行（需要 GitHub 账号与 Linux Homebrew 环境）：

1. 新版本发布后，用该 release 的 `SHA256SUMS` 更新 formula 的 `url`/`version`/
   `sha256`（不要猜校验和）；
2. 创建 `HeyTycho/homebrew-xtervo` tap 仓库，按 Homebrew 约定把 formula 放到
   `Formula/xtervo.rb`；
3. 在 Linux Homebrew 上运行 `brew audit --strict --online xtervo` 与
   `brew test xtervo`；
4. push 到 tap 后用户才能 `brew tap HeyTycho/xtervo && brew install xtervo`。

### Flatpak（本地 Docker 构建/宿主 shell/GUI smoke 已验证，可产出 `.flatpak`，未发布 Flathub）

`packaging/flatpak/io.github.HeyTycho.Xtervo.yaml` 声明了 app id
`io.github.HeyTycho.Xtervo`、`org.freedesktop.Platform 25.08`、命令 `xtervo`；
`packaging/flatpak/cargo-sources.json` 已提交（由 pinned
`flatpak-cargo-generator.py` 从 `Cargo.lock` 生成，`--offline` cargo）；Skia 预编译
archive 固定 URL/SHA-256 并通过 `SKIA_BINARIES_URL=file://...` 供离线构建。
2026-12-23 用 `scripts/test_flatpak_build.sh` 在 Docker Fedora 41 容器验证：
安装 `org.freedesktop.Platform/Sdk/rust-stable 25.08`，`flatpak-builder --repo=...`
完成完整 release 构建，从本地 repo 安装后 `flatpak run --user --command=xtervo
... --version` 输出 `xtervo 0.7.3`、`--help` 正常，desktop/AppStream 校验通过；
本地 pane 默认经 `flatpak-spawn --host` 在宿主运行（`/.flatpak-info` 不存在），
`XTERVO_FLATPAK_SANDBOX_SHELL=1` 回退沙箱 shell；Xvfb 默认字体 GUI smoke 通过
（winit-software，无 GPU 验证）。Flatpak 内 Wayland `xdg_app_id` 读取
`FLATPAK_ID`，普通安装保持 `xtervo`。`scripts/build_flatpak_bundle.sh` 可导出
`dist/xtervo-0.7.3-x86_64.flatpak`；仍**未提交 Flathub**、未接入 release CI，
真实桌面 Wayland/GPU/IME/SSH/Vault/Serial 验收未做。发布步骤（bundle / 自托管
repo / Flathub）与精确证据见 [`packaging/flatpak/README.md`](flatpak/README.md)。

### Snap（manifest/静态校验已就绪，未构建、未发布）

`packaging/snap/snapcraft.yaml` 声明 `name/app: xtervo`（`snap run xtervo`，
`command: bin/xtervo`）、`base/build-base: core24`、`confinement: classic`、
`platforms: amd64`、`adopt-info: xtervo`（版本从 `Cargo.toml` 读取）、
`plugin: rust` + `rust-channel: "1.92"`（与 `Cargo.toml` 的 `rust-version` 同步）。
desktop/AppStream/图标复用现有打包：`packaging/flatpak/io.github.HeyTycho.Xtervo.desktop`、
`packaging/flatpak/io.github.HeyTycho.Xtervo.metainfo.xml`、`assets/icon.png`
（512）与 `assets/icon-small.png`（64），通过 app 的 `common-id`/`desktop` 与
`usr/share/metainfo`、hicolor 图标集成。runtime 库通过 `stage-packages` 提供
（fontconfig/freetype、X11/XKB/XCB、Wayland、libGL/libEGL、libudev、DejaVu 字体），
GPU 驱动来自宿主，无 OpenGL 时软件回退；插件/宿主 shell/Serial/SSH 依赖 classic
confinement（终端需要启动宿主真实 shell、访问 dotfile 与设备）。

本地静态校验（离线、无 sudo、不发布）：

```bash
./scripts/test_snap_manifest.sh
```

构建/本地安装步骤（**需要 snapcraft/网络/root，当前环境未安装 snapcraft，未实际
构建或发布**；详见 [`packaging/snap/README.md`](snap/README.md)）：

```bash
# Snapcraft 只识别项目根目录 snap/snapcraft.yaml；helper 在 target/snap-build/
# 临时组装项目（不修改受跟踪文件），再调用 snapcraft pack（不 login/upload）
./packaging/snap/build-snap.sh -- --destructive-mode   # 或按环境用 LXD backend
# 产出 dist/xtervo_<version>_amd64.snap

# 真实本地安装/卸载需要 sudo（测试不执行）：
sudo snap install --dangerous --classic ./dist/xtervo_<version>_amd64.snap
snap run xtervo --version
sudo snap remove xtervo
```

仍需外部步骤：在维护者环境真实执行 `snapcraft pack` 并验收；`snapcraft login`；
确认 Store 名称 `xtervo`；因 classic confinement 提交 Store 审核/批准；
`snapcraft upload --release=stable ...` 发布与填写 Store 页面；如需 CI 上传需配置
维护者 `SNAPCRAFT_STORE_CREDENTIALS` secret（当前未接 release workflow）。在完成
这些外部步骤前**不要对外宣称 Snap 可安装/已发布**。

### APT 仓库（本地生成/签名已验证，未托管/未发布）

`scripts/build_apt_repo.sh` 从已构建 `.deb` 目录生成 Debian APT 仓库（默认输入
`dist/`，默认输出 `dist/apt-repo/`）：

```bash
./scripts/build_apt_repo.sh                              # dist/ → dist/apt-repo/
./scripts/build_apt_repo.sh dist --out /tmp/xtervo-apt   # 自定义输出
SOURCE_DATE_EPOCH=1700000000 ./scripts/build_apt_repo.sh # 固定 Release Date/可复现

# 可选签名（key 已在 keyring；或指定 GNUPGHOME）：
XTERVO_APT_GPG_KEY=<指纹/邮箱> ./scripts/build_apt_repo.sh
XTERVO_APT_GPG_KEY=<指纹> XTERVO_APT_GPG_FINGERPRINT=<40位指纹> \
  XTERVO_GPG_HOMEDIR=/path/to/gnupg ./scripts/build_apt_repo.sh
# 口令保护 key：XTERVO_GPG_PASSPHRASE 经 stdin 传入，不进 argv
```

产物：

```text
<out>/pool/main/x/xtervo/xtervo_<version>-1_amd64.deb
<out>/dists/stable/main/binary-amd64/Packages
<out>/dists/stable/main/binary-amd64/Packages.gz
<out>/dists/stable/Release             # MD5Sum/SHA1/SHA256/SHA512 + 大小
<out>/dists/stable/Release.gpg         # 设置 key/fingerprint 时
<out>/dists/stable/InRelease           # 设置 key/fingerprint 时
```

`Packages` 由 `apt-ftparchive packages pool` 生成，`Release` 由
`apt-ftparchive release` 生成（`Date` 取 `SOURCE_DATE_EPOCH`，默认 git HEAD 提交
时间；`Packages.gz` 用 `gzip -n`，同输入重复生成逐字节一致）。脚本拒绝空目录/
没有 `.deb`/伪造或空 `.deb`/架构不匹配/重复 Package+Version+Architecture/危险
`--out`（`/`、仓库根/祖先、输入目录/祖先）；输入目录中的非 `.deb` 文件（如
`dist/` 里的 tar.gz、二进制、`SHA256SUMS`）忽略。GPG 签名后立即自检；设置
`XTERVO_APT_GPG_FINGERPRINT` 时还校验 `VALIDSIG` 签名指纹必须匹配，不匹配或 key
不存在都会非 0 退出且不替换输出目录。脚本**不联网、不上传、不发布**。

本地测试：

```bash
./scripts/test_apt_repo.sh
```

**仍需维护者的外部步骤（本分支不执行）**：

1. 生成/确定真实 APT 仓库签名 key（建议独立于发布校验 key 或复用同一受保护
   key），把私钥放维护者 keyring / CI secret，绝不提交仓库；把公钥（ASCII-armored，
   如 `packaging/keys/apt-repo-signing-key.asc`）与 40 位指纹公布到文档/release notes；
2. 从干净 tag 的 `scripts/package.sh` 产物生成仓库并用真实 key 签名，按
   `gpg --verify dists/stable/Release.gpg dists/stable/Release` 与
   `gpg --verify dists/stable/InRelease` 校验收到的文件；
3. 准备 HTTPS 静态托管（GitHub Pages/对象存储/服务器）并上传 `apt-repo` 整个目录；
   更新时先上传 `pool/` 新 `.deb`，再替换 `Packages`/`Packages.gz`/`Release`/
   `Release.gpg`/`InRelease`（避免索引指向尚不存在的 pool 文件）；
4. 在用户文档中给出固定公钥与源配置（示例，主机名/路径由维护者确定）：
   ```bash
   sudo install -d /etc/apt/keyrings
   sudo cp apt-repo-signing-key.asc /etc/apt/keyrings/xtervo-archive-keyring.asc
   echo "deb [signed-by=/etc/apt/keyrings/xtervo-archive-keyring.asc] https://<host>/apt stable main" \
     | sudo tee /etc/apt/sources.list.d/xtervo.list
   sudo apt update && sudo apt install xtervo
   ```
5. 如需 CI 自动构建/上传，需在 release workflow 配置签名 secret 与上传凭据
   （当前未实现、未接 CI）；并在真实 Debian/Ubuntu 上验证 `apt update/install`。
   仓库当前不包含上传脚本/网络发布代码。

## 本地发布验证状态（2026-12-14）

**已验证（本机 Ubuntu 22.04；Docker `ubuntu:22.04` + `--network none`；不发布、
不用真实 GPG 密钥）**：

```bash
./scripts/test_packaging.sh                 # 宿主 tar/deb 生命周期 + 可复现性
./scripts/test_release_signing.sh           # 临时 key 签名/验签/失败路径（离线）
./scripts/test_release_local.sh             # 产物 + AppImage + 离线 install-release + 容器 + Flatpak 元数据
./scripts/test_flatpak_build.sh             # Flatpak 本地 Docker 构建/安装/宿主 shell/GUI smoke
./scripts/build_flatpak_bundle.sh           # 导出 dist/xtervo-<version>-x86_64.flatpak
./scripts/test_snap_manifest.sh             # Snap manifest 静态校验（不构建/不发布）
./scripts/test_apt_repo.sh                  # APT 仓库生成器离线测试（fixture + 临时 GPG key）
```

2026-12-14 实测：`test_release_local.sh` 默认 85 项通过、0 失败（`SKIP_PACKAGE=1`
为 84 项）；`test_packaging.sh` 74 项通过、0 失败；`test_release_signing.sh` 34 项
通过、0 失败。若宿主环境的 `/run/user/$UID` 只读（沙箱），跑 `test_packaging.sh`
时需给 GUI smoke 指定可写的 `XTERVO_INSTANCE_DIR` 与 `XDG_RUNTIME_DIR`（短路径）。

- `package.sh` 生成 `xtervo-stripped`、tar.gz、`.deb`、`SHA256SUMS`；tar/deb
  可复现；`.deb` 的 `Depends` 与解包内容检查通过；
- AppImage 固定工具/runtime 后可复现（二次构建逐字节一致），Ubuntu 22.04 干净
  容器离线运行（`--version`/`--help`/无 FUSE 解包/Xvfb 首帧退出 GUI smoke）；
- tar.gz 与 `.deb` 在干净容器里完成安装 → 升级（9.9.9 fixture）→ 回滚/降级 →
  卸载，配置保持；tar 默认 `~/.local` 与自定义 prefix 均验证；
- `install-release.sh` 离线（fake curl + 本地 release 目录）完成安装 → 升级 →
  回滚 → 二次回滚 → 卸载、第二 prefix、坏校验和拒绝安装；
- `scripts/test_update_local.sh` 离线验证 `--check-update`/`--update`：本地假
  release（真实 `install.sh` 与最小包）安装/升级/回滚、checksum-only、GPG 好/
  缺/坏签名/指纹不符、坏 API/asset/checksum、版本相等不更新、无状态副作用与
  本地崩溃报告 `[crash]`/`diag crash`；
- Flatpak manifest/desktop/AppStream metainfo/`cargo-sources.json` 静态校验通过；
- Flatpak 本地 Docker 构建/运行：`test_flatpak_build.sh` 在 Fedora 41 容器
  （Flatpak 1.16.1 + flatpak-builder 1.4.4）安装 25.08 runtime/SDK/rust-stable，
  `flatpak-builder --repo=...` 完整编译，本地 repo 安装后
  `flatpak run --user --command=xtervo ... --version` → `xtervo 0.7.3`，`--help`、
  `/app` 安装树、desktop/AppStream 校验通过；宿主 shell 默认经
  `flatpak-spawn --host` 在宿主运行、`XTERVO_FLATPAK_SANDBOX_SHELL=1` 回退沙箱
  shell；Xvfb 首帧 GUI smoke 在不配置 `font_family` 的默认字体下通过
  （winit-software，无 GPU 验证）；`cargo-sources.json` 与 pinned generator 生成
  结果逐字节一致；`build_flatpak_bundle.sh` 导出 `.flatpak` bundle；
- 无构建产物被 git 跟踪（`dist/`、`target/`、AppImage、`.deb`、`.tar.gz`）；
- 2026-12-25 新增离线验证（本分支，本机 Ubuntu 24.04；不联网/sudo/发布）：
  `test_snap_manifest.sh` 10 项通过、0 失败（`desktop-file-validate`/`xmllint`/
  `appstreamcli` 可用；`snapcraft` 缺失明确 SKIP，不伪造构建）；`test_apt_repo.sh`
  42 项通过、0 失败（`gpg` 可用；fixture `.deb`、`Packages`/`Release` 校验和/大小/
  确定性、异常输入拒绝、临时 key 的 `Release.gpg`/`InRelease` 验签与口令路径）；
  `bash -n` 覆盖新增脚本。

**未验证 / 阻塞（需要维护者账号、真实密钥、公开发布或额外工具）**：

- 真实 GitHub Release 上传/下载链路与 AppImage 上传（本次未推送、未 tag、未发
  release）；AppImage 尚未进入 `SHA256SUMS`/签名/release workflow；
- 真实发布签名 key、`XTERVO_GPG_PRIVATE_KEY` secret、公布公钥/指纹，以及
  release workflow 的签名实际运行（临时 key 已验证安装器验签逻辑）；
- AUR/Homebrew 实际发布（需要账号，未在 Arch/macOS 上构建）；
- Snap 真实 `snapcraft pack` 构建、本地 `snap install --classic` 验收与 Snap Store
  上架（需要 snapcraft/LXD/网络、维护者账号与 classic confinement 审核）；
- APT 仓库真实签名 key、HTTPS 托管上传、CI 集成与真机 `apt update/install` 验收
  （需要维护者密钥/基础设施；本分支只生成并验证本地目录）；
- Flatpak Flathub 发布/CI/`.flatpakrepo` 与真实桌面环境验收：本地构建/运行、
  宿主 shell、`FLATPAK_ID` app_id 与默认字体 GUI smoke 已通过；Flathub 提交
  （需要维护者账号/review）、release CI 自动构建，以及 Wayland/GPU/IME/SSH/
  Vault/Serial 在真实 Flatpak 桌面下的验证尚未完成；
- 崩溃上传仍未实现（仅本地脱敏报告）；自动更新 CLI 本地离线验证通过，但真实
  GitHub Release 下载/维护者签名 key 的在线验收仍需发布后补测；Snap 与 APT 仓库
  已有本地 manifest/生成脚本与离线测试，未真实构建/未签名托管/未发布。
