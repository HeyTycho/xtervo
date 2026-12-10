#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Tab 重命名回归：双击 Tab 后输入框必须与被双击的 Tab 同位置/同宽，
# 不能是固定在窗口左侧的浮层；Enter 提交后 Tab 标题写回。
#
# 用法：先构建
#   cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey --offline
#   ./scripts/e2e_tab_rename.sh
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=${TAB_RENAME_E2E_OUT:-$ROOT/.logs/tab-rename/e2e}
rm -rf "$OUT"; mkdir -p "$OUT/shots" "$OUT/home/.config/xtervo" "$OUT/logs" "$OUT/instance" /tmp/.X11-unix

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
XKEY=${XKEY_BIN:-$MAIN_ROOT/target/debug/xkey}
for f in "$BIN" "$XWIN" "$XCLICK" "$XKEY"; do
    [ -x "$f" ] || { echo "缺少 $f（先 cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey）" >&2; exit 2; }
done

export DISPLAY=${E2E_DISPLAY:-:153}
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

"$XVFB_BIN" "$DISPLAY" -screen 0 1600x1000x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVFB_PID=$!
for _ in $(seq 1 100); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.05; done
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb 启动失败" >&2; exit 2; }
if [ -x "$OPENBOX" ]; then
    LD_LIBRARY_PATH=$OPENBOX_LIB "$OPENBOX" >"$OUT/openbox.log" 2>&1 &
    OB_PID=$!
    sleep 0.6
fi

# Tokyo Night 的 accent 是 #7aa2f7，便于像素断言。
cat >"$OUT/home/.config/xtervo/config.toml" <<'EOF'
version = 1
language = "en"
theme = "tokyo-night"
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

shot() { xwd -silent -id "$WIN" -out "$OUT/shots/$1.xwd" && ffmpeg -y -hide_banner -loglevel error -f xwd_pipe -i "$OUT/shots/$1.xwd" "$OUT/shots/$1.png" && rm -f "$OUT/shots/$1.xwd"; }
click() { "$XCLICK" $((AX+$1)) $((AY+$2)) >/dev/null 2>&1; }

# 第一个 Tab 从 x=58 开始；双击标题区。
click 100 16; sleep 0.12; click 100 16
LOG=$(ls -t "$OUT/logs"/xtervo-*.log 2>/dev/null | head -1 || true)
for _ in $(seq 1 60); do
    grep -q "\[ui\] rename tab=0" "$LOG" 2>/dev/null && break
    sleep 0.1
done
grep -q "\[ui\] rename tab=0" "$LOG" || { echo "双击 Tab 没有打开重命名" >&2; exit 2; }
sleep 0.4
shot 01_rename_box

python3 - "$OUT/shots/01_rename_box.png" <<'PY'
import sys
from PIL import Image
im = Image.open(sys.argv[1]).convert('RGB')
w, h = im.size
acc = (122, 162, 247)  # #7aa2f7
pts = []
for y in range(0, min(48, h)):
    for x in range(40, min(420, w)):
        r, g, b = im.getpixel((x, y))
        if abs(r-acc[0]) <= 8 and abs(g-acc[1]) <= 8 and abs(b-acc[2]) <= 8:
            pts.append((x, y))
if not pts:
    print('找不到重命名框的 accent 边框'); sys.exit(1)
x0 = min(p[0] for p in pts); x1 = max(p[0] for p in pts)
y0 = min(p[1] for p in pts); y1 = max(p[1] for p in pts)
bw, bh = x1-x0+1, y1-y0+1
print(f'rename box accent bbox x={x0} y={y0} {bw}x{bh}')
# 旧实现固定在 chrome-left+32、宽 260；新实现应贴在 Tab（x≈58..150）上。
assert x0 >= 52, f'重命名框没贴住 Tab：x0={x0}'
assert x0 <= 90, f'重命名框偏右：x0={x0}'
assert 60 <= bw <= 200, f'重命名框宽度不像 Tab：{bw}'
assert y0 <= 10, f'重命名框不在标签栏：y0={y0}'
assert 18 <= bh <= 42, f'重命名框高度不像 Tab：{bh}'
PY

"$XWIN" xtervo 20 20 >/dev/null 2>&1 || true
"$XKEY" "renamed-tab" >/dev/null 2>&1
"$XKEY" --key enter >/dev/null 2>&1
for _ in $(seq 1 60); do
    grep -q '\[ws\] rename tab=0 → "renamed-tab"' "$LOG" 2>/dev/null && break
    sleep 0.1
done
grep -q '\[ws\] rename tab=0 → "renamed-tab"' "$LOG" || { echo "重命名没有写回" >&2; tail -20 "$LOG"; exit 2; }
sleep 0.3
shot 02_after_commit

python3 - "$OUT/shots/02_after_commit.png" <<'PY'
import sys
from PIL import Image
im = Image.open(sys.argv[1]).convert('RGB')
acc = (122, 162, 247)
pts = [(x, y) for y in range(0, 48) for x in range(40, 420)
       if abs(im.getpixel((x, y))[0]-acc[0]) <= 8
       and abs(im.getpixel((x, y))[1]-acc[1]) <= 8
       and abs(im.getpixel((x, y))[2]-acc[2]) <= 8]
# 提交后输入框的 accent 边框应消失；活动 Tab 的底部 2px accent 线仍可存在。
wide = [(x, y) for x, y in pts if y <= 20]
assert not wide, f'提交后重命名框仍在：{wide[:4]}'
PY

echo "PASS: Tab 重命名框贴合 Tab，Enter 写回标题；截图：$OUT/shots"
