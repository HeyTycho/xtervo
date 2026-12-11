#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# xtervo 一行安装器（Linux x86_64）：
#
#   curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh | sh
#   curl -fsSL .../install-release.sh | sh -s -- --prefix /opt/xtervo
#   curl -fsSL .../install-release.sh | sh -s -- --uninstall
#   curl -fsSL .../install-release.sh | env XTERVO_VERSION=0.6.1 sh
#   curl -fsSL .../install-release.sh | env XTERVO_PREFIX=/opt/xtervo sh
#   curl -fsSL .../install-release.sh | env \
#       XTERVO_GPG_KEY_FILE=/path/release-signing-key.asc sh
#
# 行为：
#   1. 通过 GitHub API 取 latest release（XTERVO_VERSION / --version 可固定版本）；
#   2. 下载 xtervo-<version>-linux-x86_64.tar.gz 和同一 release 的 SHA256SUMS；
#      配置了固定公钥（XTERVO_GPG_KEY_FILE / XTERVO_GPG_KEY）时，还会下载
#      SHA256SUMS.asc 并强制验签；未配置时只校验 SHA-256 并明确提示；
#   3. 校验 sha256，解压到临时目录，执行包内 install.sh（默认 prefix ~/.local）；
#   4. --uninstall 不再联网，直接调用 prefix 里已安装的 lifecycle 脚本。
#
# 安全边界：只执行校验通过的 release tarball 内的 install.sh；不执行 API 响应、
# SHA256SUMS 或其它网络内容。没有 shell 配置、sudo 或后台服务改动。
# 验签公钥必须由用户通过 env/文件固定提供，不从网络或 keyserver 自动获取。
#
# 兼容性：Debian/Ubuntu 的 /bin/sh 是 dash，不支持 pipefail；下面的分支在
# bash 下启用 `set -euo pipefail`，在 POSIX sh 下退化为 `set -eu`（本脚本的
# 每条管道都单独检查，不依赖 pipefail）。
if [ -n "${BASH_VERSION:-}" ]; then
    # shellcheck disable=SC3040 # 该分支只在 bash 下执行，dash 走 else
    set -euo pipefail
else
    set -eu
fi
umask 022

REPO="HeyTycho/xtervo"
API_URL="https://api.github.com/repos/$REPO/releases/latest"
LATEST_URL="https://github.com/$REPO/releases/latest"
DOWNLOAD_BASE="https://github.com/$REPO/releases/download"

die() {
    printf '!! %s\n' "$*" >&2
    exit 1
}
warn() { printf '  警告：%s\n' "$*" >&2; }
info() { printf '== %s ==\n' "$*"; }

usage() {
    cat <<'EOF'
用法: install-release.sh [选项]

  --prefix DIR     安装根目录（默认 $XTERVO_PREFIX 或 ~/.local）
  --version VER    指定 release 版本（默认 GitHub latest；也可用 XTERVO_VERSION）
  --uninstall      卸载 $PREFIX 下的程序文件（保留 ~/.config/xtervo 配置/Profile）
  -h, --help       显示本帮助

环境变量:
  XTERVO_VERSION   固定版本，如 0.6.1 或 v0.6.1
  XTERVO_PREFIX    安装根目录
  XTERVO_GPG_KEY_FILE  固定发布公钥文件（ASCII-armored）；设置后强制验签
  XTERVO_GPG_KEY       固定发布公钥内容（armored，可多行）；设置后强制验签
  XTERVO_GPG_FINGERPRINT  可选，期望的 40 位签名指纹（空格可省略）
  TMPDIR           临时目录

未配置公钥：只校验 SHA-256 完整性，不验证发布者身份（脚本会明确打印）。
配置公钥后：SHA256SUMS.asc 缺失、签名损坏或指纹不匹配都会拒绝安装。

示例:
  curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh | sh
  curl -fsSL .../install-release.sh | sh -s -- --prefix /tmp/xtervo
  curl -fsSL .../install-release.sh | sh -s -- --uninstall
EOF
}

MODE=install
if [ -n "${XTERVO_PREFIX:-}" ]; then
    PREFIX=$XTERVO_PREFIX
else
    [ -n "${HOME:-}" ] || die "HOME 未设置；请用 --prefix 或 XTERVO_PREFIX 指定安装目录"
    PREFIX="$HOME/.local"
fi
VERSION="${XTERVO_VERSION:-}"

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)
            [ $# -ge 2 ] || die "--prefix 需要目录参数"
            PREFIX=$2
            shift 2
            ;;
        --prefix=*)
            PREFIX=${1#*=}
            shift
            ;;
        --version)
            [ $# -ge 2 ] || die "--version 需要版本参数"
            VERSION=$2
            shift 2
            ;;
        --version=*)
            VERSION=${1#*=}
            shift
            ;;
        --uninstall)
            MODE=uninstall
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            printf '!! 未知参数：%s（-h 查看用法）\n' "$1" >&2
            exit 2
            ;;
    esac
done

[ -n "${PREFIX:-}" ] || die "安装根目录为空；请用 --prefix 或 XTERVO_PREFIX 指定"
case "$PREFIX" in
    /*) ;;
    *) PREFIX="$PWD/$PREFIX" ;;
esac
[ "$PREFIX" != "/" ] || die "拒绝以 / 作为 prefix；请用 --prefix /usr 或默认 ~/.local"

# ---- 卸载（不联网） -------------------------------------------------------
if [ "$MODE" = "uninstall" ]; then
    MANAGER="$PREFIX/lib/xtervo/install.sh"
    [ -f "$MANAGER" ] || die "未发现已安装的 xtervo：$MANAGER
   如果这是旧版安装，可手动删除 $PREFIX/bin/xtervo 及 $PREFIX/share 下对应文件。"
    command -v bash >/dev/null 2>&1 || die "需要 bash 运行 $MANAGER"
    info "卸载 $PREFIX"
    exec bash "$MANAGER" --uninstall --prefix "$PREFIX"
fi

# ---- 环境检查 -------------------------------------------------------------
[ "$(uname -s 2>/dev/null)" = "Linux" ] ||
    die "只支持 Linux x86_64（当前 $(uname -s 2>/dev/null)）"
ARCH="$(uname -m 2>/dev/null || true)"
case "$ARCH" in
    x86_64 | amd64) ;;
    *) die "只支持 x86_64（当前 $ARCH）；暂无该架构的发布包" ;;
esac
command -v tar >/dev/null 2>&1 || die "缺少 tar"
command -v bash >/dev/null 2>&1 || die "缺少 bash（发布包内 install.sh 需要）"

if command -v curl >/dev/null 2>&1; then
    fetch_to() {
        curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 \
            --retry 3 --retry-delay 1 --connect-timeout 15 -o "$2" "$1"
    }
    fetch_stdout() {
        curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 \
            --retry 3 --retry-delay 1 --connect-timeout 15 "$1"
    }
elif command -v wget >/dev/null 2>&1; then
    fetch_to() { wget -q -O "$2" "$1"; }
    fetch_stdout() { wget -q -O - "$1"; }
else
    die "需要 curl 或 wget"
fi

# GitHub API 对匿名请求限流很严（共享出口 IP 常见 403）；失败时退回读
# https://github.com/<repo>/releases/latest 的 302 Location（同样是 release 元数据，
# 只用于得到 tag，不执行其中内容）。
resolve_latest() {
    api_json=""
    if api_json="$(fetch_stdout "$API_URL" 2>/dev/null)"; then
        tag="$(printf '%s\n' "$api_json" |
            awk -F'"' '/"tag_name"[[:space:]]*:/ {print $4; exit}')"
        if [ -n "$tag" ]; then
            printf '%s\n' "$tag"
            return 0
        fi
    fi
    if command -v curl >/dev/null 2>&1; then
        redirect="$(curl -sS -o /dev/null -w '%{redirect_url}' \
            --proto '=https' --proto-redir '=https' --tlsv1.2 \
            --connect-timeout 15 "$LATEST_URL" 2>/dev/null)" || redirect=""
        case "$redirect" in
            */tag/v*)
                printf '%s\n' "${redirect##*/tag/}"
                return 0
                ;;
        esac
    fi
    return 1
}

if command -v sha256sum >/dev/null 2>&1; then
    sha256_of() { sha256sum -- "$1" | awk '{print $1}'; }
elif command -v shasum >/dev/null 2>&1; then
    sha256_of() { shasum -a 256 -- "$1" | awk '{print $1}'; }
else
    die "需要 sha256sum 或 shasum 校验发布包"
fi

# ---- 版本 ---------------------------------------------------------------
if [ -z "$VERSION" ]; then
    info "查询最新 release"
    VERSION="$(resolve_latest)" || die "无法获取最新 release（GitHub API 限流且 releases/latest 重定向不可用）
   可固定版本重试：XTERVO_VERSION=0.6.1 sh install-release.sh"
    [ -n "$VERSION" ] || die "无法解析最新 release 的 tag_name"
fi

VERSION=${VERSION#v}
printf '%s\n' "$VERSION" |
    grep -Eq '^[0-9]+(\.[0-9]+)+([.-][0-9A-Za-z]+)*$' ||
    die "版本号不合法：$VERSION（示例：0.6.1）"

TARBALL="xtervo-$VERSION-linux-x86_64.tar.gz"
BASE_URL="$DOWNLOAD_BASE/v$VERSION"

# ---- 下载 / 校验 ---------------------------------------------------------
TMP_DIR=""
cleanup() {
    if [ -n "${TMP_DIR:-}" ] && [ -d "$TMP_DIR" ]; then
        rm -rf -- "$TMP_DIR" || true
    fi
}
trap cleanup EXIT HUP INT TERM
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/xtervo-install.XXXXXX")" ||
    die "无法创建临时目录（TMPDIR=${TMPDIR:-/tmp}）"

# ---- 发布签名配置 ---------------------------------------------------------
# 只接受用户固定提供的公钥；不从 keyserver / release 自动拉取，避免把“能下载
# 公钥”当成“能证明发布者身份”。配置后强制要求 SHA256SUMS.asc。
SIGN_KEY_FILE=""
if [ -n "${XTERVO_GPG_KEY_FILE:-}" ]; then
    [ -f "$XTERVO_GPG_KEY_FILE" ] ||
        die "XTERVO_GPG_KEY_FILE 不是文件：$XTERVO_GPG_KEY_FILE"
    SIGN_KEY_FILE=$XTERVO_GPG_KEY_FILE
elif [ -n "${XTERVO_GPG_KEY:-}" ]; then
    SIGN_KEY_FILE="$TMP_DIR/xtervo-release-signing-key.asc"
    printf '%s\n' "$XTERVO_GPG_KEY" >"$SIGN_KEY_FILE" ||
        die "无法写入临时公钥文件"
fi

REQUIRE_SIGNATURE=0
if [ -n "$SIGN_KEY_FILE" ]; then
    REQUIRE_SIGNATURE=1
    [ -s "$SIGN_KEY_FILE" ] || die "发布公钥为空：$SIGN_KEY_FILE"
    command -v gpg >/dev/null 2>&1 ||
        die "已配置发布公钥，但找不到 gpg；拒绝在未验签的情况下安装"
    info "发布签名校验：已启用（固定公钥 $SIGN_KEY_FILE）"
else
    info "发布签名校验：未配置公钥"
    info "只校验 SHA-256 完整性，不验证发布者身份"
fi

info "下载 xtervo $VERSION"
fetch_to "$BASE_URL/$TARBALL" "$TMP_DIR/$TARBALL" ||
    die "下载失败：$BASE_URL/$TARBALL"
fetch_to "$BASE_URL/SHA256SUMS" "$TMP_DIR/SHA256SUMS" ||
    die "下载 SHA256SUMS 失败：$BASE_URL/SHA256SUMS"

if [ "$REQUIRE_SIGNATURE" -eq 1 ]; then
    fetch_to "$BASE_URL/SHA256SUMS.asc" "$TMP_DIR/SHA256SUMS.asc" ||
        die "已配置发布公钥，但下载 SHA256SUMS.asc 失败：$BASE_URL/SHA256SUMS.asc
   该 release 可能未签名；拒绝安装。"
    [ -s "$TMP_DIR/SHA256SUMS.asc" ] || die "SHA256SUMS.asc 为空，拒绝安装"

    SIGN_HOME="$TMP_DIR/gnupg"
    mkdir -m 700 "$SIGN_HOME" || die "无法创建验签临时 GNUPGHOME"
    if ! gpg --homedir "$SIGN_HOME" --batch --no-tty --quiet \
        --import "$SIGN_KEY_FILE" 2>"$TMP_DIR/gpg-import.log"; then
        cat "$TMP_DIR/gpg-import.log" >&2 || true
        die "导入发布公钥失败：$SIGN_KEY_FILE"
    fi

    # --status-fd 1 让 gpg 把机器可读结果写到 stdout（人类输出走 stderr）。
    if ! VERIFY_STATUS="$(gpg --homedir "$SIGN_HOME" --batch --no-tty --status-fd 1 \
        --verify "$TMP_DIR/SHA256SUMS.asc" "$TMP_DIR/SHA256SUMS" 2>"$TMP_DIR/gpg-verify.log")"; then
        cat "$TMP_DIR/gpg-verify.log" >&2 || true
        die "SHA256SUMS 签名校验失败，拒绝安装"
    fi
    SIGNER_FPR="$(printf '%s\n' "$VERIFY_STATUS" |
        awk '/^\[GNUPG:\] VALIDSIG / { print $3; exit }')"
    # 签名可能由 signing subkey 完成；VALIDSIG 第 12 列是 primary key 指纹。
    SIGNER_PRIMARY_FPR="$(printf '%s\n' "$VERIFY_STATUS" |
        awk '/^\[GNUPG:\] VALIDSIG / && NF >= 12 { print $12; exit }')"
    [ -n "$SIGNER_FPR" ] || die "gpg 返回成功但没有 VALIDSIG，拒绝安装"

    if [ -n "${XTERVO_GPG_FINGERPRINT:-}" ]; then
        EXPECTED_FPR="$(printf '%s' "$XTERVO_GPG_FINGERPRINT" | tr -d '[:space:]' | tr 'A-F' 'a-f')"
        ACTUAL_FPR="$(printf '%s' "$SIGNER_FPR" | tr 'A-F' 'a-f')"
        PRIMARY_FPR="$(printf '%s' "$SIGNER_PRIMARY_FPR" | tr 'A-F' 'a-f')"
        printf '%s\n' "$EXPECTED_FPR" | grep -Eq '^[0-9a-f]{40}$' ||
            die "XTERVO_GPG_FINGERPRINT 必须是 40 位十六进制指纹：$XTERVO_GPG_FINGERPRINT"
        if [ "$EXPECTED_FPR" != "$ACTUAL_FPR" ] &&
            { [ -z "$PRIMARY_FPR" ] || [ "$EXPECTED_FPR" != "$PRIMARY_FPR" ]; }; then
            die "签名指纹不匹配，拒绝安装
   期望：$EXPECTED_FPR
   签名：$ACTUAL_FPR
   主钥：${PRIMARY_FPR:-（无）}"
        fi
    fi
    info "GPG 签名校验通过（签名指纹：$SIGNER_FPR）"
fi

EXPECTED="$(awk -v f="$TARBALL" '
    { name = $2; sub(/^\*/, "", name); if (name == f) { print $1; exit } }
' "$TMP_DIR/SHA256SUMS")"
[ -n "$EXPECTED" ] || die "SHA256SUMS 中没有 $TARBALL"
printf '%s\n' "$EXPECTED" | grep -Eq '^[0-9a-fA-F]{64}$' ||
    die "SHA256SUMS 里的校验值格式非法：$EXPECTED"

ACTUAL="$(sha256_of "$TMP_DIR/$TARBALL")"
EXPECTED_LOWER="$(printf '%s' "$EXPECTED" | tr 'A-F' 'a-f')"
ACTUAL_LOWER="$(printf '%s' "$ACTUAL" | tr 'A-F' 'a-f')"
[ "$EXPECTED_LOWER" = "$ACTUAL_LOWER" ] ||
    die "SHA-256 校验失败，拒绝安装
   期望：$EXPECTED_LOWER
   实际：$ACTUAL_LOWER"
info "SHA-256 校验通过：$EXPECTED_LOWER"

# 发布包必须来自 GitHub，但仍检查路径穿越，避免坏 tarball 写到临时目录外。
if tar -tzf "$TMP_DIR/$TARBALL" | grep -E '(^/|(^|/)\.\.(/|$))' >/dev/null 2>&1; then
    die "发布包包含不安全路径，拒绝解压"
fi
tar -xzf "$TMP_DIR/$TARBALL" -C "$TMP_DIR" || die "解压失败：$TARBALL"

SRC="$TMP_DIR/xtervo-$VERSION-linux-x86_64"
[ -f "$SRC/install.sh" ] || die "发布包里找不到 install.sh（$SRC）"

# ---- 安装 ---------------------------------------------------------------
info "安装到 $PREFIX"
bash "$SRC/install.sh" --prefix "$PREFIX"

BIN="$PREFIX/bin/xtervo"
[ -x "$BIN" ] || die "安装器返回成功，但找不到 $BIN"
if command -v timeout >/dev/null 2>&1; then
    INSTALLED_VERSION="$(timeout 10 "$BIN" --version 2>/dev/null | sed -n '1p' || true)"
else
    INSTALLED_VERSION="$("$BIN" --version 2>/dev/null | sed -n '1p' || true)"
fi
info "完成：${INSTALLED_VERSION:-$BIN}"

case ":$PATH:" in
    *":$PREFIX/bin:"*) ;;
    *)
        printf '  提示：把 %s 加入 PATH：\n' "$PREFIX/bin"
        printf '        export PATH="%s:$PATH"\n' "$PREFIX/bin"
        ;;
esac
printf "  卸载：curl -fsSL https://raw.githubusercontent.com/%s/main/scripts/install-release.sh | sh -s -- --uninstall --prefix '%s'\n" \
    "$REPO" "$PREFIX"
