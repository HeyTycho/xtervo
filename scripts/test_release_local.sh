#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 本地发布/分发冒烟：不发布、不联网下载 release 产物、不需要维护者账号/密钥。
#
# 覆盖：
#   1. dist/ 产物（二进制/tar.gz/.deb/SHA256SUMS）与 tar/.deb 清单/依赖；
#   2. AppImage：固定 appimagetool 1.9.1 + type2 runtime 20251108，重复构建
#      字节一致；--version/--help 与解包内容检查；
#   3. install-release.sh 离线端到端（fake curl 指向本地 release 目录）：
#      真实 tar 包安装 → 不同版本升级（9.9.9 测试夹具）→ 回滚 → 二次回滚 →
#      不同 prefix 安装/升级 → 卸载（不联网）→ 配置保留；篡改校验和拒绝安装；
#   4. 干净容器（Docker，--network none）：
#      - .deb：dpkg 安装 → 升级 9.9.9 → 降级/回滚 0.6.1 → 卸载，配置保留；
#      - tar：默认 ~/.local 安装 → GUI smoke（Xvfb）→ 升级 → 回滚 → 卸载；
#        以及自定义 prefix 生命周期；
#      - install-release.sh：容器内离线安装/升级/回滚/卸载/坏校验和拒绝；
#      - AppImage：无 FUSE 运行、解包检查、Xvfb GUI smoke；
#   5. Flatpak 静态校验：YAML/desktop/AppStream metainfo（appstreamcli），并明确
#      打印当前缺失的构建工具；不伪造 Flatpak 构建；
#   6. 脚本语法与“无二进制产物被 git 跟踪”检查。
#
# 9.9.9 是测试夹具（只响应 --version/--help 的 wrapper），不是发布产物。
#
# 用法：
#   ./scripts/test_release_local.sh
#   SKIP_PACKAGE=1 ./scripts/test_release_local.sh      # 复用已有 dist/（开发迭代）
#   SKIP_CONTAINER=1 ./scripts/test_release_local.sh    # 无 Docker 时只跑本机/静态项
#   SKIP_APPIMAGE=1 ./scripts/test_release_local.sh     # 跳过 AppImage 构建
#   KEEP_TEST=1 ./scripts/test_release_local.sh         # 保留临时目录
#   UBUNTU_VERSION=24.04 ./scripts/test_release_local.sh # 换容器基础镜像
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

mkdir -p "$ROOT/target"
WORK="$(mktemp -d "$ROOT/target/release-local.XXXXXX")"
chmod 755 "$WORK"
CHECKS=0
SKIP_PACKAGE="${SKIP_PACKAGE:-0}"
SKIP_APPIMAGE="${SKIP_APPIMAGE:-0}"
SKIP_CONTAINER="${SKIP_CONTAINER:-0}"
UBUNTU_VERSION="${UBUNTU_VERSION:-22.04}"
SMOKE_IMAGE="xtervo-release-smoke:${UBUNTU_VERSION}"
FIXTURE_VERSION="9.9.9"
DIST="${XTERVO_DIST:-$ROOT/dist}"
case "$DIST" in
    /*) ;;
    *) DIST="$ROOT/$DIST" ;;
esac

pass() {
    CHECKS=$((CHECKS + 1))
    printf '  PASS  %s\n' "$1"
}
fail() {
    printf '  FAIL  %s\n' "$1" >&2
    exit 1
}
skip() { printf '  SKIP  %s\n' "$1"; }
note() { printf '\n== %s ==\n' "$1"; }

assert_file() { [[ -f "$1" ]] && pass "$2" || fail "$2（缺文件 $1）"; }
assert_exec() { [[ -x "$1" ]] && pass "$2" || fail "$2（不可执行 $1）"; }
assert_no_file() { [[ ! -e "$1" ]] && pass "$2" || fail "$2（仍存在 $1）"; }
assert_contains() { grep -qF -- "$2" "$1" && pass "$3" || fail "$3（$1 不含 $2）"; }
assert_grep() { grep -Eq -- "$2" "$1" && pass "$3" || fail "$3（$1 不匹配 $2）"; }

cleanup() {
    if [[ "${KEEP_TEST:-0}" == 1 ]]; then
        echo "保留测试目录：$WORK" >&2
    else
        rm -rf -- "$WORK"
    fi
}
trap cleanup EXIT

mkdir -p "$WORK/tmp" "$WORK/home/.config/xtervo" "$WORK/bin" "$WORK/tests" "$WORK/fixtures"
chmod -R a+rX "$WORK"

# ---- 当前版本 / 产物名 -----------------------------------------------------
VERSION="$(awk '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
' Cargo.toml)"
[[ -n "$VERSION" ]] || fail "无法从 Cargo.toml 读取版本"
ARCH="$(uname -m)"
[[ "$ARCH" == "x86_64" ]] || fail "当前脚本只支持 x86_64（实际 $ARCH）"
TARBALL_NAME="xtervo-$VERSION-linux-x86_64.tar.gz"
DEB_NAME="xtervo_${VERSION}-1_amd64.deb"
APPIMAGE_NAME="xtervo-$VERSION-x86_64.AppImage"

# ---- 0. 脚本语法 -----------------------------------------------------------
note "0/8 脚本语法"
bash -n "$ROOT/scripts/package.sh" "$ROOT/scripts/install.sh" "$ROOT/scripts/install-release.sh" \
    "$ROOT/scripts/test_packaging.sh" "$ROOT/scripts/test_release_signing.sh" \
    "$ROOT/scripts/test_release_local.sh" \
    "$ROOT/packaging/appimage/build-appimage.sh" &&
    pass "bash -n 通过（相关脚本）" || fail "bash -n 失败"
sh -n "$ROOT/scripts/install-release.sh" && pass "sh -n install-release.sh 通过" || fail "install-release.sh sh -n 失败"

# ---- 1. 打包 / 产物清单 ----------------------------------------------------
note "1/8 打包与产物检查"
if [[ "$SKIP_PACKAGE" != 1 ]]; then
    if ! "$ROOT/scripts/package.sh" "$DIST" >"$WORK/package.log" 2>&1; then
        cat "$WORK/package.log" >&2
        fail "package.sh 失败（dirty worktree 请先提交，或临时用 ALLOW_DIRTY=1）"
    fi
    pass "package.sh 生成产物（$DIST）"
else
    skip "SKIP_PACKAGE=1，复用已有 $DIST"
fi
TARBALL="$DIST/$TARBALL_NAME"
DEB="$DIST/$DEB_NAME"
BINARY="$DIST/xtervo-stripped"
assert_exec "$BINARY" "xtervo-stripped 存在且可执行"
assert_file "$TARBALL" "$TARBALL_NAME 存在"
assert_file "$DEB" "$DEB_NAME 存在"
assert_file "$DIST/SHA256SUMS" "SHA256SUMS 存在"
(
    cd "$DIST"
    sha256sum -c SHA256SUMS >/dev/null
) && pass "SHA256SUMS 校验通过" || fail "SHA256SUMS 校验失败"
BIN_VERSION="$("$BINARY" --version)"
printf '%s\n' "$BIN_VERSION" | grep -qxF "xtervo $VERSION" &&
    pass "发布二进制 --version 版本为 $VERSION" || fail "发布二进制版本不对：$BIN_VERSION"
"$BINARY" --help >/dev/null && pass "发布二进制 --help 可用" || fail "发布二进制 --help 失败"
assert_file "$DIST/xtervo-stripped.sha256" "xtervo-stripped.sha256 存在"

echo "  .deb 控制字段：$(dpkg-deb -f "$DEB" Package Version Architecture) Depends=$(dpkg-deb -f "$DEB" Depends)"
[[ "$(dpkg-deb -f "$DEB" Package)" == "xtervo" ]] && pass ".deb Package=xtervo" || fail ".deb Package 不对"
[[ "$(dpkg-deb -f "$DEB" Version)" == "$VERSION-1" ]] &&
    pass ".deb Version=$VERSION-1" || fail ".deb Version 不对"
[[ -n "$(dpkg-deb -f "$DEB" Depends)" ]] && pass ".deb 含 Depends" || fail ".deb 缺 Depends"
tar -tzf "$TARBALL" >"$WORK/tar-list.txt"
for f in xtervo install.sh LICENSE README.md THIRD_PARTY_NOTICES.md LICENSING.md BUILD-INFO \
    share/applications/xtervo.desktop share/icons/hicolor/512x512/apps/xtervo.png \
    share/icons/hicolor/64x64/apps/xtervo.png; do
    grep -qxF "xtervo-$VERSION-linux-x86_64/$f" "$WORK/tar-list.txt" &&
        pass "tar 包含 $f" || fail "tar 缺少 $f"
done
DEB_LIST="$(dpkg-deb -c "$DEB")"
for f in ./usr/bin/xtervo ./usr/share/applications/xtervo.desktop \
    ./usr/share/icons/hicolor/512x512/apps/xtervo.png \
    ./usr/share/icons/hicolor/64x64/apps/xtervo.png \
    ./usr/share/doc/xtervo/BUILD-INFO; do
    grep -qF -- "$f" <<<"$DEB_LIST" && pass ".deb 包含 $f" || fail ".deb 缺少 $f"
done

# 检查没有构建产物/大块二进制被 git 跟踪。
TRACKED_ARTIFACTS="$(git ls-files -- 'dist/*' '*.AppImage' '*.deb' '*.tar.gz' '*.stripped' \
    'target/*' 2>/dev/null || true)"
[[ -z "$TRACKED_ARTIFACTS" ]] && pass "dist/target/AppImage/.deb/tar.gz 未被 git 跟踪" ||
    fail "发现被 git 跟踪的构建产物：$TRACKED_ARTIFACTS"

# ---- 2. 测试夹具（9.9.9 wrapper / fixture .deb） ----------------------------
write_fixture_binary() { # <path> <version>
    local path=$1 version=$2
    cat >"$path" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
    printf 'xtervo ${version}\\ncommit:  deadbeefcafe\\nbuilt:   2030-01-01T00:00:00Z\\ntarget:  x86_64-unknown-linux-gnu\\n'
    exit 0
fi
if [ "\${1:-}" = "--help" ]; then
    printf 'xtervo ${version} (test fixture)\\n'
    exit 0
fi
printf '!! xtervo ${version} test fixture only supports --version/--help\\n' >&2
exit 1
EOF
    chmod 755 "$path"
}

make_fixture_tarball() { # <src-tarball> <out-tarball> <new-version>
    local src_tar=$1 out_tar=$2 new_version=$3
    local tmp="$WORK/fixtures/tmp-tar-$new_version"
    local new_name="xtervo-$new_version-linux-x86_64"
    rm -rf -- "$tmp"
    mkdir -p "$tmp/extract" "$(dirname "$out_tar")"
    tar -xzf "$src_tar" -C "$tmp/extract"
    local src_dir
    src_dir="$(find "$tmp/extract" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
    [[ -n "$src_dir" ]] || fail "夹具 tarball 解压后没有顶层目录"
    mv "$src_dir" "$tmp/extract/$new_name"
    local root="$tmp/extract/$new_name"
    write_fixture_binary "$root/xtervo" "$new_version"
    cat >"$root/BUILD-INFO" <<EOF
format=1
version=$new_version
commit=deadbeefcafe
dirty=0
built=2030-01-01T00:00:00Z
target=x86_64-unknown-linux-gnu
source_date_epoch=1893456000
EOF
    tar -C "$tmp/extract" -czf "$out_tar" "$new_name"
}

make_fixture_deb() { # <src-deb> <out-deb> <new-version>
    local src_deb=$1 out_deb=$2 new_version=$3
    local root="$WORK/fixtures/tmp-deb-$new_version"
    rm -rf -- "$root"
    mkdir -p "$(dirname "$out_deb")"
    dpkg-deb -R "$src_deb" "$root"
    write_fixture_binary "$root/usr/bin/xtervo" "$new_version"
    sed -i "s/^Version: .*/Version: ${new_version}-1/" "$root/DEBIAN/control"
    local installed_kb
    installed_kb="$(du -sk --apparent-size "$root/usr" | awk '{print $1}')"
    sed -i "s/^Installed-Size: .*/Installed-Size: $installed_kb/" "$root/DEBIAN/control"
    (
        cd "$root"
        find . -type f ! -path './DEBIAN/*' -printf '%P\0' |
            sort -z | xargs -0 -r md5sum >DEBIAN/md5sums
    )
    dpkg-deb --build --root-owner-group "$root" "$out_deb" >/dev/null
}

note "构造 9.9.9 测试夹具（仅用于升级/回滚测试，不是发布产物）"
FIXTURE_TAR="$WORK/fixtures/xtervo-$FIXTURE_VERSION-linux-x86_64.tar.gz"
FIXTURE_DEB="$WORK/fixtures/xtervo_${FIXTURE_VERSION}-1_amd64.deb"
make_fixture_tarball "$TARBALL" "$FIXTURE_TAR" "$FIXTURE_VERSION"
make_fixture_deb "$DEB" "$FIXTURE_DEB" "$FIXTURE_VERSION"
assert_file "$FIXTURE_TAR" "9.9.9 fixture tar.gz 已生成"
assert_file "$FIXTURE_DEB" "9.9.9 fixture .deb 已生成"

# 离线 release 目录（给 install-release.sh 的 fake curl 用）
FAKE_RELEASE="$WORK/fixtures/fake-release"
FAKE_RELEASE_BAD="$WORK/fixtures/fake-release-bad"
mkdir -p "$FAKE_RELEASE" "$FAKE_RELEASE_BAD"
cp -f "$TARBALL" "$FAKE_RELEASE/$TARBALL_NAME"
cp -f "$FIXTURE_TAR" "$FAKE_RELEASE/xtervo-$FIXTURE_VERSION-linux-x86_64.tar.gz"
(
    cd "$FAKE_RELEASE"
    sha256sum "$TARBALL_NAME" "xtervo-$FIXTURE_VERSION-linux-x86_64.tar.gz" |
        sort -k2 >SHA256SUMS
)
cp -a "$FAKE_RELEASE/." "$FAKE_RELEASE_BAD/"
(
    cd "$FAKE_RELEASE_BAD"
    sha256sum "$TARBALL_NAME" "xtervo-$FIXTURE_VERSION-linux-x86_64.tar.gz" |
        sort -k2 |
        sed "s/^[0-9a-f]\{64\}/$(printf '%064d' 0)/" >SHA256SUMS
)

cat >"$WORK/bin/curl" <<'SH'
#!/usr/bin/env bash
# 离线 curl 替身：把 GitHub release URL 映射到 $FAKE_RELEASES/<basename>。
set -euo pipefail
args=("$@")
url="${args[${#args[@]}-1]}"
out=""
for ((i = 0; i < ${#args[@]}; i++)); do
    if [[ "${args[i]}" == "-o" ]]; then
        out="${args[i + 1]}"
    fi
done
src="${FAKE_RELEASES:?}/$(basename "$url")"
if [[ ! -f "$src" ]]; then
    printf 'fake curl: 404 %s\n' "$url" >&2
    exit 22
fi
if [[ -n "$out" ]]; then
    cp -f -- "$src" "$out"
else
    cat -- "$src"
fi
SH
chmod 755 "$WORK/bin/curl"

# ---- 3. install-release.sh 离线端到端（本机） ------------------------------
note "2/8 install-release.sh 离线安装/升级/回滚/卸载"
CFG="$WORK/home/.config/xtervo/config.toml"
printf 'theme = "nord"\n' >"$CFG"
CFG_SUM="$(sha256sum "$CFG" | awk '{print $1}')"

run_install_release() { # <release-dir> <prefix> <version> <log>
    local rel=$1 prefix=$2 ver=$3 log=$4
    env -u XTERVO_GPG_KEY_FILE -u XTERVO_GPG_KEY -u XTERVO_GPG_FINGERPRINT \
        HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/home/.config" \
        PATH="$WORK/bin:$PATH" FAKE_RELEASES="$rel" TMPDIR="$WORK/tmp" \
        XTERVO_VERSION="$ver" \
        sh "$ROOT/scripts/install-release.sh" --prefix "$prefix" >"$log" 2>&1
}

PREFIX_A="$WORK/prefix-a"
if run_install_release "$FAKE_RELEASE" "$PREFIX_A" "$VERSION" "$WORK/ir-install.log"; then
    pass "install-release 离线安装 $VERSION 成功"
else
    cat "$WORK/ir-install.log" >&2
    fail "install-release 离线安装失败"
fi
assert_exec "$PREFIX_A/bin/xtervo" "install-release 安装后 bin/xtervo 可执行"
"$PREFIX_A/bin/xtervo" --version | grep -qxF "xtervo $VERSION" &&
    pass "install-release 安装版本正确（$VERSION）" || fail "install-release 安装版本不对"
assert_contains "$WORK/ir-install.log" "SHA-256 校验通过" "install-release 打印 SHA-256 校验通过"
assert_contains "$WORK/ir-install.log" "不验证发布者身份" "install-release 明确说明 checksum-only"
assert_contains "$PREFIX_A/share/applications/xtervo.desktop" "Exec=$PREFIX_A/bin/xtervo" \
    "install-release 安装的 desktop Exec 为绝对路径"
[[ "$(sha256sum "$CFG" | awk '{print $1}')" == "$CFG_SUM" ]] &&
    pass "install-release 安装后配置不变" || fail "install-release 安装改动了配置"

if run_install_release "$FAKE_RELEASE" "$PREFIX_A" "$FIXTURE_VERSION" "$WORK/ir-upgrade.log"; then
    pass "install-release 离线升级到 $FIXTURE_VERSION 成功"
else
    cat "$WORK/ir-upgrade.log" >&2
    fail "install-release 离线升级失败"
fi
"$PREFIX_A/bin/xtervo" --version | grep -qxF "xtervo $FIXTURE_VERSION" &&
    pass "install-release 升级后版本为 $FIXTURE_VERSION" || fail "install-release 升级后版本不对"
assert_exec "$PREFIX_A/lib/xtervo/previous/xtervo" "升级后保留 previous/xtervo"
[[ -n "$(find "$PREFIX_A/lib/xtervo/versions" -mindepth 2 -maxdepth 2 -name xtervo -print -quit)" ]] &&
    pass "升级后存在历史版本归档" || fail "升级后没有历史版本归档"
[[ "$(sha256sum "$CFG" | awk '{print $1}')" == "$CFG_SUM" ]] &&
    pass "install-release 升级后配置不变" || fail "install-release 升级改动了配置"

bash "$PREFIX_A/lib/xtervo/install.sh" --rollback --prefix "$PREFIX_A" >"$WORK/ir-rollback.log" 2>&1 ||
    { cat "$WORK/ir-rollback.log" >&2; fail "install-release 安装后的回滚失败"; }
"$PREFIX_A/bin/xtervo" --version | grep -qxF "xtervo $VERSION" &&
    pass "回滚后版本回到 $VERSION" || fail "回滚后版本不对"
[[ "$(sha256sum "$CFG" | awk '{print $1}')" == "$CFG_SUM" ]] &&
    pass "回滚后配置不变" || fail "回滚改动了配置"
bash "$PREFIX_A/lib/xtervo/install.sh" --rollback --prefix "$PREFIX_A" >"$WORK/ir-rollback2.log" 2>&1 ||
    fail "二次回滚失败"
"$PREFIX_A/bin/xtervo" --version | grep -qxF "xtervo $FIXTURE_VERSION" &&
    pass "二次回滚切回 $FIXTURE_VERSION" || fail "二次回滚版本不对"

# 卸载入口不联网：PATH 不放 fake curl，代理指向不可用端口作为额外保险。
if env -u XTERVO_VERSION -u XTERVO_GPG_KEY_FILE -u XTERVO_GPG_KEY -u XTERVO_GPG_FINGERPRINT \
    HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/home/.config" \
    http_proxy=http://127.0.0.1:9 https_proxy=http://127.0.0.1:9 \
    PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
    sh "$ROOT/scripts/install-release.sh" --uninstall --prefix "$PREFIX_A" >"$WORK/ir-uninstall.log" 2>&1; then
    pass "install-release --uninstall 离线卸载成功"
else
    cat "$WORK/ir-uninstall.log" >&2
    fail "install-release --uninstall 失败"
fi
assert_no_file "$PREFIX_A/bin/xtervo" "卸载后 bin/xtervo 已移除"
assert_no_file "$PREFIX_A/lib/xtervo" "卸载后 lib/xtervo 状态目录已移除"
assert_contains "$WORK/ir-uninstall.log" "已卸载 xtervo" "卸载日志包含已卸载"
[[ "$(sha256sum "$CFG" | awk '{print $1}')" == "$CFG_SUM" ]] &&
    pass "install-release 卸载后配置保留且不变" || fail "install-release 卸载改动了配置"

# 不同 prefix（XTERVO_PREFIX 环境变量）+ 升级/卸载
PREFIX_B="$WORK/prefix-b"
env -u XTERVO_GPG_KEY_FILE -u XTERVO_GPG_KEY -u XTERVO_GPG_FINGERPRINT \
    HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/home/.config" \
    PATH="$WORK/bin:$PATH" FAKE_RELEASES="$FAKE_RELEASE" TMPDIR="$WORK/tmp" \
    XTERVO_VERSION="$VERSION" XTERVO_PREFIX="$PREFIX_B" \
    sh "$ROOT/scripts/install-release.sh" >"$WORK/ir-prefix-b.log" 2>&1 ||
    { cat "$WORK/ir-prefix-b.log" >&2; fail "install-release XTERVO_PREFIX 安装失败"; }
assert_exec "$PREFIX_B/bin/xtervo" "XTERVO_PREFIX 指定的第二 prefix 安装成功"
run_install_release "$FAKE_RELEASE" "$PREFIX_B" "$FIXTURE_VERSION" "$WORK/ir-prefix-b-up.log" ||
    { cat "$WORK/ir-prefix-b-up.log" >&2; fail "第二 prefix 升级失败"; }
"$PREFIX_B/bin/xtervo" --version | grep -qxF "xtervo $FIXTURE_VERSION" &&
    pass "第二 prefix 升级到 $FIXTURE_VERSION" || fail "第二 prefix 升级版本不对"
bash "$PREFIX_B/lib/xtervo/install.sh" --uninstall --prefix "$PREFIX_B" >"$WORK/ir-prefix-b-un.log" 2>&1 ||
    fail "第二 prefix 卸载失败"
assert_no_file "$PREFIX_B/bin/xtervo" "第二 prefix 卸载后二进制已移除"
[[ "$(sha256sum "$CFG" | awk '{print $1}')" == "$CFG_SUM" ]] &&
    pass "第二 prefix 升级/卸载后配置不变" || fail "第二 prefix 改动了配置"

PREFIX_BAD="$WORK/prefix-bad"
if run_install_release "$FAKE_RELEASE_BAD" "$PREFIX_BAD" "$VERSION" "$WORK/ir-bad.log"; then
    fail "校验和不匹配竟然安装成功"
else
    pass "校验和不匹配导致安装失败（fail closed）"
fi
assert_contains "$WORK/ir-bad.log" "SHA-256 校验失败" "安装器报告 SHA-256 校验失败"
assert_no_file "$PREFIX_BAD/bin/xtervo" "校验失败不写入 prefix"

# ---- 4. AppImage -----------------------------------------------------------
note "3/8 AppImage 构建/复现/运行检查"
if [[ "$SKIP_APPIMAGE" == 1 ]]; then
    skip "SKIP_APPIMAGE=1"
    APPIMAGE=""
else
    if ! XTERVO_TARBALL="$TARBALL" "$ROOT/packaging/appimage/build-appimage.sh" "$DIST" \
        >"$WORK/appimage-build.log" 2>&1; then
        cat "$WORK/appimage-build.log" >&2
        fail "build-appimage.sh 失败"
    fi
    APPIMAGE="$DIST/$APPIMAGE_NAME"
    assert_exec "$APPIMAGE" "AppImage 生成且可执行（$APPIMAGE_NAME）"
    grep -qF "appimagetool SHA-256" "$WORK/appimage-build.log" &&
        pass "AppImage 构建校验了固定 appimagetool SHA-256" || fail "未见 appimagetool SHA-256 校验"
    grep -qF "type2 runtime SHA-256" "$WORK/appimage-build.log" &&
        pass "AppImage 构建校验了固定 type2 runtime SHA-256" || fail "未见 runtime SHA-256 校验"
    APPIMAGE_VERSION_OUT="$("$APPIMAGE" --appimage-extract-and-run --version)" ||
        fail "AppImage --version 运行失败"
    printf '%s\n' "$APPIMAGE_VERSION_OUT" | grep -qxF "xtervo $VERSION" &&
        pass "AppImage --version 输出 xtervo $VERSION" || fail "AppImage --version 不对：$APPIMAGE_VERSION_OUT"
    "$APPIMAGE" --appimage-extract-and-run --help >/dev/null &&
        pass "AppImage --help 可用" || fail "AppImage --help 失败"
    mkdir -p "$WORK/appimage-extract"
    (
        cd "$WORK/appimage-extract"
        "$APPIMAGE" --appimage-extract >/dev/null
    )
    AI_ROOT="$WORK/appimage-extract/squashfs-root"
    assert_exec "$AI_ROOT/AppRun" "AppImage 含可执行 AppRun"
    assert_exec "$AI_ROOT/usr/bin/xtervo" "AppImage 含 usr/bin/xtervo"
    assert_file "$AI_ROOT/xtervo.desktop" "AppImage 含根 desktop 文件"
    assert_file "$AI_ROOT/xtervo.png" "AppImage 含根图标"
    assert_file "$AI_ROOT/usr/share/xtervo/BUILD-INFO" "AppImage 含 BUILD-INFO"
    cmp -s "$BINARY" "$AI_ROOT/usr/bin/xtervo" &&
        pass "AppImage 内二进制与 dist/xtervo-stripped 一致" || fail "AppImage 内二进制不一致"
    if command -v desktop-file-validate >/dev/null 2>&1; then
        desktop-file-validate "$AI_ROOT/xtervo.desktop" &&
            pass "AppImage desktop 文件通过 desktop-file-validate" || fail "AppImage desktop 校验失败"
    fi

    # 可复现：同 tarball + 固定工具/runtime，二次构建逐字节一致。
    if [[ "${SKIP_APPIMAGE_REPRO:-0}" != 1 ]]; then
        mkdir -p "$WORK/appimage-repro"
        XTERVO_TARBALL="$TARBALL" "$ROOT/packaging/appimage/build-appimage.sh" \
            "$WORK/appimage-repro" >"$WORK/appimage-repro.log" 2>&1 ||
            { cat "$WORK/appimage-repro.log" >&2; fail "AppImage 二次构建失败"; }
        cmp -s "$APPIMAGE" "$WORK/appimage-repro/$APPIMAGE_NAME" &&
            pass "AppImage 二次构建逐字节一致（可复现）" || fail "AppImage 二次构建字节不一致"
    else
        skip "SKIP_APPIMAGE_REPRO=1，跳过 AppImage 二次构建"
    fi
fi

# ---- 5. Flatpak 静态/元数据校验 --------------------------------------------
note "4/8 Flatpak manifest / AppStream 校验（不构建）"
FLATPAK_DIR="$ROOT/packaging/flatpak"
MANIFEST="$FLATPAK_DIR/io.github.HeyTycho.Xtervo.yaml"
METAINFO="$FLATPAK_DIR/io.github.HeyTycho.Xtervo.metainfo.xml"
FLATPAK_DESKTOP="$FLATPAK_DIR/io.github.HeyTycho.Xtervo.desktop"
assert_file "$MANIFEST" "Flatpak manifest 存在"
assert_file "$METAINFO" "Flatpak AppStream metainfo 存在"
assert_file "$FLATPAK_DESKTOP" "Flatpak desktop 文件存在"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$ROOT/packaging/xtervo.desktop" \
        "$ROOT/packaging/appimage/xtervo.desktop" "$FLATPAK_DESKTOP" &&
        pass "三份 desktop 文件通过 desktop-file-validate" || fail "desktop 文件校验失败"
else
    skip "desktop-file-validate 未安装"
fi
if command -v python3 >/dev/null 2>&1 && python3 -c 'import yaml' >/dev/null 2>&1; then
    if python3 - "$MANIFEST" "$METAINFO" "$FLATPAK_DESKTOP" "$VERSION" <<'PY'
import json
import os
import sys
import yaml

manifest_path, metainfo_path, desktop_path, version = sys.argv[1:5]
with open(manifest_path, encoding="utf-8") as f:
    m = yaml.safe_load(f)
assert m["app-id"] == "io.github.HeyTycho.Xtervo", m["app-id"]
assert m["runtime"] == "org.freedesktop.Platform", m["runtime"]
assert str(m["runtime-version"]) == "25.08", m["runtime-version"]
assert m["sdk"] == "org.freedesktop.Sdk", m["sdk"]
assert "org.freedesktop.Sdk.Extension.rust-stable" in m["sdk-extensions"], m["sdk-extensions"]
assert m["command"] == "xtervo", m["command"]
mod = m["modules"][0]
assert mod["name"] == "xtervo"
build_cmds = " ".join(mod["build-commands"])
assert "/app/share/metainfo/io.github.HeyTycho.Xtervo.metainfo.xml" in build_cmds
assert "/app/share/applications/io.github.HeyTycho.Xtervo.desktop" in build_cmds
git_sources = [s for s in mod["sources"] if isinstance(s, dict) and s.get("type") == "git"]
assert git_sources, "manifest 缺 git 源"
if "tag" in git_sources[0]:
    assert git_sources[0]["tag"] == f"v{version}", git_sources[0]["tag"]
else:
    commit = git_sources[0].get("commit", "")
    assert len(commit) == 40 and all(c in "0123456789abcdef" for c in commit), commit
assert any(isinstance(s, dict) and s.get("type") == "file"
           and s.get("dest-filename") == "skia-binaries.tar.gz"
           for s in mod["sources"]), "manifest 缺 Skia 预编译 archive 源"
assert any(s == "cargo-sources.json" for s in mod["sources"]), "manifest 缺 cargo-sources.json"
with open(os.path.join(os.path.dirname(manifest_path), "cargo-sources.json"), encoding="utf-8") as f:
    cargo_sources = json.load(f)
assert isinstance(cargo_sources, list) and len(cargo_sources) > 100, len(cargo_sources)
assert any(isinstance(s, dict) and s.get("dest-filename") == "config"
           and "[source.vendored-sources]" in s.get("contents", "") for s in cargo_sources)

with open(metainfo_path, encoding="utf-8") as f:
    meta = f.read()
assert "<id>io.github.HeyTycho.Xtervo</id>" in meta
assert "<launchable type=\"desktop-id\">io.github.HeyTycho.Xtervo.desktop</launchable>" in meta
assert "<project_license>GPL-3.0-only</project_license>" in meta
assert "<metadata_license>CC0-1.0</metadata_license>" in meta
assert f'version="{version}"' in meta

with open(desktop_path, encoding="utf-8") as f:
    desktop = f.read()
assert "Exec=xtervo" in desktop
assert "Icon=io.github.HeyTycho.Xtervo" in desktop
PY
    then
        pass "Flatpak manifest YAML 与 metainfo/desktop 交叉校验通过"
    else
        fail "Flatpak manifest/metainfo 交叉校验失败"
    fi
else
    skip "PyYAML 未安装，跳过 Flatpak manifest YAML 校验"
fi
if command -v appstreamcli >/dev/null 2>&1; then
    if appstreamcli validate --no-net "$METAINFO" >"$WORK/appstream-validate.log" 2>&1; then
        pass "appstreamcli validate --no-net 通过（$(appstreamcli --version 2>&1 | head -n 1)）"
    else
        cat "$WORK/appstream-validate.log" >&2
        fail "AppStream metainfo 校验失败"
    fi
else
    skip "appstreamcli 未安装，跳过 AppStream 校验"
fi

# 精确记录 Flatpak 构建阻塞项，不伪装构建通过。
MISSING_FLATPAK=()
command -v flatpak-builder >/dev/null 2>&1 || MISSING_FLATPAK+=("flatpak-builder 未安装")
if command -v flatpak >/dev/null 2>&1; then
    flatpak info org.freedesktop.Sdk//25.08 >/dev/null 2>&1 ||
        MISSING_FLATPAK+=("org.freedesktop.Sdk//25.08 未安装")
    flatpak info org.freedesktop.Sdk.Extension.rust-stable//25.08 >/dev/null 2>&1 ||
        MISSING_FLATPAK+=("org.freedesktop.Sdk.Extension.rust-stable//25.08 未安装")
else
    MISSING_FLATPAK+=("flatpak CLI 未安装")
fi
[[ -f "$FLATPAK_DIR/cargo-sources.json" ]] ||
    MISSING_FLATPAK+=("packaging/flatpak/cargo-sources.json 未生成")
if [[ "${#MISSING_FLATPAK[@]}" -gt 0 ]]; then
    echo "  SKIP  Flatpak 端到端构建（未伪造）：${MISSING_FLATPAK[*]}"
else
    echo "  INFO  Flatpak 构建工具已就绪，但本地冒烟不自动构建/发布（见 packaging/flatpak/README.md）"
fi

# ---- 6. 干净容器测试 -------------------------------------------------------
note "5/8 干净容器准备"
if [[ "$SKIP_CONTAINER" == 1 ]]; then
    skip "SKIP_CONTAINER=1，跳过 Docker 干净容器测试"
else
    command -v docker >/dev/null 2>&1 || fail "需要 docker 运行干净容器测试（或设置 SKIP_CONTAINER=1）"
    if ! docker image inspect "$SMOKE_IMAGE" >/dev/null 2>&1 ||
        [[ "${REBUILD_SMOKE_IMAGE:-0}" == 1 ]]; then
        echo "  构建容器镜像 $SMOKE_IMAGE（仅首次/REBUILD_SMOKE_IMAGE=1 需要 apt 网络）"
        if ! docker build --network host -t "$SMOKE_IMAGE" \
            --build-arg "UBUNTU_VERSION=$UBUNTU_VERSION" \
            -f "$ROOT/packaging/docker/Dockerfile.packaging-smoke" \
            "$ROOT/packaging/docker" >"$WORK/docker-build.log" 2>&1; then
            tail -40 "$WORK/docker-build.log" >&2
            fail "Docker 镜像构建失败（$SMOKE_IMAGE）"
        fi
    fi
    pass "干净容器镜像就绪（$SMOKE_IMAGE，Ubuntu $UBUNTU_VERSION）"

    # 把容器内脚本与测试 release 放入只读挂载点。
    cp -f "$ROOT/scripts/install-release.sh" "$WORK/tests/install-release.sh"
    cp -f "$WORK/bin/curl" "$WORK/fixtures/curl"
    mkdir -p "$WORK/fixtures/bin"
    cp -f "$WORK/bin/curl" "$WORK/fixtures/bin/curl"
    chmod 755 "$WORK/fixtures/bin/curl" "$WORK/tests/install-release.sh"
    chmod -R a+rX "$WORK/fixtures" "$WORK/tests"

    cat >"$WORK/tests/container-deb.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
# 官方 Docker Ubuntu 镜像默认用 dpkg excludes 跳过 /usr/share/doc；
# 这里恢复常规 Ubuntu 行为，以便验证 .deb 的完整文档载荷（保留 copyright 除外）。
rm -f /etc/dpkg/dpkg.cfg.d/excludes
mkdir -p /root/.config/xtervo
cfg=/root/.config/xtervo/config.toml
printf 'theme = "nord"\n' >"$cfg"
before="$(sha256sum "$cfg" | awk '{print $1}')"
check_cfg() {
    [[ -f "$cfg" && "$(sha256sum "$cfg" | awk '{print $1}')" == "$before" ]]
    echo "CFG_OK $1"
}
dpkg -i /artifacts/xtervo_@VERSION@-1_amd64.deb
"$(command -v xtervo)" --version | grep -qxF "xtervo @VERSION@"
test -x /usr/bin/xtervo
test -f /usr/share/applications/xtervo.desktop
test -f /usr/share/icons/hicolor/512x512/apps/xtervo.png
test -f /usr/share/doc/xtervo/BUILD-INFO
dpkg -s xtervo | grep -qxF 'Status: install ok installed'
check_cfg install-@VERSION@

dpkg -i /fixtures/xtervo_9.9.9-1_amd64.deb
xtervo --version | grep -qxF "xtervo 9.9.9"
dpkg -s xtervo | grep -qxF 'Version: 9.9.9-1'
check_cfg upgrade-9.9.9

dpkg --force-downgrade -i /artifacts/xtervo_@VERSION@-1_amd64.deb
xtervo --version | grep -qxF "xtervo @VERSION@"
dpkg -s xtervo | grep -qxF 'Version: @VERSION@-1'
check_cfg rollback-@VERSION@

dpkg -r xtervo
test ! -e /usr/bin/xtervo
test ! -e /usr/share/applications/xtervo.desktop
test ! -e /usr/share/icons/hicolor/512x512/apps/xtervo.png
check_cfg uninstall
echo DEB_CONTAINER_OK
SH

    cat >"$WORK/tests/container-tar.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
mkdir -p "$HOME/.config/xtervo"
cfg="$HOME/.config/xtervo/config.toml"
printf 'theme = "nord"\n' >"$cfg"
before="$(sha256sum "$cfg" | awk '{print $1}')"
check_cfg() {
    [[ -f "$cfg" && "$(sha256sum "$cfg" | awk '{print $1}')" == "$before" ]]
    echo "CFG_OK $1"
}
mkdir -p /tmp/pkg-old /tmp/pkg-new
tar -xzf /artifacts/xtervo-@VERSION@-linux-x86_64.tar.gz -C /tmp/pkg-old --strip-components=1
tar -xzf /fixtures/xtervo-9.9.9-linux-x86_64.tar.gz -C /tmp/pkg-new --strip-components=1

/tmp/pkg-old/install.sh >/tmp/tar-install.log 2>&1
test -x "$HOME/.local/bin/xtervo"
"$HOME/.local/bin/xtervo" --version | grep -qxF "xtervo @VERSION@"
grep -qxF "Exec=$HOME/.local/bin/xtervo" "$HOME/.local/share/applications/xtervo.desktop"
grep -qxF "TryExec=$HOME/.local/bin/xtervo" "$HOME/.local/share/applications/xtervo.desktop"
test -f "$HOME/.local/share/doc/xtervo/BUILD-INFO"
test -f "$HOME/.local/lib/xtervo/manifest"
check_cfg tar-install-@VERSION@

# 干净 HOME + Xvfb 跑首帧退出 smoke；不碰上面的配置保留检查文件。
mkdir -p /tmp/gui-home /tmp/gui-xdg /tmp/gui-logs
Xvfb :99 -screen 0 1280x800x24 -ac -nolisten tcp >/tmp/xvfb.log 2>&1 &
xpid=$!
trap 'kill "$xpid" 2>/dev/null || true' EXIT
for _ in $(seq 1 100); do
    [ -S /tmp/.X11-unix/X99 ] && break
    sleep 0.05
done
[ -S /tmp/.X11-unix/X99 ]
timeout 30 env DISPLAY=:99 SLINT_BACKEND=winit-software \
    HOME=/tmp/gui-home XDG_CONFIG_HOME=/tmp/gui-xdg XTERVO_LOG_DIR=/tmp/gui-logs \
    "$HOME/.local/bin/xtervo" --exit-after-first >/tmp/tar-gui.log 2>&1
echo TAR_GUI_SMOKE_OK

/tmp/pkg-new/install.sh --prefix "$HOME/.local" >/tmp/tar-upgrade.log 2>&1
"$HOME/.local/bin/xtervo" --version | grep -qxF "xtervo 9.9.9"
test -x "$HOME/.local/lib/xtervo/previous/xtervo"
test -n "$(find "$HOME/.local/lib/xtervo/versions" -mindepth 2 -maxdepth 2 -name xtervo -print -quit)"
check_cfg tar-upgrade-9.9.9

"$HOME/.local/lib/xtervo/install.sh" --rollback --prefix "$HOME/.local" >/tmp/tar-rollback.log 2>&1
"$HOME/.local/bin/xtervo" --version | grep -qxF "xtervo @VERSION@"
check_cfg tar-rollback-@VERSION@

# 自定义 prefix 生命周期
/tmp/pkg-old/install.sh --prefix "$HOME/custom-prefix" >/tmp/tar-custom.log 2>&1
"$HOME/custom-prefix/bin/xtervo" --version | grep -qxF "xtervo @VERSION@"
grep -qxF "Exec=$HOME/custom-prefix/bin/xtervo" \
    "$HOME/custom-prefix/share/applications/xtervo.desktop"
/tmp/pkg-new/install.sh --prefix "$HOME/custom-prefix" >/tmp/tar-custom-up.log 2>&1
"$HOME/custom-prefix/bin/xtervo" --version | grep -qxF "xtervo 9.9.9"
"$HOME/custom-prefix/lib/xtervo/install.sh" --rollback --prefix "$HOME/custom-prefix" >/tmp/tar-custom-rb.log 2>&1
"$HOME/custom-prefix/bin/xtervo" --version | grep -qxF "xtervo @VERSION@"
"$HOME/custom-prefix/lib/xtervo/install.sh" --uninstall --prefix "$HOME/custom-prefix" >/tmp/tar-custom-un.log 2>&1
test ! -e "$HOME/custom-prefix/bin/xtervo"
check_cfg tar-custom-prefix

"$HOME/.local/lib/xtervo/install.sh" --uninstall --prefix "$HOME/.local" >/tmp/tar-uninstall.log 2>&1
test ! -e "$HOME/.local/bin/xtervo"
test ! -e "$HOME/.local/lib/xtervo"
test ! -e "$HOME/.local/share/applications/xtervo.desktop"
check_cfg tar-uninstall
/tmp/pkg-old/install.sh --uninstall --prefix "$HOME/.local" >/tmp/tar-uninstall2.log 2>&1
grep -q "未发现已安装的 xtervo" /tmp/tar-uninstall2.log
check_cfg tar-uninstall-idempotent
kill "$xpid" 2>/dev/null || true
trap - EXIT
echo TAR_CONTAINER_OK
SH

    cat >"$WORK/tests/container-install-release.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
export HOME=/home/tester
mkdir -p "$HOME/.config/xtervo"
cfg="$HOME/.config/xtervo/config.toml"
printf 'theme = "nord"\n' >"$cfg"
before="$(sha256sum "$cfg" | awk '{print $1}')"
check_cfg() {
    [[ -f "$cfg" && "$(sha256sum "$cfg" | awk '{print $1}')" == "$before" ]]
    echo "CFG_OK $1"
}
run_ir() { # <release-dir> <version> <prefix> <log> [extra env...]
    local rel=$1 ver=$2 prefix=$3 log=$4
    shift 4
    env -u XTERVO_GPG_KEY_FILE -u XTERVO_GPG_KEY -u XTERVO_GPG_FINGERPRINT \
        PATH="/fixtures/bin:$PATH" FAKE_RELEASES="$rel" TMPDIR=/tmp \
        XTERVO_VERSION="$ver" XDG_CONFIG_HOME="$HOME/.config" "$@" \
        sh /tests/install-release.sh --prefix "$prefix" >"$log" 2>&1
}
prefix="$HOME/ir-prefix"
run_ir /fixtures/fake-release @VERSION@ "$prefix" /tmp/ir-install.log
grep -qF "SHA-256 校验通过" /tmp/ir-install.log
grep -qF "不验证发布者身份" /tmp/ir-install.log
"$prefix/bin/xtervo" --version | grep -qxF "xtervo @VERSION@"
check_cfg ir-install

run_ir /fixtures/fake-release 9.9.9 "$prefix" /tmp/ir-upgrade.log
"$prefix/bin/xtervo" --version | grep -qxF "xtervo 9.9.9"
test -x "$prefix/lib/xtervo/previous/xtervo"
check_cfg ir-upgrade

"$prefix/lib/xtervo/install.sh" --rollback --prefix "$prefix" >/tmp/ir-rollback.log 2>&1
"$prefix/bin/xtervo" --version | grep -qxF "xtervo @VERSION@"
check_cfg ir-rollback

# 卸载不联网：PATH 移除 fake curl，纯系统 PATH。
env -u XTERVO_VERSION -u FAKE_RELEASES -u XTERVO_GPG_KEY_FILE -u XTERVO_GPG_KEY \
    -u XTERVO_GPG_FINGERPRINT \
    PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
    XDG_CONFIG_HOME="$HOME/.config" \
    sh /tests/install-release.sh --uninstall --prefix "$prefix" >/tmp/ir-uninstall.log 2>&1
test ! -e "$prefix/bin/xtervo"
test ! -e "$prefix/lib/xtervo"
grep -q "已卸载 xtervo" /tmp/ir-uninstall.log
check_cfg ir-uninstall

# 坏校验和拒绝安装（不同 prefix）
if run_ir /fixtures/fake-release-bad @VERSION@ "$HOME/ir-bad" /tmp/ir-bad.log; then
    echo "FAIL: tampered checksum installed" >&2
    exit 1
fi
grep -q "SHA-256 校验失败" /tmp/ir-bad.log
test ! -e "$HOME/ir-bad/bin/xtervo"
check_cfg ir-bad

# XTERVO_PREFIX 环境变量 + 不同 prefix
env -u XTERVO_GPG_KEY_FILE -u XTERVO_GPG_KEY -u XTERVO_GPG_FINGERPRINT \
    PATH="/fixtures/bin:$PATH" FAKE_RELEASES=/fixtures/fake-release TMPDIR=/tmp \
    XTERVO_VERSION=@VERSION@ XTERVO_PREFIX="$HOME/ir-env-prefix" XDG_CONFIG_HOME="$HOME/.config" \
    sh /tests/install-release.sh >/tmp/ir-env.log 2>&1
test -x "$HOME/ir-env-prefix/bin/xtervo"
run_ir /fixtures/fake-release 9.9.9 "$HOME/ir-env-prefix" /tmp/ir-env-up.log
"$HOME/ir-env-prefix/bin/xtervo" --version | grep -qxF "xtervo 9.9.9"
"$HOME/ir-env-prefix/lib/xtervo/install.sh" --uninstall --prefix "$HOME/ir-env-prefix" >/tmp/ir-env-un.log 2>&1
test ! -e "$HOME/ir-env-prefix/bin/xtervo"
check_cfg ir-env-prefix
echo INSTALL_RELEASE_CONTAINER_OK
SH

    cat >"$WORK/tests/container-appimage.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
ai=/artifacts/xtervo-@VERSION@-x86_64.AppImage
test -x "$ai"
"$ai" --appimage-extract-and-run --version | grep -qxF "xtervo @VERSION@"
"$ai" --appimage-extract-and-run --help >/dev/null
rm -rf /tmp/aiext
mkdir -p /tmp/aiext
(
    cd /tmp/aiext
    "$ai" --appimage-extract >/dev/null
)
test -x /tmp/aiext/squashfs-root/AppRun
test -x /tmp/aiext/squashfs-root/usr/bin/xtervo
test -f /tmp/aiext/squashfs-root/xtervo.desktop
test -f /tmp/aiext/squashfs-root/xtervo.png
test -f /tmp/aiext/squashfs-root/usr/share/xtervo/BUILD-INFO
mkdir -p /tmp/gui-home /tmp/gui-xdg /tmp/gui-logs
Xvfb :99 -screen 0 1280x800x24 -ac -nolisten tcp >/tmp/xvfb.log 2>&1 &
xpid=$!
trap 'kill "$xpid" 2>/dev/null || true' EXIT
for _ in $(seq 1 100); do
    [ -S /tmp/.X11-unix/X99 ] && break
    sleep 0.05
done
[ -S /tmp/.X11-unix/X99 ]
timeout 30 env DISPLAY=:99 SLINT_BACKEND=winit-software \
    HOME=/tmp/gui-home XDG_CONFIG_HOME=/tmp/gui-xdg XTERVO_LOG_DIR=/tmp/gui-logs \
    "$ai" --appimage-extract-and-run --exit-after-first >/tmp/gui-ai.log 2>&1
echo APPIMAGE_GUI_SMOKE_OK
kill "$xpid" 2>/dev/null || true
trap - EXIT
echo APPIMAGE_CONTAINER_OK
SH

    for f in "$WORK/tests/"*.sh; do
        sed -i "s/@VERSION@/$VERSION/g" "$f"
    done
    chmod 755 "$WORK/tests/"*.sh

    run_container() { # <log> <user> <script> [extra docker args...]
        local log=$1 user=$2 script=$3
        shift 3
        local status=0
        docker run --rm --network none --user "$user" \
            -v "$DIST:/artifacts:ro" \
            -v "$WORK/fixtures:/fixtures:ro" \
            -v "$WORK/tests:/tests:ro" \
            "$@" "$SMOKE_IMAGE" bash "/tests/$script" >"$log" 2>&1 || status=$?
        if [[ "$status" -ne 0 ]]; then
            cat "$log" >&2
            return "$status"
        fi
    }

    note "6/8 干净容器：.deb 安装 → 升级 → 降级/回滚 → 卸载"
    if run_container "$WORK/container-deb.log" 0:0 container-deb.sh -e HOME=/root -w /root; then
        grep -qF "DEB_CONTAINER_OK" "$WORK/container-deb.log" &&
            pass "干净容器 .deb 生命周期通过（含配置保留）" || fail "容器 .deb 生命周期缺完成标记"
    else
        fail "干净容器 .deb 生命周期失败"
    fi

    note "7/8 干净容器：tar.gz 安装/升级/回滚/卸载 + GUI smoke"
    if run_container "$WORK/container-tar.log" tester container-tar.sh \
        -e HOME=/home/tester -w /home/tester; then
        grep -qF "TAR_GUI_SMOKE_OK" "$WORK/container-tar.log" &&
            pass "干净容器 tar 安装二进制 Xvfb 首帧退出 smoke 通过" || fail "容器 tar GUI smoke 缺失"
        grep -qF "TAR_CONTAINER_OK" "$WORK/container-tar.log" &&
            pass "干净容器 tar/自定义 prefix 生命周期通过（含配置保留、卸载幂等）" ||
            fail "容器 tar 生命周期缺完成标记"
    else
        fail "干净容器 tar 生命周期失败"
    fi

    note "8/8 干净容器：install-release.sh 生命周期 + AppImage"
    if run_container "$WORK/container-ir.log" tester container-install-release.sh \
        -e HOME=/home/tester -w /home/tester; then
        grep -qF "INSTALL_RELEASE_CONTAINER_OK" "$WORK/container-ir.log" &&
            pass "干净容器 install-release.sh 离线安装/升级/回滚/卸载/坏校验和拒绝通过" ||
            fail "容器 install-release 生命周期缺完成标记"
    else
        fail "干净容器 install-release.sh 生命周期失败"
    fi
    if [[ "$SKIP_APPIMAGE" != 1 ]]; then
        if run_container "$WORK/container-appimage.log" tester container-appimage.sh \
            -e HOME=/home/tester -w /home/tester; then
            grep -qF "APPIMAGE_GUI_SMOKE_OK" "$WORK/container-appimage.log" &&
                pass "干净容器 AppImage（无 FUSE）Xvfb 首帧退出 smoke 通过" ||
                fail "容器 AppImage GUI smoke 缺失"
            grep -qF "APPIMAGE_CONTAINER_OK" "$WORK/container-appimage.log" &&
                pass "干净容器 AppImage 运行/解包检查通过" ||
                fail "容器 AppImage 检查缺完成标记"
        else
            fail "干净容器 AppImage 测试失败"
        fi
    else
        skip "SKIP_APPIMAGE=1，跳过容器 AppImage 测试"
    fi
fi

note "结果"
printf '  %d 项检查通过，0 失败\n' "$CHECKS"
echo "  临时目录：$WORK（默认由 trap 清理；KEEP_TEST=1 可保留日志/夹具）"
