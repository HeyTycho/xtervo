#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 字体下拉回归：设置 → 终端 → 字体必须是下拉列表；选一项后 config 写回
# font_family，进程不崩、设置页仍可用。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=${FONT_E2E_OUT:-$ROOT/.logs/font-picker/e2e}
rm -rf "$OUT"; mkdir -p "$OUT/home/.config/xtervo" "$OUT/logs" "$OUT/instance" "$OUT/shots" /tmp/.X11-unix

COMMON=$(git rev-parse --git-common-dir)
MAIN_ROOT=$(cd "$(dirname "$COMMON")" && pwd)
PERF=${XTERVO_PERF_DIR:-$MAIN_ROOT/.perf}
XVFB_BIN=${E2E_XVFB_BIN:-$PERF/xvfb/usr/bin/Xvfb}
[ -x "$XVFB_BIN" ] || XVFB_BIN=$(command -v Xvfb || true)
[ -x "$XVFB_BIN" ] || { echo "找不到 Xvfb" >&2; exit 2; }
OPENBOX=$PERF/openbox/usr/bin/openbox
OPENBOX_LIB=$PERF/openbox/usr/lib/x86_64-linux-gnu
BIN=${XTERVO_BIN:-$MAIN_ROOT/target/debug/xtervo}
XWIN=${XWIN_BIN:-$MAIN_ROOT/target/debug/xwin}
XCLICK=${XCLICK_BIN:-$MAIN_ROOT/target/debug/xclick}
for f in "$BIN" "$XWIN" "$XCLICK"; do
    [ -x "$f" ] || { echo "缺少 $f" >&2; exit 2; }
done

export DISPLAY=${E2E_DISPLAY:-:154}
export HOME=$OUT/home
export XMODIFIERS=@im=none
export SLINT_BACKEND=winit-software
export XTERVO_LOG_DIR=$OUT/logs
export XTERVO_INSTANCE_DIR=$OUT/instance
export XTERVO_SINGLE_INSTANCE=0

XVFB_PID=""; OB_PID=""; APP_PID=""
cleanup() {
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$OB_PID" ] && kill "$OB_PID" 2>/dev/null || true
    [ -n "$XVFB_PID" ] && kill "$XVFB_PID" 2>/dev/null || true
}
trap cleanup EXIT

"$XVFB_BIN" "$DISPLAY" -screen 0 1280x900x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVFB_PID=$!
for _ in $(seq 1 100); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.05; done
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb 启动失败" >&2; exit 2; }
if [ -x "$OPENBOX" ]; then
    LD_LIBRARY_PATH=$OPENBOX_LIB "$OPENBOX" >"$OUT/openbox.log" 2>&1 &
    OB_PID=$!
    sleep 0.6
fi

cat >"$OUT/home/.config/xtervo/config.toml" <<'EOF'
version = 1
language = "zh"
theme = "gruvbox-dark"
font_size = 15.0
confirm_close = false
restore_session_on_startup = false
EOF

"$BIN" --cols 118 --rows 34 --title xtervo --shell /bin/bash >"$OUT/app.log" 2>&1 &
APP_PID=$!
WIN=""
for _ in $(seq 1 200); do
    WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true)
    [ -n "$WIN" ] && break
    sleep 0.05
done
[ -n "$WIN" ] || { echo "没有窗口" >&2; tail -20 "$OUT/app.log"; exit 2; }
"$XWIN" xtervo 20 20 >/dev/null 2>&1 || true
sleep 1.6
AX=$(xwininfo -id "$WIN" | awk '/Absolute upper-left X/{print $NF}')
AY=$(xwininfo -id "$WIN" | awk '/Absolute upper-left Y/{print $NF}')
W=$(xwininfo -id "$WIN" | awk '/Width:/{print $2}')
shot() { xwd -silent -id "$WIN" -out "$OUT/shots/$1.xwd" && ffmpeg -y -hide_banner -loglevel error -f xwd_pipe -i "$OUT/shots/$1.xwd" "$OUT/shots/$1.png" && rm -f "$OUT/shots/$1.xwd"; }
click() { "$XCLICK" $((AX+$1)) $((AY+$2)) >/dev/null 2>&1; }

click $((W-118)) 16          # 齿轮
sleep 1.1
click 64 176                 # 终端
sleep 0.8
shot 01_terminal
click 640 199                # 字体下拉
sleep 0.7
shot 02_dropdown
kill -0 "$APP_PID" || { echo "打开字体下拉后进程退出" >&2; exit 2; }

# 选第二行（Default 之下第一个真实字体）
click 570 260
sleep 1.2
kill -0 "$APP_PID" || { echo "选择字体后进程退出" >&2; exit 2; }
FAM=$(grep -E '^font_family = "' "$OUT/home/.config/xtervo/config.toml" | sed -E 's/^font_family = "(.*)"/\1/' || true)
[ -n "$FAM" ] || { echo "字体选择没有写回 config" >&2; tail -10 "$OUT/app.log"; exit 2; }
fc-list :spacing=mono --format='%{family}\n' | tr ',' '\n' | sed 's/^ *//; s/ *$//' | grep -Fxq "$FAM" \
    || { echo "写回的字体不在 fc-list 里: $FAM" >&2; exit 2; }
shot 03_selected
echo "PASS: 字体下拉可选，写回 font_family=\"$FAM\"；shots=$OUT/shots"
