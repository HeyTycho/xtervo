#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# session v3 滚动历史恢复 e2e（headless Xvfb :191）。
#
# 覆盖：
#   1. 双 pane（Ctrl+Shift+E 分屏）opt-in 正常退出：session.json v3 的 split tree
#      每个 leaf 都有 scrollback（gzip+base64），解压后 history/标记行各自正确；
#   2. 重启自动恢复：两个 pane 都有 `[pty] scrollback preload: history=...`，
#      分别在各自可见区域滚轮上滚，Frame dump 能看到自己的旧标记行
#      （同时验证按 leaf 矩形创建的 Term 尺寸对位）；
#   3. opt-out（restore_scrollback=false）：同一个快照的 2 个 leaf 被整体忽略，
#      日志明确跳过，上滚看不到旧历史（行为与旧版一致）。
#
# 用法：
#   cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey
#   ./scripts/e2e_scrollback_restore.sh
# 环境变量：XTERVO_BIN / XWIN_BIN / XCLICK_BIN / XKEY_BIN / SCROLLBACK_E2E_OUT /
#           E2E_DISPLAY。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=${SCROLLBACK_E2E_OUT:-$ROOT/.logs/scrollback-restore/e2e}
export XTERVO_INSTANCE_DIR="$OUT/instance"
export XTERVO_SINGLE_INSTANCE=0
export XDG_RUNTIME_DIR="$OUT/runtime"
mkdir -p "$XTERVO_INSTANCE_DIR" "$XDG_RUNTIME_DIR" "$OUT/shots" "$OUT/home" "$OUT/logs" /tmp/.X11-unix
chmod 700 "$XDG_RUNTIME_DIR"
rm -f "$OUT"/shots/*.png "$OUT"/app_*.log "$OUT"/frame_*.txt \
    "$OUT/session.json" "$OUT/session.json.bak" "$OUT/session.running" "$OUT/session.crashes"
rm -rf "$OUT/home" && mkdir -p "$OUT/home"

COMMON=$(git rev-parse --git-common-dir)
MAIN_ROOT=$(cd "$(dirname "$COMMON")" && pwd)
PERF=${XTERVO_PERF_DIR:-$MAIN_ROOT/.perf}
XVFB_BIN=${E2E_XVFB_BIN:-$PERF/xvfb/usr/bin/Xvfb}
[ -x "$XVFB_BIN" ] || XVFB_BIN=$(command -v Xvfb || true)
[ -x "$XVFB_BIN" ] || { echo "找不到 Xvfb；不会回退到 Xephyr" >&2; exit 2; }
OPENBOX=$PERF/openbox/usr/bin/openbox
OPENBOX_LIB=$PERF/openbox/usr/lib/x86_64-linux-gnu

BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=${XWIN_BIN:-$ROOT/target/debug/xwin}
XCLICK=${XCLICK_BIN:-$ROOT/target/debug/xclick}
XKEY=${XKEY_BIN:-$ROOT/target/debug/xkey}
for f in "$BIN" "$XWIN" "$XCLICK" "$XKEY"; do
    [ -x "$f" ] || { echo "缺少 $f（先 cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey）" >&2; exit 2; }
done

export DISPLAY=${E2E_DISPLAY:-:191}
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

start_app() {  # <tag> [extra args...]
    local tag=$1
    shift
    local log="$OUT/app_$tag.log"
    : >"$log"
    XTERVO_CONFIG="$OUT/config.toml" \
    XTERVO_PROFILES="$OUT/profiles.toml" \
    XTERVO_SESSION="$OUT/session.json" \
    XTERVO_LOG_DIR="$OUT/logs" \
    XTERVO_FRAME_DUMP="$OUT/frame_$tag.txt" \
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
    echo "  app=$tag window=${W}x${H} at ${ABS_X},${ABS_Y}"
}

focus_term() { "$XWIN" xtervo >/dev/null 2>&1 || true; sleep 0.15; }
type_text() { focus_term; "$XKEY" "$1" >/dev/null; }
enter() { "$XKEY" --key enter >/dev/null; }

close_app() {
    [ -n "$APP_PID" ] || return 0
    # Ctrl+Shift+Q (window.close) 走正常退出路径，才会写 scrollback。
    # Xvfb 下焦点/滚轮后偶尔丢第一次按键，重试几次；再不行点标题栏关闭按钮。
    local attempts=0
    # 先在终端中心单击一次把 X 输入焦点交回窗口（合成滚轮后偶发焦点留空）。
    refresh_geom
    "$XCLICK" "$((ABS_X + W / 2))" "$((ABS_Y + H / 2))" >/dev/null 2>&1 || true
    sleep 0.2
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

shot() {
    local name=$1
    refresh_geom
    xwd -silent -id "$WIN" -out "$OUT/shots/$name.xwd"
    python3 "$ROOT/scripts/xwd2png.py" "$OUT/shots/$name.xwd" "$OUT/shots/$name.png" >/dev/null
    rm -f "$OUT/shots/$name.xwd"
    echo "  shot $OUT/shots/$name.png"
}

wheel_up_at() {  # <abs-x> <abs-y> <times>
    local x=$1
    local y=$2
    local times=${3:-8}
    focus_term
    for _ in $(seq 1 "$times"); do
        "$XCLICK" "$x" "$y" 4 >/dev/null 2>&1 || true
        sleep 0.05
    done
    sleep 0.5
}

wheel_up() {  # <times>，窗口中心（单 pane）
    wheel_up_at "$((ABS_X + W / 2))" "$((ABS_Y + H / 2))" "${1:-8}"
}

# ---------------------------------------------------------------- 配置
cat >"$OUT/config.toml" <<'EOF'
version = 1
language = "en"
restore_session_on_startup = true
restore_scrollback = true
restore_scrollback_lines = 500
confirm_close = false
EOF

# ---------------------------------------------------------------- 1. 退出写历史
echo "== app A: two panes produce history and exit cleanly"
start_app A
type_text 'echo XTERVO_OLD_MARKER'
enter
sleep 0.4
type_text 'seq 1 120'
enter
sleep 1.0
# Ctrl+Shift+E = pane.split-right；新 pane 立即获得焦点/自己的网格尺寸。
"$XKEY" e --ctrl --shift >/dev/null
sleep 1.2
type_text 'echo XTERVO_SPLIT_MARKER'
enter
sleep 0.4
type_text 'seq 200 260'
enter
sleep 1.2
shot A_bottom
close_app
grep -q '\[session\] exit: 已保存' "$OUT/app_A.log" || {
    echo "退出快照未写入：$OUT/app_A.log" >&2
    exit 1
}

python3 - "$OUT/session.json" <<'PY'
import base64, gzip, json, sys

def decode(blob):
    assert blob["codec"] == "gzip+base64", blob
    snapshot = json.loads(gzip.decompress(base64.b64decode(blob["data"])))
    text = [
        "".join(cell["ch"] for cell in line["cells"])
        for line in snapshot["history"] + snapshot["visible"]
    ]
    return snapshot, text

path = sys.argv[1]
data = json.load(open(path, encoding="utf-8"))
assert data["version"] == 3, data.get("version")
windows = data["windows"]
assert len(windows) == 1, len(windows)
tabs = windows[0]["tabs"]
assert len(tabs) == 1, len(tabs)
root = tabs[0]["tree"]
assert root["kind"] == "split" and root["dir"] == "row", root
leaves = [root["a"], root["b"]]
snapshots = []
for leaf, (marker, last_line) in zip(
    leaves, [("XTERVO_OLD_MARKER", "120"), ("XTERVO_SPLIT_MARKER", "260")]
):
    assert leaf["kind"] == "leaf", leaf
    snapshot, text = decode(leaf["scrollback"])
    assert (snapshot["cols"], snapshot["rows"])[1] == 24, snapshot
    assert any(marker in line for line in text), text[-25:]
    assert any(line.strip() == last_line for line in text), text[-25:]
    assert leaf["scrollback"]["data"], "empty scrollback data"
    snapshots.append(snapshot)
# 两个 pane 尺寸独立导出；第一个 pane 输出更长。
assert snapshots[0]["cols"] == snapshots[1]["cols"], [s["cols"] for s in snapshots]
history = [len(s["history"]) for s in snapshots]
assert history[0] >= 90, history
assert history[1] >= 30, history
print(
    "PASS session v3 split: history=%s visible=%s bytes=%s"
    % (
        history,
        [len(s["visible"]) for s in snapshots],
        [len(leaf["scrollback"]["data"]) for leaf in leaves],
    )
)
PY

# ---------------------------------------------------------------- 2. 恢复 + 上滚
echo "== app B: restore and scroll back"
start_app B
for _ in $(seq 1 100); do
    grep -q 'scrollback preload: history=' "$OUT/app_B.log" && break
    sleep 0.1
done
grep -q 'scrollback preload: history=' "$OUT/app_B.log" || {
    echo "恢复日志缺失（未在 PTY 输出前 preload）：$OUT/app_B.log" >&2
    exit 1
}
preloads=$(grep -o 'scrollback preload: history=[0-9]*' "$OUT/app_B.log" | sed 's/.*=//')
echo "  preload histories: $(echo "$preloads" | tr '\n' ' ')"
[ "$(echo "$preloads" | wc -l)" -eq 2 ] || {
    echo "两个 pane 应各有一条 preload 日志：$(echo "$preloads" | tr '\n' ' ')" >&2
    exit 1
}
while read -r hist; do
    [ "$hist" -ge 30 ] || { echo "恢复历史行数不足：$hist" >&2; exit 1; }
done <<<"$preloads"

# Frame dump 只保留最后一次重绘的 pane；恢复后的底部应能看到任一 pane 的最后输出。
if ! grep -qE '(^|[^0-9])(120|260)[[:space:]]*$' "$OUT/frame_B.txt" 2>/dev/null; then
    if ! wait_frame_contains "$OUT/frame_B.txt" "120" 50 \
        && ! wait_frame_contains "$OUT/frame_B.txt" "260" 1; then
        echo "恢复后的可见屏没有 pane 最后输出（120/260）：$OUT/frame_B.txt" >&2
        exit 1
    fi
fi
cp "$OUT/frame_B.txt" "$OUT/frame_B_bottom.txt"
shot B_restored_bottom
refresh_geom
wheel_up_at "$((ABS_X + W * 3 / 4))" "$((ABS_Y + H / 2))" 24
wait_frame_contains "$OUT/frame_B.txt" "XTERVO_SPLIT_MARKER" 60 || {
    echo "上滚后未看到第二个 pane 的恢复历史：$OUT/frame_B.txt" >&2
    exit 1
}
cp "$OUT/frame_B.txt" "$OUT/frame_B_pane2_scrolled.txt"
shot B_scrolled_history

# 点第一个 pane 并上滚，验证它自己的历史也已恢复（尺寸/内容对位）。
refresh_geom
"$XCLICK" "$((ABS_X + W / 4))" "$((ABS_Y + H / 2))" >/dev/null 2>&1 || true
sleep 0.4
wheel_up_at "$((ABS_X + W / 4))" "$((ABS_Y + H / 2))" 24
wait_frame_contains "$OUT/frame_B.txt" "XTERVO_OLD_MARKER" 60 || {
    echo "第一个 pane 上滚后未看到恢复的旧历史：$OUT/frame_B.txt" >&2
    exit 1
}
cp "$OUT/frame_B.txt" "$OUT/frame_B_pane1_scrolled.txt"
shot B_first_pane_history
if [ "${XTERVO_SCROLL_SOAK_SECONDS:-0}" -gt 0 ]; then
    echo "== app B keep-alive soak: ${XTERVO_SCROLL_SOAK_SECONDS}s (restore -> input -> clean capture)"
    soak_end=$(( $(date +%s) + XTERVO_SCROLL_SOAK_SECONDS ))
    tick=0
    while [ "$(date +%s)" -lt "$soak_end" ]; do
        tick=$((tick + 1))
        type_text "echo soak_tick_${tick}"
        enter
        sleep 10
    done
    echo "  soak ticks: $tick"
fi
close_app
grep -q '\[session\] exit: 已保存' "$OUT/app_B.log" || {
    echo "恢复后退出快照未写入：$OUT/app_B.log" >&2
    exit 1
}
# app C 以 restore_scrollback=false 退出时会重写 session.json；保留 B 的
# 捕获结果供长测/复核，避免被 opt-out 的布局-only 快照覆盖。
cp "$OUT/session.json" "$OUT/session_after_B.json"
[ "$(stat -c %a "$OUT/session_after_B.json")" = "600" ] || {
    echo "session_after_B.json 权限不是 600" >&2
    exit 1
}

# ---------------------------------------------------------------- 3. opt-out
echo "== app C: opt-out ignores the same snapshot"
sed -i 's/^restore_scrollback = true$/restore_scrollback = false/' "$OUT/config.toml"
start_app C
for _ in $(seq 1 50); do
    grep -q 'restore_scrollback=false' "$OUT/app_C.log" && break
    sleep 0.1
done
grep -q '快照含 2 个 pane 历史，但 restore_scrollback=false' "$OUT/app_C.log" || {
    echo "opt-out 未记录跳过日志：$OUT/app_C.log" >&2
    exit 1
}
if grep -q 'scrollback preload: history=' "$OUT/app_C.log"; then
    echo "opt-out 仍然恢复了历史：$OUT/app_C.log" >&2
    exit 1
fi
wheel_up 24
if grep -qF "XTERVO_OLD_MARKER" "$OUT/frame_C.txt" 2>/dev/null; then
    echo "opt-out 仍能看到旧历史：$OUT/frame_C.txt" >&2
    exit 1
fi
cp "$OUT/frame_C.txt" "$OUT/frame_C_opt_out.txt" 2>/dev/null || true
shot C_opt_out
close_app

echo "PASS scrollback restore e2e：$OUT"
