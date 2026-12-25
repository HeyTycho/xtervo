#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# 原生 Wayland 外部文件拖放 e2e（无 DISPLAY / 无 XWayland）。
#
# 环境：host headless Mutter + 私有 HOME/XDG/DBus/instance；外部拖放源用
# python3-gi GTK3 Wayland 客户端（全屏接收注入按下 → drag-begin 后取消全屏
# 让出 xtervo 窗口）；指针注入走 org.gnome.Mutter.RemoteDesktop。
#
# 覆盖：
#   1. 本地 file:// URI（percent-encoded 空格）→ text/uri-list → xtervo
#      hover/drop 窗口局部坐标 → 现有 drop_files_into_pane → PTY 收到路径；
#   2. 非本地/HTTP URI list → 解析 fail closed：FileDropEvent::Failed，无 drop；
#   3. 仅 text/plain offer → 不应被接受（无 hover/drop/failed）；
#   4. read-only / bracketed paste 由同一条 drop_files_into_pane 路径处理，
#      不在本脚本重复 X11 行为；X11 路径未改动。
#
# 用法：
#   XTERVO_BIN=/path/to/xtervo XTERVO_E2E_OUT=$PWD/.logs/e2e-wl-filedrop \
#     ./scripts/e2e_wayland_native_file_drop.sh
set -u

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${XTERVO_E2E_OUT:-$ROOT/.logs/e2e-wayland-native-file-drop}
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
mkdir -p "$OUT"/{rt,home,config,cache,data,state,logs,pane}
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

WL_DBG=""
if [ "${XTERVO_E2E_WAYLAND_DEBUG:-0}" = 1 ]; then WL_DBG="WAYLAND_DEBUG=1"; fi
INST=$(mktemp -d /tmp/xtwlfiledrop-inst.XXXXXX)
chmod 700 "$INST"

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
def drag_drop(x1, y1, x2, y2):
    move(x1, y1)
    session.NotifyPointerButton(272, True); time.sleep(0.15)
    session.NotifyPointerMotionRelative(10.0, 0.0); time.sleep(0.08)
    session.NotifyPointerMotionRelative(10.0, 0.0); time.sleep(0.08)
    # Allow GTK drag-begin to unfullscreen/shrink its source surface.
    time.sleep(1.0)
    session.NotifyPointerMotionRelative(float(x2 - x1 - 20), float(y2 - y1)); time.sleep(0.5)
    session.NotifyPointerMotionRelative(2.0, 1.0); time.sleep(0.3)
    session.NotifyPointerButton(272, False); time.sleep(1.0)
action = sys.argv[1]
if action == "click":
    click(float(sys.argv[2]), float(sys.argv[3]))
elif action == "drag_drop":
    drag_drop(float(sys.argv[2]), float(sys.argv[3]), float(sys.argv[4]), float(sys.argv[5]))
PY
inject() { DBUS_SESSION_BUS_ADDRESS="$BUS" python3 "$OUT/inject.py" "$@"; }

cat >"$OUT/gtk_drop_source.py" <<'PY'
import sys
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Gdk, GLib

mime = sys.argv[1]
payload = sys.argv[2].encode("utf-8")
hold = float(sys.argv[3]) if len(sys.argv) > 3 else 8.0

win = Gtk.Window(title="xtervo-gtk-drop-source")
win.set_decorated(False)
win.set_default_size(240, 140)
box = Gtk.EventBox()
box.add(Gtk.Label(label="DROP HERE"))
box.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.BUTTON_RELEASE_MASK
               | Gdk.EventMask.POINTER_MOTION_MASK)
win.add(box)
win.set_position(Gtk.WindowPosition.CENTER)
target = Gtk.TargetEntry.new(mime, 0, 0)
box.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [target], Gdk.DragAction.COPY)
loop = GLib.MainLoop()
state = {"done": False}

def finish():
    if not state["done"]:
        state["done"] = True
        loop.quit()
    return False

def on_data_get(widget, context, selection_data, info, time):
    selection_data.set(selection_data.get_target(), 8, payload)
    print("GTK_DRAG_DATA_GET", flush=True)

def on_drag_begin(widget, context):
    print("GTK_DRAG_BEGIN", flush=True)
    def shrink():
        win.unfullscreen()
        win.resize(240, 140)
        print("GTK_SHRUNK", flush=True)
        return False
    GLib.timeout_add(350, shrink)

def on_drag_end(widget, context):
    print("GTK_DRAG_END", flush=True)

box.connect("drag-data-get", on_data_get)
box.connect("drag-begin", on_drag_begin)
box.connect("drag-end", on_drag_end)
win.show_all()
win.fullscreen()
print("GTK_DROP_READY", flush=True)
GLib.timeout_add_seconds(int(hold), finish)
loop.run()
PY
start_drag_source() { # <mime> <payload> <hold> <outfile>
    env -u DISPLAY $WL_DBG HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 \
        timeout 20 python3 "$OUT/gtk_drop_source.py" "$1" "$2" "$3" >"$4" 2>"$4.err" &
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
count_log() { grep -acF "$1" "$LOG" 2>/dev/null || true; }

PANEDIR="$OUT/pane"
cat >"$PANEDIR/pane.sh" <<'EOS'
#!/bin/sh
stty raw -echo
exec cat > "$1/drop.bin"
EOS
chmod +x "$PANEDIR/pane.sh"
CFG="$OUT/app.toml"
printf 'version = 1\nosc52 = "allow"\nmcp_enabled = false\n' >"$CFG"
LOG="$OUT/app.log"
: >"$LOG"
env -u DISPLAY $WL_DBG HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
    WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
    XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
    GSETTINGS_BACKEND=memory LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe \
    XTERVO_CONFIG="$CFG" XTERVO_INSTANCE_DIR="$INST" XTERVO_SINGLE_INSTANCE=1 \
    XTERVO_LOG_DIR="$OUT/logs" \
    "$BIN" --title "wl-filedrop" --cols 80 --rows 20 \
    --shell "$PANEDIR/pane.sh" -- "$PANEDIR" \
    >"$LOG" 2>&1 &
APP_PID=$!
for _ in $(seq 1 150); do
    grep -qF 'READY TIMING' "$LOG" 2>/dev/null && break
    sleep 0.2
done
if ! grep -qF 'READY TIMING' "$LOG"; then
    echo "FAIL: xtervo 未 READY" >&2
    tail -60 "$LOG" >&2
    exit 1
fi
sleep 1.2
inject click 640 400
sleep 0.6
wait_log "$LOG" '[file-drop] handler window=window-1 installed=true enabled=true' 4 \
    && pass "Wayland file-drop handler 已安装并启用（无 DISPLAY）" \
    || fail "file-drop handler 未启用"

# 1) Valid local file:// URI with percent-encoded space.
FILE="$OUT/drop me.txt"
printf 'xtervo-file-drop-payload\n' >"$FILE"
URI=$(python3 -c 'import sys,urllib.parse; print("file://" + urllib.parse.quote(sys.argv[1]))' "$FILE")
H0=$(count_log '[file-drop] target=window-1 drop')
start_drag_source "text/uri-list" "$URI" 8 "$OUT/gtk_file.log"
wait_file "$OUT/gtk_file.log" GTK_DROP_READY 5 || fail "GTK 文件拖放源未就绪"
sleep 0.5
inject drag_drop 100 700 450 280
if wait_log "$LOG" '[file-drop] target=window-1 drop pane=1 files=1' 6; then
    pass "外部 file:// URI 触发 Wayland drop（窗口局部坐标命中 pane）"
else
    fail "未收到外部 file:// URI drop（见 app.log / gtk_file.log）"
fi
wait_log "$LOG" '[ui] drop pane=1 files=1' 3 && pass "drop_files_into_pane 已执行" \
    || fail "缺少 [ui] drop 日志"
if wait_file "$PANEDIR/drop.bin" "drop me.txt" 4; then
    pass "PTY 收到解码后的本地路径（percent-decoding 生效）"
else
    fail "PTY 未收到路径: $(cat -v "$PANEDIR/drop.bin" 2>/dev/null)"
fi
grep -qF "[file-drop] target=window-1 hover pane=Some(1)" "$LOG" \
    && pass "hover 预览带窗口局部坐标命中 pane=1" \
    || fail "缺少 hover pane=1 日志"
# Wait for GTK source hold to finish / exit without blocking on gnome-shell.
sleep 2

# 2) HTTP URI list: must fail closed, no drop into PTY.
H1=$(count_log '[file-drop] target=window-1 failed')
DROP1=$(count_log '[file-drop] target=window-1 drop')
start_drag_source "text/uri-list" "https://example.com/not-local.txt" 6 "$OUT/gtk_http.log"
wait_file "$OUT/gtk_http.log" GTK_DROP_READY 5 || fail "GTK HTTP 拖放源未就绪"
sleep 0.5
inject drag_drop 100 700 450 280
wait_log "$LOG" '[file-drop] target=window-1 failed' 6 \
    && pass "HTTP URI list 被拒绝（FileDropEvent::Failed）" \
    || fail "HTTP URI list fail-closed 未触发 failed 日志"
sleep 0.5
[ "$(count_log '[file-drop] target=window-1 failed')" -gt "$H1" ] \
    && pass "failed 计数增加" || fail "failed 计数未增加"
[ "$(count_log '[file-drop] target=window-1 drop')" -eq "$DROP1" ] \
    && pass "拒绝后未触发 drop" || fail "HTTP URI 仍触发了 drop"
sleep 2

# 3) Arbitrary text/plain offer: must not be accepted at all.
start_drag_source "text/plain" "plain text is not a file drop" 6 "$OUT/gtk_plain.log"
wait_file "$OUT/gtk_plain.log" GTK_DROP_READY 5 || fail "GTK text/plain 拖放源未就绪"
sleep 0.5
H3=$(count_log '[file-drop] target=window-1 hover')
DROP3=$(count_log '[file-drop] target=window-1 drop')
FAIL3=$(count_log '[file-drop] target=window-1 failed')
inject drag_drop 100 700 450 280
sleep 1.2
[ "$(count_log '[file-drop] target=window-1 hover')" -eq "$H3" ] \
    && [ "$(count_log '[file-drop] target=window-1 drop')" -eq "$DROP3" ] \
    && [ "$(count_log '[file-drop] target=window-1 failed')" -eq "$FAIL3" ] \
    && pass "非 text/uri-list（text/plain）offer 未被接受" \
    || fail "非 text/uri-list offer 产生了 file-drop 事件"
if kill -0 "$APP_PID" 2>/dev/null; then
    pass "外部文件拖放后进程仍存活"
else
    fail "外部文件拖放后进程退出"
fi

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT（app.log / gtk_*.log / pane/drop.bin / gnome-shell.log）"
[ "$FAIL" -eq 0 ]
