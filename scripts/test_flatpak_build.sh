#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 本地 Flatpak 构建/运行冒烟（Docker，不需要宿主 sudo / 不装宿主包）：
#   1. 构建带 flatpak + flatpak-builder 的 Fedora 41 镜像；
#   2. 用 pinned flatpak-cargo-generator.py 从 Cargo.lock 重新生成
#      packaging/flatpak/cargo-sources.json 并逐字节比对；
#   3. 在容器内 `flatpak --user install` org.freedesktop.Platform//25.08、
#      org.freedesktop.Sdk//25.08 与 rust-stable extension；
#   4. 运行 `flatpak-builder --repo=...` 构建 manifest（离线构建沙箱）；
#   5. 从本地 repo 安装，`flatpak run --command=xtervo ... --version/--help`
#      以及检查 /app 安装树；
#   6. 可选 Xvfb 首帧 GUI smoke（winit-software）。
#
# 所有 SDK/runtime 缓存、构建目录、repo 与日志都放在 target/flatpak-build/，
# 不会写入宿主系统包，也不会提交构建产物。
#
# 用法：
#   ./scripts/test_flatpak_build.sh
#   REGEN_SOURCES=1 ./scripts/test_flatpak_build.sh   # 重新生成并覆盖 cargo-sources.json
#   USE_BUILDER_CACHE=1 ./scripts/test_flatpak_build.sh # 复用 flatpak-builder state 缓存
#   SKIP_GUI=1 ./scripts/test_flatpak_build.sh        # 跳过 Xvfb GUI smoke
#   REBUILD_IMAGE=1 ./scripts/test_flatpak_build.sh   # 重建 Docker 镜像
#   FLATPAK_IMAGE=name ./scripts/test_flatpak_build.sh # 换镜像 tag
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

IMAGE="${FLATPAK_IMAGE:-xtervo-flatpak-builder:41}"
DOCKERFILE="$ROOT/packaging/docker/Dockerfile.flatpak-builder"
WORK="$ROOT/target/flatpak-build"
HOME_DIR="$WORK/home"
MANIFEST="$ROOT/packaging/flatpak/io.github.HeyTycho.Xtervo.yaml"
CARGO_SOURCES="$ROOT/packaging/flatpak/cargo-sources.json"
APP_ID="io.github.HeyTycho.Xtervo"
RUNTIME_VERSION="25.08"
GEN_COMMIT="9d86d336a39b9af38b86f114b6ce5820fe260f91"
GEN_URL="https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/$GEN_COMMIT/cargo/flatpak-cargo-generator.py"
GEN_SHA256="0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380"
GEN_SCRIPT="$WORK/tools/flatpak-cargo-generator.py"
HOST_UID="$(id -u)"
HOST_GID="$(id -g)"
REBUILD_IMAGE="${REBUILD_IMAGE:-0}"
REGEN_SOURCES="${REGEN_SOURCES:-0}"
USE_BUILDER_CACHE="${USE_BUILDER_CACHE:-0}"
SKIP_GUI="${SKIP_GUI:-0}"

CHECKS=0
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

# 容器内模拟系统 D-Bus：Flatpak 1.16 安装 app 时会查询 parental controls，
# 没有 system bus socket 会报 "Could not connect: No such file or directory"。
# 在容器内用 user 可写的 session dbus 作为 DBUS_SYSTEM_BUS_ADDRESS 即可。
container_exec() {
    docker run --rm --privileged \
        --user "$HOST_UID:$HOST_GID" \
        -e HOME=/home/builder \
        -e XDG_RUNTIME_DIR=/home/builder/.run \
        -v "$ROOT:/work" \
        -v "$HOME_DIR:/home/builder" \
        -w /work "$IMAGE" bash -ec '
set -euo pipefail
export HOME=/home/builder
export XDG_RUNTIME_DIR=/home/builder/.run
mkdir -p "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
SYS_BUS="$XDG_RUNTIME_DIR/system_bus_socket"
rm -f "$SYS_BUS"
dbus-daemon --session --address="unix:path=$SYS_BUS" --fork --print-address >/dev/null
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$SYS_BUS"
exec "$@"
' bash "$@"
}

container_plain() {
    docker run --rm \
        --user "$HOST_UID:$HOST_GID" \
        -e HOME=/home/builder \
        -v "$ROOT:/work" \
        -w /work "$IMAGE" "$@"
}

for tool in docker curl sha256sum cmp; do
    command -v "$tool" >/dev/null 2>&1 || fail "需要 $tool"
done
docker info >/dev/null 2>&1 || fail "Docker daemon 不可用"

mkdir -p "$WORK/tools" "$HOME_DIR/.local/share/flatpak" "$HOME_DIR/.cache" "$HOME_DIR/.config" "$HOME_DIR/.run"
chmod 700 "$HOME_DIR/.run"
chmod 755 "$WORK"

VERSION="$(awk '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
' Cargo.toml)"
[[ -n "$VERSION" ]] || fail "无法从 Cargo.toml 读取版本"

note "0/5 脚本语法"
bash -n "$ROOT/scripts/test_flatpak_build.sh" && pass "bash -n test_flatpak_build.sh 通过" || fail "bash -n 失败"

note "1/5 Docker 镜像（flatpak + flatpak-builder）"
if [[ "$REBUILD_IMAGE" == 1 ]] || ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    echo "  构建镜像 $IMAGE（首次需要 dnf 网络下载）"
    if ! docker build --network host -t "$IMAGE" -f "$DOCKERFILE" "$(dirname "$DOCKERFILE")" \
        >"$WORK/docker-build.log" 2>&1; then
        tail -60 "$WORK/docker-build.log" >&2
        fail "Docker 镜像构建失败（日志 $WORK/docker-build.log）"
    fi
    pass "Docker 镜像已构建（$IMAGE）"
else
    pass "复用已有 Docker 镜像（$IMAGE）"
fi

note "2/5 cargo-sources.json（pinned flatpak-cargo-generator）"
if ! printf '%s  %s\n' "$GEN_SHA256" "$GEN_SCRIPT" | sha256sum -c - >/dev/null 2>&1; then
    echo "  下载 pinned generator: $GEN_URL"
    curl -fsSL --retry 3 "$GEN_URL" -o "$GEN_SCRIPT.tmp"
    printf '%s  %s\n' "$GEN_SHA256" "$GEN_SCRIPT.tmp" | sha256sum -c - >/dev/null
    mv -f "$GEN_SCRIPT.tmp" "$GEN_SCRIPT"
fi
pass "flatpak-cargo-generator.py 校验通过（commit ${GEN_COMMIT:0:12}）"
GEN_OUT="$WORK/cargo-sources.generated.json"
rm -f "$GEN_OUT"
docker run --rm --network none \
    --user "$HOST_UID:$HOST_GID" \
    -v "$ROOT:/work" -w /work "$IMAGE" \
    python3 -B /work/target/flatpak-build/tools/flatpak-cargo-generator.py \
    /work/Cargo.lock -o /work/target/flatpak-build/cargo-sources.generated.json
if [[ "$REGEN_SOURCES" == 1 || ! -f "$CARGO_SOURCES" ]]; then
    cp -f "$GEN_OUT" "$CARGO_SOURCES"
    pass "cargo-sources.json 已生成（$(du -h "$CARGO_SOURCES" | cut -f1)）"
elif cmp -s "$GEN_OUT" "$CARGO_SOURCES"; then
    pass "cargo-sources.json 与 pinned generator 生成结果逐字节一致（$(du -h "$CARGO_SOURCES" | cut -f1)）"
else
    fail "cargo-sources.json 与 Cargo.lock 不一致；运行 REGEN_SOURCES=1 $0 重新生成"
fi

note "3/5 SDK / runtime / rust-stable extension（容器 user 安装，缓存在 target/）"
if ! container_exec bash -ec '
set -euo pipefail
missing=()
for ref in \
    "org.freedesktop.Platform//25.08" \
    "org.freedesktop.Sdk//25.08" \
    "org.freedesktop.Sdk.Extension.rust-stable//25.08"; do
    flatpak info --user "$ref" >/dev/null 2>&1 || missing+=("$ref")
done
if [ "${#missing[@]}" -gt 0 ]; then
    flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
    flatpak install --user -y --noninteractive --no-related flathub "${missing[@]}"
fi
flatpak --version
flatpak-builder --version
flatpak info --user org.freedesktop.Platform//25.08 | grep -m1 "Version:"
flatpak info --user org.freedesktop.Sdk//25.08 | grep -m1 "Version:"
flatpak info --user org.freedesktop.Sdk.Extension.rust-stable//25.08 | grep -m1 "Version:"
' >"$WORK/sdk-install.log" 2>&1; then
    tail -60 "$WORK/sdk-install.log" >&2
    fail "Flatpak SDK/runtime/rust-stable extension 安装或检查失败（日志 $WORK/sdk-install.log）"
fi
pass "flatpak-builder + Platform/Sdk/rust-stable $RUNTIME_VERSION 就绪"

note "4/5 flatpak-builder --repo=... 构建"
rm -rf "$WORK/repo" "$WORK/build-dir" "$WORK/build-dir.tmp"
if [[ "$USE_BUILDER_CACHE" != 1 ]]; then
    rm -rf "$WORK/state"
fi
mkdir -p "$WORK/repo" "$WORK/build-dir" "$WORK/state"
if ! container_exec bash -ec '
set -euo pipefail
flatpak-builder --user --force-clean --disable-rofiles-fuse --keep-build-dirs \
    --repo=/work/target/flatpak-build/repo \
    --state-dir=/work/target/flatpak-build/state \
    /work/target/flatpak-build/build-dir \
    /work/packaging/flatpak/io.github.HeyTycho.Xtervo.yaml
' >"$WORK/build.log" 2>&1; then
    tail -80 "$WORK/build.log" >&2
    fail "flatpak-builder 构建失败（日志 $WORK/build.log）"
fi
pass "flatpak-builder 构建成功并导出本地 repo"
find "$WORK/repo/refs/heads/app/$APP_ID" -type f 2>/dev/null | grep -q . &&
    pass "本地 repo 含 app/$APP_ID 引用" || fail "本地 repo 缺少 app/$APP_ID 引用"
FILES="$WORK/build-dir/files"
assert_exec "$FILES/bin/xtervo" "构建产物包含 /app/bin/xtervo"
assert_file "$FILES/share/applications/$APP_ID.desktop" "构建产物包含 desktop 文件"
assert_file "$FILES/share/metainfo/$APP_ID.metainfo.xml" "构建产物包含 AppStream metainfo"
assert_file "$FILES/share/icons/hicolor/512x512/apps/$APP_ID.png" "构建产物包含 512 图标"
assert_file "$FILES/share/icons/hicolor/64x64/apps/$APP_ID.png" "构建产物包含 64 图标"
assert_file "$FILES/share/licenses/$APP_ID/LICENSE" "构建产物包含 LICENSE"
assert_file "$FILES/share/doc/$APP_ID/THIRD_PARTY_NOTICES.md" "构建产物包含 THIRD_PARTY_NOTICES.md"
if ! container_plain bash -ec '
set -euo pipefail
desktop-file-validate /work/target/flatpak-build/build-dir/files/share/applications/io.github.HeyTycho.Xtervo.desktop
appstreamcli validate --no-net /work/target/flatpak-build/build-dir/files/share/metainfo/io.github.HeyTycho.Xtervo.metainfo.xml
' >"$WORK/metadata-validate.log" 2>&1; then
    tail -40 "$WORK/metadata-validate.log" >&2
    fail "构建产物 desktop/AppStream 校验失败（日志 $WORK/metadata-validate.log）"
fi
pass "desktop-file-validate 与 appstreamcli validate --no-net 通过"

note "5/5 安装后运行（--version / --help / Xvfb GUI smoke）"
if ! container_exec bash -ec '
set -euo pipefail
flatpak --user install --reinstall --noninteractive /work/target/flatpak-build/repo io.github.HeyTycho.Xtervo
' >"$WORK/install.log" 2>&1; then
    tail -40 "$WORK/install.log" >&2
    fail "flatpak --user install <repo> 失败（日志 $WORK/install.log）"
fi
pass "从本地 repo 安装 $APP_ID 成功"
if ! container_exec bash -ec '
set -euo pipefail
flatpak run --user --command=xtervo io.github.HeyTycho.Xtervo --version
flatpak run --user --command=xtervo io.github.HeyTycho.Xtervo --help >/dev/null
flatpak run --user --command=ls io.github.HeyTycho.Xtervo -l \
    /app/bin/xtervo \
    /app/share/applications/io.github.HeyTycho.Xtervo.desktop \
    /app/share/metainfo/io.github.HeyTycho.Xtervo.metainfo.xml \
    /app/share/icons/hicolor/512x512/apps/io.github.HeyTycho.Xtervo.png \
    /app/share/icons/hicolor/64x64/apps/io.github.HeyTycho.Xtervo.png \
    /app/share/licenses/io.github.HeyTycho.Xtervo/LICENSE
' >"$WORK/run.log" 2>&1; then
    tail -40 "$WORK/run.log" >&2
    fail "flatpak run --command=xtervo 失败（日志 $WORK/run.log）"
fi
grep -qxF "xtervo $VERSION" <(grep -m1 '^xtervo ' "$WORK/run.log") &&
    pass "flatpak run --command=xtervo ... --version 输出 xtervo $VERSION" ||
    fail "flatpak run --version 输出异常（见 $WORK/run.log）"
grep -q "/app/bin/xtervo" "$WORK/run.log" &&
    pass "flatpak run 沙箱 /app 安装树可读" ||
    fail "flatpak run 沙箱 /app 检查失败（见 $WORK/run.log）"

# 宿主 shell：Flatpak 内本地 pane 必须经 flatpak-spawn --host 在宿主机运行，
# 而不是 runtime 的沙箱 shell；同时验证显式回退开关。
HOST_CHECK_DIR="$HOME_DIR/.flatpak-shell-check"
rm -rf "$HOST_CHECK_DIR"
mkdir -p "$HOST_CHECK_DIR"
cat >"$WORK/host-shell-check.sh" <<'EOF'
#!/bin/bash
set -euo pipefail
export HOME=/home/builder XDG_RUNTIME_DIR=/home/builder/.run
mkdir -p "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
Xvfb :98 -screen 0 1280x800x24 -nolisten tcp >/work/target/flatpak-build/xvfb-host.log 2>&1 &
XPID=$!
trap 'kill $XPID 2>/dev/null || true' EXIT
for _ in $(seq 1 100); do
    [ -S /tmp/.X11-unix/X98 ] && break
    sleep 0.1
done
run_marker() {
    local marker="$1" cmd="$2" expected="$3"; shift 3
    rm -f "$marker"
    local inst="/home/builder/.run/xtervo-shell-check-$(basename "$marker")"
    rm -rf "$inst"
    mkdir -p "$inst"
    DISPLAY=:98 flatpak run --user \
        --env=SLINT_BACKEND=winit-software \
        --env=XTERVO_SINGLE_INSTANCE=0 \
        --env=XTERVO_INSTANCE_DIR="$inst" \
        "$@" io.github.HeyTycho.Xtervo --cols 80 --rows 24 \
        --shell /bin/sh -- -c "$cmd" \
        >/work/target/flatpak-build/host-shell-app.log 2>&1 &
    local pid=$!
    for _ in $(seq 1 150); do
        [ -f "$marker" ] && break
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    flatpak kill io.github.HeyTycho.Xtervo >/dev/null 2>&1 || true
    if [ ! -f "$marker" ]; then
        echo "SHELL_CHECK_FAILED expected=$marker"
        cat /work/target/flatpak-build/host-shell-app.log || true
        return 1
    fi
    grep -qxF "$expected" "$marker" || { echo "SHELL_CHECK_BAD_MARKER $marker"; return 1; }
    return 0
}
run_marker /home/builder/.flatpak-host-shell-ok \
    'test ! -e /.flatpak-info && printf HOST_SHELL_OK > /home/builder/.flatpak-host-shell-ok' \
    HOST_SHELL_OK
echo HOST_SHELL_CHECK_OK
run_marker /home/builder/.flatpak-sandbox-shell-ok \
    'test -e /.flatpak-info && printf SANDBOX_SHELL_OK > /home/builder/.flatpak-sandbox-shell-ok' \
    SANDBOX_SHELL_OK --env=XTERVO_FLATPAK_SANDBOX_SHELL=1
echo SANDBOX_SHELL_CHECK_OK
EOF
chmod 755 "$WORK/host-shell-check.sh"
if ! container_exec env HOME=/home/builder XDG_RUNTIME_DIR=/home/builder/.run \
    dbus-run-session -- bash /work/target/flatpak-build/host-shell-check.sh \
    >"$WORK/host-shell-check.log" 2>&1; then
    tail -60 "$WORK/host-shell-check.log" >&2
    fail "Flatpak host-shell / sandbox-shell 检查失败（日志 $WORK/host-shell-check.log）"
fi
grep -q HOST_SHELL_CHECK_OK "$WORK/host-shell-check.log" &&
    pass "本地 pane 默认经 flatpak-spawn --host 在宿主运行（/.flatpak-info 不存在）" ||
    fail "宿主 shell 检查缺少 HOST_SHELL_CHECK_OK"
grep -q SANDBOX_SHELL_CHECK_OK "$WORK/host-shell-check.log" &&
    pass "XTERVO_FLATPAK_SANDBOX_SHELL=1 回退沙箱 shell 通过" ||
    fail "沙箱 shell 回退检查失败"

if [[ "$SKIP_GUI" == 1 ]]; then
    skip "SKIP_GUI=1，跳过 Xvfb GUI smoke"
else
    # 默认字体链必须能找到 Freedesktop runtime 的 /usr/share/fonts/dejavu/...；
    # 这里故意不写 font_family，验证默认字体路径修复。
    APP_DATA="$HOME_DIR/.var/app/$APP_ID"
    rm -rf "$APP_DATA"
    mkdir -p "$APP_DATA/config/xtervo"
    cat >"$WORK/gui-smoke.sh" <<'EOF'
#!/bin/bash
set -euo pipefail
export HOME=/home/builder XDG_RUNTIME_DIR=/home/builder/.run
mkdir -p "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
Xvfb :99 -screen 0 1280x800x24 -nolisten tcp >/work/target/flatpak-build/xvfb.log 2>&1 &
XPID=$!
trap 'kill $XPID 2>/dev/null || true' EXIT
for _ in $(seq 1 100); do
    [ -S /tmp/.X11-unix/X99 ] && break
    sleep 0.1
done
if [ ! -S /tmp/.X11-unix/X99 ]; then
    echo XVFB_NOT_READY
    cat /work/target/flatpak-build/xvfb.log
    exit 1
fi
DISPLAY=:99 timeout 120 flatpak run --user \
    --env=SLINT_BACKEND=winit-software \
    --env=XTERVO_INSTANCE_DIR=/home/builder/.run/xtervo-instance \
    io.github.HeyTycho.Xtervo --exit-after-first
EOF
    chmod 755 "$WORK/gui-smoke.sh"
    if ! container_exec env HOME=/home/builder XDG_RUNTIME_DIR=/home/builder/.run \
        dbus-run-session -- bash /work/target/flatpak-build/gui-smoke.sh \
        >"$WORK/gui-smoke.log" 2>&1; then
        tail -60 "$WORK/gui-smoke.log" >&2
        fail "Xvfb GUI smoke 失败（日志 $WORK/gui-smoke.log）"
    fi
    grep -q "FIRST_DAMAGE_US" "$WORK/gui-smoke.log" &&
        pass "Xvfb 首帧 GUI smoke 通过（--exit-after-first，winit-software，默认字体）" ||
        fail "Xvfb GUI smoke 缺少首帧输出（日志 $WORK/gui-smoke.log）"
fi

note "完成"
echo "  $CHECKS 项检查通过；日志与构建产物保留在 target/flatpak-build/"
echo "  build.log / install.log / run.log / host-shell-check.log / gui-smoke.log / metadata-validate.log"
