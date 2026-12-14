#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Scrollback v3 HiDPI (2×) 保存/恢复 e2e（headless Xvfb :192）。
#
# 覆盖：SLINT_SCALE_FACTOR=2 下窗口物理尺寸 2× 逻辑尺寸；session v3 保存
# physical w/h + scale_factor，重启同一 2× 显示时应按逻辑尺寸创建 pane 网格，
# 让 scrollback preload 尺寸匹配（旧实现按物理 w/h 算逻辑网格会翻倍丢历史），
# 且上滚能看到保存的历史标记。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=${SCROLLBACK_HIDPI_E2E_OUT:-$ROOT/.logs/scrollback-hidpi/e2e}
export XTERVO_INSTANCE_DIR="$OUT/instance"
export XTERVO_SINGLE_INSTANCE=0
export XDG_RUNTIME_DIR="$OUT/runtime"
mkdir -p "$XTERVO_INSTANCE_DIR" "$XDG_RUNTIME_DIR" "$OUT/home" "$OUT/logs" /tmp/.X11-unix
chmod 700 "$XDG_RUNTIME_DIR"
rm -f "$OUT"/app_*.log "$OUT"/frame_*.txt \
    "$OUT/session.json" "$OUT/session.json.bak" "$OUT/session.running" "$OUT/session.crashes"
rm -rf "$OUT/home" && mkdir -p "$OUT/home"

COMMON=$(git rev-parse --git-common-dir)
MAIN_ROOT=$(cd "$(dirname "$COMMON")" && pwd)
PERF=${XTERVO_PERF_DIR:-$MAIN_ROOT/.perf}
XVFB_BIN=${E2E_XVFB_BIN:-$PERF/xvfb/usr/bin/Xvfb}
[ -x "$XVFB_BIN" ] || XVFB_BIN=$(command -v Xvfb || true)
[ -x "$XVFB_BIN" ] || { echo "找不到 Xvfb" >&2; exit 2; }
OPENBOX=$PERF/openbox/usr/bin/openbox
OPENBOX_LIB=$PERF/openbox/usr/lib/x86_64-linux-gnu

BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=${XWIN_BIN:-$ROOT/target/debug/xwin}
XCLICK=${XCLICK_BIN:-$ROOT/target/debug/xclick}
XKEY=${XKEY_BIN:-$ROOT/target/debug/xkey}
for f in "$BIN" "$XWIN" "$XCLICK" "$XKEY"; do
    [ -x "$f" ] || { echo "缺少 $f（先 cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey）" >&2; exit 2; }
done

export DISPLAY=${E2E_DISPLAY:-:192}
export HOME=$OUT/home
export LANG=C.UTF-8
export LC_ALL=C.UTF-8
export XMODIFIERS=@im=none
export SLINT_BACKEND=winit-software
unset XTERVO_SETTINGS_LEGACY
if xdpyinfo >/dev/null 2>&1; then
    echo "display $DISPLAY 已被占用；先停掉占用它的会话。" >&2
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

"$XVFB_BIN" "$DISPLAY" -screen 0 2000x1400x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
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

start_app() {  # <tag> [extra args...]
    local tag=$1
    shift
    local log="$OUT/app_$tag.log"
    : >"$log"
    # 同一台 2× 显示器：保存与恢复都使用 SLINT_SCALE_FACTOR=2。
    XTERVO_CONFIG="$OUT/config.toml" \
    XTERVO_PROFILES="$OUT/profiles.toml" \
    XTERVO_SESSION="$OUT/session.json" \
    XTERVO_LOG_DIR="$OUT/logs" \
    XTERVO_FRAME_DUMP="$OUT/frame_$tag.txt" \
    SLINT_SCALE_FACTOR=2 \
        "$BIN" --cols 100 --rows 24 --shell /bin/sh "$@" >"$log" 2>&1 &
    APP_PID=$!
    WIN=""
    for _ in $(seq 1 200); do
        WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true)
        [ -n "$WIN" ] && break
        sleep 0.05
    done
    [ -n "$WIN" ] || { echo "启动失败（$tag）：$log" >&2; exit 2; }
    "$XWIN" xtervo 20 20 >/dev/null 2>&1 || true
    sleep 1.5
    refresh_geom
    echo "  app=$tag window=${W}x${H} at ${ABS_X},${ABS_Y} (scale=2)"
}

focus_term() { "$XWIN" xtervo >/dev/null 2>&1 || true; sleep 0.15; }
type_text() { focus_term; "$XKEY" "$1" >/dev/null; }
enter() { "$XKEY" --key enter >/dev/null; }

close_app() {
    [ -n "$APP_PID" ] || return 0
    refresh_geom
    "$XCLICK" "$((ABS_X + W / 2))" "$((ABS_Y + H / 2))" >/dev/null 2>&1 || true
    sleep 0.2
    local attempts=0
    while kill -0 "$APP_PID" 2>/dev/null && [ "$attempts" -lt 3 ]; do
        attempts=$((attempts + 1))
        focus_term
        "$XKEY" q --ctrl --shift >/dev/null 2>&1 || true
        for _ in $(seq 1 40); do
            kill -0 "$APP_PID" 2>/dev/null || break
            sleep 0.05
        done
    done
    if kill -0 "$APP_PID" 2>/dev/null; then
        refresh_geom
        "$XCLICK" "$((ABS_X + W - 16))" "$((ABS_Y + 16))" >/dev/null 2>&1 || true
        for _ in $(seq 1 80); do
            kill -0 "$APP_PID" 2>/dev/null || break
            sleep 0.05
        done
    fi
    if kill -0 "$APP_PID" 2>/dev/null; then
        echo "正常关闭超时，强制结束" >&2
        kill "$APP_PID" 2>/dev/null || true
    fi
    wait "$APP_PID" 2>/dev/null || true
    APP_PID=""
    sleep 0.4
}

wait_frame_contains() {  # <file> <needle> <timeout-deciseconds>
    local file=$1 needle=$2 limit=${3:-100}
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

cat >"$OUT/config.toml" <<'EOF'
version = 1
language = "en"
restore_session_on_startup = true
restore_scrollback = true
restore_scrollback_lines = 500
confirm_close = false
EOF

echo "== app A: produce history under 2x scale and exit cleanly"
start_app A
type_text 'echo XTERVO_HIDPI_MARKER'
enter
sleep 0.4
type_text 'seq 1 120'
enter
sleep 1.0
close_app
grep -q '\[session\] exit: 已保存' "$OUT/app_A.log" || {
    echo "退出快照未写入：$OUT/app_A.log" >&2
    exit 1
}

python3 - "$OUT/session.json" <<'PY'
import base64, gzip, json, sys
path = sys.argv[1]
data = json.load(open(path, encoding="utf-8"))
assert data["version"] == 3, data.get("version")
window = data["windows"][0]
geom = window["geometry"]
assert geom.get("scale_factor") == 2.0, geom
assert geom["w"] >= 1000 and geom["h"] >= 400, geom
leaf = window["tabs"][0]["tree"]
blob = leaf["scrollback"]
snapshot = json.loads(gzip.decompress(base64.b64decode(blob["data"])))
text = [
    "".join(cell["ch"] for cell in line["cells"])
    for line in snapshot["history"] + snapshot["visible"]
]
assert any("XTERVO_HIDPI_MARKER" in line for line in text), text[-30:]
assert any(line.strip() == "120" for line in text), text[-30:]
assert (snapshot["cols"], snapshot["rows"])[1] == 24, snapshot
print("  saved geometry=%sx%s scale=%s snapshot=%sx%s history=%d" % (
    geom["w"], geom["h"], geom.get("scale_factor"),
    snapshot["cols"], snapshot["rows"], len(snapshot["history"]),
))
PY

# 2× 下文件权限也必须是 0600（创建即限制，不依赖 umask）。
mode=$(stat -c '%a' "$OUT/session.json")
[ "$mode" = "600" ] || { echo "session.json mode=$mode（应为 600）" >&2; exit 1; }

echo "== app B: restore same 2x display; history preload must keep its size"
start_app B
for _ in $(seq 1 100); do
    grep -q 'scrollback preload: history=' "$OUT/app_B.log" && break
    sleep 0.1
done
grep -q 'scrollback preload: history=' "$OUT/app_B.log" || {
    echo "2× 恢复未 preload（可能逻辑/物理网格不匹配）：$OUT/app_B.log" >&2
    exit 1
}
if grep -q 'scrollback preload 失败' "$OUT/app_B.log"; then
    echo "2× 恢复 preload 尺寸不匹配丢历史：$OUT/app_B.log" >&2
    exit 1
fi
preload=$(grep -o 'scrollback preload: history=[0-9]*' "$OUT/app_B.log" | head -1 | sed 's/.*=//')
[ "${preload:-0}" -ge 100 ] || {
    echo "2× 恢复历史行数不足：$preload：$OUT/app_B.log" >&2
    exit 1
}
echo "  preload history=$preload"

# 恢复后的保存会轮转 .bak；主文件与备份都保持 0600。
for _ in $(seq 1 30); do
    [ -f "$OUT/session.json.bak" ] && break
    sleep 0.1
done
for f in "$OUT/session.json" "$OUT/session.json.bak"; do
    [ -f "$f" ] || { echo "缺少 $f" >&2; exit 1; }
    mode=$(stat -c '%a' "$f")
    [ "$mode" = "600" ] || { echo "$(basename "$f") mode=$mode（应为 600）" >&2; exit 1; }
done

refresh_geom
wheel_up_at "$((ABS_X + W / 2))" "$((ABS_Y + H / 2))" 30
wait_frame_contains "$OUT/frame_B.txt" "XTERVO_HIDPI_MARKER" 80 || {
    echo "2× 恢复上滚未看到历史标记：$OUT/frame_B.txt" >&2
    exit 1
}
close_app

echo "PASS scrollback HiDPI 2x e2e：$OUT"
