#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 本地构建 Snap 包（不发布、不上传）。
#
# Snapcraft 只识别项目根目录下的 snapcraft.yaml / snap/snapcraft.yaml，
# 而本仓库把 manifest 放在 packaging/snap/snapcraft.yaml。本脚本把仓库
# 复制到 target/snap-build/project（忽略 target/dist/.git 等），再把
# manifest 放到 project/snap/snapcraft.yaml，最后在该目录运行 `snapcraft pack`。
#
# 用法:
#   ./packaging/snap/build-snap.sh [--out DIR] [-- snapcraft 参数...]
#   ./packaging/snap/build-snap.sh -- --destructive-mode
#   XTERVO_SNAP_OUT=/tmp/out ./packaging/snap/build-snap.sh
#
# 要求:
#   - 已安装 snapcraft（本脚本不安装 snapcraft/LXD，也不联网下载工具）；
#   - 构建本身需要网络获取 build-packages、Rust 工具链、crates 与 Skia
#     预编译 archive（除非已有本地缓存）；
#   - 不执行 snapcraft login/upload/release，不修改宿主 snapd 状态。
set -euo pipefail
umask 022
export LC_ALL=C TZ=UTC

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
CALLER_PWD="$PWD"

die() { echo "!! $*" >&2; exit 1; }
info() { printf '== %s ==\n' "$*"; }

usage() {
    cat <<'EOF'
用法: ./packaging/snap/build-snap.sh [--out DIR] [-- snapcraft 参数...]

  -o, --out DIR     输出目录（默认 $XTERVO_SNAP_OUT 或仓库 dist/）
  -h, --help        显示本帮助
  --                之后的参数原样传给 `snapcraft pack`（例如 --destructive-mode）

环境变量:
  XTERVO_SNAP_OUT   输出目录（默认 dist/）
  KEEP_WORK=1       保留 target/snap-build/project 供排查
EOF
}

OUT_ARG=""
SNAP_ARGS=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        -o | --out)
            [[ $# -ge 2 ]] || die "--out 需要目录参数"
            OUT_ARG=$2
            shift 2
            ;;
        --out=*)
            OUT_ARG=${1#*=}
            shift
            ;;
        --)
            shift
            SNAP_ARGS+=("$@")
            break
            ;;
        -*)
            die "未知参数：$1（snapcraft 参数请放在 -- 之后；-h 查看用法）"
            ;;
        *)
            die "未知位置参数：$1（-h 查看用法）"
            ;;
    esac
done

if [[ -n "$OUT_ARG" ]]; then
    case "$OUT_ARG" in
        /*) OUT_DIR=$OUT_ARG ;;
        *) OUT_DIR="$CALLER_PWD/$OUT_ARG" ;;
    esac
else
    OUT_DIR="${XTERVO_SNAP_OUT:-$ROOT/dist}"
    case "$OUT_DIR" in
        /*) ;;
        *) OUT_DIR="$CALLER_PWD/$OUT_DIR" ;;
    esac
fi

command -v snapcraft >/dev/null 2>&1 ||
    die "找不到 snapcraft；请先安装 Snapcraft 8+（见 packaging/snap/README.md）"
for tool in tar cp mkdir find sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || die "缺少命令：$tool"
done
[[ -f "$ROOT/packaging/snap/snapcraft.yaml" ]] ||
    die "缺少 manifest：$ROOT/packaging/snap/snapcraft.yaml"
[[ "$(uname -s)" == "Linux" ]] || die "Snap 只能在 Linux 上构建（当前 $(uname -s)）"
[[ "$(uname -m)" == "x86_64" ]] ||
    die "当前 manifest 只定义 amd64/x86_64（宿主机 $(uname -m)）"

WORK="$ROOT/target/snap-build"
PROJECT="$WORK/project"
rm -rf -- "$PROJECT"
mkdir -p -- "$PROJECT/snap"
cleanup() {
    if [[ "${KEEP_WORK:-0}" == 1 ]]; then
        echo "保留构建目录：$PROJECT" >&2
    else
        rm -rf -- "$WORK"
    fi
}
trap cleanup EXIT

info "从仓库复制源码到 $PROJECT"
# 排除 VCS/构建/实验产物与其它 worktree；其余源码（含 .cargo/config.toml、
# vendor/、third_party/、packaging/、assets/）都进入 snapcraft 项目根目录。
tar -C "$ROOT" \
    --exclude=./.git \
    --exclude=./target \
    --exclude=./dist \
    --exclude=./dist-preview \
    --exclude=./.tmp \
    --exclude=./.logs \
    --exclude=./.perf \
    --exclude=./site \
    --exclude='*.stripped' \
    -cf - . | tar -C "$PROJECT" -xf -
cp -f -- "$ROOT/packaging/snap/snapcraft.yaml" "$PROJECT/snap/snapcraft.yaml"

info "运行 snapcraft pack（不发布）"
(
    cd "$PROJECT"
    if [[ "${#SNAP_ARGS[@]}" -gt 0 ]]; then
        snapcraft pack "${SNAP_ARGS[@]}"
    else
        snapcraft pack
    fi
)

mapfile -t SNAPS < <(find "$PROJECT" -maxdepth 2 -type f -name '*.snap' -print | LC_ALL=C sort)
[[ "${#SNAPS[@]}" -ge 1 ]] || die "snapcraft 未产出 .snap 文件（检查上方输出）"
SNAP_FILE="${SNAPS[0]}"
[[ "${#SNAPS[@]}" -eq 1 ]] ||
    die "产出多个 .snap，拒绝猜测要发布哪个：${SNAPS[*]}"
mkdir -p -- "$OUT_DIR"
OUT_FILE="$OUT_DIR/$(basename -- "$SNAP_FILE")"
cp -f -- "$SNAP_FILE" "$OUT_FILE"
chmod 644 -- "$OUT_FILE"

info "完成（未上传/未发布）"
printf '  snap      %s\n' "$OUT_FILE"
printf '  SHA-256   %s\n' "$(sha256sum "$OUT_FILE" | awk '{print $1}')"
