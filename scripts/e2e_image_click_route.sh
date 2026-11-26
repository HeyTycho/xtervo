#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 图片点击路由 e2e：应用开了鼠标上报时，点 Sixel 图必须把点击交给应用；
# Ctrl/Shift+点击才打开 xtervo 灯箱。没开鼠标上报时保持“点图开灯箱”。
#
# 背景：dsh-tui 这类 TUI 自己处理缩略图点击打开大图预览，但 xtervo 的图片
# 命中层在 pane 之上，过去会无条件吞掉点击、弹自己的灯箱（见
# docs/DSH_IMAGE_PREVIEW_E2E.md §4.1）。
#
# 只用隔离 Xvfb；只 kill 本脚本启动的 Xvfb/OpenBox/xtervo；不碰 :1。
#
# 用法：
#   cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey
#   ./scripts/e2e_image_click_route.sh
#
# 环境变量：E2E_BIN、E2E_OUT、E2E_DISPLAY、XTERVO_PERF_DIR、E2E_XVFB_BIN。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=${E2E_OUT:-$ROOT/.logs/image-click-route}
DISPLAY_NUM=${E2E_DISPLAY:-:$((260 + $$ % 10))}
SCREEN=${E2E_SCREEN:-1100x760x24}

BIN=${E2E_BIN:-$ROOT/target/debug/xtervo}
XWIN=${E2E_XWIN:-$ROOT/target/debug/xwin}
XCLICK=${E2E_XCLICK:-$ROOT/target/debug/xclick}
XKEY=${E2E_XKEY:-$ROOT/target/debug/xkey}
for f in "$BIN" "$XWIN" "$XCLICK" "$XKEY"; do
    [ -x "$f" ] || { echo "缺少 $f；先 cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey" >&2; exit 2; }
done

XVFB_BIN=${E2E_XVFB_BIN:-$ROOT/.perf/xvfb/usr/bin/Xvfb}
[ -x "$XVFB_BIN" ] || XVFB_BIN=$(command -v Xvfb || true)
[ -x "$XVFB_BIN" ] || { echo "找不到 Xvfb；不会回退到 Xephyr" >&2; exit 2; }
OPENBOX=$ROOT/.perf/openbox/usr/bin/openbox
OPENBOX_LIB=$ROOT/.perf/openbox/usr/lib/x86_64-linux-gnu
command -v xdpyinfo xwininfo xwd ffmpeg >/dev/null || {
    echo "缺少 xdpyinfo/xwininfo/xwd/ffmpeg" >&2; exit 2; }

rm -rf "$OUT"
mkdir -p "$OUT/home" "$OUT/logs" "$OUT/inst" /tmp/.X11-unix

export DISPLAY=$DISPLAY_NUM
export HOME=$OUT/home
export XMODIFIERS=@im=none
export SLINT_BACKEND=winit-software
export XTERVO_LOG_DIR=$OUT/logs
export XTERVO_INSTANCE_DIR=$OUT/inst
export XTERVO_SINGLE_INSTANCE=0

XVFB_PID=""
OB_PID=""
APP_PID=""
cleanup() {
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$OB_PID" ] && kill "$OB_PID" 2>/dev/null || true
    [ -n "$XVFB_PID" ] && kill "$XVFB_PID" 2>/dev/null || true
}
trap cleanup EXIT
fail() {
    echo "FAIL: $*" >&2
    echo "--- app log tail ---" >&2
    tail -40 "$OUT/app.log" 2>/dev/null >&2 || true
    exit 1
}
ok() { echo "PASS: $*"; }

if xdpyinfo >/dev/null 2>&1; then
    echo "display $DISPLAY_NUM 已被占用；本脚本退出以避免干扰。" >&2
    exit 2
fi

echo "== 启动 Xvfb $DISPLAY_NUM =="
"$XVFB_BIN" "$DISPLAY_NUM" -screen 0 "$SCREEN" -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVFB_PID=$!
for _ in $(seq 1 100); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.05; done
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb 启动失败：$OUT/xvfb.log" >&2; exit 2; }
if [ -x "$OPENBOX" ]; then
    LD_LIBRARY_PATH=$OPENBOX_LIB "$OPENBOX" >"$OUT/openbox.log" 2>&1 &
    OB_PID=$!
    sleep 0.6
fi

# 240x140 红/蓝条纹：截图里按红色找图心，和 e2e_image_display 同一套 fixture。
FIXTURE="$OUT/image.six"
python3 - "$FIXTURE" <<'PYGEN'
import sys
p = sys.argv[1]
W, H = 240, 140
out = [b'\x1bPq"1;1;%d;%d#0;2;100;0;0#1;2;0;0;100' % (W, H)]
for _y in range(0, H, 20):
    out.append(b'#0!' + str(W).encode() + b'~$-')
    out.append(b'#1!' + str(W).encode() + b'~$-')
out.append(b'\x1b\\')
open(p, 'wb').write(b''.join(out))
PYGEN

# 假 TUI：清屏 → 开 SGR 鼠标上报 → 画图 → 进入循环把 stdin 原样落盘。
cat > "$OUT/mouse_app.sh" <<'APP'
#!/bin/sh
printf '\033[2J\033[1;1H'
printf '\033[?1000h\033[?1006h'
cat 'FIXTURE_PLACEHOLDER'
printf '\r\nMOUSE-APP-READY\r\n'
# 真实 TUI 都会进 raw；不进的话 PTY 行缓冲会吞掉没有换行的 SGR 上报。
stty raw -echo 2>/dev/null || true
exec cat > 'INPUT_PLACEHOLDER'
APP
sed -i "s#FIXTURE_PLACEHOLDER#$FIXTURE#; s#INPUT_PLACEHOLDER#$OUT/input.bin#" "$OUT/mouse_app.sh"
chmod +x "$OUT/mouse_app.sh"
: > "$OUT/input.bin"

cat > "$OUT/cfg.toml" <<'CFG'
theme = "gruvbox-dark"
font_size = 15
language = "en"
confirm_close = false
desktop_notifications = false
CFG

start_app() { # <script>
    stop_app
    XTERVO_CONFIG="$OUT/cfg.toml" "$BIN" --cols 90 --rows 26 --title xtervo \
        --shell /bin/sh -- "$1" >"$OUT/app.log" 2>&1 &
    APP_PID=$!
    WIN=""
    for _ in $(seq 1 200); do
        WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true)
        [ -n "$WIN" ] && break
        sleep 0.05
    done
    [ -n "$WIN" ] || { echo "找不到 xtervo 窗口；见 $OUT/app.log" >&2; tail -30 "$OUT/app.log" >&2; exit 2; }
    "$XWIN" xtervo 10 10 >/dev/null 2>&1 || true
    sleep 1.2
    WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}')
    read -r ABS_X ABS_Y W H < <(xwininfo -id "$WIN" | awk '
        /Absolute upper-left X/{x=$NF} /Absolute upper-left Y/{y=$NF}
        /Width:/{w=$2} /Height:/{h=$2} END{print x, y, w, h}')
    focus_window "$WIN"
}

# Xvfb 里的 openbox 不一定会给新窗口焦点；Ctrl/Shift 修饰键需要真实键盘焦点
# 才会进 winit 的 modifier 状态，所以这里显式 XSetInputFocus。
focus_window() {
    python3 - "$1" <<'PYFOCUS'
import ctypes, sys
x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.argtypes = [ctypes.c_char_p]
x.XOpenDisplay.restype = ctypes.c_void_p
d = x.XOpenDisplay(None)
if not d:
    sys.exit("no display")
win = int(sys.argv[1], 0)
x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
x.XSetInputFocus.restype = ctypes.c_int
x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
x.XSync.restype = ctypes.c_int
x.XSetInputFocus(d, win, 2, 0)
x.XSync(d, 0)
PYFOCUS
    sleep 0.2
}
stop_app() {
    if [ -n "${APP_PID:-}" ]; then
        kill "$APP_PID" 2>/dev/null || true
        wait "$APP_PID" 2>/dev/null || true
        APP_PID=""
    fi
    sleep 0.2
}

shot() {
    xwd -silent -id "$WIN" -out "$OUT/$1.xwd"
    ffmpeg -y -hide_banner -loglevel error -f xwd_pipe -i "$OUT/$1.xwd" "$OUT/$1.png"
    rm -f "$OUT/$1.xwd"
}

# 红色像素 bbox 中心（图心），坐标是窗口客户区。
image_center() {
    python3 - "$1" <<'PY'
from PIL import Image
import sys
im = Image.open(sys.argv[1]).convert('RGB')
w, h = im.size
px = im.load()
xs = []
ys = []
for y in range(0, h, 2):
    for x in range(0, w, 2):
        r, g, b = px[x, y]
        if r > 180 and g < 80 and b < 80:
            xs.append(x)
            ys.append(y)
if not xs:
    print('NONE')
else:
    print((min(xs) + max(xs)) // 2, (min(ys) + max(ys)) // 2, len(xs))
PY
}

echo "== 启动带鼠标上报的假 TUI =="
start_app "$OUT/mouse_app.sh"
grep -q 'MOUSE-APP-READY\|\[sixel\]' "$OUT/app.log" || true
shot 01-initial
read -r IX IY CNT < <(image_center "$OUT/01-initial.png")
[ "$IX" != "NONE" ] || fail "截图里找不到 Sixel 图（fixture 未渲染）"
echo "  image center client=($IX,$IY) red_px=$CNT window=$W x $H"

# 等 xtervo 记下图片 placement（同时证明 mouse-reporting 已生效）。
for _ in $(seq 1 60); do
    grep -q '\[sixel\].*images=' "$OUT/app.log" && break
    sleep 0.05
done

echo "== 1) 普通左键点图：应交给应用（SGR 上报），不弹 xtervo 灯箱 =="
: > "$OUT/input.bin"
"$XCLICK" $((ABS_X + IX)) $((ABS_Y + IY)) 1 >/dev/null 2>&1
sleep 0.5
if grep -q '\[image\] preview open' "$OUT/app.log"; then
    fail "点图弹出了 xtervo 灯箱（应用收不到点击）"
fi
if ! grep -a -q $'\033\[<0;' "$OUT/input.bin"; then
    fail "应用没收到 SGR 鼠标上报：input=$(xxd -p "$OUT/input.bin" | head -c 200)"
fi
ok "普通点击路由给应用（SGR 上报，无灯箱）"
tr -d '\000' < "$OUT/input.bin" | sed -n 'l' | head -2 | sed 's/^/    /'

echo "== 2) Ctrl+左键点图：应打开 xtervo 灯箱 =="
before=$(grep -c '\[image\] preview open' "$OUT/app.log" || true)
"$XCLICK" $((ABS_X + IX)) $((ABS_Y + IY)) 1 ctrl >/dev/null 2>&1
sleep 0.6
after=$(grep -c '\[image\] preview open' "$OUT/app.log" || true)
[ "$after" -gt "$before" ] || fail "Ctrl+点击没有打开 xtervo 灯箱"
shot 02-lightbox
ok "Ctrl+点击打开 xtervo 灯箱"
# 关灯箱：Esc 由 root.key-input 处理；关掉后图片才重新可点。
"$XKEY" --key escape >/dev/null 2>&1 || true
sleep 0.5
grep -q 'key' "$OUT/app.log" || true

echo "== 3) 右键点图：mouse-reporting + right_click=menu 应弹 xtervo 菜单 =="
before_menu=$(grep -c 'pane menu open' "$OUT/app.log" || true)
"$XCLICK" $((ABS_X + IX)) $((ABS_Y + IY)) 3 >/dev/null 2>&1
sleep 0.6
after_menu=$(grep -c 'pane menu open' "$OUT/app.log" || true)
[ "$after_menu" -gt "$before_menu" ] || fail "右键点图没有弹出 xtervo 菜单"
"$XKEY" --key escape >/dev/null 2>&1 || true
sleep 0.4
ok "右键点图弹出 xtervo 菜单（右键没被图片层吞掉）"

echo "== 4) 滚轮在图上：应转发给应用（SGR 64） =="
: > "$OUT/input.bin"
"$XCLICK" $((ABS_X + IX)) $((ABS_Y + IY)) 4 >/dev/null 2>&1
sleep 0.5
grep -a -q $'\033\[<64;' "$OUT/input.bin" || fail "滚轮没有转发给应用：$(xxd -p "$OUT/input.bin" | head -c 160)"
ok "滚轮在图上转发给应用"

echo "== 5) 非鼠标上报应用：普通点图仍开灯箱 =="
cat > "$OUT/plain_app.sh" <<PLAIN
#!/bin/sh
printf '\033[2J\033[1;1H'
cat '$FIXTURE'
printf '\r\nPLAIN-APP-READY\r\n'
sleep 30
PLAIN
chmod +x "$OUT/plain_app.sh"
start_app "$OUT/plain_app.sh"
shot 03-plain
read -r PX PY PCNT < <(image_center "$OUT/03-plain.png")
[ "$PX" != "NONE" ] || fail "普通应用截图里找不到 Sixel 图"
before=$(grep -c '\[image\] preview open' "$OUT/app.log" || true)
"$XCLICK" $((ABS_X + PX)) $((ABS_Y + PY)) 1 >/dev/null 2>&1
sleep 0.6
after=$(grep -c '\[image\] preview open' "$OUT/app.log" || true)
[ "$after" -gt "$before" ] || fail "非鼠标上报应用点图没有开灯箱"
ok "非上报应用普通点击仍开灯箱"

echo "OK: $OUT"
