#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# 原生 Wayland Tab 拖出近似 tear-off 的隔离 e2e。
#
# 覆盖 docs/WAYLAND_DND_DECISION.md 的“近似”路径（不是原生跨窗口 DnD）：
#   - 默认（未配置）：保持旧行为，不新建窗口，只提示命令
#   - wayland_tab_drag_out = "single"：单窗口、拖出释放 -> 新建窗口并迁移同一 Tab
#
# 环境：headless Mutter（gnome-shell --headless --wayland --no-x11）+ 私有
# HOME/XDG/DBus；指针用 org.gnome.Mutter.RemoteDesktop 注入。不需要 Xvfb，
# 不碰宿主桌面，不读写真实剪贴板。
#
# 用法：
#   cargo build -p xtervo-app --bin xtervo
#   ./scripts/e2e_wayland_tab_drag_out.sh
#   XTERVO_BIN=target/debug/xtervo XTERVO_E2E_TAB_X=426 ./scripts/e2e_wayland_tab_drag_out.sh
#
# 坐标按 1280x800 虚拟显示器、默认 80x20 窗口标定；窗口主题/字号/放置策略
# 变化时用 XTERVO_E2E_TAB_X / TAB_Y / PLUS_X 覆盖。找不到 + 按钮会 SKIP，
# 不会伪 PASS。

set -u

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${XTERVO_E2E_OUT:-$ROOT/.logs/e2e-wayland-tab-drag-out}
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
VIRTUAL=${XTERVO_E2E_MONITOR:-1280x800}
TAB_X=${XTERVO_E2E_TAB_X:-426}
TAB_Y=${XTERVO_E2E_TAB_Y:-141}
PLUS_X=${XTERVO_E2E_PLUS_X:-503}
PLUS_Y=${XTERVO_E2E_PLUS_Y:-141}

PASS=0 FAIL=0 SKIP=0
pass() { PASS=$((PASS + 1)); echo "PASS: $*"; }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $*"; }
skip() { SKIP=$((SKIP + 1)); echo "SKIP: $*"; }

if [ ! -x "$BIN" ]; then
    echo "缺少可执行文件 $BIN（先 cargo build -p xtervo-app --bin xtervo）" >&2
    exit 1
fi
for cmd in gnome-shell dbus-run-session python3; do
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
    tail -20 "$OUT/gnome-shell.log" >&2 || true
    exit 1
fi
BUS=$(cat "$OUT/bus.env")
sleep 1

# 返回 app 日志里最新的 tabs=N。
tabs_now() {
    grep -oE '\[ws\] new tab: tabs=[0-9]+' "$1" 2>/dev/null | tail -1 | grep -oE '[0-9]+$' || true
}

wait_tabs() { # <log> <n> <timeout-sec>
    local log=$1 want=$2 timeout=${3:-5} i=0
    while [ "$i" -lt $((timeout * 5)) ]; do
        [ "$(tabs_now "$log")" = "$want" ] && return 0
        sleep 0.2
        i=$((i + 1))
    done
    return 1
}

# 私有 Wayland 会话里注入：相对归零 -> 目标点；button 272 = evdev BTN_LEFT。
inject() {
    DBUS_SESSION_BUS_ADDRESS="$BUS" python3 - "$@" <<'PY'
import dbus, sys, time
bus = dbus.SessionBus()
remote = bus.get_object("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop")
path = remote.CreateSession(dbus_interface="org.gnome.Mutter.RemoteDesktop")
session = dbus.Interface(bus.get_object("org.gnome.Mutter.RemoteDesktop", path),
                         "org.gnome.Mutter.RemoteDesktop.Session")
session.Start()
time.sleep(0.4)

def home():
    session.NotifyPointerMotionRelative(-20000.0, -20000.0)
    time.sleep(0.1)

def move(x, y):
    home()
    session.NotifyPointerMotionRelative(float(x), float(y))
    time.sleep(0.15)

def click():
    session.NotifyPointerButton(272, True); time.sleep(0.12)
    session.NotifyPointerButton(272, False); time.sleep(0.6)

def drag_out(x, y):
    move(x, y)
    session.NotifyPointerButton(272, True); time.sleep(0.2)
    # 一步跳到窗口左外侧：winit 在 Wayland 隐式 grab 下仍会收到负坐标。
    session.NotifyPointerMotionRelative(-1000.0, 150.0); time.sleep(0.4)
    session.NotifyPointerButton(272, False); time.sleep(1.0)

def ctrl_shift_t():
    for ks in (0xffe3, 0xffe1, 0x74):
        session.NotifyKeyboardKeysym(ks, True); time.sleep(0.05)
    for ks in (0x74, 0xffe1, 0xffe3):
        session.NotifyKeyboardKeysym(ks, False); time.sleep(0.05)
    time.sleep(0.8)

action = sys.argv[1]
if action == "click_plus":
    move(float(sys.argv[2]), float(sys.argv[3])); click()
elif action == "ctrl_shift_t":
    ctrl_shift_t()
elif action == "drag_out":
    drag_out(float(sys.argv[2]), float(sys.argv[3]))
PY
}

launch_app() { # <name> <mode>
    local name=$1 mode=$2
    local cfg="$OUT/$name.toml" log="$OUT/$name.log"
    if [ "$mode" = default ]; then
        printf 'version = 1\ntheme = "auto"\nwayland_native_tab_drag = false\n' >"$cfg"
    else
        printf 'version = 1\nwayland_tab_drag_out = "%s"\nwayland_native_tab_drag = false\ntheme = "auto"\n' "$mode" >"$cfg"
    fi
    : >"$log"
    env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory XTERVO_CONFIG="$cfg" \
        XTERVO_INSTANCE_DIR="$OUT/instance-$name" XTERVO_SINGLE_INSTANCE=0 \
        XTERVO_LOG_DIR="$OUT/logs/$name" \
        "$BIN" --title "wl-dnd-$name" --cols 80 --rows 20 --shell /bin/cat \
        >"$log" 2>&1 &
    APP_PID=$!
    for _ in $(seq 1 100); do
        grep -q 'READY TIMING' "$log" 2>/dev/null && return 0
        sleep 0.2
    done
    return 1
}

stop_app() {
    [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true
    APP_PID=""
    sleep 0.5
}

ensure_two_tabs() { # <log>
    local log=$1
    if wait_tabs "$log" 2 1; then
        return 0
    fi
    inject click_plus "$PLUS_X" "$PLUS_Y" || true
    wait_tabs "$log" 2 2 && return 0
    # 布局不同 / 点击没命中时退回键盘快捷键（Ctrl+Shift+T）。
    inject ctrl_shift_t || true
    wait_tabs "$log" 2 2
}

run_case() { # <name> <mode> <expect_teardown 0|1>
    local name=$1 mode=$2 expect=$3
    local log="$OUT/$name.log"
    echo "== case $name (wayland_tab_drag_out=$mode) =="
    if ! launch_app "$name" "$mode"; then
        fail "$name: app 未 READY"
        stop_app
        return
    fi
    if ! ensure_two_tabs "$log"; then
        skip "$name: 未能创建 2 个 Tab（窗口位置/字号可能不同；可用 XTERVO_E2E_* 覆盖坐标）"
        stop_app
        return
    fi
    # 从第 1 个 Tab 拖到窗口左外侧释放。
    inject drag_out "$TAB_X" "$TAB_Y" || true
    sleep 1

    if ! grep -qE '\[ui\] wayland tab (drag-out|drop outside)' "$log"; then
        skip "$name: 拖拽起点未命中 Tab（TAB_X/Y 需按当前布局调整）"
        stop_app
        return
    fi
    if ! grep -qE 'x=-[0-9]' "$log"; then
        fail "$name: 释放点没有被记录为窗口外负坐标"
        stop_app
        return
    fi
    if [ "$expect" = 1 ]; then
        grep -q '\[ui\] wayland tab drag-out' "$log" \
            && pass "$name: 记录 wayland drag-out" \
            || fail "$name: 缺少 wayland drag-out 日志"
        grep -q '\[ui\] moved tab into window=window-2' "$log" \
            && pass "$name: Tab 已迁移到新窗口" \
            || fail "$name: 未迁移到 window-2"
    else
        grep -q '\[ui\] wayland tab drop outside: no tear-off' "$log" \
            && pass "$name: 默认 off 明确不 tear-off" \
            || fail "$name: 缺少 no tear-off 提示"
        ! grep -q '\[ui\] moved tab into window=window-2' "$log" \
            && pass "$name: 未创建第二个窗口" \
            || fail "$name: off 模式仍创建了窗口"
    fi
    stop_app
}

run_case single single 1
run_case default default 0

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT（gnome-shell.log / *.log）"
[ "$FAIL" -eq 0 ]
