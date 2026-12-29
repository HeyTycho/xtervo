# xtervo 版本与发布管理

> 状态：v1（2026-11-09）
> 适用：`Cargo.toml`、`scripts/package.sh`、`dist/`、Git tag、CHANGELOG。

## 0. 一句话

**一个版本 = 一个 SemVer 号 + 一个不可变的 annotated tag + 一组可复现产物。**

不要用日期 tag、不要移动 tag、不要对同一版本重复发布不同二进制。

---

## 1. 版本号来源

唯一来源：

```toml
# Cargo.toml
[workspace.package]
version = "0.6.0"
```

派生位置：

| 位置 | 来源/行为 |
|---|---|
| `xtervo --version` | 编译期 `CARGO_PKG_VERSION` |
| tar.gz 文件名 | `xtervo-<version>-linux-<arch>.tar.gz` |
| .deb 版本 | `<version>-1`，可用 `DEB_VERSION` 覆盖 |
| BUILD-INFO / SHA256 | `scripts/package.sh` 自动生成 |
| commit / built | build.rs 写入 `--version`，dirty 时标 `(dirty)` |

发版前必须同时更新：

```text
Cargo.toml       workspace.package.version
Cargo.lock       随 cargo build/update 自动更新
CHANGELOG.md     对应版本条目
docs/RETEST_CHECKLIST.md  版本/commit/哈希
```

---

## 2. SemVer 规则（0.x 阶段）

xtervo 在 1.0 前采用“0.x 也要可预期”的规则：

| 变更 | 版本 |
|---|---|
| Bugfix、安全修复、文档/打包修复，无行为变化 | `PATCH` `0.1.1` |
| 新功能、明显行为变化、配置/CLI/菜单语义变化 | `MINOR` `0.6.0` |
| 稳定公共接口破坏（1.0 后） | `MAJOR` `1.0.0` |

0.x 约定：

- 新功能用 `MINOR`，不要塞进 `PATCH`。
- 破坏性变更在 `MINOR` 里也必须在 CHANGELOG 标 **Breaking**。
- 只有真正的 bugfix 才发 `PATCH`；不要为了“重新打包”升 PATCH。
- 同一版本不允许“修一下再发一次”；必须升版本。

预发布：

```text
v0.6.0-rc.1
v0.6.0-beta.2
```

- 预发布也占版本号，不能与正式版共用 tag。
- 排序按 SemVer；不要用 `+build` 承担排序语义。
- 构建 metadata `+gitsha` 可以出现在 `--version`，不要放进 tag。

插件 ABI 与应用版本分开管理；插件 manifest 的 `host_abi` 不跟随每次 app PATCH 跳变。

---

## 3. Tag 规范

### 3.1 格式

```text
vMAJOR.MINOR.PATCH
vMAJOR.MINOR.PATCH-rc.N
vMAJOR.MINOR.PATCH-beta.N
```

示例：

```text
v0.5.0
v0.6.0
v0.6.1
v0.7.0-rc.1
```

### 3.2 规则

- 必须是 **annotated tag**：

```bash
git tag -a v0.6.0 -m "xtervo 0.6.0"
```

- tag 必须指向**实际构建产物的 commit**（release commit）；release workflow
  在打包前校验 `v<Cargo.toml version> == tag` 且 `tag commit == GITHUB_SHA`，
  并在同 SHA 上跑 `cargo test --locked -p xtervo-app --bin xtervo`。任一项
  失败都不会上传产物。
- tag 一旦推送，**不可移动、不可覆盖、不可删除后重打**。
- 一个版本只对应一个 tag；hotfix 升 PATCH 重新打 tag。
- 不再新增 `final-YYYY-MM-DD`、`stable-*`、`release-*` 这类日期/阶段 tag。
- 历史 tag 保留但视为 legacy，不作为当前发布依据。
- tag 推送：

```bash
git push origin v0.6.0
```

- 可选签名：

```bash
git tag -s v0.6.0 -m "xtervo 0.6.0"
```

### 3.3 当前状态

```text
当前版本：0.8.0 发布线
预发布 tag：v0.6.0-dev.N（历史）
正式 tag：v0.8.0（发布 commit 以 BUILD-INFO 为准；v0.7.3 为上一正式版；v0.7.2/v0.7.1/v0.7.0 历史见 CHANGELOG）
历史 tag：v0.7.2 / v0.7.1 / v0.7.0 / v0.5.0 / v0.3.1 / v0.1.0 / final-2026-11-09 / stable-*-2026-11-06（legacy，不再使用）
下一个功能版本：0.9.0（按需）
```

---

## 4. 发布流程

### 4.1 冻结

1. 确认要发布的范围；feature 分支全部合入 `master`。
2. 跑完整门禁：

```bash
# 完整门禁说明/原则/嵌套关系见 docs/TEST_GATES.md
export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json
export WGPU_BACKEND=vulkan SLINT_SCALE_FACTOR=1 SLINT_WGPU_CPU=1
export XTERVO_TEST_STRICT_FONTS=1 XTERVO_TEST_STRICT_GPU=1
cargo test --workspace --locked -- --test-threads=1
cargo build --locked -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey
DISPLAY_NUM=:77 ./scripts/e2e_gpu_native.sh
E2E_DISPLAY=:290 ./scripts/e2e_tab_tearoff.sh
E2E_DISPLAY=:153 ./scripts/e2e_multi_window_gpu.sh
./scripts/e2e_compositor_alpha.sh   # headless sway+grim；缺工具直接失败
SOAK_EXPECT_BACKEND=gpu-native SOAK_STRICT=1 DURATION=2m \
  XTERVO_GPU=1 XTERVO_GPU_NATIVE=1 ./scripts/soak.sh
# 大型改动/渲染/终端核心：15m；发布候选：30m（Release workflow package-gate 强制 30m）
```

打 tag 后 Release workflow 的嵌套门禁：
`gate-tests + gate-compositor → build（打包/校验和/SHA 记录）→ package-gate
（下载产物并核对哈希；对打包后的二进制跑 GPU e2e + 合成器透明 + 30m GPU-native
soak）→ publish`；任一 gate 失败或哈希不一致都不会上传 GitHub Release 资产。

3. 更新 `CHANGELOG.md`，把 `Unreleased` 收到版本号下。
4. 更新 `docs/RETEST_CHECKLIST.md` 的预期版本与已知限制。
5. **文档对账**（ACT-037）：

```bash
python3 scripts/matrix_stats.py            # 矩阵现算
python3 scripts/check_docs_counts.py       # CLOSURE 数字必须与矩阵一致，否则退出 1
```

不一致时先手工改 `CLOSURE.md` §2/§3 与 `docs/internal/ACTION_ITEMS.md` 的状态，或对 §2 用
`--fix`；**不要**只改一处。上线前这两条必须 PASS。

### 4.2 升版本

```bash
# 修改 Cargo.toml workspace.package.version
cargo build --workspace        # 让 Cargo.lock 更新
cargo test --workspace --locked
git add Cargo.toml Cargo.lock CHANGELOG.md docs/
git commit -m "chore(release): v0.6.0"
```

### 4.3 打 tag

```bash
git tag -a v0.6.0 -m "xtervo 0.6.0"
git show v0.6.0 --stat
git describe --tags --exact-match   # 必须输出 v0.6.0
```

### 4.4 从 tag 构建

```bash
git checkout v0.6.0
git status --short                  # 必须为空
BUILD_APPIMAGE=1 ./scripts/package.sh   # 发布候选：同时构建 AppImage 并纳入 SHA256SUMS/签名
./dist/xtervo-stripped --version     # 版本/commit/built 必须匹配 tag
sha256sum -c dist/SHA256SUMS
```

- 发布产物必须来自 **clean worktree + exact tag**。
- 不要在 tag 后改源码再打包。
- 文档-only 的提交可以在 tag 后，但不能改变二进制行为。

### 4.5 发布

1. 先写 `docs/release-notes/<tag>.md`（例如 `docs/release-notes/v0.6.0.md`）：
   版本号、commit、主要变更 / Breaking、已知限制、反馈入口。推到 `main` 后再打 tag。
2. 打 tag 并推送后，`.github/workflows/release.yml` 会自动构建 `dist/` 并把
   tar.gz / .deb / AppImage / `SHA256SUMS` 传到 GitHub Release，release body 取
   `body_path: docs/release-notes/<tag>.md`。如果配置了发布签名 secret，还会
   额外生成并上传 `SHA256SUMS.asc`（见 §4.6）。
3. 如果 Actions 不可用，手工上传 `dist/` 全部产物（tar.gz/.deb/AppImage/
   `xtervo-stripped` + `SHA256SUMS`，如签名则再加 `SHA256SUMS.asc`），body 粘贴
   同一份 release notes。
4. 保留上一版本产物，不要覆盖同名文件。
5. `release.yml` 的 Build 步骤使用 `BUILD_APPIMAGE=1` 构建
   `xtervo-<version>-x86_64.AppImage`，将其纳入 `SHA256SUMS`/可选 `.asc` 签名，
   package-gate 会校验 AppImage 校验和、可执行性与 `--appimage-extract-and-run`
   的 `--version`/`--help`，publish 步骤上传到 GitHub Release。AppImage 固定
   `appimagetool 1.9.1` + type2 runtime `20251108`（SHA-256 固定），仅支持
   x86_64；本地单独构建命令见 `packaging/README.md` 的 AppImage 章节。
6. Flatpak **不在 release workflow 中，也未发布到 Flathub**。本地可复现构建/运行
   用 `scripts/test_flatpak_build.sh`（Docker Fedora 41 容器，不修改宿主），
   `scripts/build_flatpak_bundle.sh` 可导出 `dist/xtervo-<version>-x86_64.flatpak`；
   2026-12-23 已验证宿主 shell（`flatpak-spawn --host`）、Flatpak `FLATPAK_ID`
   app_id、metadata 校验与默认字体 GUI smoke。manifest 已把 git source pin 到
   Flatpak 适配 commit `e4c9c73`；每次发版/提交 Flathub 前仍需要：把 source 更新到
   新 release commit、重跑 `REGEN_SOURCES=1 ./scripts/test_flatpak_build.sh` 核对
   `cargo-sources.json` 与 Skia archive，并按 `packaging/flatpak/README.md` 提交
   Flathub 或上传 bundle。

### 4.6 可选发布签名（GPG detached）

发布包默认仍是 **SHA-256 only**。签名是可选增强，只有显式提供 GPG key 时才
生成；仓库不保存私钥，也不改变未签名流程的产物字节。

- 签名对象：`dist/SHA256SUMS`
- 签名文件：`dist/SHA256SUMS.asc`（ASCII-armored detached signature）
- `SHA256SUMS.asc` 本身不写入 `SHA256SUMS`（避免循环依赖）

本地手动签名：

```bash
# key 已在默认 keyring（或加 XTERVO_GPG_HOMEDIR=/path/to/gnupg）
XTERVO_SIGNING_KEY=<指纹/邮箱> ./scripts/package.sh
gpg --verify dist/SHA256SUMS.asc dist/SHA256SUMS

# 口令保护 key：口令经 stdin 传入，不进入 argv
XTERVO_SIGNING_KEY=<指纹> XTERVO_GPG_PASSPHRASE='...' ./scripts/package.sh
```

未设置 `XTERVO_SIGNING_KEY` 时不出 `.asc`，与旧版行为一致；设置后签名失败或
自检失败会让 `package.sh` 非 0 退出，不产出 `SHA256SUMS.asc`。

#### GitHub Actions secrets

Settings → Secrets and variables → Actions → **Repository secrets**：

| Secret | 何时需要 | 内容 |
|---|---|---|
| `XTERVO_GPG_PRIVATE_KEY` | 启用 release 签名时必需 | ASCII-armored 私钥，例如 `gpg --armor --export-secret-keys <指纹>`。只存 repo secret，绝不提交。 |
| `XTERVO_GPG_PASSPHRASE` | 可选 | 对应私钥口令；无口令 key 不要设置。 |

权限/范围：

- workflow 使用内置 `GITHUB_TOKEN`，已有 `permissions: contents: write`，
  只需该权限（创建 Release、上传 asset）；不需要额外 PAT、`id-token`、
  `packages` 或 environment。
- 这些 secret 只在 `v*` tag push 触发的 workflow 中读取；fork PR 不会触发
  release workflow。
- 建议在仓库设置里保护 `v*` tag，并为 release 配置 required reviewer；这不是
  workflow 的硬依赖。

行为：

- secret 未配置：workflow 打印 notice，上传列表里没有 `SHA256SUMS.asc`，
  发布仍是 checksum-only。
- secret 已配置：导入私钥 → `package.sh` 签名 → CI 用导入的 key 执行
  `gpg --verify` → 上传 `SHA256SUMS.asc`。任一步失败 job 非 0，失败时不会发布
  未签名/坏签名产物。
- 如果私钥有口令但 `XTERVO_GPG_PASSPHRASE` 缺失/错误，`package.sh` 在 batch
  模式下直接失败，不会静默发布未签名包。

#### 公钥发布与安装器验签

维护者导出**公钥**并公布其指纹（公钥可以提交/发布，私钥不行）：

```bash
gpg --armor --export <指纹> > packaging/keys/release-signing-key.asc
gpg --fingerprint <指纹>
```

用户安装时显式固定公钥（推荐同时固定 40 位指纹）：

```bash
# 注意 env 必须传给管道右侧的 sh，而不是 curl
curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh |
  env XTERVO_GPG_KEY_FILE=/path/release-signing-key.asc \
      XTERVO_GPG_FINGERPRINT=<40位指纹> sh
```

也可以用 `XTERVO_GPG_KEY="$(cat ...)"` 内联公钥。安装器**不会**自动从
keyserver 或 release 下载公钥，信任锚必须由用户带外确定。

- 未配置公钥：`install-release.sh` 只校验 SHA-256，并明确打印“不验证发布者
  身份”；旧命令行为不变。
- 配置公钥：强制要求同一 release 里的 `SHA256SUMS.asc`；用临时 GNUPGHOME
  导入固定公钥后验签。缺签名、坏签名、指纹不匹配都拒绝安装（fail closed）。
- 配置公钥后再发布一个未签名 release，用户会安装失败；这是有意的。

离线回归：

```bash
./scripts/test_release_signing.sh
```

在临时 GNUPGHOME 生成一次性 key，覆盖签名、公钥验签、坏签名、缺签名、指纹
不符、checksum-only，以及所有 shell 脚本 `bash -n`；不联网、不构建 Rust。

### 4.7 自动更新 CLI 与本地崩溃报告

用户可用无 UI CLI 检查/安装最新 release（不执行 API 响应，只执行校验通过包内的
`install.sh --prefix`，并保留安装器的 previous/`--rollback` 路径）：

```bash
xtervo --check-update          # 只查询 latest API 并比较版本；不下载/不安装/不写状态
xtervo --update                # 下载 tar.gz + SHA256SUMS（+可选 .asc）→ 校验 → install.sh
xtervo --check-update --install --prefix /opt/xtervo   # 等价 --update；默认 $XTERVO_PREFIX 或 ~/.local
```

安全/离线覆盖：

- 默认 API/download URL 与 `scripts/install-release.sh` 一致：
  `https://api.github.com/repos/HeyTycho/xtervo/releases/latest` 与
  `https://github.com/HeyTycho/xtervo/releases/download/v<version>/xtervo-<version>-linux-<arch>.tar.gz`；
- 离线测试覆盖：`XTERVO_UPDATE_API_URL`、`XTERVO_RELEASE_BASE_URL`（可指向
  `file://` 目录或本地 HTTP）、`XTERVO_GPG_KEY_FILE`、`XTERVO_GPG_KEY`、
  `XTERVO_GPG_FINGERPRINT`、`XTERVO_PREFIX`；
- 校验：始终核对 SHA-256；配置固定公钥后强制 `gpgv` 验证 `SHA256SUMS.asc`
  （缺签名/坏签名/指纹不符/无校验和都拒绝），curl 带连接/总超时并下载到私有
  临时目录，解压拒绝路径穿越/链接，只执行包内 `install.sh`，不用 sudo/后台服务；
- 无更新（版本相等或远端更旧）时直接退出 0，不下载/不安装；网络/解析/验签失败
  非零退出并打印可读错误；`--help`/`--version`/更新 CLI 不初始化日志/UI；
- 离线冒烟（需要已构建的 release 二进制）：

```bash
./scripts/test_update_local.sh        # 或 XTERVO_BIN=/path/to/xtervo ./scripts/test_update_local.sh
```

用本地假 release（真实 `scripts/install.sh` + 最小包）、一次性 GPG key、`file://`
URL 与 fake curl 超时覆盖安装/升级/回滚、checksum-only、好签名、缺/坏签名、
指纹不符、坏 API/asset/checksum、版本相等不更新、`--check-update` 无副作用，以及
本地崩溃报告未读提示/`diag crash`，全程不联网、不发布。

本地崩溃报告（`~/.local/state/xtervo/crash/crash-*.txt`）由 panic hook 生成，
脱敏/限额/0600 与下次启动 `[crash]` 提示见 `docs/LOGGING.md`；不上传。仓库内
`cargo test -p xtervo-app --bin xtervo crash::tests` 覆盖格式化、脱敏、截断、轮转、
未读检测与子进程 panic 冒烟。真实 release 上传/下载与维护者签名 key 仍属于外部
发布步骤，不在离线测试范围内。

---

## 5. Hotfix

```bash
git checkout -b hotfix/v0.6.1 v0.6.0
# 只修 bug，不夹带 feature
cargo test --workspace --locked
# 升 PATCH 到 0.6.1，更新 CHANGELOG
git commit -m "chore(release): v0.6.1"
git tag -a v0.6.1 -m "xtervo 0.6.1"
./scripts/package.sh
```

- hotfix 从**出问题的 tag** 拉分支。
- 修完合回 master，再打 patch tag。
- 不回滚/移动旧 tag。

---

## 6. CHANGELOG 规则

使用 Keep a Changelog 风格：

```markdown
## [Unreleased]

### Added
### Changed
### Fixed
### Breaking

## [0.6.0] - 2026-12-01
```

- 每个用户可见变更都写；内部重构可不写。
- Breaking 单独标出。
- 版本条目按时间倒序。
- 不把“重新打包/文档错字”写成新版本。

---

## 7. 禁止事项

```text
□ 用日期当版本号/tag
□ git tag -f / 移动已发布 tag
□ 同一版本重新打包不同二进制
□ dirty worktree 打包发布
□ 把 feature 塞进 PATCH
□ tag 在 A commit，产物从 B commit 构建
□ 没有 CHANGELOG 就发布
□ 发布后改源码再覆盖 dist
```

---

## 8. 快速检查表

发布前：

- [ ] 版本号只改在 `Cargo.toml`
- [ ] `Cargo.lock` 已更新
- [ ] CHANGELOG 有对应条目
- [ ] workspace tests 全绿
- [ ] 2m/15m/30m 门禁按要求通过
- [ ] 复测清单版本/哈希已更新
- [ ] worktree clean

构建后：

- [ ] `dist/xtervo-stripped --version` 版本/commit 正确
- [ ] `SHA256SUMS` 可校验
- [ ] tar.gz/deb 文件名版本一致
- [ ] 没有 dirty 标记
- [ ] 启用签名时：`SHA256SUMS.asc` 存在，`gpg --verify dist/SHA256SUMS.asc dist/SHA256SUMS` 通过
- [ ] 启用签名时：公钥已发布，用户可用 `XTERVO_GPG_KEY_FILE` + 指纹验签

打 tag 后：

- [ ] annotated tag
- [ ] `git describe --tags --exact-match` = 版本 tag
- [ ] tag 指向 release commit
- [ ] 已推送 tag
