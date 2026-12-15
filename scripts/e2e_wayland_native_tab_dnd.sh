#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# 原生 Wayland 跨窗口 Tab DnD e2e（patched winit wl_data_device bridge）。
#
# 环境：host headless Mutter（gnome-shell --headless --wayland --no-x11）+
# 私有 HOME/XDG/DBus；指针用 org.gnome.Mutter.RemoteDesktop 注入。
# 覆盖：
#   1. cross: wayland_native_tab_drag 默认开，window-1 的 Tab 拖入 window-2
#      （真实 Wayland data_device enter/drop + 同进程 PTY 迁移）。
#   2. tearoff: wayland_tab_drag_out="single" + 拖出窗口外释放 -> 取消后 tear-off。
#   3. off: 默认 wayland_tab_drag_out="off" + 拖出窗口外 -> 不创建新窗口。
#   4. disabled: wayland_native_tab_drag=false -> 回退旧 Slint 拖拽/近似路径。
#
# 坐标按 1280x800 虚拟显示器、80x20 窗口（默认居中）标定；可用环境变量覆盖。
# 缺少 gnome-shell/dbus/python3-dbus 或未建立 Wayland handler 时 SKIP/FAIL，
# 不伪 PASS。窗口 2 通过真实 single-instance IPC (`xtervo --window`) 创建。
set -u

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${XTERVO_E2E_OUT:-$ROOT/.logs/e2e-wayland-native-tab-dnd}
case "$OUT" in /*) ;; *) OUT="$ROOT/$OUT" ;; esac
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
case "$BIN" in /*) ;; *) BIN="$ROOT/$BIN" ;; esac
VIRTUAL=${XTERVO_E2E_MONITOR:-1280x800}
TAB_X=${XTERVO_E2E_TAB_X:-426}
TAB_Y=${XTERVO_E2E_TAB_Y:-141}
PLUS_X=${XTERVO_E2E_PLUS_X:-503}
PLUS_Y=${XTERVO_E2E_PLUS_Y:-141}
TARGET_X=${XTERVO_E2E_TARGET_X:-1200}
TARGET_Y=${XTERVO_E2E_TARGET_Y:-400}

PASS=0 FAIL=0 SKIP=0
pass() { PASS=$((PASS + 1)); echo "PASS: $*"; }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $*"; }
skip() { SKIP=$((SKIP + 1)); echo "SKIP: $*"; }

[ -x "$BIN" ] || { echo "缺少可执行文件 $BIN" >&2; exit 1; }
for cmd in gnome-shell dbus-run-session python3 curl; do
    command -v "$cmd" >/dev/null 2>&1 || { echo "SKIP: 缺少 $cmd"; exit 0; }
done
python3 -c 'import dbus' >/dev/null 2>&1 || { echo "SKIP: 缺少 python3-dbus"; exit 0; }

rm -rf "$OUT"
mkdir -p "$OUT"/{rt,home,config,cache,data,state,logs}
chmod 700 "$OUT/rt"

SHELL_PID=""
APP_PID=""
cleanup() {
    [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true
    if [ -n "${SHELL_PID:-}" ]; then
        kill -- -"$SHELL_PID" 2>/dev/null || kill "$SHELL_PID" 2>/dev/null || true
    fi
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
log, action = sys.argv[1], sys.argv[2]
bus = dbus.SessionBus()
remote = bus.get_object("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop")
path = remote.CreateSession(dbus_interface="org.gnome.Mutter.RemoteDesktop")
session = dbus.Interface(bus.get_object("org.gnome.Mutter.RemoteDesktop", path),
                         "org.gnome.Mutter.RemoteDesktop.Session")
session.Start(); time.sleep(0.4)
def move(x, y):
    # Move to bottom-right (no GNOME hot corner), then relative delta to target.
    session.NotifyPointerMotionRelative(20000.0, 20000.0); time.sleep(0.1)
    session.NotifyPointerMotionRelative(float(x - 1279.0), float(y - 799.0)); time.sleep(0.15)
def click(x, y):
    move(x, y); session.NotifyPointerButton(272, True); time.sleep(0.12)
    session.NotifyPointerButton(272, False); time.sleep(0.5)
def keys(ks):
    for k in ks: session.NotifyKeyboardKeysym(k, True); time.sleep(0.05)
    for k in reversed(ks): session.NotifyKeyboardKeysym(k, False); time.sleep(0.05)
    time.sleep(0.8)
def drag(x1, y1, x2, y2):
    move(x1, y1); session.NotifyPointerButton(272, True); time.sleep(0.15)
    session.NotifyPointerMotionRelative(10.0, 0.0); time.sleep(0.08)
    session.NotifyPointerMotionRelative(10.0, 0.0); time.sleep(0.08)
    session.NotifyPointerMotionRelative(float(x2 - x1 - 20), float(y2 - y1)); time.sleep(0.3)
    time.sleep(0.4)
    session.NotifyPointerButton(272, False); time.sleep(1.0)
if action == "click":
    click(float(sys.argv[3]), float(sys.argv[4]))
elif action == "super_right":
    keys([0xffeb, 0xff53])
elif action == "drag":
    drag(float(sys.argv[3]), float(sys.argv[4]), float(sys.argv[5]), float(sys.argv[6]))
elif action == "drag_roundtrip":
    # 离开窗口后回到源窗口内释放：应命中同一窗口 drop 并保持 Tab 不动。
    x1, y1, x2, y2 = map(float, sys.argv[3:7])
    move(x1, y1); session.NotifyPointerButton(272, True); time.sleep(0.15)
    session.NotifyPointerMotionRelative(10.0, 0.0); time.sleep(0.08)
    session.NotifyPointerMotionRelative(10.0, 0.0); time.sleep(0.08)
    session.NotifyPointerMotionRelative(float(x2 - x1 - 20), float(y2 - y1)); time.sleep(0.3)
    time.sleep(0.3)
    session.NotifyPointerMotionRelative(float(400 - x2), float(300 - y2)); time.sleep(0.3)
    time.sleep(0.3)
    session.NotifyPointerButton(272, False); time.sleep(1.0)
PY
inject() { DBUS_SESSION_BUS_ADDRESS="$BUS" python3 "$OUT/inject.py" "$1" "${@:2}"; }

new_instance_dir() {
    local dir
    dir=$(mktemp -d /tmp/xtdnd-inst.XXXXXX)
    chmod 700 "$dir"
    echo "$dir"
}

launch_app() { # <name> <config-body> <instance-dir>
    local name=$1 body=$2 inst=$3
    local cfg="$OUT/$name.toml" log="$OUT/$name.log"
    printf 'version = 1\ntheme = "auto"\n%s\n' "$body" >"$cfg"
    : >"$log"
    env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory XTERVO_CONFIG="$cfg" \
        XTERVO_INSTANCE_DIR="$inst" XTERVO_SINGLE_INSTANCE=1 \
        XTERVO_LOG_DIR="$OUT/logs/$name" \
        "$BIN" --title "wl-dnd-$name" --cols 80 --rows 20 --shell /bin/cat \
        >"$log" 2>&1 &
    APP_PID=$!
    for _ in $(seq 1 120); do
        grep -q 'READY TIMING' "$log" 2>/dev/null && return 0
        sleep 0.2
    done
    return 1
}

wait_log() { # <log> <pattern> <timeout-sec>
    local log=$1 pat=$2 timeout=${3:-6} i=0
    while [ "$i" -lt $((timeout * 5)) ]; do
        grep -qF "$pat" "$log" 2>/dev/null && return 0
        sleep 0.2
        i=$((i + 1))
    done
    return 1
}

stop_app() {
    [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true
    APP_PID=""
    sleep 0.4
}

ensure_two_tabs() { # <log> <name>
    local log=$1 name=$2
    inject "$log" click "$PLUS_X" "$PLUS_Y"
    if wait_log "$log" 'tabs=2' 4; then return 0; fi
    # 某些合成器（GNOME 46）首个窗口首击可能只激活窗口；重试一次。
    sleep 0.6
    inject "$log" click "$PLUS_X" "$PLUS_Y"
    if wait_log "$log" 'tabs=2' 4; then return 0; fi
    return 1
}

run_cross() {
    local name=cross log="$OUT/cross.log" inst
    inst=$(new_instance_dir)
    echo "== case cross (native Wayland drag into existing window) =="
    if ! launch_app "$name" 'wayland_tab_drag_out = "off"' "$inst"; then
        fail "cross: app 未 READY"; stop_app; rm -rf "$inst"; return
    fi
    if ! wait_log "$log" '[dnd] handler window=window-1 installed=true' 4; then
        skip "cross: 二进制/环境未启用 Wayland DnD handler"
        stop_app; rm -rf "$inst"; return
    fi
    if ! ensure_two_tabs "$log" "$name"; then
        skip "cross: 未能创建 2 个 Tab（坐标需调整）"
        stop_app; rm -rf "$inst"; return
    fi
    # 通过真实单实例 IPC 开第二窗口（同进程 window-2）。
    env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory XTERVO_CONFIG="$OUT/cross.toml" \
        XTERVO_INSTANCE_DIR="$inst" XTERVO_SINGLE_INSTANCE=1 \
        XTERVO_LOG_DIR="$OUT/logs/cross" \
        "$BIN" --window >"$OUT/cross-secondary.log" 2>&1 &
    if ! wait_log "$log" 'in-process window created id=window-2' 8 \
        || ! wait_log "$log" '[dnd] handler window=window-2 installed=true' 5; then
        fail "cross: 第二窗口未创建/未注册 DnD handler"
        stop_app; rm -rf "$inst"; return
    fi
    inject "$log" super_right
    sleep 0.8
    inject "$log" click 300 300
    sleep 0.4
    inject "$log" drag "$TAB_X" "$TAB_Y" "$TARGET_X" "$TARGET_Y"
    sleep 0.8
    grep -qF '[dnd] start source=window-1 tab_key=' "$log" \
        && pass "cross: 启动原生 Wayland drag source" \
        || fail "cross: 缺少 [dnd] start"
    grep -qF '[dnd] target=window-2 enter' "$log" \
        && pass "cross: 指针 enter 目标窗口 window-2" \
        || fail "cross: 目标窗口未收到 enter（平铺/坐标问题？）"
    grep -qF '[dnd] drop target=window-2 source=window-1' "$log" \
        && pass "cross: Wayland drop 到 window-2" \
        || fail "cross: 缺少目标 drop 日志"
    grep -qF '[ui] moved tab into window=window-2 panes=2' "$log" \
        && pass "cross: Tab 迁移到 window-2（panes=2，未重启）" \
        || fail "cross: 未执行 Move Tab 事务"
    grep -qF '[dnd] source=window-1 finished' "$log" \
        && pass "cross: source 收到 dnd_finished" \
        || fail "cross: source 缺少 finished"
    stop_app
    rm -rf "$inst"
}

run_tearoff_case() { # <name> <config-body> <expect_teardown 0|1> <require_native 0|1>
    local name=$1 body=$2 expect=$3 require_native=$4
    local log="$OUT/$name.log" inst
    inst=$(new_instance_dir)
    echo "== case $name (wayland_tab_drag_out / native=$require_native) =="
    if ! launch_app "$name" "$body" "$inst"; then
        fail "$name: app 未 READY"; stop_app; rm -rf "$inst"; return
    fi
    if ! wait_log "$log" '[dnd] handler window=window-1 installed=true' 4; then
        if [ "$require_native" = 1 ]; then
            skip "$name: 未启用 Wayland DnD handler"
            stop_app; rm -rf "$inst"; return
        fi
    fi
    if ! ensure_two_tabs "$log" "$name"; then
        skip "$name: 未能创建 2 个 Tab"
        stop_app; rm -rf "$inst"; return
    fi
    # 拖到窗口左下方（居中窗口外、且非右半屏目标区域）。
    inject "$log" drag "$TAB_X" "$TAB_Y" 60 750
    sleep 1.2
    if [ "$require_native" = 0 ]; then
        grep -qF '[dnd] handler window=window-1 installed=true enabled=false' "$log" \
            && pass "$name: 关闭开关后目标窗口 DnD 接收 gate=false" \
            || fail "$name: 关闭开关未禁用目标接收 gate"
    fi
    if [ "$require_native" = 1 ]; then
        grep -qF '[dnd] start source=window-1 tab_key=' "$log" \
            && pass "$name: 启动原生 drag" || fail "$name: 缺少 [dnd] start"
        grep -qF '[dnd] source=window-1 cancelled' "$log" \
            && pass "$name: 窗口外释放触发 source cancelled" || fail "$name: 缺少 cancelled"
    else
        ! grep -qF '[dnd] start ' "$log" \
            && pass "$name: 开关关闭后不启动原生 drag" || fail "$name: 开关关闭仍启动原生 drag"
    fi
    if [ "$expect" = 1 ]; then
        wait_log "$log" '[ui] moved tab into window=window-2' 5 \
            && pass "$name: tear-off 迁移到新窗口" || fail "$name: 未 tear-off"
        grep -qF 'cancelled -> tear-off' "$log" \
            && pass "$name: 日志记录 cancelled → tear-off" || fail "$name: 缺少 tear-off 日志"
    else
        if [ "$require_native" = 1 ]; then
            grep -qF 'cancelled -> no tear-off' "$log" \
                && pass "$name: 默认 off 明确不 tear-off" || fail "$name: 缺少 no tear-off 日志"
        else
            grep -qF '[ui] wayland tab drop outside: no tear-off' "$log" \
                && pass "$name: 原生关闭后走旧近似路径，默认不 tear-off" \
                || fail "$name: 缺少旧路径 no tear-off 日志"
        fi
        ! grep -qF 'in-process window created id=window-2' "$log" \
            && pass "$name: 未创建第二窗口" || fail "$name: 意外创建了第二窗口"
    fi
    stop_app
    rm -rf "$inst"
}

run_roundtrip() {
    local name=roundtrip log="$OUT/roundtrip.log" inst
    inst=$(new_instance_dir)
    echo "== case roundtrip (drag out then back into source, single tear-off enabled) =="
    if ! launch_app "$name" 'wayland_tab_drag_out = "single"' "$inst"; then
        fail "roundtrip: app 未 READY"; stop_app; rm -rf "$inst"; return
    fi
    if ! wait_log "$log" '[dnd] handler window=window-1 installed=true' 4; then
        skip "roundtrip: 未启用 Wayland DnD handler"
        stop_app; rm -rf "$inst"; return
    fi
    if ! ensure_two_tabs "$log" "$name"; then
        skip "roundtrip: 未能创建 2 个 Tab"
        stop_app; rm -rf "$inst"; return
    fi
    inject "$log" drag_roundtrip "$TAB_X" "$TAB_Y" 60 750
    sleep 1.0
    grep -qF '[dnd] target=window-1 enter' "$log" \
        && pass "roundtrip: 回到源窗口收到 enter" || fail "roundtrip: 缺少源窗口 enter"
    grep -qF '[dnd] drop target=window-1 same-window' "$log" \
        && pass "roundtrip: 同窗口 drop 标记 noop" || fail "roundtrip: 缺少 same-window drop"
    grep -qF '[dnd] source=window-1 finished' "$log" \
        && pass "roundtrip: source 收到 finished" || fail "roundtrip: 缺少 finished"
    ! grep -qF 'in-process window created id=window-2' "$log" \
        && pass "roundtrip: 同窗口释放不 tear-off" || fail "roundtrip: 同窗口释放误 tear-off"
    ! grep -qF '[dnd] drop target=window-2' "$log" \
        && pass "roundtrip: 未迁移到其它窗口" || fail "roundtrip: 意外迁移"
    stop_app
    rm -rf "$inst"
}

run_cross
run_roundtrip
run_tearoff_case tearoff 'wayland_tab_drag_out = "single"' 1 1
run_tearoff_case off 'wayland_tab_drag_out = "off"' 0 1
run_tearoff_case disabled $'wayland_tab_drag_out = "off"\nwayland_native_tab_drag = false' 0 0

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT（gnome-shell.log / *.log）"
[ "$FAIL" -eq 0 ]
