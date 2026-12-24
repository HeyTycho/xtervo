#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# 原生 Wayland 文本剪贴板 e2e（无 DISPLAY / 无 XWayland / 无 data-control）。
#
# 环境：host headless Mutter（gnome-shell --headless --wayland --no-x11）+
# 私有 HOME/XDG/DBus/instance dir；外部 Wayland 客户端用 python3-gi GTK3；
# 指针/键盘注入走 org.gnome.Mutter.RemoteDesktop。
#
# 覆盖：
#   1. xtervo（OSC 52）-> GTK Wayland：GTK 读取 CLIPBOARD 文本；
#   2. GTK Wayland -> xtervo（OSC 52 query）：切回 xtervo 焦点后读取并回包；
#   3. OSC 52 clear：清空后不再读到旧文本；
#   4. PRIMARY 协议缺失（GNOME/Mutter 无 wp_primary_selection）时优雅回退，
#      不崩溃、不伪造成功。
#
# 用法：
#   XTERVO_BIN=/path/to/xtervo XTERVO_E2E_OUT=$PWD/.logs/e2e-wl-clip \
#     ./scripts/e2e_wayland_native_clipboard.sh
set -u

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${XTERVO_E2E_OUT:-$ROOT/.logs/e2e-wayland-native-clipboard}
case "$OUT" in /*) ;; *) OUT="$ROOT/$OUT" ;; esac
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
case "$BIN" in /*) ;; *) BIN="$ROOT/$BIN" ;; esac
VIRTUAL=${XTERVO_E2E_MONITOR:-1280x800}

PASS=0 FAIL=0 SKIP=0
pass() { PASS=$((PASS + 1)); echo "PASS: $*"; }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $*"; }
skip() { SKIP=$((SKIP + 1)); echo "SKIP: $*"; }

[ -x "$BIN" ] || { echo "SKIP: 缺少可执行文件 $BIN"; exit 0; }
for cmd in gnome-shell dbus-run-session python3 base64; do
    command -v "$cmd" >/dev/null 2>&1 || { echo "SKIP: 缺少 $cmd"; exit 0; }
done
python3 -c 'import dbus' >/dev/null 2>&1 || { echo "SKIP: 缺少 python3-dbus"; exit 0; }
python3 -c 'import gi; gi.require_version("Gtk","3.0"); from gi.repository import Gtk, Gdk' >/dev/null 2>&1 \
    || { echo "SKIP: 缺少 python3-gi GTK3"; exit 0; }

rm -rf "$OUT"
mkdir -p "$OUT"/{rt,home,config,cache,data,state,logs}
chmod 700 "$OUT/rt"

SHELL_PID=""
APP_PID=""
GTK_PIDS=""
INST=""
cleanup() {
    set +e
    [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null
    for p in ${GTK_PIDS:-}; do kill "$p" 2>/dev/null; done
    if [ -n "${SHELL_PID:-}" ]; then
        kill -- -"$SHELL_PID" 2>/dev/null || kill "$SHELL_PID" 2>/dev/null
    fi
    [ -n "${INST:-}" ] && rm -rf "$INST"
}
trap cleanup EXIT

setsid env HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
    XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
    GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 LIBGL_ALWAYS_SOFTWARE=1 \
    GALLIUM_DRIVER=llvmpipe \
    dbus-run-session -- bash -c \
    "echo \"\$DBUS_SESSION_BUS_ADDRESS\" > '$OUT/bus.env'; \
     exec gnome-shell --headless --wayland --no-x11 --virtual-monitor $VIRTUAL" \
    >"$OUT/gnome-shell.log" 2>&1 &
SHELL_PID=$!
for _ in $(seq 1 150); do
    [ -S "$OUT/rt/wayland-0" ] && [ -s "$OUT/bus.env" ] && break
    sleep 0.2
done
if [ ! -S "$OUT/rt/wayland-0" ] || [ ! -s "$OUT/bus.env" ]; then
    echo "FAIL: headless Mutter 未启动，见 $OUT/gnome-shell.log" >&2
    exit 1
fi
BUS=$(cat "$OUT/bus.env")
sleep 1

cat >"$OUT/inject.py" <<'PY'
import dbus, sys, time
bus = dbus.SessionBus()
remote = bus.get_object("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop")
path = remote.CreateSession(dbus_interface="org.gnome.Mutter.RemoteDesktop")
session = dbus.Interface(bus.get_object("org.gnome.Mutter.RemoteDesktop", path),
                         "org.gnome.Mutter.RemoteDesktop.Session")
session.Start(); time.sleep(0.4)
def move(x, y):
    session.NotifyPointerMotionRelative(20000.0, 20000.0); time.sleep(0.1)
    session.NotifyPointerMotionRelative(float(x - 1279.0), float(y - 799.0)); time.sleep(0.15)
def click(x, y):
    move(x, y); session.NotifyPointerButton(272, True); time.sleep(0.12)
    session.NotifyPointerButton(272, False); time.sleep(0.5)
def keys(ks):
    for k in ks: session.NotifyKeyboardKeysym(k, True); time.sleep(0.06)
    for k in reversed(ks): session.NotifyKeyboardKeysym(k, False); time.sleep(0.06)
    time.sleep(0.8)
action = sys.argv[1]
if action == "click":
    click(float(sys.argv[2]), float(sys.argv[3]))
elif action == "alt_tab":
    keys([0xffe9, 0xff09])  # Alt+Tab
PY
inject() { DBUS_SESSION_BUS_ADDRESS="$BUS" python3 "$OUT/inject.py" "$@"; }

cat >"$OUT/gtk_clip.py" <<'PY'
import sys
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk, GLib

mode = sys.argv[1]
clipboard = Gtk.Clipboard.get(Gdk.Atom.intern("CLIPBOARD", False))
loop = GLib.MainLoop()
state = {"done": False}

win = Gtk.Window(title="xtervo-gtk-clip")
win.set_decorated(False)
win.set_default_size(400, 250)
win.add(Gtk.DrawingArea())
win.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.KEY_PRESS_MASK)
win.show_all()
win.present()
if mode == "set":
    win.fullscreen()

def finish(code=0):
    if state["done"]:
        return False
    state["done"] = True
    loop.quit()
    return False

if mode == "get":
    def do_get():
        if state["done"]:
            return False
        text = clipboard.wait_for_text()
        if text is None:
            print("GTK_EMPTY", flush=True)
            finish(2)
        else:
            print("GTK_TEXT:" + text, flush=True)
            finish(0)
        return False
    def on_focus(widget, event):
        GLib.timeout_add(300, do_get)
        return False
    win.connect("focus-in-event", on_focus)
    GLib.timeout_add(1500, do_get)
    GLib.timeout_add_seconds(7, lambda: (print("GTK_TIMEOUT", flush=True), finish(3))[1])
elif mode == "set":
    text = sys.argv[2]
    hold = float(sys.argv[3]) if len(sys.argv) > 3 else 10.0
    def do_set():
        if state["done"] or state.get("setting"):
            return False
        state["setting"] = True
        clipboard.set_text(text, -1)
        clipboard.store()
        print("GTK_SET:" + text, flush=True)
        def hide_after_set():
            win.hide()
            print("GTK_HIDDEN", flush=True)
            return False
        GLib.timeout_add(300, hide_after_set)
        GLib.timeout_add(int(hold * 1000), lambda: finish(0))
        return False
    def on_input(widget, event):
        GLib.timeout_add(100, do_set)
        return False
    win.connect("button-press-event", on_input)
    win.connect("key-press-event", on_input)
    print("GTK_WINDOW_READY", flush=True)
    GLib.timeout_add_seconds(int(hold) + 10, lambda: finish(0))

loop.run()
PY
start_gtk_get() { # <outfile>
    env -u DISPLAY $WL_DBG HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 \
        timeout 9 python3 "$OUT/gtk_clip.py" get >"$1" 2>"$1.err" &
    GTK_PIDS="$GTK_PIDS $!"
}
start_gtk_set() { # <text> <hold> <outfile>
    env -u DISPLAY $WL_DBG HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 \
        timeout 15 python3 "$OUT/gtk_clip.py" set "$1" "$2" >"$3" 2>"$3.err" &
    GTK_PIDS="$GTK_PIDS $!"
}

wait_log() { # <log> <fixed-pattern> <timeout-sec>
    local log=$1 pat=$2 timeout=${3:-6} i=0
    while [ "$i" -lt $((timeout * 5)) ]; do
        grep -qF "$pat" "$log" 2>/dev/null && return 0
        sleep 0.2
        i=$((i + 1))
    done
    return 1
}
wait_file() { # <file> <fixed-pattern> <timeout-sec>
    local file=$1 pat=$2 timeout=${3:-6} i=0
    while [ "$i" -lt $((timeout * 5)) ]; do
        grep -qF "$pat" "$file" 2>/dev/null && return 0
        sleep 0.2
        i=$((i + 1))
    done
    return 1
}

WL_DBG=""
if [ "${XTERVO_E2E_WAYLAND_DEBUG:-0}" = 1 ]; then WL_DBG="WAYLAND_DEBUG=1"; fi
INST=$(mktemp -d /tmp/xtwlclip-inst.XXXXXX)
chmod 700 "$INST"
CFG="$OUT/app.toml"
printf 'version = 1\nosc52 = "allow"\nmcp_enabled = false\n' >"$CFG"
PANEDIR="$OUT/pane"
mkdir -p "$PANEDIR"
cat >"$PANEDIR/pane.sh" <<'EOS'
#!/bin/sh
stty raw -echo
mkfifo "$1/cmd.fifo" 2>/dev/null || true
exec 3<>"$1/cmd.fifo"
printf 'PANE_READY\n'
while IFS= read -r line <&3; do
    case "$line" in
        set:*) printf '\033]52;c;%s\007' "${line#set:}" ;;
        pset:*) printf '\033]52;p;%s\007' "${line#pset:}" ;;
        clear:*) printf '\033]52;c;\007' ;;
        q:*) printf '\033]52;c;?\007'; timeout --foreground 3 cat > "$1/reply.bin" ;;
        pq:*) printf '\033]52;p;?\007'; timeout --foreground 3 cat > "$1/preply.bin" ;;
    esac
done
EOS
chmod +x "$PANEDIR/pane.sh"

LOG="$OUT/app.log"
start_app() {
    : >"$LOG"
    env -u DISPLAY $WL_DBG HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe \
        XTERVO_CONFIG="$CFG" XTERVO_INSTANCE_DIR="$INST" XTERVO_SINGLE_INSTANCE=1 \
        XTERVO_LOG_DIR="$OUT/logs" \
        "$BIN" --title "wl-clip" --cols 80 --rows 20 \
        --shell "$PANEDIR/pane.sh" -- "$PANEDIR" \
        >"$LOG" 2>&1 &
    APP_PID=$!
    for _ in $(seq 1 150); do
        grep -qF 'READY TIMING' "$LOG" 2>/dev/null && return 0
        sleep 0.2
    done
    return 1
}

if ! start_app; then
    echo "FAIL: xtervo 未启动/未 READY" >&2
    tail -40 "$LOG" >&2
    exit 1
fi
sleep 1.5
# Focus + give xtervo a valid keyboard/pointer serial for set_selection.
inject click 640 400
sleep 0.8
grep -qE 'backend.*wayland|ui_backend=wayland' "$LOG" && pass "app 后端确认 Wayland" \
    || echo "INFO: app 启动日志未包含 backend 行（继续以协议行为为准）"

# 1) xtervo -> GTK Wayland
TEXT1="hello-from-xtervo"
B64_1=$(printf '%s' "$TEXT1" | base64 -w0)
printf 'set:%s\n' "$B64_1" >"$PANEDIR/cmd.fifo"
wait_log "$LOG" 'osc52 store' 5 && pass "OSC52 store 已由 xtervo 处理" \
    || fail "缺少 osc52 store 日志"
wait_log "$LOG" '使用原生 Wayland 文本剪贴板' 5 && pass "使用原生 Wayland 剪贴板（无 DISPLAY）" \
    || fail "日志未显示原生 Wayland 剪贴板使用"
sleep 0.5
start_gtk_get "$OUT/gtk_get.txt"
if wait_file "$OUT/gtk_get.txt" "GTK_TEXT:$TEXT1" 8; then
    pass "GTK Wayland 读取到 xtervo 设置的文本"
else
    fail "GTK Wayland 未读到 xtervo 文本: $(cat "$OUT/gtk_get.txt" 2>/dev/null | tr '\n' ' ')"
fi
sleep 1.5
GTK_PIDS=""

# 2) GTK Wayland -> xtervo
TEXT2="hello-from-gtk-wayland"
B64_2=$(printf '%s' "$TEXT2" | base64 -w0)
rm -f "$PANEDIR/reply.bin"
start_gtk_set "$TEXT2" 14 "$OUT/gtk_set.txt"
wait_file "$OUT/gtk_set.txt" "GTK_WINDOW_READY" 5 \
    || fail "GTK Wayland 窗口未就绪"
sleep 0.8
# Deliver a real pointer event to the fullscreen GTK window so GTK's Wayland
# backend has a valid input serial for wl_data_device.set_selection; the
# helper hides its window after setting so xtervo is reachable again.
inject click 100 700
wait_file "$OUT/gtk_set.txt" "GTK_SET:$TEXT2" 5 && pass "GTK Wayland 已设置 CLIPBOARD" \
    || fail "GTK Wayland 未能设置 CLIPBOARD"
wait_file "$OUT/gtk_set.txt" "GTK_HIDDEN" 4 || true
sleep 0.8
# Switch focus back to xtervo (visible corner outside the small GTK window)
# so compositor sends the current selection offer on focus.
inject click 400 300
sleep 1.0
printf 'q:\n' >"$PANEDIR/cmd.fifo"
if wait_file "$PANEDIR/reply.bin" "$B64_2" 7; then
    pass "xtervo（无 DISPLAY）经 OSC52 query 读到 GTK Wayland 文本"
else
    fail "xtervo 未读到 GTK 文本，reply=$(cat "$PANEDIR/reply.bin" 2>/dev/null | tr '\n' ' ')"
fi
wait_log "$LOG" 'osc52 query' 3 && pass "日志包含 osc52 query" || fail "缺少 osc52 query 日志"

# 3) clear
printf 'clear:\n' >"$PANEDIR/cmd.fifo"
wait_log "$LOG" 'osc52 clear' 5 && pass "OSC52 clear 已处理" || fail "缺少 osc52 clear 日志"
sleep 0.5
start_gtk_get "$OUT/gtk_get_after_clear.txt"
sleep 2
if grep -qE 'GTK_TEXT:' "$OUT/gtk_get_after_clear.txt" 2>/dev/null; then
    fail "clear 后 GTK 仍读到文本: $(cat "$OUT/gtk_get_after_clear.txt" | tr '\n' ' ')"
else
    pass "clear 后 GTK 读不到任何文本"
fi
sleep 1.5
GTK_PIDS=""

# 4) PRIMARY: this Mutter advertises zwp_primary_selection_device_manager_v1;
# if a compositor lacks it the app must fall back gracefully without crashing.
TEXT_P="primary-hello"
B64_P=$(printf '%s' "$TEXT_P" | base64 -w0)
rm -f "$PANEDIR/preply.bin"
printf 'pset:%s\n' "$B64_P" >"$PANEDIR/cmd.fifo"
wait_log "$LOG" 'PRIMARY 写入' 3 && pass "PRIMARY 写入路径已触发" \
    || fail "缺少 PRIMARY 写入日志"
sleep 0.5
inject click 400 300
sleep 0.5
printf 'pq:\n' >"$PANEDIR/cmd.fifo"
if wait_file "$PANEDIR/preply.bin" "$B64_P" 6; then
    pass "原生 Wayland PRIMARY 写入并读回成功"
else
    if grep -qF '回退 arboard/XWayland' "$LOG"; then
        pass "合成器缺少 PRIMARY 协议时优雅回退（未崩溃）"
    else
        fail "PRIMARY 读回失败: $(cat "$PANEDIR/preply.bin" 2>/dev/null | tr '\n' ' ')"
    fi
fi
if kill -0 "$APP_PID" 2>/dev/null; then
    pass "PRIMARY 操作后进程仍存活（未崩溃）"
else
    fail "PRIMARY 操作导致进程退出"
fi

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT（app.log / gtk_*.txt / gnome-shell.log）"
[ "$FAIL" -eq 0 ]
