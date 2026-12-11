#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 发布签名/验签离线测试（不联网、不构建 Rust、不安装系统包）。
#
# 覆盖：
#   1. bash -n 所有 scripts/ 与 packaging/ 下的 shell 脚本；
#   2. 在临时 GNUPGHOME 生成一次性 GPG key（无需网络/真实密钥）；
#   3. scripts/package.sh 设置 XTERVO_SIGNING_KEY 后生成 SHA256SUMS.asc，
#      公钥可验签；未设置时保持 checksum-only（无 .asc）；
#   4. 口令保护的 key 通过 XTERVO_GPG_PASSPHRASE 签名；
#   5. 错误 key 时 package.sh 失败且不留下 .asc；
#   6. scripts/install-release.sh 在配置固定公钥时：
#      - 好签名 + 正确校验和 → 安装成功；
#      - SHA256SUMS 被篡改（坏签名）→ 拒绝安装；
#      - 缺 SHA256SUMS.asc → 拒绝安装（fail closed）；
#      - 指纹不匹配 → 拒绝安装；
#      - 未配置公钥 → 只校验 SHA-256 并明确打印，仍然安装成功。
#
# 用法：
#   ./scripts/test_release_signing.sh
#   KEEP_TEST=1 ./scripts/test_release_signing.sh   # 保留临时目录排查
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

WORK="$(mktemp -d "${TMPDIR:-/tmp}/xtervo-signing-test.XXXXXX")"
CHECKS=0
export GNUPGHOME="$WORK/gnupg"
mkdir -m 700 "$GNUPGHOME"

pass() {
    CHECKS=$((CHECKS + 1))
    printf '  PASS  %s\n' "$1"
}
fail() {
    printf '  FAIL  %s\n' "$1" >&2
    exit 1
}
note() { printf '\n== %s ==\n' "$1"; }

assert_file() { [[ -f "$1" ]] && pass "$2" || fail "$2（缺文件 $1）"; }
assert_no_file() { [[ ! -e "$1" ]] && pass "$2" || fail "$2（仍存在 $1）"; }
assert_exec() { [[ -x "$1" ]] && pass "$2" || fail "$2（不可执行 $1）"; }
assert_contains() { grep -qF -- "$2" "$1" && pass "$3" || fail "$3（$1 不含 $2）"; }

cleanup() {
    gpgconf --homedir "$GNUPGHOME" --kill all >/dev/null 2>&1 || true
    if [[ "${KEEP_TEST:-0}" == 1 ]]; then
        echo "保留测试目录：$WORK" >&2
    else
        rm -rf -- "$WORK"
    fi
}
trap cleanup EXIT

command -v gpg >/dev/null 2>&1 || fail "需要 gpg 才能跑签名测试"
command -v sha256sum >/dev/null 2>&1 || fail "需要 sha256sum"

# ---- 0. bash -n ----------------------------------------------------------
note "0/6 bash -n 所有 shell 脚本"
mapfile -t SCRIPTS < <(find scripts packaging -type f -name '*.sh' -print | sort)
[[ "${#SCRIPTS[@]}" -gt 0 ]] || fail "没有找到 shell 脚本"
for f in "${SCRIPTS[@]}"; do
    bash -n "$f" || fail "bash -n 失败：$f"
done
pass "bash -n 通过（${#SCRIPTS[@]} 个脚本）"

# ---- 1. 一次性 GPG key ---------------------------------------------------
note "1/6 生成临时 GPG key"
if ! gpg --batch --pinentry-mode loopback --passphrase '' \
    --quick-generate-key "xtervo release test <release-test@example.invalid>" \
    rsa2048 sign 1d >"$WORK/keygen.log" 2>&1; then
    cat "$WORK/keygen.log" >&2
    fail "临时 GPG key 生成失败"
fi
KEY_FPR="$(gpg --batch --with-colons --list-keys |
    awk -F: '$1 == "fpr" { print $10; exit }')"
[[ -n "$KEY_FPR" ]] || fail "无法读取临时 key 指纹"
gpg --batch --armor --export "$KEY_FPR" >"$WORK/release-signing-key.asc" ||
    fail "导出临时公钥失败"
pass "临时 key：$KEY_FPR"
assert_file "$WORK/release-signing-key.asc" "临时公钥已导出"

# 口令保护的 key，用于覆盖 XTERVO_GPG_PASSPHRASE 路径。
if ! gpg --batch --pinentry-mode loopback --passphrase 'signing-test-pass' \
    --quick-generate-key "xtervo passphrase test <release-pass@example.invalid>" \
    rsa2048 sign 1d >"$WORK/keygen-pass.log" 2>&1; then
    cat "$WORK/keygen-pass.log" >&2
    fail "口令保护 key 生成失败"
fi
PASS_FPR="$(gpg --batch --with-colons --list-keys |
    awk -F: '$1 == "fpr" && $10 != "'"$KEY_FPR"'" { print $10; exit }')"
[[ -n "$PASS_FPR" ]] || fail "无法读取口令保护 key 指纹"
gpg --batch --armor --export "$PASS_FPR" >"$WORK/release-signing-key-pass.asc" ||
    fail "导出口令保护 key 公钥失败"

# ---- 2. package.sh：签名 + checksum-only + 失败路径 ----------------------
note "2/6 package.sh 可选签名"
FAKE="$WORK/fake-repo"
mkdir -p "$FAKE/scripts" "$FAKE/target/release"
cp "$ROOT/scripts/package.sh" "$FAKE/scripts/package.sh"
chmod 755 "$FAKE/scripts/package.sh"
cat >"$FAKE/Cargo.toml" <<'EOF'
[workspace.package]
version = "9.9.9"
EOF
printf '#!/bin/sh\nexit 0\n' >"$FAKE/target/release/xtervo"
chmod 755 "$FAKE/target/release/xtervo"

package_fake() { # <dist-dir> <log> [env assignments...]
    local dist=$1 log=$2
    shift 2
    env -u XTERVO_SIGNING_KEY -u XTERVO_GPG_HOMEDIR -u XTERVO_GPG_PASSPHRASE \
        GIT_CEILING_DIRECTORIES="$WORK" GNUPGHOME="$GNUPGHOME" \
        SKIP_BUILD=1 SKIP_SMOKE=1 SKIP_TAR=1 SKIP_DEB=1 STRIP=true \
        XTERVO_DIST="$dist" "$@" "$FAKE/scripts/package.sh" >"$log" 2>&1
}

DIST_SIGNED="$WORK/dist-signed"
if ! package_fake "$DIST_SIGNED" "$WORK/package-sign.log" \
    XTERVO_SIGNING_KEY="$KEY_FPR" XTERVO_GPG_HOMEDIR="$GNUPGHOME"; then
    cat "$WORK/package-sign.log" >&2
    fail "package.sh 签名路径失败"
fi
assert_file "$DIST_SIGNED/SHA256SUMS" "package.sh 生成 SHA256SUMS"
assert_file "$DIST_SIGNED/SHA256SUMS.asc" "package.sh 生成 SHA256SUMS.asc"
assert_contains "$DIST_SIGNED/SHA256SUMS.asc" "BEGIN PGP SIGNATURE" "签名为 ASCII-armored detached"
(
    cd "$DIST_SIGNED"
    sha256sum -c SHA256SUMS >/dev/null
) && pass "签名产物校验和自检通过" || fail "签名产物校验和自检失败"

VERIFY_HOME="$WORK/verify-gnupg"
mkdir -m 700 "$VERIFY_HOME"
gpg --batch --homedir "$VERIFY_HOME" --import "$WORK/release-signing-key.asc" \
    >/dev/null 2>&1 || fail "导入公钥到独立 keyring 失败"
gpg --batch --homedir "$VERIFY_HOME" \
    --verify "$DIST_SIGNED/SHA256SUMS.asc" "$DIST_SIGNED/SHA256SUMS" \
    >/dev/null 2>&1 && pass "独立 keyring 用公钥验签通过" || fail "独立 keyring 验签失败"

DIST_PLAIN="$WORK/dist-plain"
if ! package_fake "$DIST_PLAIN" "$WORK/package-plain.log"; then
    cat "$WORK/package-plain.log" >&2
    fail "package.sh checksum-only 路径失败"
fi
assert_file "$DIST_PLAIN/SHA256SUMS" "未配置 key 时仍生成 SHA256SUMS"
assert_no_file "$DIST_PLAIN/SHA256SUMS.asc" "未配置 key 时不生成 SHA256SUMS.asc"
assert_contains "$WORK/package-plain.log" "签名        未启用" "package.sh 明确提示签名未启用"

DIST_PASS="$WORK/dist-pass"
if ! package_fake "$DIST_PASS" "$WORK/package-pass.log" \
    XTERVO_SIGNING_KEY="$PASS_FPR" XTERVO_GPG_PASSPHRASE='signing-test-pass'; then
    cat "$WORK/package-pass.log" >&2
    fail "带口令 key 的签名路径失败"
fi
assert_file "$DIST_PASS/SHA256SUMS.asc" "口令保护 key 生成 .asc"
gpg --batch --homedir "$VERIFY_HOME" --import "$WORK/release-signing-key-pass.asc" \
    >/dev/null 2>&1 || fail "导入口令 key 公钥失败"
gpg --batch --homedir "$VERIFY_HOME" \
    --verify "$DIST_PASS/SHA256SUMS.asc" "$DIST_PASS/SHA256SUMS" \
    >/dev/null 2>&1 && pass "口令 key 签名可验" || fail "口令 key 签名验证失败"

DIST_BADKEY="$WORK/dist-badkey"
if package_fake "$DIST_BADKEY" "$WORK/package-badkey.log" \
    XTERVO_SIGNING_KEY='NO_SUCH_KEY_IN_KEYRING'; then
    fail "不存在的签名 key 竟然打包成功"
else
    pass "不存在的签名 key 使 package.sh 失败（fail closed）"
fi
assert_no_file "$DIST_BADKEY/SHA256SUMS.asc" "签名失败不留 .asc"

# ---- 3. 构造可离线分发的假 release --------------------------------------
note "3/6 构造本地假 release（fake curl）"
VERSION="9.9.9"
TARBALL="xtervo-$VERSION-linux-x86_64.tar.gz"
REL="$WORK/release"
STAGE_PARENT="$WORK/stage"
STAGE="$STAGE_PARENT/xtervo-$VERSION-linux-x86_64"
mkdir -p "$REL" "$STAGE"
cat >"$STAGE/install.sh" <<'SH'
#!/bin/sh
set -eu
prefix=""
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) [ $# -ge 2 ] || exit 2; prefix=$2; shift 2 ;;
        *) shift ;;
    esac
done
[ -n "$prefix" ] || exit 2
mkdir -p "$prefix/bin"
cat >"$prefix/bin/xtervo" <<'EOF'
#!/bin/sh
printf 'xtervo 9.9.9\n'
EOF
chmod 755 "$prefix/bin/xtervo"
SH
chmod 755 "$STAGE/install.sh"
tar -czf "$REL/$TARBALL" -C "$STAGE_PARENT" "xtervo-$VERSION-linux-x86_64"
(
    cd "$REL"
    sha256sum "$TARBALL" >SHA256SUMS
    gpg --batch --yes --armor --detach-sign --local-user "$KEY_FPR" \
        --output SHA256SUMS.asc SHA256SUMS
)

mkdir -p "$WORK/bin" "$WORK/tmp"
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

run_install() { # <release-dir> <prefix> <log> [env assignments...]
    local rel=$1 prefix=$2 log=$3
    shift 3
    env -u XTERVO_GPG_KEY_FILE -u XTERVO_GPG_KEY -u XTERVO_GPG_FINGERPRINT \
        PATH="$WORK/bin:$PATH" FAKE_RELEASES="$rel" TMPDIR="$WORK/tmp" \
        XTERVO_VERSION="$VERSION" "$@" \
        sh "$ROOT/scripts/install-release.sh" --prefix "$prefix" >"$log" 2>&1
}

# ---- 4. install-release：好签名 -----------------------------------------
note "4/6 install-release.sh 好签名 + 指纹固定"
PREFIX_OK="$WORK/prefix-ok"
if run_install "$REL" "$PREFIX_OK" "$WORK/install-ok.log" \
    XTERVO_GPG_KEY_FILE="$WORK/release-signing-key.asc" \
    XTERVO_GPG_FINGERPRINT="$KEY_FPR"; then
    pass "配置固定公钥 + 好签名时安装成功"
else
    cat "$WORK/install-ok.log" >&2
    fail "好签名安装失败"
fi
assert_exec "$PREFIX_OK/bin/xtervo" "好签名安装后 bin/xtervo 可执行"
assert_contains "$WORK/install-ok.log" "GPG 签名校验通过" "安装器打印验签通过"
assert_contains "$WORK/install-ok.log" "SHA-256 校验通过" "安装器仍校验 SHA-256"

# ---- 5. install-release：坏签名 / 缺签名 / 指纹不符 ----------------------
note "5/6 install-release.sh fail closed"
REL_BAD="$WORK/release-bad"
mkdir -p "$REL_BAD"
cp -a "$REL/." "$REL_BAD/"
printf '\n# tampered after signing\n' >>"$REL_BAD/SHA256SUMS"
PREFIX_BAD="$WORK/prefix-bad"
if run_install "$REL_BAD" "$PREFIX_BAD" "$WORK/install-bad.log" \
    XTERVO_GPG_KEY_FILE="$WORK/release-signing-key.asc"; then
    fail "坏签名竟然安装成功"
else
    pass "坏签名导致安装失败（fail closed）"
fi
assert_no_file "$PREFIX_BAD/bin/xtervo" "坏签名不写入 prefix"
assert_contains "$WORK/install-bad.log" "签名校验失败" "安装器明确报告签名校验失败"

REL_MISSING="$WORK/release-missing"
mkdir -p "$REL_MISSING"
cp -a "$REL/." "$REL_MISSING/"
rm -f "$REL_MISSING/SHA256SUMS.asc"
PREFIX_MISSING="$WORK/prefix-missing"
if run_install "$REL_MISSING" "$PREFIX_MISSING" "$WORK/install-missing.log" \
    XTERVO_GPG_KEY_FILE="$WORK/release-signing-key.asc"; then
    fail "配置公钥但缺 .asc 竟然安装成功"
else
    pass "配置公钥但缺 .asc 时拒绝安装（fail closed）"
fi
assert_no_file "$PREFIX_MISSING/bin/xtervo" "缺签名不写入 prefix"
assert_contains "$WORK/install-missing.log" "下载 SHA256SUMS.asc 失败" "安装器报告缺 .asc"

PREFIX_FPR="$WORK/prefix-fpr"
if run_install "$REL" "$PREFIX_FPR" "$WORK/install-fpr.log" \
    XTERVO_GPG_KEY_FILE="$WORK/release-signing-key.asc" \
    XTERVO_GPG_FINGERPRINT="0000000000000000000000000000000000000000"; then
    fail "指纹不匹配竟然安装成功"
else
    pass "签名指纹不匹配时拒绝安装"
fi
assert_no_file "$PREFIX_FPR/bin/xtervo" "指纹不匹配不写入 prefix"
assert_contains "$WORK/install-fpr.log" "签名指纹不匹配" "安装器报告指纹不匹配"

# ---- 6. checksum-only：未配置公钥 ---------------------------------------
note "6/6 install-release.sh checksum-only（未配置公钥）"
PREFIX_PLAIN="$WORK/prefix-plain"
if run_install "$REL" "$PREFIX_PLAIN" "$WORK/install-plain.log"; then
    pass "未配置公钥时保持 checksum-only 安装"
else
    cat "$WORK/install-plain.log" >&2
    fail "未配置公钥时安装失败"
fi
assert_exec "$PREFIX_PLAIN/bin/xtervo" "checksum-only 安装后 bin/xtervo 可执行"
assert_contains "$WORK/install-plain.log" "未配置公钥" "安装器明确说明未配置公钥"
assert_contains "$WORK/install-plain.log" "不验证发布者身份" "安装器明确说明不验证来源"

# 内联公钥 env（而不是文件）也必须工作。
note "附加：XTERVO_GPG_KEY 内联公钥"
PREFIX_INLINE="$WORK/prefix-inline"
if run_install "$REL" "$PREFIX_INLINE" "$WORK/install-inline.log" \
    XTERVO_GPG_KEY="$(cat "$WORK/release-signing-key.asc")"; then
    pass "内联 armored 公钥验签成功"
else
    cat "$WORK/install-inline.log" >&2
    fail "内联公钥验签失败"
fi

# manifest 至少要是合法 YAML，并声明 app id/runtime/command。flatpak-builder
# 不要求存在；没有 PyYAML 时明确 SKIP。
note "附加：Flatpak manifest YAML"
MANIFEST="$ROOT/packaging/flatpak/io.github.HeyTycho.Xtervo.yaml"
if python3 -c 'import yaml' >/dev/null 2>&1; then
    if python3 - "$MANIFEST" <<'PY'
import sys
import yaml

with open(sys.argv[1], encoding="utf-8") as f:
    data = yaml.safe_load(f)
assert data["app-id"] == "io.github.HeyTycho.Xtervo"
assert data["runtime"]
assert data["runtime-version"]
assert data["command"] == "xtervo"
assert data["modules"]
PY
    then
        pass "Flatpak manifest 是合法 YAML 且含 app-id/runtime/command"
    else
        fail "Flatpak manifest YAML 校验失败：$MANIFEST"
    fi
else
    echo "  SKIP  PyYAML 未安装，跳过 manifest YAML 解析"
fi

note "结果"
printf '  %d 项检查通过，0 失败\n' "$CHECKS"
if [[ "${KEEP_TEST:-0}" != 1 ]]; then
    echo "  临时目录由 trap 清理；KEEP_TEST=1 可保留日志/公钥"
fi
