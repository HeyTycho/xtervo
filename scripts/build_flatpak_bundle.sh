#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 从本地 Flatpak repo 导出可分发的单文件 .flatpak bundle：
#   dist/xtervo-<version>-x86_64.flatpak
# 若 target/flatpak-build/repo 不存在，会先运行 test_flatpak_build.sh 完整构建。
# 用户安装：flatpak install --user ./dist/xtervo-<version>-x86_64.flatpak
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
IMAGE="${FLATPAK_IMAGE:-xtervo-flatpak-builder:41}"
APP_ID="io.github.HeyTycho.Xtervo"
VERSION="$(awk '
    /^\[workspace.package\]/ { in_pkg=1; next }
    /^\[/ { in_pkg=0 }
    in_pkg && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
' Cargo.toml)"
[[ -n "$VERSION" ]] || { echo "无法从 Cargo.toml 读取版本" >&2; exit 1; }
REPO="$ROOT/target/flatpak-build/repo"
OUT="$ROOT/dist/xtervo-${VERSION}-x86_64.flatpak"
if [[ ! -d "$REPO/refs/heads/app/$APP_ID" ]]; then
    echo "未找到本地 Flatpak repo，先运行 scripts/test_flatpak_build.sh ..." >&2
    "$ROOT/scripts/test_flatpak_build.sh"
fi
mkdir -p "$ROOT/dist"
rm -f "$OUT"
docker run --rm \
    --user "$(id -u):$(id -g)" \
    -v "$ROOT:/work" -w /work "$IMAGE" \
    flatpak build-bundle \
    --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
    /work/target/flatpak-build/repo "/work/dist/$(basename "$OUT")" "$APP_ID"
[[ -f "$OUT" ]] || { echo "未生成 $OUT" >&2; exit 1; }
(cd "$ROOT/dist" && sha256sum "$(basename "$OUT")" >"$(basename "$OUT").sha256")
cat "$OUT.sha256"
echo "bundle 已生成：$OUT"
