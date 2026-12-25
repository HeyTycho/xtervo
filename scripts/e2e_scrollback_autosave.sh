#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 周期 scrollback autosave + 崩溃恢复 e2e（隔离 HOME/XDG/Xvfb，不触碰用户会话）。
#
# 覆盖：
#   1. 开启 restore_scrollback + autosave_scrollback 后，运行中后台 worker 把
#      v3 scrollback（gzip+base64）写入 session.json（无需正常退出）；
#   2. 进程被 SIGKILL 后 running marker 保留；
#   3. 重新启动检测到异常退出，恢复最近周期快照里的屏幕/历史（preload 日志 +
#      上滚 Frame dump 能看到崩溃前标记行）；
#   4. 恢复后的会话继续周期 autosave，最后正常关闭走最终保存并清除 marker。
#
# 用法：
#   cargo build -p xtervo-app --release --bin xtervo --bin xwin --bin xclick --bin xkey
#   ./scripts/e2e_scrollback_autosave.sh
# 环境变量：XTERVO_BIN / XWIN_BIN / XCLICK_BIN / XKEY_BIN /
#           SCROLLBACK_AUTOSAVE_E2E_OUT / E2E_DISPLAY。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=${SCROLLBACK_AUTOSAVE_E2E_OUT:-$ROOT/.logs/scrollback-autosave/e2e}
export XTERVO_INSTANCE_DIR="$OUT/instance"
export XTERVO_SINGLE_INSTANCE=0
export XDG_RUNTIME_DIR="$OUT/runtime"
mkdir -p "$OUT/shots" "$OUT/home" "$OUT/logs" "$OUT/instance" "$OUT/runtime" /tmp/.X11-unix
chmod 700 "$OUT/runtime"
rm -f "$OUT"/app_*.log "$OUT"/frame_*.txt "$OUT/session.json" \
    "$OUT/session.json.bak" "$OUT/session.json.tmp" "$OUT/session.running" \
    "$OUT/session.crashes" "$OUT/config.toml" "$OUT/profiles.toml"
rm -rf "$OUT/xdg" && mkdir -p "$OUT/xdg/config" "$OUT/xdg/state"

COMMON=$(git rev-parse --git-common-dir)
MAIN_ROOT=$(cd "$(dirname "$COMMON")" && pwd)
PERF=${XTERVO_PERF_DIR:-$MAIN_ROOT/.perf}
XVFB_BIN=${E2E_XVFB_BIN:-$PERF/xvfb/usr/bin/Xvfb}
[ -x "$XVFB_BIN" ] || XVFB_BIN=$(command -v Xvfb || true)
[ -x "$XVFB_BIN" ] || { echo "找不到 Xvfb；不会回退到 Xephyr" >&2; exit 2; }
OPENBOX=$PERF/openbox/usr/bin/openbox
OPENBOX_LIB=$PERF/openbox/usr/lib/x86_64-linux-gnu

BIN=${XTERVO_BIN:-$ROOT/target/release/xtervo}
XWIN=${XWIN_BIN:-$ROOT/target/release/xwin}
XCLICK=${XCLICK_BIN:-$ROOT/target/release/xclick}
XKEY=${XKEY_BIN:-$ROOT/target/release/xkey}
for f in "$BIN" "$XWIN" "$XCLICK" "$XKEY"; do
    [ -x "$f" ] || { echo "缺少 $f（先构建 release 二进制或设置 XTERVO_BIN 等）" >&2; exit 2; }
done

export DISPLAY=${E2E_DISPLAY:-:193}
# 宿主是 Wayland 会话时 WAYLAND_DISPLAY 仍在环境里，winit 会优先找 Wayland
# 合成器而忽略隔离的 Xvfb；e2e 明确只验证 X11/Xvfb 路径。
unset WAYLAND_DISPLAY WAYLAND_SOCKET
export HOME="$OUT/home"
export XDG_CONFIG_HOME="$OUT/xdg/config"
export XDG_STATE_HOME="$OUT/xdg/state"
export LANG=C.UTF-8
export LC_ALL=C.UTF-8
export XMODIFIERS=@im=none
export SLINT_BACKEND=winit-software
unset XTERVO_SETTINGS_LEGACY
if xdpyinfo >/dev/null 2>&1; then
    echo "display $DISPLAY 已被占用；先换 E2E_DISPLAY 或停掉占用它的测试会话。" >&2
    exit 2
fi

XVFB_PID=""
OB_PID=""
APP_PID=""
cleanup() {
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$OB_PID" ] && kill "$OB_PID" 2>/dev/null || true
    [ -n "$XVFB_PID" ] && kill "$XVFB_PID" 2>/dev/null || true
}
trap cleanup EXIT

"$XVFB_BIN" "$DISPLAY" -screen 0 1600x1000x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVFB_PID=$!
for _ in $(seq 1 100); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.05; done
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb 启动失败：$OUT/xvfb.log" >&2; exit 2; }
if [ -x "$OPENBOX" ]; then
    LD_LIBRARY_PATH=$OPENBOX_LIB "$OPENBOX" >"$OUT/openbox.log" 2>&1 &
    OB_PID=$!
    sleep 0.6
fi

WIN=""
ABS_X=0
ABS_Y=0
W=0
H=0

refresh_geom() {
    WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}')
    [ -n "$WIN" ] || { echo "找不到 xtervo 窗口" >&2; exit 2; }
    ABS_X=$(xwininfo -id "$WIN" | awk '/Absolute upper-left X/{print $NF}')
    ABS_Y=$(xwininfo -id "$WIN" | awk '/Absolute upper-left Y/{print $NF}')
    W=$(xwininfo -id "$WIN" | awk '/Width:/{print $2}')
    H=$(xwininfo -id "$WIN" | awk '/Height:/{print $2}')
}

start_app() {  # <tag>
    local tag=$1
    local log="$OUT/app_$tag.log"
    : >"$log"
    XTERVO_CONFIG="$OUT/config.toml" \
    XTERVO_PROFILES="$OUT/profiles.toml" \
    XTERVO_SESSION="$OUT/session.json" \
    XTERVO_LOG_DIR="$OUT/logs" \
    XTERVO_FRAME_DUMP="$OUT/frame_$tag.txt" \
        "$BIN" --cols 100 --rows 24 --shell /bin/sh >"$log" 2>&1 &
    APP_PID=$!
    WIN=""
    for _ in $(seq 1 200); do
        WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true)
        [ -n "$WIN" ] && break
        sleep 0.05
    done
    [ -n "$WIN" ] || { echo "启动失败（$tag）：$log" >&2; tail -40 "$log" >&2 || true; exit 2; }
    "$XWIN" xtervo 20 20 >/dev/null 2>&1 || true
    sleep 1.5
    refresh_geom
    echo "  app=$tag window=${W}x${H} at ${ABS_X},${ABS_Y}"
}

focus_term() { "$XWIN" xtervo >/dev/null 2>&1 || true; sleep 0.15; }
type_text() { focus_term; "$XKEY" "$1" >/dev/null; }
enter() { "$XKEY" --key enter >/dev/null; }

wait_log() {  # <file> <needle> <timeout-deciseconds>
    local file=$1 needle=$2 limit=${3:-150}
    for _ in $(seq 1 "$limit"); do
        grep -qF "$needle" "$file" 2>/dev/null && return 0
        sleep 0.1
    done
    return 1
}

wait_frame_contains() {  # <file> <needle> <timeout-deciseconds>
    local file=$1 needle=$2 limit=${3:-80}
    for _ in $(seq 1 "$limit"); do
        [ -f "$file" ] && grep -qF "$needle" "$file" && return 0
        sleep 0.1
    done
    return 1
}

wheel_up_at() {  # <abs-x> <abs-y> <times>
    local x=$1 y=$2 times=${3:-8}
    focus_term
    for _ in $(seq 1 "$times"); do
        "$XCLICK" "$x" "$y" 4 >/dev/null 2>&1 || true
        sleep 0.05
    done
    sleep 0.5
}

close_app_gracefully() {
    [ -n "$APP_PID" ] || return 0
    refresh_geom
    "$XCLICK" "$((ABS_X + W / 2))" "$((ABS_Y + H / 2))" >/dev/null 2>&1 || true
    sleep 0.2
    for _attempt in 1 2 3; do
        focus_term
        "$XKEY" q --ctrl --shift >/dev/null 2>&1 || true
        for _ in $(seq 1 60); do
            kill -0 "$APP_PID" 2>/dev/null || break
            sleep 0.05
        done
        kill -0 "$APP_PID" 2>/dev/null || break
    done
    if kill -0 "$APP_PID" 2>/dev/null; then
        echo "正常关闭超时，强制结束" >&2
        kill "$APP_PID" 2>/dev/null || true
    fi
    wait "$APP_PID" 2>/dev/null || true
    APP_PID=""
    sleep 0.4
}

cat >"$OUT/config.toml" <<'EOF'
version = 1
language = "en"
restore_session_on_startup = true
restore_scrollback = true
restore_scrollback_lines = 500
autosave_scrollback = true
confirm_close = false
EOF
cat >"$OUT/profiles.toml" <<'EOF'
version = 2
next_id = 1
EOF

echo "== app A: produce history, wait for periodic scrollback autosave, crash with SIGKILL"
start_app A
type_text 'echo XTERVO_AUTOSAVE_MARKER'
enter
sleep 0.4
type_text 'seq 1 150'
enter
sleep 0.6
# 首次周期保存可能在输入输出前就发生；等到包含本轮输出的下一轮保存（约 15s）。
for _ in $(seq 1 350); do
    saved=$(grep -c '\[session\] autosave-scrollback: 已保存' "$OUT/app_A.log" 2>/dev/null || true)
    [ "${saved:-0}" -ge 2 ] && break
    sleep 0.1
done
saved=$(grep -c '\[session\] autosave-scrollback: 已保存' "$OUT/app_A.log" 2>/dev/null || true)
[ "${saved:-0}" -ge 2 ] || {
    echo "周期 scrollback autosave 未在超时内写盘：$OUT/app_A.log" >&2
    tail -80 "$OUT/app_A.log" >&2
    exit 1
}
grep -q '\[session\] autosave-scrollback: 已启动后台捕获' "$OUT/app_A.log" || {
    echo "缺少后台捕获启动日志：$OUT/app_A.log" >&2; exit 1;
}
[ "$(stat -c %a "$OUT/session.json")" = "600" ] || {
    echo "周期 autosave 的 session.json 权限不是 600" >&2; exit 1;
}
python3 - "$OUT/session.json" <<'PY'
import base64, gzip, json, sys

path = sys.argv[1]
data = json.load(open(path, encoding="utf-8"))
assert data["version"] == 3, data.get("version")
leaf = data["windows"][0]["tabs"][0]["tree"]
assert leaf["kind"] == "leaf", leaf
blob = leaf["scrollback"]
assert blob["codec"] == "gzip+base64", blob.get("codec")
snapshot = json.loads(gzip.decompress(base64.b64decode(blob["data"])))
lines = ["".join(cell["ch"] for cell in line["cells"]) for line in snapshot["history"] + snapshot["visible"]]
assert any("XTERVO_AUTOSAVE_MARKER" in line for line in lines), lines[-20:]
assert any(line.strip() == "150" for line in lines), lines[-20:]
print("  PASS periodic autosave v3: history=%d visible=%d bytes=%d" % (
    len(snapshot["history"]), len(snapshot["visible"]), len(blob["data"])))
PY
# 硬杀：不触发退出保存/mark_clean，running marker 必须留下。
kill -9 "$APP_PID" 2>/dev/null || true
wait "$APP_PID" 2>/dev/null || true
APP_PID=""
sleep 0.3
[ -f "$OUT/session.running" ] || { echo "SIGKILL 后 running marker 丢失" >&2; exit 1; }

echo "== app B: restart, verify unclean detection + restored scrollback + periodic autosave"
start_app B
wait_log "$OUT/app_B.log" "[session] 检测到上次异常退出" 100 || {
    echo "重启未检测到 crash marker：$OUT/app_B.log" >&2; tail -60 "$OUT/app_B.log" >&2; exit 1;
}
wait_log "$OUT/app_B.log" "[pty] scrollback preload: history=" 100 || {
    echo "崩溃恢复后未 preload scrollback：$OUT/app_B.log" >&2; tail -80 "$OUT/app_B.log" >&2; exit 1;
}
refresh_geom
wheel_up_at "$((ABS_X + W / 2))" "$((ABS_Y + H / 2))" 30
wait_frame_contains "$OUT/frame_B.txt" "XTERVO_AUTOSAVE_MARKER" 80 || {
    echo "恢复后上滚未看到周期 autosave 的标记行：$OUT/frame_B.txt" >&2
    tail -40 "$OUT/frame_B.txt" >&2 || true
    exit 1
}
grep -q '\[session\] restore tab ' "$OUT/app_B.log" || {
    echo "恢复日志缺少 restore tab：$OUT/app_B.log" >&2; exit 1;
}
# 恢复后的会话也要继续周期保存（2s tick 在布局去重后仍会触发后台捕获）。
wait_log "$OUT/app_B.log" "[session] autosave-scrollback: 已保存" 200 || {
    echo "恢复后的会话未继续周期 autosave：$OUT/app_B.log" >&2
    tail -80 "$OUT/app_B.log" >&2
    exit 1
}
echo "  PASS crash recovery: preload=$(grep -o 'scrollback preload: history=[0-9]*' "$OUT/app_B.log" | head -1)"

close_app_gracefully
wait_log "$OUT/app_B.log" "[session] exit: 已保存" 100 || {
    echo "正常退出最终保存缺失：$OUT/app_B.log" >&2; tail -80 "$OUT/app_B.log" >&2; exit 1;
}
for _ in $(seq 1 40); do
    [ ! -f "$OUT/session.running" ] && break
    sleep 0.05
done
[ ! -f "$OUT/session.running" ] || { echo "正常退出后 running marker 未清除" >&2; exit 1; }
python3 - "$OUT/session.json" <<'PY'
import base64, gzip, json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
leaf = data["windows"][0]["tabs"][0]["tree"]
blob = leaf["scrollback"]
assert blob["codec"] == "gzip+base64"
snap = json.loads(gzip.decompress(base64.b64decode(blob["data"])))
assert snap["history"] or snap["visible"], "exit snapshot lost scrollback"
PY

echo "PASS scrollback autosave e2e：$OUT"
