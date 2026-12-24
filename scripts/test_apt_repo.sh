#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# APT 仓库生成器离线测试（不联网、不构建 Rust、不需要 root/sudo）。
#
# 覆盖：
#   1. bash -n scripts/build_apt_repo.sh；
#   2. 用 dpkg-deb 构造两个小 fixture .deb（xtervo 1.0.0-1 / 1.0.1-1），
#      验证 pool/、Packages[.gz]、Release 字段、大小与校验和一致；
#   3. 同一输入 + 固定 SOURCE_DATE_EPOCH 二次生成逐字节一致（确定性）；
#   4. 默认输出 <输入>/apt-repo、非 .deb 杂项忽略；
#   5. 拒绝空目录、伪造 .deb、架构不匹配、重复坐标、危险 --out；
#   6. gpg 可用时：临时 GNUPGHOME + 一次性 key 签 Release.gpg/InRelease，
#      独立 keyring 验签，并验证指纹固定/错误指纹拒绝；无 gpg 时明确 SKIP。
#
# 临时目录在退出时清理（KEEP_TEST=1 可保留排查）。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

WORK="$(mktemp -d "${TMPDIR:-/tmp}/xtervo-apt-repo-test.XXXXXX")"
CHECKS=0
FIXED_EPOCH=1700000000
TEST_GNUPGHOME=""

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
assert_no_file() { [[ ! -e "$1" ]] && pass "$2" || fail "$2（仍存在 $1）"; }
assert_contains() { grep -qF -- "$2" "$1" && pass "$3" || fail "$3（$1 不含 $2）"; }

cleanup() {
    if [[ -n "$TEST_GNUPGHOME" && -d "$TEST_GNUPGHOME" ]]; then
        gpgconf --homedir "$TEST_GNUPGHOME" --kill all >/dev/null 2>&1 || true
    fi
    if [[ "${KEEP_TEST:-0}" == 1 ]]; then
        echo "保留测试目录：$WORK" >&2
    else
        rm -rf -- "$WORK"
    fi
}
trap cleanup EXIT

for tool in dpkg-deb apt-ftparchive python3 gzip sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || fail "缺少命令：$tool（本测试需要离线 dpkg-deb/apt-ftparchive/python3）"
done

BUILD="$ROOT/scripts/build_apt_repo.sh"
TEST_SCRIPT="$ROOT/scripts/test_apt_repo.sh"
[[ -x "$BUILD" ]] || fail "build_apt_repo.sh 不存在或不可执行"

# ---- 0. 脚本语法 -----------------------------------------------------------
note "0/8 脚本语法"
bash -n "$BUILD" && bash -n "$TEST_SCRIPT" &&
    pass "bash -n 通过（build_apt_repo.sh / test_apt_repo.sh）" ||
    fail "bash -n 失败"

# ---- 1. 构造 fixture .deb --------------------------------------------------
note "1/8 构造 fixture .deb"
mkdeb() { # <version> <arch> <out-dir>
    local ver=$1 arch=$2 outdir=$3
    local root="$WORK/root-${ver//[:\/~]/_}-$arch"
    rm -rf -- "$root"
    mkdir -p "$root/DEBIAN" "$root/usr/bin"
    cat >"$root/DEBIAN/control" <<EOF
Package: xtervo
Version: $ver
Architecture: $arch
Maintainer: xtervo APT test <apt-test@example.invalid>
Section: x11
Priority: optional
Description: xtervo APT repository fixture $ver
 xtervo fixture package for offline APT repository tests.
EOF
    cat >"$root/usr/bin/xtervo" <<EOF
#!/bin/sh
printf 'xtervo $ver\\n'
EOF
    chmod 755 "$root/usr/bin/xtervo"
    (
        cd "$root"
        find . -type f ! -path './DEBIAN/*' -printf '%P\0' |
            sort -z | xargs -0 -r md5sum >DEBIAN/md5sums
    )
    chmod 644 "$root/DEBIAN/control" "$root/DEBIAN/md5sums"
    find "$root" -exec touch -h -d "@$FIXED_EPOCH" {} +
    mkdir -p -- "$outdir"
    SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
        dpkg-deb --build --root-owner-group "$root" \
        "$outdir/xtervo_${ver}_${arch}.deb" >/dev/null
}

DEBS="$WORK/debs"
mkdir -p "$DEBS"
mkdeb "1.0.0-1" amd64 "$DEBS"
mkdeb "1.0.1-1" amd64 "$DEBS"
# 模拟 dist/ 中的其它发布产物：应被忽略而不是导致失败。
printf 'not a package\n' >"$DEBS/SHA256SUMS"
printf 'not a deb\n' >"$DEBS/README.txt"
pass "fixture：xtervo_1.0.0-1_amd64.deb、xtervo_1.0.1-1_amd64.deb + 非 .deb 杂项"

# ---- 2. 生成仓库（未签名）并校验布局/Packages/Release ----------------------
note "2/8 生成未签名仓库并校验元数据"
REPO_A="$WORK/repo-a"
if ! SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
    "$BUILD" "$DEBS" --out "$REPO_A" >"$WORK/build-a.log" 2>&1; then
    cat "$WORK/build-a.log" >&2
    fail "build_apt_repo.sh 生成失败"
fi
pass "build_apt_repo.sh 生成仓库成功"

POOL_A="$REPO_A/pool/main/x/xtervo"
for ver in 1.0.0-1 1.0.1-1; do
    assert_file "$POOL_A/xtervo_${ver}_amd64.deb" "pool 中存在 xtervo_${ver}_amd64.deb"
    cmp -s "$DEBS/xtervo_${ver}_amd64.deb" "$POOL_A/xtervo_${ver}_amd64.deb" &&
        pass "pool 中 .deb 与输入逐字节一致（$ver）" ||
        fail "pool 中 .deb 与输入不一致（$ver）"
done
assert_file "$REPO_A/dists/stable/main/binary-amd64/Packages" "Packages 存在"
assert_file "$REPO_A/dists/stable/main/binary-amd64/Packages.gz" "Packages.gz 存在"
assert_file "$REPO_A/dists/stable/Release" "Release 存在"
assert_no_file "$REPO_A/dists/stable/Release.gpg" "未启用签名时不生成 Release.gpg"
assert_no_file "$REPO_A/dists/stable/InRelease" "未启用签名时不生成 InRelease"

gzip -dc -- "$REPO_A/dists/stable/main/binary-amd64/Packages.gz" \
    >"$WORK/Packages.unzipped"
cmp -s "$REPO_A/dists/stable/main/binary-amd64/Packages" \
    "$WORK/Packages.unzipped" &&
    pass "gzip -dc Packages.gz 与 Packages 一致" ||
    fail "Packages.gz 解压内容与 Packages 不一致"

if python3 - "$REPO_A" "$DEBS" "$FIXED_EPOCH" <<'PY'
import datetime
import email.utils
import hashlib
import os
import sys

repo, input_dir, epoch = sys.argv[1], sys.argv[2], int(sys.argv[3])


def read(path):
    with open(path, "rb") as f:
        return f.read()


def parse_stanzas(text):
    stanzas = []
    current = {}
    key = None
    for line in text.splitlines():
        if not line.strip():
            if current:
                stanzas.append(current)
                current = {}
            key = None
            continue
        if line[0] in " \t":
            assert key is not None, f"continuation without key: {line!r}"
            current[key] += "\n" + line
            continue
        assert ":" in line, f"bad field line: {line!r}"
        key, value = line.split(":", 1)
        assert key not in current, f"duplicate field {key}"
        current[key] = value.strip()
    if current:
        stanzas.append(current)
    return stanzas


# ---- Packages ----
packages_path = os.path.join(repo, "dists/stable/main/binary-amd64/Packages")
packages = parse_stanzas(read(packages_path).decode("utf-8"))
assert len(packages) == 2, f"expected 2 stanzas, got {len(packages)}"
by_version = {p["Version"]: p for p in packages}
assert set(by_version) == {"1.0.0-1", "1.0.1-1"}, set(by_version)
for version, stanza in by_version.items():
    for field in (
        "Package",
        "Version",
        "Architecture",
        "Filename",
        "Size",
        "MD5sum",
        "SHA1",
        "SHA256",
        "SHA512",
        "Description",
    ):
        assert field in stanza and stanza[field], f"{version} missing {field}"
    assert stanza["Package"] == "xtervo", stanza["Package"]
    assert stanza["Architecture"] == "amd64", stanza["Architecture"]
    rel = stanza["Filename"]
    assert rel == f"pool/main/x/xtervo/xtervo_{version}_amd64.deb", rel
    path = os.path.join(repo, rel)
    assert os.path.isfile(path), f"missing pool file {rel}"
    data = read(path)
    assert int(stanza["Size"]) == len(data), f"size mismatch for {version}"
    assert stanza["MD5sum"] == hashlib.md5(data).hexdigest(), f"md5 mismatch {version}"
    assert stanza["SHA1"] == hashlib.sha1(data).hexdigest(), f"sha1 mismatch {version}"
    assert stanza["SHA256"] == hashlib.sha256(data).hexdigest(), f"sha256 mismatch {version}"
    assert stanza["SHA512"] == hashlib.sha512(data).hexdigest(), f"sha512 mismatch {version}"
    input_path = os.path.join(input_dir, os.path.basename(rel))
    assert read(input_path) == data, f"input/output mismatch {version}"

# ---- Release ----
release_path = os.path.join(repo, "dists/stable/Release")
release_text = read(release_path).decode("utf-8")
release = parse_stanzas(release_text)
assert len(release) == 1, f"Release should have one stanza, got {len(release)}"
rel = release[0]
# 解析时 MD5Sum/SHA1/... 会带上续行；重新按原始段解析校验和表。
for field, expected in {
    "Origin": "xtervo",
    "Label": "xtervo",
    "Suite": "stable",
    "Codename": "stable",
    "Architectures": "amd64",
    "Components": "main",
    "Description": "xtervo APT repository",
}.items():
    assert rel.get(field) == expected, (field, rel.get(field))

assert "Date" in rel, "Release missing Date"
release_date = email.utils.parsedate_to_datetime(rel["Date"])
expected_date = datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc)
assert release_date == expected_date, (rel["Date"], expected_date)
assert "+0000" in rel["Date"] or "UTC" in rel["Date"], rel["Date"]

expected_paths = {
    "main/binary-amd64/Packages",
    "main/binary-amd64/Packages.gz",
}
hash_fields = {
    "MD5Sum": hashlib.md5,
    "SHA1": hashlib.sha1,
    "SHA256": hashlib.sha256,
    "SHA512": hashlib.sha512,
}
raw_lines = release_text.splitlines()
for field, func in hash_fields.items():
    try:
        idx = raw_lines.index(field + ":")
    except ValueError:
        raise AssertionError(f"Release missing checksum section {field}")
    entries = {}
    for line in raw_lines[idx + 1 :]:
        if not line.startswith(" "):
            break
        parts = line.split()
        assert len(parts) == 3, f"bad Release line: {line!r}"
        digest, size, path = parts
        assert path not in entries, f"duplicate path {path}"
        entries[path] = (digest, int(size))
    assert set(entries) == expected_paths, (field, set(entries))
    for path, (digest, size) in entries.items():
        data = read(os.path.join(repo, "dists/stable", path))
        assert size == len(data), (field, path, size, len(data))
        assert digest == func(data).hexdigest(), (field, path)

gz = read(os.path.join(repo, "dists/stable/main/binary-amd64/Packages.gz"))
assert gz[:2] == b"\x1f\x8b", "Packages.gz is not gzip"
assert gz[4:8] == b"\x00\x00\x00\x00", "gzip header mtime is not zero (use gzip -n)"
print("Packages/Release ok: 2 packages, all hashes/sizes match, gzip -n deterministic")
PY
then
    pass "Packages 字段/哈希、Release 大小/SHA256 与全部校验和段、gzip -n 校验通过"
else
    fail "Packages/Release 元数据校验失败"
fi

# ---- 3. 确定性（二次生成逐字节一致） --------------------------------------
note "3/8 确定性"
REPO_B="$WORK/repo-b"
if ! SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
    "$BUILD" "$DEBS" --out "$REPO_B" >"$WORK/build-b.log" 2>&1; then
    cat "$WORK/build-b.log" >&2
    fail "第二次生成失败"
fi
diff -r "$REPO_A" "$REPO_B" >"$WORK/repo-diff.log" 2>&1 &&
    pass "相同输入 + SOURCE_DATE_EPOCH 二次生成逐字节一致（diff -r 无差异）" ||
    { cat "$WORK/repo-diff.log" >&2; fail "二次生成不一致"; }

# ---- 4. 默认输出路径 ------------------------------------------------------
note "4/8 默认输出 dist 风格（<输入>/apt-repo）"
DEFAULT_IN="$WORK/default-dist"
mkdir -p "$DEFAULT_IN"
cp -a "$DEBS/." "$DEFAULT_IN/"
if ! SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
    "$BUILD" "$DEFAULT_IN" >"$WORK/build-default.log" 2>&1; then
    cat "$WORK/build-default.log" >&2
    fail "默认输出路径生成失败"
fi
assert_file "$DEFAULT_IN/apt-repo/dists/stable/Release" "默认输出为 <输入>/apt-repo"
if ! SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
    "$BUILD" --in "$DEFAULT_IN" --out "$WORK/repo-flags" \
    >"$WORK/build-flags.log" 2>&1; then
    cat "$WORK/build-flags.log" >&2
    fail "--in/--out 形式生成失败"
fi
diff -r "$DEFAULT_IN/apt-repo" "$WORK/repo-flags" >/dev/null 2>&1 &&
    pass "--out 与默认输出内容一致" ||
    fail "--out 与默认输出内容不一致"

# ---- 5. 拒绝空/意外输入 ----------------------------------------------------
note "5/8 拒绝空/意外输入"
expect_fail() { # <label> <out-dir> <cmd...>
    local label=$1 out_dir=$2
    shift 2
    if "$@" >"$WORK/fail.log" 2>&1; then
        fail "$label 竟然成功"
    fi
    [[ ! -e "$out_dir" ]] ||
        fail "$label 失败时仍创建了输出：$out_dir"
    pass "$label 被拒绝且不留下输出"
}

EMPTY="$WORK/empty"
mkdir -p "$EMPTY"
expect_fail "空输入目录" "$WORK/out-empty" \
    "$BUILD" "$EMPTY" --out "$WORK/out-empty"

ONLY_TXT="$WORK/only-txt"
mkdir -p "$ONLY_TXT"
printf 'x\n' >"$ONLY_TXT/README"
expect_fail "没有 .deb 的目录" "$WORK/out-txt" \
    "$BUILD" "$ONLY_TXT" --out "$WORK/out-txt"

BAD_DEB="$WORK/bad-deb"
mkdir -p "$BAD_DEB"
printf 'not a deb\n' >"$BAD_DEB/evil.deb"
expect_fail "伪造 .deb" "$WORK/out-bad" \
    "$BUILD" "$BAD_DEB" --out "$WORK/out-bad"

EMPTY_DEB="$WORK/empty-deb"
mkdir -p "$EMPTY_DEB"
: >"$EMPTY_DEB/empty.deb"
expect_fail "空 .deb 文件" "$WORK/out-empty-deb" \
    "$BUILD" "$EMPTY_DEB" --out "$WORK/out-empty-deb"

WRONG_ARCH="$WORK/wrong-arch"
mkdeb "1.0.0-1" arm64 "$WRONG_ARCH"
expect_fail "架构不匹配的 .deb" "$WORK/out-arch" \
    "$BUILD" "$WRONG_ARCH" --out "$WORK/out-arch"

DUP="$WORK/dup"
mkdir -p "$DUP"
cp "$DEBS/xtervo_1.0.0-1_amd64.deb" "$DUP/xtervo_1.0.0-1_amd64.deb"
cp "$DEBS/xtervo_1.0.0-1_amd64.deb" "$DUP/duplicate-name.deb"
expect_fail "重复 Package/Version/Architecture" "$WORK/out-dup" \
    "$BUILD" "$DUP" --out "$WORK/out-dup"

if "$BUILD" "$DEBS" --out "$DEBS" >"$WORK/fail.log" 2>&1; then
    fail "--out 等于输入目录竟然成功"
fi
if "$BUILD" "$DEBS" --out "$WORK" >"$WORK/fail.log" 2>&1; then
    fail "--out 为输入目录祖先竟然成功"
fi
pass "危险 --out（输入目录/祖先）被拒绝"

# ---- 6. GPG 签名/验签 ------------------------------------------------------
note "6/8 GPG 签名与验签"
if command -v gpg >/dev/null 2>&1; then
    TEST_GNUPGHOME="$WORK/gnupg"
    mkdir -m 700 "$TEST_GNUPGHOME"
    export GNUPGHOME="$TEST_GNUPGHOME"
    if ! gpg --batch --pinentry-mode loopback --passphrase '' \
        --quick-generate-key "xtervo apt test <apt-test@example.invalid>" \
        rsa2048 sign 1d >"$WORK/keygen.log" 2>&1; then
        cat "$WORK/keygen.log" >&2
        fail "临时 GPG key 生成失败"
    fi
    KEY_FPR="$(gpg --batch --with-colons --list-keys 2>/dev/null |
        awk -F: '$1 == "fpr" { print $10; exit }')"
    [[ -n "$KEY_FPR" ]] || fail "无法读取临时 key 指纹"
    gpg --batch --armor --export "$KEY_FPR" >"$WORK/pubkey.asc" ||
        fail "导出临时公钥失败"

    REPO_SIGNED="$WORK/repo-signed"
    if ! SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
        XTERVO_APT_GPG_KEY="$KEY_FPR" \
        XTERVO_APT_GPG_FINGERPRINT="$KEY_FPR" \
        XTERVO_GPG_HOMEDIR="$TEST_GNUPGHOME" \
        "$BUILD" "$DEBS" --out "$REPO_SIGNED" >"$WORK/build-signed.log" 2>&1; then
        cat "$WORK/build-signed.log" >&2
        fail "GPG 签名仓库生成失败"
    fi
    pass "使用临时 key 生成签名仓库（key + fingerprint）"
    assert_file "$REPO_SIGNED/dists/stable/Release.gpg" "Release.gpg 存在"
    assert_file "$REPO_SIGNED/dists/stable/InRelease" "InRelease 存在"
    assert_contains "$REPO_SIGNED/dists/stable/Release.gpg" "BEGIN PGP SIGNATURE" \
        "Release.gpg 是 ASCII-armored detached 签名"
    assert_contains "$REPO_SIGNED/dists/stable/InRelease" "BEGIN PGP SIGNED MESSAGE" \
        "InRelease 是 clearsigned"
    assert_contains "$REPO_SIGNED/dists/stable/InRelease" "BEGIN PGP SIGNATURE" \
        "InRelease 含 PGP 签名"

    VERIFY_HOME="$WORK/verify-gnupg"
    mkdir -m 700 "$VERIFY_HOME"
    gpg --batch --homedir "$VERIFY_HOME" --import "$WORK/pubkey.asc" \
        >/dev/null 2>&1 || fail "导入公钥到独立 keyring 失败"
    gpg --batch --homedir "$VERIFY_HOME" \
        --verify "$REPO_SIGNED/dists/stable/Release.gpg" \
        "$REPO_SIGNED/dists/stable/Release" >/dev/null 2>&1 &&
        pass "独立 keyring 验证 Release.gpg + Release 通过" ||
        fail "Release.gpg 验签失败"
    gpg --batch --homedir "$VERIFY_HOME" \
        --verify "$REPO_SIGNED/dists/stable/InRelease" >/dev/null 2>&1 &&
        pass "独立 keyring 验证 InRelease 通过" ||
        fail "InRelease 验签失败"

    # 只通过 fingerprint 环境变量启用签名。
    REPO_FPR="$WORK/repo-fpr"
    if ! SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
        XTERVO_APT_GPG_FINGERPRINT="$KEY_FPR" \
        XTERVO_GPG_HOMEDIR="$TEST_GNUPGHOME" \
        "$BUILD" "$DEBS" --out "$REPO_FPR" >"$WORK/build-fpr.log" 2>&1; then
        cat "$WORK/build-fpr.log" >&2
        fail "仅 fingerprint 签名失败"
    fi
    gpg --batch --homedir "$VERIFY_HOME" \
        --verify "$REPO_FPR/dists/stable/InRelease" >/dev/null 2>&1 &&
        pass "仅 XTERVO_APT_GPG_FINGERPRINT 也可签名且可验证" ||
        fail "仅 fingerprint 的 InRelease 验签失败"

    # 错误 fingerprint 必须 fail closed，且不产出/不替换目标目录。
    if SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
        XTERVO_APT_GPG_KEY="$KEY_FPR" \
        XTERVO_APT_GPG_FINGERPRINT="0000000000000000000000000000000000000000" \
        XTERVO_GPG_HOMEDIR="$TEST_GNUPGHOME" \
        "$BUILD" "$DEBS" --out "$WORK/repo-bad-fpr" \
        >"$WORK/build-bad-fpr.log" 2>&1; then
        fail "错误 fingerprint 竟然签名成功"
    fi
    assert_no_file "$WORK/repo-bad-fpr" "错误 fingerprint 不产出仓库目录"
    assert_contains "$WORK/build-bad-fpr.log" "签名指纹不匹配" \
        "错误 fingerprint 明确报告指纹不匹配"

    # 不存在的 key 也必须 fail closed。
    if SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
        XTERVO_APT_GPG_KEY="NO_SUCH_KEY_IN_KEYRING" \
        XTERVO_GPG_HOMEDIR="$TEST_GNUPGHOME" \
        "$BUILD" "$DEBS" --out "$WORK/repo-bad-key" \
        >"$WORK/build-bad-key.log" 2>&1; then
        fail "不存在的签名 key 竟然成功"
    fi
    assert_no_file "$WORK/repo-bad-key" "签名失败不产出仓库目录"
    pass "不存在的签名 key 被拒绝（fail closed）"
else
    skip "gpg 未安装，跳过临时 key 签名/验签测试"
fi

# ---- 7. 密码保护 key（可选分支） -------------------------------------------
note "7/8 GPG 口令（stdin）可选路径"
if command -v gpg >/dev/null 2>&1; then
    PASS_GNUPGHOME="$WORK/gnupg-pass"
    mkdir -m 700 "$PASS_GNUPGHOME"
    if gpg --batch --homedir "$PASS_GNUPGHOME" \
        --pinentry-mode loopback --passphrase 'apt-repo-test-pass' \
        --quick-generate-key "xtervo apt pass <apt-pass@example.invalid>" \
        rsa2048 sign 1d >"$WORK/keygen-pass.log" 2>&1; then
        PASS_FPR="$(gpg --batch --homedir "$PASS_GNUPGHOME" \
            --with-colons --list-keys 2>/dev/null |
            awk -F: '$1 == "fpr" { print $10; exit }')"
        if ! SOURCE_DATE_EPOCH="$FIXED_EPOCH" \
            XTERVO_APT_GPG_KEY="$PASS_FPR" \
            XTERVO_GPG_HOMEDIR="$PASS_GNUPGHOME" \
            XTERVO_GPG_PASSPHRASE='apt-repo-test-pass' \
            "$BUILD" "$DEBS" --out "$WORK/repo-pass" \
            >"$WORK/build-pass.log" 2>&1; then
            cat "$WORK/build-pass.log" >&2
            fail "带口令 key 的签名失败"
        fi
        assert_file "$WORK/repo-pass/dists/stable/InRelease" \
            "口令保护 key 生成 InRelease"
        VERIFY2="$WORK/verify-gnupg-pass"
        mkdir -m 700 "$VERIFY2"
        gpg --batch --homedir "$PASS_GNUPGHOME" --armor --export "$PASS_FPR" \
            >"$WORK/pubkey-pass.asc" 2>/dev/null || fail "导出口令 key 公钥失败"
        gpg --batch --homedir "$VERIFY2" --import "$WORK/pubkey-pass.asc" \
            >/dev/null 2>&1 || fail "导入口令 key 公钥失败"
        gpg --batch --homedir "$VERIFY2" \
            --verify "$WORK/repo-pass/dists/stable/InRelease" >/dev/null 2>&1 &&
            pass "口令经 stdin 签名后独立验签通过" ||
            fail "口令 key 生成的 InRelease 验签失败"
        gpgconf --homedir "$PASS_GNUPGHOME" --kill all >/dev/null 2>&1 || true
    else
        cat "$WORK/keygen-pass.log" >&2
        fail "口令保护 GPG key 生成失败"
    fi
else
    skip "gpg 未安装，跳过口令签名测试"
fi

# ---- 8. 帮助与清理提示 -----------------------------------------------------
note "8/8 帮助信息"
"$BUILD" --help >"$WORK/help.log" 2>&1 || fail "--help 失败"
assert_contains "$WORK/help.log" "--out DIR" "build_apt_repo.sh --help 列出 --out"
assert_contains "$WORK/help.log" "XTERVO_APT_GPG_KEY" "build_apt_repo.sh --help 列出自定义 GPG 变量"
pass "帮助信息完整"

note "结果"
printf '  %d 项检查通过，0 失败\n' "$CHECKS"
if [[ "${KEEP_TEST:-0}" != 1 ]]; then
    echo "  临时目录由 trap 清理；KEEP_TEST=1 可保留日志/fixture/临时 key"
fi
