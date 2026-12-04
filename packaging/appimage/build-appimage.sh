#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 从发布 tarball 生成单文件 AppImage（Linux x86_64）。
#
#   ./packaging/appimage/build-appimage.sh                 # → dist/xtervo-<ver>-x86_64.AppImage
#   ./packaging/appimage/build-appimage.sh /tmp/out        # 指定输出目录
#   XTERVO_APPIMAGE_OUT=/tmp/out ./packaging/appimage/build-appimage.sh
#   XTERVO_TARBALL=dist/...tar.gz ./packaging/appimage/build-appimage.sh
#   APPIMAGETOOL=/path/to/appimagetool ./packaging/appimage/build-appimage.sh
#   KEEP_WORK=1 ./packaging/appimage/build-appimage.sh     # 保留 target/appimage-build/AppDir
#
# 说明：
#   - 没有 dist tarball 时调用 scripts/package.sh（只出 tar.gz），与发布包同源；
#   - AppDir 布局对齐 scripts/install.sh：usr/bin/xtervo、usr/share/xtervo、
#     hicolor 图标与 desktop 项；
#   - appimagetool 首次运行下载到 target/appimage-cache/（可执行文件，约 10MB），
#     没有 FUSE 时用 APPIMAGE_EXTRACT_AND_RUN=1 运行；
#   - 不联网获取其它东西；脚本可在仓库根或任意目录运行。
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
CALLER_PWD="$PWD"
cd "$ROOT"

ARCH="$(uname -m)"
APPIMAGE_ARCH="x86_64"

die() { echo "!! $*" >&2; exit 1; }
info() { printf '== %s ==\n' "$*"; }
warn() { echo "  警告：$*" >&2; }

usage() {
    cat <<'EOF'
用法: ./packaging/appimage/build-appimage.sh [输出目录]

  -h, --help     显示本帮助

环境变量:
  XTERVO_APPIMAGE_OUT  输出目录（默认 dist/）
  XTERVO_TARBALL       指定发布 tarball（默认 dist/xtervo-<version>-linux-x86_64.tar.gz）
  APPIMAGETOOL         已有 appimagetool 可执行文件（跳过下载）
  APPIMAGETOOL_URL     覆盖 appimagetool 下载地址
  APPIMAGETOOL_CACHE   appimagetool 缓存目录（默认 target/appimage-cache）
  KEEP_WORK=1          保留 target/appimage-build/AppDir
  SKIP_SMOKE=1         跳过生成后的 --version 冒烟
EOF
}

case "${1:-}" in
    -h | --help)
        usage
        exit 0
        ;;
    -*)
        die "未知参数：$1（-h 查看用法）"
        ;;
esac
[[ $# -le 1 ]] || die "参数过多（-h 查看用法）"

[[ "$ARCH" == "$APPIMAGE_ARCH" ]] || die "只支持 x86_64（当前 $ARCH）；AppImage 运行时仅提供 x86_64"
[[ "$(uname -s)" == "Linux" ]] || die "AppImage 只能在 Linux 上构建（当前 $(uname -s)）"
for tool in tar gzip sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
done

# ---- 版本 / 输出目录 -----------------------------------------------------
VERSION="$(awk '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
' Cargo.toml)"
[[ -n "$VERSION" ]] || die "无法从 Cargo.toml 读取 workspace.package.version"

OUT_ARG="${1:-}"
if [[ -n "$OUT_ARG" ]]; then
    case "$OUT_ARG" in
        /*) OUT_DIR="$OUT_ARG" ;;
        *) OUT_DIR="$CALLER_PWD/$OUT_ARG" ;;
    esac
else
    OUT_DIR="${XTERVO_APPIMAGE_OUT:-$ROOT/dist}"
fi
mkdir -p -- "$OUT_DIR"
OUT_DIR="$(cd -- "$OUT_DIR" && pwd)"

# ---- 定位发布 tarball -----------------------------------------------------
TARBALL="${XTERVO_TARBALL:-}"
if [[ -z "$TARBALL" ]]; then
    TARBALL="$ROOT/dist/xtervo-$VERSION-linux-$APPIMAGE_ARCH.tar.gz"
    if [[ ! -f "$TARBALL" ]]; then
        info "dist/ 没有 xtervo-$VERSION-linux-$APPIMAGE_ARCH.tar.gz，调用 scripts/package.sh"
        # package.sh 会拒绝 dirty worktree；需要临时包时由调用者显式 ALLOW_DIRTY=1。
        SKIP_DEB=1 "$ROOT/scripts/package.sh" "$ROOT/dist"
        TARBALL="$ROOT/dist/xtervo-$VERSION-linux-$APPIMAGE_ARCH.tar.gz"
    fi
fi
[[ -f "$TARBALL" ]] || die "找不到发布 tarball：$TARBALL（先跑 scripts/package.sh）"
TARBALL="$(readlink -m -- "$TARBALL")"
info "使用 tarball：$TARBALL"

# ---- 解压 -----------------------------------------------------------------
WORK="$ROOT/target/appimage-build"
rm -rf -- "$WORK"
mkdir -p -- "$WORK/extract"
trap '[[ "${KEEP_WORK:-0}" == 1 ]] || rm -rf -- "$WORK"' EXIT

info "解压发布包"
tar -xzf "$TARBALL" -C "$WORK/extract" || die "解压失败：$TARBALL"
SRC=""
for candidate in "$WORK/extract/xtervo-$VERSION-linux-$APPIMAGE_ARCH" \
    "$WORK/extract"/*/; do
    if [[ -x "${candidate%/}/xtervo" ]]; then
        SRC="${candidate%/}"
        break
    fi
done
[[ -n "$SRC" ]] || die "tarball 里没有可执行的 xtervo"
[[ -x "$SRC/xtervo" ]] || die "找不到可执行文件：$SRC/xtervo"

# 以产物自身的 BUILD-INFO 为准命名，避免把旧 tarball 标成当前 Cargo 版本。
if [[ -f "$SRC/BUILD-INFO" ]]; then
    TARBALL_VERSION="$(sed -n 's/^version=//p' "$SRC/BUILD-INFO" | sed -n '1p')"
    if [[ -n "$TARBALL_VERSION" && "$TARBALL_VERSION" != "$VERSION" ]]; then
        warn "tarball 版本是 $TARBALL_VERSION，Cargo.toml 是 $VERSION；按 $TARBALL_VERSION 命名"
        VERSION="$TARBALL_VERSION"
    fi
fi
printf '%s\n' "$VERSION" | grep -Eq '^[0-9]+(\.[0-9]+)+([.-][0-9A-Za-z]+)*$' ||
    die "版本号不合法（无法安全用于文件名）：$VERSION"

# ---- AppDir ---------------------------------------------------------------
APPDIR="$WORK/AppDir"
DESKTOP_SRC="$ROOT/packaging/appimage/xtervo.desktop"
[[ -f "$DESKTOP_SRC" ]] || die "缺少 desktop 文件：$DESKTOP_SRC"
[[ -f "$ROOT/assets/icon.png" ]] || die "缺少图标：$ROOT/assets/icon.png"
[[ -f "$ROOT/assets/icon-small.png" ]] || die "缺少图标：$ROOT/assets/icon-small.png"

info "组装 AppDir"
mkdir -p -- "$APPDIR/usr/bin" \
    "$APPDIR/usr/share/applications" \
    "$APPDIR/usr/share/icons/hicolor/512x512/apps" \
    "$APPDIR/usr/share/icons/hicolor/64x64/apps" \
    "$APPDIR/usr/share/xtervo"

install -m 755 "$SRC/xtervo" "$APPDIR/usr/bin/xtervo"

# AppImage 规范要求 AppDir 根部有与 Icon= 同名的 PNG，以及 .DirIcon。
install -m 644 "$ROOT/assets/icon.png" "$APPDIR/xtervo.png"
ln -sfn xtervo.png "$APPDIR/.DirIcon"
install -m 644 "$ROOT/assets/icon.png" \
    "$APPDIR/usr/share/icons/hicolor/512x512/apps/xtervo.png"
install -m 644 "$ROOT/assets/icon-small.png" \
    "$APPDIR/usr/share/icons/hicolor/64x64/apps/xtervo.png"
# 与 scripts/install.sh 的 usr/share 布局对齐；图标也放一份供 XTERVO_ASSETS
# 的消费方使用（当前二进制的窗口图标是编译期内嵌的）。
install -m 644 "$ROOT/assets/icon.png" "$APPDIR/usr/share/xtervo/icon.png"

install -m 644 "$DESKTOP_SRC" "$APPDIR/xtervo.desktop"
install -m 644 "$DESKTOP_SRC" "$APPDIR/usr/share/applications/xtervo.desktop"

for doc in LICENSE README.md THIRD_PARTY_NOTICES.md LICENSING.md BUILD-INFO; do
    if [[ -f "$SRC/$doc" ]]; then
        install -m 644 "$SRC/$doc" "$APPDIR/usr/share/xtervo/$doc"
    else
        warn "tarball 缺少 $doc，跳过"
    fi
done

if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$APPDIR/xtervo.desktop" ||
        die "desktop 文件校验失败：$APPDIR/xtervo.desktop"
fi

# ---- AppRun ---------------------------------------------------------------
# 运行时不依赖 FUSE；APPDIR 由 AppImage runtime 设置，直接跑 AppDir 时用 $0 推导。
cat >"$APPDIR/AppRun" <<'APPRUN'
#!/bin/sh
# AppRun for xtervo — sets up the bundled paths and execs the terminal.
set -eu

APPDIR="${APPDIR:-$(dirname "$(readlink -f "$0")")}"

# 资源目录与 scripts/install.sh 的 usr/share 布局一致；当前二进制内嵌窗口图标，
# 保留该变量供资源查找/后续版本使用。
if [ -d "$APPDIR/usr/share/xtervo" ]; then
    XTERVO_ASSETS="${XTERVO_ASSETS:-$APPDIR/usr/share/xtervo}"
    export XTERVO_ASSETS
fi

# 如果将来随包带私有库，优先用 AppDir 内的版本；现在该目录通常不存在。
if [ -d "$APPDIR/usr/lib/xtervo" ]; then
    LD_LIBRARY_PATH="$APPDIR/usr/lib/xtervo${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    export LD_LIBRARY_PATH
fi

PATH="$APPDIR/usr/bin${PATH:+:$PATH}"
export PATH
if [ -n "${XDG_DATA_DIRS:-}" ]; then
    XDG_DATA_DIRS="$APPDIR/usr/share:$XDG_DATA_DIRS"
else
    XDG_DATA_DIRS="$APPDIR/usr/share:/usr/local/share:/usr/share"
fi
export XDG_DATA_DIRS

exec "$APPDIR/usr/bin/xtervo" "$@"
APPRUN
chmod 755 "$APPDIR/AppRun"

# ---- appimagetool ---------------------------------------------------------
APPIMAGETOOL_URL="${APPIMAGETOOL_URL:-https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage}"
CACHE_DIR="${APPIMAGETOOL_CACHE:-$ROOT/target/appimage-cache}"

if [[ -n "${APPIMAGETOOL:-}" ]]; then
    [[ -x "$APPIMAGETOOL" ]] ||
        die "APPIMAGETOOL 不可执行：$APPIMAGETOOL（去掉该变量则自动下载到 $CACHE_DIR）"
else
    APPIMAGETOOL="$CACHE_DIR/appimagetool-x86_64.AppImage"
fi

if [[ ! -x "$APPIMAGETOOL" ]]; then
    info "下载 appimagetool（$APPIMAGETOOL_URL）"
    mkdir -p -- "$CACHE_DIR"
    TOOL_TMP="$CACHE_DIR/.appimagetool.$$"
    if command -v curl >/dev/null 2>&1; then
        curl -fL --proto '=https' --proto-redir '=https' --tlsv1.2 \
            --retry 3 --connect-timeout 15 -o "$TOOL_TMP" "$APPIMAGETOOL_URL" ||
            { rm -f -- "$TOOL_TMP"; die "下载 appimagetool 失败"; }
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$TOOL_TMP" "$APPIMAGETOOL_URL" ||
            { rm -f -- "$TOOL_TMP"; die "下载 appimagetool 失败"; }
    else
        die "需要 curl 或 wget 下载 appimagetool（或设置 APPIMAGETOOL=/path/to/appimagetool）"
    fi
    chmod 755 -- "$TOOL_TMP"
    mv -f -- "$TOOL_TMP" "$APPIMAGETOOL"
fi
[[ -x "$APPIMAGETOOL" ]] || die "appimagetool 不可执行：$APPIMAGETOOL"

# ---- 生成 -----------------------------------------------------------------
OUT="$OUT_DIR/xtervo-$VERSION-$APPIMAGE_ARCH.AppImage"
rm -f -- "$OUT"
info "生成 $OUT"
# APPIMAGE_EXTRACT_AND_RUN 让 appimagetool 在无 FUSE 的构建机/容器里也能跑。
ARCH="$APPIMAGE_ARCH" APPIMAGE_EXTRACT_AND_RUN=1 \
    "$APPIMAGETOOL" "$APPDIR" "$OUT" || die "appimagetool 生成失败"
chmod 755 -- "$OUT"

if [[ "${SKIP_SMOKE:-0}" != 1 ]]; then
    info "冒烟：AppImage --version"
    VERSION_OUT="$("$OUT" --appimage-extract-and-run --version)" ||
        die "AppImage 冒烟失败（--version 退出码非 0）"
    printf '%s\n' "$VERSION_OUT" | grep -qxF "xtervo $VERSION" ||
        die "AppImage 的 --version 不是 xtervo $VERSION：$VERSION_OUT"
fi

info "完成"
printf '  AppImage  %s\n' "$OUT"
printf '  体积      %s\n' "$(du -h "$OUT" | awk '{print $1}')"
printf '  SHA-256   %s\n' "$(sha256sum "$OUT" | awk '{print $1}')"
if [[ "${KEEP_WORK:-0}" == 1 ]]; then
    printf '  AppDir    %s\n' "$APPDIR"
fi
