#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 离线自动更新 / 本地崩溃报告 CLI 冒烟（不联网、不发布、不改系统）。
#
# 覆盖：
#   - --help/--version 无日志/状态副作用，帮助包含更新选项；
#   - --check-update：有新版本 / 已是最新 / 远端更旧 / 坏 API/asset/tag；
#     全程不写 prefix、HOME、XDG state、TMPDIR；
#   - --update / --check-update --install：真实 scripts/install.sh 包安装 →
#     升级 → --rollback 保留；最小根目录 install.sh 包；
#   - 固定 GPG 公钥（XTERVO_GPG_KEY_FILE / XTERVO_GPG_KEY + 指纹）：
#     好签名成功；缺 .asc、坏签名、指纹不匹配、非法指纹、签名有效但
#     校验和不符都拒绝安装；未配置公钥明确提示只校验 SHA-256；
#   - 缺 asset / 缺 SHA256SUMS / 坏校验和 / 网络失败（fake curl timeout）；
#   - 版本相等/更旧时 --update 不下载不安装；
#   - 本地崩溃报告：diag env/crash 只读暴露；下次 --diagnose 输出 [crash]
#     未读提示并写入日志，已读后不再提示。
#
# 用法：
#   XTERVO_BIN=target/release/xtervo ./scripts/test_update_local.sh
#   XTERVO_BIN=/path/to/xtervo KEEP_TEST=1 ./scripts/test_update_local.sh
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
BIN="${XTERVO_BIN:-$ROOT/target/release/xtervo}"
if [[ ! -x "$BIN" ]]; then
    echo "!! 找不到可执行文件：$BIN（先构建 release 或设置 XTERVO_BIN）" >&2
    exit 1
fi
BIN="$(readlink -f -- "$BIN")"
command -v curl >/dev/null 2>&1 || { echo "!! 需要 curl" >&2; exit 1; }
command -v sha256sum >/dev/null 2>&1 || { echo "!! 需要 sha256sum" >&2; exit 1; }
command -v gpg >/dev/null 2>&1 || { echo "!! 需要 gpg 生成一次性测试 key" >&2; exit 1; }
command -v gpgv >/dev/null 2>&1 || { echo "!! 需要 gpgv" >&2; exit 1; }
command -v tar >/dev/null 2>&1 || { echo "!! 需要 tar" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/xtervo-update-test.XXXXXX")"
chmod 755 "$WORK"
export GNUPGHOME="$WORK/gnupg"
mkdir -m 700 "$GNUPGHOME"
mkdir -p "$WORK/tmp" "$WORK/home" "$WORK/state" "$WORK/api" "$WORK/fakebin"
chmod 700 "$WORK/tmp"
CHECKS=0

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
assert_no_file() { [[ ! -e "$1" ]] && pass "$2" || fail "$2（不应存在 $1）"; }
assert_contains() { grep -qF -- "$2" "$1" && pass "$3" || fail "$3（$1 不含 $2）"; }
assert_not_contains() { ! grep -qF -- "$2" "$1" && pass "$3" || fail "$3（$1 不应含 $2）"; }
assert_empty_dir() {
    local found
    found="$(find "$1" -mindepth 1 -print -quit 2>/dev/null || true)"
    [[ -z "$found" ]] && pass "$2" || fail "$2（$1 仍含 $found）"
}
cleanup() {
    gpgconf --homedir "$GNUPGHOME" --kill all >/dev/null 2>&1 || true
    if [[ "${KEEP_TEST:-0}" == 1 ]]; then
        echo "保留测试目录：$WORK" >&2
    else
        rm -rf -- "$WORK"
    fi
}
trap cleanup EXIT

CURRENT="$("$BIN" --version 2>/dev/null | sed -n '1s/^xtervo  *//p' | awk '{print $1}')"
[[ -n "$CURRENT" ]] || fail "无法读取当前 xtervo 版本"
NEW="9.9.9"
NEWER="9.9.10"
OLDER="0.0.1"
echo "被测二进制：$BIN（当前版本 $CURRENT）"

write_fake_binary() { # <path> <version>
    local path=$1 version=$2
    cat >"$path" <<BIN_EOF
#!/bin/sh
case "\${1:-}" in
  --version)
    printf 'xtervo ${version}\\ncommit:  deadbeefcafe\\nbuilt:   2030-01-01T00:00:00Z\\ntarget:  x86_64-unknown-linux-gnu\\n'
    exit 0
    ;;
  --help)
    printf 'xtervo ${version} (test fixture)\\n'
    exit 0
    ;;
esac
printf '!! xtervo ${version} test fixture only supports --version/--help\\n' >&2
exit 1
BIN_EOF
    chmod 755 "$path"
}

make_payload_release() { # <version> <out-release-dir>
    local version=$1 out=$2
    local parent="$WORK/stage-$version"
    local stage="$parent/xtervo-$version-linux-x86_64"
    rm -rf -- "$parent"
    mkdir -p "$stage/share/applications" \
        "$stage/share/icons/hicolor/512x512/apps" \
        "$stage/share/icons/hicolor/64x64/apps"
    cp "$ROOT/scripts/install.sh" "$stage/install.sh"
    write_fake_binary "$stage/xtervo" "$version"
    cp "$ROOT/LICENSE" "$stage/LICENSE"
    cp "$ROOT/README.md" "$stage/README.md"
    cp "$ROOT/THIRD_PARTY_NOTICES.md" "$stage/THIRD_PARTY_NOTICES.md"
    cp "$ROOT/docs/LICENSING.md" "$stage/LICENSING.md"
    cp "$ROOT/packaging/xtervo.desktop" "$stage/share/applications/xtervo.desktop"
    cp "$ROOT/assets/icon.png" "$stage/share/icons/hicolor/512x512/apps/xtervo.png"
    cp "$ROOT/assets/icon-small.png" "$stage/share/icons/hicolor/64x64/apps/xtervo.png"
    mkdir -p "$out"
    tar -czf "$out/xtervo-$version-linux-x86_64.tar.gz" -C "$parent" "xtervo-$version-linux-x86_64"
    (cd "$out" && sha256sum "xtervo-$version-linux-x86_64.tar.gz" >SHA256SUMS)
}

make_minimal_release() { # <version> <out-release-dir> [top-dir]
    local version=$1 out=$2 top=${3:-0}
    local stage="$WORK/min-$version"
    rm -rf -- "$stage"
    mkdir -p "$stage"
    cat >"$stage/install.sh" <<MIN_EOF
#!/bin/sh
set -eu
prefix=""
while [ \$# -gt 0 ]; do
  case "\$1" in
    --prefix) [ \$# -ge 2 ] || exit 2; prefix=\$2; shift 2 ;;
    *) shift ;;
  esac
done
[ -n "\$prefix" ] || exit 2
mkdir -p "\$prefix"
printf 'harmless install ${version}\\n' > "\$prefix/harmless-installed"
MIN_EOF
    chmod 755 "$stage/install.sh"
    mkdir -p "$out"
    if [[ "$top" == 1 ]]; then
        local parent="$WORK/min-top-$version"
        rm -rf -- "$parent"
        mkdir -p "$parent/xtervo-$version-linux-x86_64"
        cp "$stage/install.sh" "$parent/xtervo-$version-linux-x86_64/install.sh"
        tar -czf "$out/xtervo-$version-linux-x86_64.tar.gz" -C "$parent" "xtervo-$version-linux-x86_64"
    else
        tar -czf "$out/xtervo-$version-linux-x86_64.tar.gz" -C "$stage" install.sh
    fi
    (cd "$out" && sha256sum "xtervo-$version-linux-x86_64.tar.gz" >SHA256SUMS)
}

make_api() { # <name> <version>
    local name=$1 version=$2
    local path="$WORK/api/$name.json"
    cat >"$path" <<API_EOF
{"tag_name":"v$version","assets":[{"name":"xtervo-$version-linux-x86_64.tar.gz","browser_download_url":"https://example.invalid/never-used"},{"name":"SHA256SUMS"},{"name":"SHA256SUMS.asc"}]}
API_EOF
    printf '%s\n' "$path"
}

run_xtervo() { # <log> <api-url-or-empty> [ENV=V ...] -- <args...>
    local api=$2
    shift 2
    local -a env_args=(env -i PATH="$PATH" HOME="$WORK/home" XDG_STATE_HOME="$WORK/state" TMPDIR="$WORK/tmp")
    if [[ -n "$api" ]]; then
        env_args+=(XTERVO_UPDATE_API_URL="$api")
    fi
    while [[ $# -gt 0 && "$1" != "--" ]]; do
        env_args+=("$1")
        shift
    done
    [[ "${1:-}" == "--" ]] && shift
    "${env_args[@]}" "$BIN" "$@"
}

expect_ok() { # <log> <description> <cmd...>
    local log=$1 desc=$2
    shift 2
    if "$@" >"$log" 2>&1; then
        pass "$desc"
    else
        cat "$log" >&2 || true
        fail "$desc"
    fi
}

expect_fail() { # <log> <description> <cmd...>
    local log=$1 desc=$2
    shift 2
    if "$@" >"$log" 2>&1; then
        cat "$log" >&2 || true
        fail "$desc（不应成功）"
    else
        pass "$desc"
    fi
}

# 一次性 GPG key（密码为空，只在临时 GNUPGHOME 使用）。
if ! gpg --batch --pinentry-mode loopback --passphrase '' \
    --quick-generate-key "xtervo update test <update-test@example.invalid>" \
    rsa2048 sign 1d >"$WORK/keygen.log" 2>&1; then
    cat "$WORK/keygen.log" >&2
    fail "临时 GPG key 生成失败"
fi
KEY_FPR="$(gpg --batch --with-colons --list-keys 2>/dev/null |
    awk -F: '$1 == "fpr" { print $10; exit }')"
[[ -n "$KEY_FPR" ]] || fail "无法读取临时 key 指纹"
gpg --batch --armor --export "$KEY_FPR" >"$WORK/release-key.asc" 2>/dev/null ||
    fail "导出临时公钥失败"

# ---- 1. help / version 无副作用 -----------------------------------------
note "1/10 help/version 与无副作用"
expect_ok "$WORK/help.log" "--help 可用" \
    env -i PATH="$PATH" HOME="$WORK/help-home" XDG_STATE_HOME="$WORK/help-state" \
    "$BIN" --help
assert_contains "$WORK/help.log" "--check-update" "帮助列出 --check-update"
assert_contains "$WORK/help.log" "--update" "帮助列出 --update"
assert_no_file "$WORK/help-home" "--help 不创建 HOME"
assert_no_file "$WORK/help-state" "--help 不创建 XDG state"
expect_ok "$WORK/version.log" "--version 可用" \
    env -i PATH="$PATH" HOME="$WORK/ver-home" XDG_STATE_HOME="$WORK/ver-state" \
    "$BIN" --version
assert_contains "$WORK/version.log" "xtervo $CURRENT" "--version 输出当前版本"
assert_no_file "$WORK/ver-home" "--version 不创建 HOME"
assert_no_file "$WORK/ver-state" "--version 不创建 XDG state"

# ---- 2. --check-update ---------------------------------------------------
note "2/10 --check-update"
API_NEW="$(make_api new "$NEW")"
API_EQUAL="$(make_api equal "$CURRENT")"
API_OLD="$(make_api old "$OLDER")"
CHECK_PREFIX="$WORK/check-prefix"
expect_ok "$WORK/check-new.log" "--check-update 发现新版本" \
    env -i PATH="$PATH" HOME="$WORK/check-home" XDG_STATE_HOME="$WORK/check-state" \
    TMPDIR="$WORK/tmp" XTERVO_UPDATE_API_URL="file://$API_NEW" \
    XTERVO_PREFIX="$CHECK_PREFIX" "$BIN" --check-update
assert_contains "$WORK/check-new.log" "有可用更新" "check 提示有可用更新"
assert_contains "$WORK/check-new.log" "$NEW" "check 输出新版本号"
assert_no_file "$CHECK_PREFIX" "--check-update 不创建 prefix"
assert_no_file "$WORK/check-home" "--check-update 不创建 HOME"
assert_no_file "$WORK/check-state" "--check-update 不创建 XDG state"
assert_empty_dir "$WORK/tmp" "--check-update 清理临时目录"

expect_ok "$WORK/check-equal.log" "--check-update 版本相等" \
    env -i PATH="$PATH" HOME="$WORK/check-home" XDG_STATE_HOME="$WORK/check-state" \
    TMPDIR="$WORK/tmp" XTERVO_UPDATE_API_URL="file://$API_EQUAL" \
    "$BIN" --check-update
assert_contains "$WORK/check-equal.log" "已是最新版本" "check 版本相等提示已是最新"
assert_not_contains "$WORK/check-equal.log" "有可用更新" "check 版本相等不提示更新"

expect_ok "$WORK/check-old.log" "--check-update 远端更旧" \
    env -i PATH="$PATH" HOME="$WORK/check-home" XDG_STATE_HOME="$WORK/check-state" \
    TMPDIR="$WORK/tmp" XTERVO_UPDATE_API_URL="file://$API_OLD" \
    "$BIN" --check-update
assert_contains "$WORK/check-old.log" "无需更新" "check 远端更旧提示无需更新"

printf 'not json\n' >"$WORK/api/bad-json.json"
expect_fail "$WORK/check-bad-json.log" "--check-update 拒绝非法 JSON API" \
    env -i PATH="$PATH" HOME="$WORK/check-home" XDG_STATE_HOME="$WORK/check-state" \
    TMPDIR="$WORK/tmp" XTERVO_UPDATE_API_URL="file://$WORK/api/bad-json.json" \
    "$BIN" --check-update
assert_contains "$WORK/check-bad-json.log" "JSON" "坏 API 错误可读"

printf '{"tag_name":"v../../evil"}\n' >"$WORK/api/bad-tag.json"
expect_fail "$WORK/check-bad-tag.log" "--check-update 拒绝非法 tag" \
    env -i PATH="$PATH" HOME="$WORK/check-home" XDG_STATE_HOME="$WORK/check-state" \
    TMPDIR="$WORK/tmp" XTERVO_UPDATE_API_URL="file://$WORK/api/bad-tag.json" \
    "$BIN" --check-update
assert_contains "$WORK/check-bad-tag.log" "不合法" "非法 tag 错误可读"

printf '{"tag_name":"v9.9.9","assets":[{"name":"../evil"}]}\n' >"$WORK/api/bad-asset.json"
expect_fail "$WORK/check-bad-asset.log" "--check-update 拒绝非法 asset 名" \
    env -i PATH="$PATH" HOME="$WORK/check-home" XDG_STATE_HOME="$WORK/check-state" \
    TMPDIR="$WORK/tmp" XTERVO_UPDATE_API_URL="file://$WORK/api/bad-asset.json" \
    "$BIN" --check-update
assert_contains "$WORK/check-bad-asset.log" "asset" "非法 asset 错误可读"

expect_fail "$WORK/check-missing-api.log" "--check-update 网络/缺失 API 失败非零" \
    env -i PATH="$PATH" HOME="$WORK/check-home" XDG_STATE_HOME="$WORK/check-state" \
    TMPDIR="$WORK/tmp" XTERVO_UPDATE_API_URL="file://$WORK/api/no-such-file.json" \
    "$BIN" --check-update
assert_contains "$WORK/check-missing-api.log" "release API" "缺失 API 错误可读"
assert_empty_dir "$WORK/tmp" "失败路径也清理临时目录"

# ---- 3. 真实安装器包：安装 → 升级 → 回滚 --------------------------------
note "3/10 --update 安装/升级/回滚（真实 scripts/install.sh）"
PLAIN_BASE="$WORK/rel-plain"
make_payload_release "$NEW" "$PLAIN_BASE/v$NEW"
make_payload_release "$NEWER" "$PLAIN_BASE/v$NEWER"
API_NEWER="$(make_api newer "$NEWER")"
PREFIX1="$WORK/prefix1"
expect_ok "$WORK/update-plain.log" "--update 从 checksum-only release 安装" \
    run_xtervo "$WORK/update-plain.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$PLAIN_BASE" -- \
    --update --prefix "$PREFIX1"
assert_contains "$WORK/update-plain.log" "SHA-256 校验通过" "更新器校验 SHA-256"
assert_contains "$WORK/update-plain.log" "未配置公钥" "未配置公钥时明确提示"
assert_contains "$WORK/update-plain.log" "完成" "更新完成提示"
assert_file "$PREFIX1/bin/xtervo" "安装后 bin/xtervo 存在"
[[ -x "$PREFIX1/bin/xtervo" ]] && pass "安装后 bin/xtervo 可执行" || fail "bin/xtervo 不可执行"
V1="$("$PREFIX1/bin/xtervo" --version | sed -n '1p')"
[[ "$V1" == "xtervo $NEW" ]] && pass "首次更新安装版本为 $NEW" || fail "安装版本不对：$V1"

expect_ok "$WORK/update-upgrade.log" "--update 升级并保留上一版" \
    run_xtervo "$WORK/update-upgrade.log" "file://$API_NEWER" \
    XTERVO_RELEASE_BASE_URL="file://$PLAIN_BASE" XTERVO_PREFIX="$PREFIX1" -- \
    --update
V2="$("$PREFIX1/bin/xtervo" --version | sed -n '1p')"
[[ "$V2" == "xtervo $NEWER" ]] && pass "升级后版本为 $NEWER（XTERVO_PREFIX）" || fail "升级版本不对：$V2"
assert_file "$PREFIX1/lib/xtervo/previous/xtervo" "上一版二进制保留"

expect_ok "$WORK/rollback.log" "安装器 --rollback 可用（回滚保留）" \
    "$PREFIX1/lib/xtervo/install.sh" --rollback --prefix "$PREFIX1"
V3="$("$PREFIX1/bin/xtervo" --version | sed -n '1p')"
[[ "$V3" == "xtervo $NEW" ]] && pass "回滚后版本回到 $NEW" || fail "回滚版本不对：$V3"

# ---- 4. 最小根目录 install.sh + GPG 验签 --------------------------------
note "4/10 最小包与 GPG 验签"
SIGNED_BASE="$WORK/rel-signed"
make_minimal_release "$NEW" "$SIGNED_BASE/v$NEW"
(
    cd "$SIGNED_BASE/v$NEW"
    gpg --batch --yes --armor --detach-sign --local-user "$KEY_FPR" \
        --output SHA256SUMS.asc SHA256SUMS 2>/dev/null
)
PREFIX_MIN="$WORK/prefix-min"
expect_ok "$WORK/update-gpg.log" "GPG 好签名 + 正确指纹安装最小根目录 install.sh 包" \
    run_xtervo "$WORK/update-gpg.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$SIGNED_BASE" \
    XTERVO_GPG_KEY_FILE="$WORK/release-key.asc" \
    XTERVO_GPG_FINGERPRINT="$KEY_FPR" -- \
    --update --prefix "$PREFIX_MIN"
assert_contains "$WORK/update-gpg.log" "GPG 签名校验通过" "更新器打印 GPG 验签通过"
assert_contains "$WORK/update-gpg.log" "SHA-256 校验通过" "验签后仍校验 SHA-256"
assert_file "$PREFIX_MIN/harmless-installed" "最小包 install.sh 被执行"
assert_contains "$PREFIX_MIN/harmless-installed" "harmless install $NEW" "install.sh 收到 --prefix"

PREFIX_INLINE="$WORK/prefix-inline"
expect_ok "$WORK/update-gpg-inline.log" "GPG 内联公钥 + 精确版本目录 base URL 成功" \
    run_xtervo "$WORK/update-gpg-inline.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$SIGNED_BASE/v$NEW" \
    XTERVO_GPG_KEY="$(cat "$WORK/release-key.asc")" -- \
    --update --prefix "$PREFIX_INLINE"
assert_file "$PREFIX_INLINE/harmless-installed" "内联公钥/直接 base URL 安装成功"

# ---- 5. GPG / 校验和失败必须拒绝 ----------------------------------------
note "5/10 GPG / 校验和 fail closed"
PREFIX_BAD="$WORK/prefix-bad"

REL_NOASC="$WORK/rel-noasc/v$NEW"
mkdir -p "$WORK/rel-noasc"
cp -a "$SIGNED_BASE/v$NEW" "$REL_NOASC"
rm -f "$REL_NOASC/SHA256SUMS.asc"
expect_fail "$WORK/gpg-missing.log" "配置公钥但缺 SHA256SUMS.asc 拒绝安装" \
    run_xtervo "$WORK/gpg-missing.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-noasc" \
    XTERVO_GPG_KEY_FILE="$WORK/release-key.asc" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/gpg-missing.log" "SHA256SUMS.asc" "缺签名错误可读"
assert_not_contains "$WORK/gpg-missing.log" "SHA-256 校验通过" "缺签名不进入校验通过"
assert_no_file "$PREFIX_BAD" "缺签名不创建 prefix"

REL_BADSIG="$WORK/rel-badsig/v$NEW"
mkdir -p "$WORK/rel-badsig"
cp -a "$SIGNED_BASE/v$NEW" "$REL_BADSIG"
printf '# tampered\n' >>"$REL_BADSIG/SHA256SUMS"
expect_fail "$WORK/gpg-badsig.log" "SHA256SUMS 被篡改（坏签名）拒绝安装" \
    run_xtervo "$WORK/gpg-badsig.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-badsig" \
    XTERVO_GPG_KEY_FILE="$WORK/release-key.asc" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/gpg-badsig.log" "签名校验失败" "坏签名错误可读"
assert_no_file "$PREFIX_BAD" "坏签名不创建 prefix"

expect_fail "$WORK/gpg-wrong-fpr.log" "指纹不匹配拒绝安装" \
    run_xtervo "$WORK/gpg-wrong-fpr.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$SIGNED_BASE" \
    XTERVO_GPG_KEY_FILE="$WORK/release-key.asc" \
    XTERVO_GPG_FINGERPRINT="0000000000000000000000000000000000000000" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/gpg-wrong-fpr.log" "指纹不匹配" "指纹不匹配错误可读"
assert_no_file "$PREFIX_BAD" "指纹不匹配不创建 prefix"

expect_fail "$WORK/gpg-bad-fpr.log" "非法指纹格式拒绝安装" \
    run_xtervo "$WORK/gpg-bad-fpr.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$SIGNED_BASE" \
    XTERVO_GPG_KEY_FILE="$WORK/release-key.asc" \
    XTERVO_GPG_FINGERPRINT="not-a-fingerprint" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/gpg-bad-fpr.log" "40 位" "非法指纹错误可读"
assert_no_file "$PREFIX_BAD" "非法指纹不创建 prefix"

REL_BADHASH="$WORK/rel-badhash/v$NEW"
mkdir -p "$WORK/rel-badhash"
cp -a "$SIGNED_BASE/v$NEW" "$REL_BADHASH"
sed -i 's/^[0-9a-fA-F]\{64\}/0000000000000000000000000000000000000000000000000000000000000000/' \
    "$REL_BADHASH/SHA256SUMS"
(
    cd "$REL_BADHASH"
    gpg --batch --yes --armor --detach-sign --local-user "$KEY_FPR" \
        --output SHA256SUMS.asc SHA256SUMS 2>/dev/null
)
expect_fail "$WORK/gpg-badhash.log" "签名有效但 SHA-256 不符仍拒绝安装" \
    run_xtervo "$WORK/gpg-badhash.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-badhash" \
    XTERVO_GPG_KEY_FILE="$WORK/release-key.asc" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/gpg-badhash.log" "GPG 签名校验通过" "坏校验和场景签名本身通过"
assert_contains "$WORK/gpg-badhash.log" "SHA-256 校验失败" "校验和失败错误可读"
assert_no_file "$PREFIX_BAD" "校验和失败不创建 prefix"

REL_PLAIN_BADHASH="$WORK/rel-plain-badhash/v$NEW"
mkdir -p "$WORK/rel-plain-badhash"
make_minimal_release "$NEW" "$REL_PLAIN_BADHASH"
sed -i 's/^[0-9a-fA-F]\{64\}/ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff/' \
    "$REL_PLAIN_BADHASH/SHA256SUMS"
expect_fail "$WORK/plain-badhash.log" "未配置公钥时坏 SHA-256 也拒绝安装" \
    run_xtervo "$WORK/plain-badhash.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-plain-badhash" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/plain-badhash.log" "SHA-256 校验失败" "明文坏校验和错误可读"
assert_no_file "$PREFIX_BAD" "明文坏校验和不创建 prefix"

# ---- 6. 缺失 asset / SHA256SUMS / 网络失败 ------------------------------
note "6/10 缺失 asset / 网络失败"
REL_NOTAR="$WORK/rel-notar/v$NEW"
mkdir -p "$REL_NOTAR"
cp "$SIGNED_BASE/v$NEW/SHA256SUMS" "$REL_NOTAR/SHA256SUMS"
expect_fail "$WORK/missing-tar.log" "release 缺 tarball 失败" \
    run_xtervo "$WORK/missing-tar.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-notar" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/missing-tar.log" "下载发布包失败" "缺 tarball 错误可读"
assert_no_file "$PREFIX_BAD" "缺 tarball 不创建 prefix"

REL_NOSUMS="$WORK/rel-nosums/v$NEW"
mkdir -p "$REL_NOSUMS"
cp "$SIGNED_BASE/v$NEW/xtervo-$NEW-linux-x86_64.tar.gz" "$REL_NOSUMS/"
expect_fail "$WORK/missing-sums.log" "release 缺 SHA256SUMS 失败" \
    run_xtervo "$WORK/missing-sums.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-nosums" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/missing-sums.log" "SHA256SUMS" "缺 SHA256SUMS 错误可读"
assert_no_file "$PREFIX_BAD" "缺 SHA256SUMS 不创建 prefix"

expect_fail "$WORK/update-net.log" "网络/API 缺失时 --update 非零且不安装" \
    run_xtervo "$WORK/update-net.log" "file://$WORK/api/no-such.json" -- \
    --update --prefix "$PREFIX_BAD"
assert_contains "$WORK/update-net.log" "release API" "网络失败错误可读"
assert_no_file "$PREFIX_BAD" "网络失败不创建 prefix"

cat >"$WORK/fakebin/curl" <<'CURL_EOF'
#!/bin/sh
printf 'curl: (28) Operation timed out after test\n' >&2
exit 28
CURL_EOF
chmod 755 "$WORK/fakebin/curl"
expect_fail "$WORK/curl-timeout.log" "curl 超时/错误非零并可读" \
    run_xtervo "$WORK/curl-timeout.log" "file://$API_NEW" \
    PATH="$WORK/fakebin:$PATH" -- --check-update
assert_contains "$WORK/curl-timeout.log" "timed out" "curl 超时错误可读"
assert_empty_dir "$WORK/tmp" "超时失败也清理临时目录"

# ---- 7. 版本相等 / 更旧不更新；--check-update --install 别名 ------------
note "7/10 无更新路径与 --check-update --install"
expect_ok "$WORK/update-equal.log" "--update 版本相等退出 0" \
    run_xtervo "$WORK/update-equal.log" "file://$API_EQUAL" -- \
    --update --prefix "$WORK/prefix-equal"
assert_contains "$WORK/update-equal.log" "已是最新版本" "版本相等不下载/不安装"
assert_no_file "$WORK/prefix-equal" "版本相等不创建 prefix"

expect_ok "$WORK/update-old.log" "--update 远端更旧退出 0 且不降级" \
    run_xtervo "$WORK/update-old.log" "file://$API_OLD" -- \
    --update --prefix "$WORK/prefix-old"
assert_contains "$WORK/update-old.log" "不执行更新" "远端更旧提示不更新"
assert_no_file "$WORK/prefix-old" "远端更旧不创建 prefix"

REL_MIN_UNSIGNED="$WORK/rel-min-unsigned/v$NEW"
make_minimal_release "$NEW" "$REL_MIN_UNSIGNED" 1
PREFIX_ALIAS="$WORK/prefix-alias"
expect_ok "$WORK/update-alias.log" "--check-update --install 等价于 --update（顶层目录包）" \
    run_xtervo "$WORK/update-alias.log" "file://$API_NEW" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-min-unsigned" -- \
    --check-update --install --prefix "$PREFIX_ALIAS"
assert_file "$PREFIX_ALIAS/harmless-installed" "--check-update --install 执行安装"

# ---- 8. 本地崩溃报告（diag / --diagnose） --------------------------------
note "8/10 本地崩溃报告暴露与未读提示"
CRASH_STATE="$WORK/crash-state"
CRASH_DIR="$CRASH_STATE/xtervo/crash"
mkdir -p "$CRASH_DIR"
REPORT="$CRASH_DIR/crash-0000000001-000-999.txt"
cat >"$REPORT" <<'REPORT_EOF'
xtervo crash report v1
version: 9.9.9
commit: deadbeefcafe
os: linux x86_64
panic:
thread 'main' panicked at src/main.rs:1:1:
boom
backtrace:
   0: xtervo::main
recent log (last 40 lines):
(none)
REPORT_EOF
chmod 600 "$REPORT"
expect_ok "$WORK/diag-crash.log" "xtervo diag crash --json 读取报告" \
    env -i PATH="$PATH" HOME="$WORK/diag-home" XDG_STATE_HOME="$CRASH_STATE" \
    "$BIN" diag crash --json
assert_contains "$WORK/diag-crash.log" '"kind": "crash"' "diag crash JSON kind"
assert_contains "$WORK/diag-crash.log" "$REPORT" "diag crash 输出报告路径"
assert_contains "$WORK/diag-crash.log" "xtervo crash report v1" "diag crash 输出报告内容"
assert_no_file "$CRASH_DIR/.notified" "diag crash 只读不改未读状态"

expect_ok "$WORK/diag-env.log" "xtervo diag env 暴露崩溃路径" \
    env -i PATH="$PATH" HOME="$WORK/diag-home" XDG_STATE_HOME="$CRASH_STATE" \
    "$BIN" diag env
assert_contains "$WORK/diag-env.log" "$CRASH_DIR" "diag env 含 crash_dir"
assert_contains "$WORK/diag-env.log" "$REPORT" "diag env 含最新 crash_report"
assert_contains "$WORK/diag-env.log" '"crash_unread": 1' "diag env 报告未读计数"

expect_ok "$WORK/diagnose1.log" "下次 --diagnose 输出 [crash] 未读提示" \
    env -i PATH="$PATH" HOME="$WORK/diag-home" XDG_STATE_HOME="$CRASH_STATE" \
    XTERVO_CRASH_DIR="$CRASH_DIR" XTERVO_LOG_DIR="$WORK/diag-logs1" TMPDIR="$WORK/tmp" \
    "$BIN" --diagnose
assert_contains "$WORK/diagnose1.log" "[crash] 检测到未读崩溃报告" "--diagnose 打印 [crash] 提示"
assert_contains "$WORK/diagnose1.log" "$REPORT" "--diagnose 提示包含报告路径"
assert_contains "$WORK/diagnose1.log" "crash_report=$REPORT" "--diagnose 字段包含最新报告"
LOG1="$(ls -1 "$WORK/diag-logs1"/xtervo-*.log 2>/dev/null | head -1 || true)"
assert_file "$LOG1" "--diagnose 生成日志文件"
assert_contains "$LOG1" "[crash] 检测到未读崩溃报告" "日志文件同步记录 [crash] 提示"

expect_ok "$WORK/diagnose2.log" "已读后再次 --diagnose 不再提示未读" \
    env -i PATH="$PATH" HOME="$WORK/diag-home" XDG_STATE_HOME="$CRASH_STATE" \
    XTERVO_CRASH_DIR="$CRASH_DIR" XTERVO_LOG_DIR="$WORK/diag-logs2" TMPDIR="$WORK/tmp" \
    "$BIN" --diagnose
assert_not_contains "$WORK/diagnose2.log" "未读崩溃报告" "已读后不重复提示"
assert_contains "$WORK/diagnose2.log" "crash_unread=0" "已读后 crash_unread=0"

# ---- 9. 更新路径不创建日志/配置状态 -------------------------------------
note "9/10 更新路径无 UI/log 副作用"
UPDATE_HOME="$WORK/update-home"
UPDATE_STATE="$WORK/update-state"
expect_ok "$WORK/update-clean.log" "--update 成功路径不写 HOME/XDG state" \
    run_xtervo "$WORK/update-clean.log" "file://$API_NEW" \
    HOME="$UPDATE_HOME" XDG_STATE_HOME="$UPDATE_STATE" \
    XTERVO_RELEASE_BASE_URL="file://$WORK/rel-min-unsigned" -- \
    --update --prefix "$WORK/prefix-clean"
assert_no_file "$UPDATE_HOME" "更新不创建 HOME"
assert_no_file "$UPDATE_STATE" "更新不创建 XDG state"
assert_empty_dir "$WORK/tmp" "更新成功清理临时目录"

# ---- 10. 脚本自检 --------------------------------------------------------
note "10/10 汇总"
bash -n "$ROOT/scripts/test_update_local.sh" && pass "bash -n test_update_local.sh 通过" || fail "bash -n 失败"
printf '\n全部通过：%d 项检查\n' "$CHECKS"
