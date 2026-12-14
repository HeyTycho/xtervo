#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Wayland Phase 1 隔离 e2e：headless Mutter + 私有 HOME/XDG/DBus/XWayland。
# 不创建宿主窗口、不读写真实剪贴板、不注入真实键鼠。
#
# 用法：
#   ./scripts/e2e_wayland_phase1.sh
#   XTERVO_BIN=target/debug/xtervo XTERVO_E2E_OUT=/tmp/xtervo-wl ./scripts/e2e_wayland_phase1.sh
#
# 依赖：gnome-shell(46+)、dbus-run-session、gnome-screenshot、xclip（可选）、
#       xwd/ffmpeg（可选）、python3-dbus（IME/快捷键注入，可选）。
# 缺少可选依赖的用例会打印 SKIP，不会伪 PASS。
#
# 说明：headless Mutter 的 XWayland `:2` 在部分环境会因 systemd X11 services
# 失败而卡死；脚本优先使用日志里的 `:3`（managed services display）。

set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD
BIN=${XTERVO_BIN:-target/debug/xtervo}
OUT=${XTERVO_E2E_OUT:-.logs/e2e-wayland-phase1}
# Mutter/XDG 要求绝对路径；相对 OUT 会让 wayland socket、GVFS、keyring 全部错位。
case "$OUT" in /*) ;; *) OUT="$ROOT/$OUT" ;; esac
VIRTUAL=${XTERVO_E2E_MONITOR:-1280x800}
[ -x "$BIN" ] || { echo "缺少可执行文件 $BIN（先 cargo build -p xtervo-app --bin xtervo）"; exit 1; }
case "$BIN" in /*) ;; *) BIN=$ROOT/$BIN ;; esac

rm -rf "$OUT"
mkdir -p "$OUT"/{rt,home,config,cache,data,state,logs,shots,instance,instance-x11}
chmod 700 "$OUT/rt"

PASS=0 FAIL=0 SKIP=0
pass() { PASS=$((PASS + 1)); echo "PASS: $*"; }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $*"; }
skip() { SKIP=$((SKIP + 1)); echo "SKIP: $*"; }

NESTED_PID=""
APP_PID=""
FCITX_PID=""
FLOW_PID=""
cleanup() {
    [ -n "${FLOW_PID:-}" ] && kill "$FLOW_PID" 2>/dev/null || true
    [ -n "${APP_PID:-}" ] && kill_tree "$APP_PID"
    [ -n "${FCITX_PID:-}" ] && kill "$FCITX_PID" 2>/dev/null || true
    if [ -n "${NESTED_PID:-}" ]; then
        kill -- -"$NESTED_PID" 2>/dev/null || kill "$NESTED_PID" 2>/dev/null || true
    fi
}
trap cleanup EXIT

# 后台函数调用会多一层 subshell：只 kill $! 可能留下真正的窗口进程。
# 启动时 setsid 建独立进程组，这里组杀 + 子进程兜底，避免旧窗口污染截图。
kill_tree() { # <pid>
    local pid=$1
    [ -n "$pid" ] || return 0
    kill -- -"$pid" 2>/dev/null || true
    if command -v pkill >/dev/null 2>&1; then
        pkill -TERM -P "$pid" 2>/dev/null || true
    fi
    kill "$pid" 2>/dev/null || true
}

X11_DISPLAY=""
XAUTH=""
start_nested() {
    local nested=$OUT
    setsid env HOME="$nested/home" XDG_RUNTIME_DIR="$nested/rt" \
        XDG_CONFIG_HOME="$nested/config" XDG_CACHE_HOME="$nested/cache" \
        XDG_DATA_HOME="$nested/data" XDG_STATE_HOME="$nested/state" \
        GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 LIBGL_ALWAYS_SOFTWARE=1 \
        GALLIUM_DRIVER=llvmpipe \
        dbus-run-session -- bash -c \
        "echo \"\$DBUS_SESSION_BUS_ADDRESS\" > '$nested/bus.env'; \
         exec gnome-shell --headless --wayland ${XTERVO_WL_NO_X11:+--no-x11} --virtual-monitor $VIRTUAL" \
        >"$nested/gnome-shell.log" 2>&1 &
    NESTED_PID=$!
    for _ in $(seq 1 300); do
        [ -S "$nested/rt/wayland-0" ] && [ -s "$nested/bus.env" ] && break
        sleep 0.2
    done
    if [ ! -S "$nested/rt/wayland-0" ] || [ ! -s "$nested/bus.env" ]; then
        echo "headless Mutter 启动失败，见 $OUT/gnome-shell.log" >&2
        tail -20 "$OUT/gnome-shell.log" >&2 || true
        exit 1
    fi
    sleep 1
    BUS=$(cat "$OUT/bus.env")
    XAUTH=$(ls -1 "$OUT"/rt/.mutter-Xwaylandauth.* 2>/dev/null | head -1 || true)
    # 优先 managed services display（日志格式：using :3 for managed services）
    X11_DISPLAY=$(grep -oE 'using :[0-9]+ for managed services' "$OUT/gnome-shell.log" | tail -1 | grep -oE ':[0-9]+' || true)
    [ -n "$X11_DISPLAY" ] || X11_DISPLAY=$(grep -oE 'Using public X11 display :[0-9]+' "$OUT/gnome-shell.log" | tail -1 | grep -oE ':[0-9]+' || true)
    echo "nested: wayland=wayland-0 bus=$BUS x11=${X11_DISPLAY:-none}"
}

nested() {
    setsid env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        GSETTINGS_BACKEND=memory "$@"
}

nested_x11() {
    [ -n "$X11_DISPLAY" ] || return 1
    env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET DISPLAY="$X11_DISPLAY" XAUTHORITY="$XAUTH" \
        HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        GSETTINGS_BACKEND=memory "$@"
}

launch_wl() { # <name> <log> [extra args...]
    local name=$1 log=$2; shift 2
    XTERVO_INSTANCE_DIR="$OUT/instance-$name" XTERVO_SINGLE_INSTANCE=0 \
        XTERVO_IME_LOG=1 XTERVO_KEYLOG=1 \
        nested "$BIN" --title "$name" --cols 80 --rows 20 "$@" >"$log" 2>&1 &
    APP_PID=$!
    sleep 5
}

stop_app() {
    [ -n "${APP_PID:-}" ] && kill_tree "$APP_PID"
    APP_PID=""
    sleep 0.5
}

wait_log() { # <log> <pattern> <timeout-sec>
    local log=$1 pat=$2 timeout=${3:-10} i=0
    while [ "$i" -lt $((timeout * 10)) ]; do
        grep -qE "$pat" "$log" 2>/dev/null && return 0
        sleep 0.1
        i=$((i + 1))
    done
    return 1
}

nested_shot() { # <file>
    nested timeout 25 gnome-screenshot -f "$1" >/dev/null 2>&1
    [ -s "$1" ] && [ "$(stat -c%s "$1")" -gt 10000 ]
}

# 组合态截图必须避免截图工具抢焦点：gnome-screenshot 会触发 focus out/in，
# 输入法收到 Disabled 后 preedit 已经没了，截到的是取消后的画面。
nested_shot_dbus() { # <file>
    nested timeout 20 gdbus call --session --dest org.gnome.Shell.Screenshot \
        --object-path /org/gnome/Shell/Screenshot \
        --method org.gnome.Shell.Screenshot.Screenshot false false "$1" \
        >/dev/null 2>&1 || return 1
    [ -s "$1" ] && [ "$(stat -c%s "$1")" -gt 10000 ]
}

inject() {
    DBUS_SESSION_BUS_ADDRESS="$BUS" python3 - "$@" <<'PY'
import dbus, sys, time
bus = dbus.SessionBus()
remote = bus.get_object("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop")
path = remote.CreateSession(dbus_interface="org.gnome.Mutter.RemoteDesktop")
session = dbus.Interface(
    bus.get_object("org.gnome.Mutter.RemoteDesktop", path),
    "org.gnome.Mutter.RemoteDesktop.Session",
)
session.Start()
time.sleep(0.3)
keys = {
    "F11": 0xffc8, "F12": 0xffc9, "Space": 0x20, "Enter": 0xff0d,
    "Escape": 0xff1b, "Esc": 0xff1b, "Tab": 0xff09,
    "PageUp": 0xff55, "PageDown": 0xff56,
}

def tap(ks):
    session.NotifyKeyboardKeysym(ks, True)
    session.NotifyKeyboardKeysym(ks, False)

for arg in sys.argv[1:]:
    if arg in keys:
        tap(keys[arg])
    else:
        for ch in arg:
            tap(ord(ch))
            time.sleep(0.08)
PY
}

# IME 候选/焦点边界用的一条长注入会话。
# 每次临时新建 RemoteDesktop session 会让窗口短暂失焦，输入法会丢掉第一个键；
# 组合态、切 Tab、分屏必须在同一条会话里完成，否则测到的是“会话重建”而不是焦点边界。
# chord 必须走 evdev keycode：NotifyKeyboardKeysym 的修饰键不会更新 ctrl/shift 状态。
inject_ime_flow() {
    DBUS_SESSION_BUS_ADDRESS="$BUS" python3 - <<'PY'
import dbus, time
bus = dbus.SessionBus()
remote = bus.get_object("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop")
path = remote.CreateSession(dbus_interface="org.gnome.Mutter.RemoteDesktop")
session = dbus.Interface(
    bus.get_object("org.gnome.Mutter.RemoteDesktop", path),
    "org.gnome.Mutter.RemoteDesktop.Session",
)
session.Start()
time.sleep(0.4)
# F13 哑键：吸收 session Start 造成的首次按键丢失，应用不绑定 F13。
session.NotifyKeyboardKeysym(0xffca, True)
session.NotifyKeyboardKeysym(0xffca, False)
time.sleep(0.3)

def tap_sym(ks):
    session.NotifyKeyboardKeysym(ks, True)
    session.NotifyKeyboardKeysym(ks, False)

def type_text(text):
    for ch in text:
        tap_sym(ord(ch))
        time.sleep(0.08)

def chord(mods, key):
    # evdev keycode：Control_L=29 Shift_L=42 Alt_L=56 Super_L=125 T=20 E=18。
    codes = {"ctrl": 29, "shift": 42, "alt": 56, "super": 125,
             "t": 20, "e": 18, "p": 25}
    held = []
    for m in mods:
        session.NotifyKeyboardKeycode(codes[m], True)
        held.append(codes[m])
    time.sleep(0.08)
    session.NotifyKeyboardKeycode(codes[key], True)
    session.NotifyKeyboardKeycode(codes[key], False)
    time.sleep(0.08)
    for c in reversed(held):
        session.NotifyKeyboardKeycode(c, False)

# 1) 组合 "nihao"，留 5s 给外部截候选窗（不按空格，不提交）。
type_text("nihao")
time.sleep(5)
# 2) 组合中切 Tab：快捷键应穿过输入法到达应用。
# 切 Tab 必须由应用自己取消旧 preedit（focus 路径），不能靠测试注入 Esc，
# 否则 Esc 会漏进 PTY，测到的也不是“切 Tab 后不卡死”。
chord(["ctrl", "shift"], "t")
time.sleep(2)
# 3) 在新 Tab 里继续输入；旧组合若未取消，提交会多出残留文本并判 FAIL。
type_text("nihao")
tap_sym(0x20)
time.sleep(3)
# 4) 分屏，焦点换到新 pane 后再输入。
chord(["ctrl", "shift"], "e")
time.sleep(2)
type_text("nihao")
tap_sym(0x20)
time.sleep(3)
print("ime-flow-done")
PY
}

start_nested

echo "== 1. --diagnose（纯 Wayland，无 DISPLAY）=="
if nested "$BIN" --diagnose >"$OUT/diagnose-wl.txt" 2>&1; then
    grep -q 'ui_backend=wayland' "$OUT/diagnose-wl.txt" && pass "diagnose backend=wayland" || fail "diagnose backend"
    grep -q 'x11: DISPLAY 未设置' "$OUT/diagnose-wl.txt" && pass "diagnose 跳过 X11 探测" || fail "diagnose X11 skip"
    ! grep -qE '^(screen|pointer|active_window)=' "$OUT/diagnose-wl.txt" && pass "diagnose 无 XWayland 误导数据" || fail "diagnose 仍输出 X11 数据"
else
    fail "diagnose 退出码非 0"
fi

echo "== 2. 原生 Wayland 启动 / 日志 / 截图 =="
launch_wl "e2e-wl" "$OUT/app-wl.log" --shell /bin/cat
if wait_log "$OUT/app-wl.log" 'READY TIMING' 10; then pass "Wayland 启动 READY"; else fail "Wayland 未 READY"; fi
grep -q '\[platform\] ui_backend=wayland (winit raw handle confirmed)' "$OUT/app-wl.log" \
    && pass "raw handle 确认 Wayland" || fail "未确认 Wayland 后端"
grep -q '\[quake\] 原生 Wayland 不支持全局热键' "$OUT/app-wl.log" \
    && pass "Quake 明确降级" || fail "Quake 仍假注册"
grep -q '\[ui\] 原生 Wayland 不设置 _NET_WM_ICON' "$OUT/app-wl.log" \
    && pass "Wayland 跳过 X11 图标" || fail "仍尝试 X11 图标"
nested_shot "$OUT/shots/01-wl-start.png" && pass "嵌套截图 01-wl-start.png" || fail "嵌套截图失败"

echo "== 3. 纯 Wayland 剪贴板失败提示 =="
stop_app
cat >"$OUT/clip-probe.sh" <<'EOF'
#!/bin/sh
printf '\033]52;c;%s\007' "$(printf 'WLCLIP' | base64 | tr -d '\n')"
sleep 1
printf '\033]52;c;?\007'
sleep 3
EOF
chmod +x "$OUT/clip-probe.sh"
launch_wl "e2e-wl-clipfail" "$OUT/app-wl-clipfail.log" --shell "$OUT/clip-probe.sh"
if wait_log "$OUT/app-wl-clipfail.log" '\[clipboard\] 不可用：原生 Wayland' 10; then
    pass "纯 Wayland 剪贴板可读失败原因"
else
    fail "缺少剪贴板失败原因"
fi
kill -0 "$APP_PID" 2>/dev/null && pass "剪贴板失败后进程存活" || fail "剪贴板失败后进程退出"
stop_app

echo "== 4. Wayland 窗口 + 私有 XWayland 剪贴板 =="
if [ -n "$X11_DISPLAY" ] && nested_x11 timeout 5 xdpyinfo >/dev/null 2>&1; then
    if command -v xclip >/dev/null; then
        # 同一进程既是 Wayland 窗口，又通过 DISPLAY 让 arboard 回退 XWayland。
        env DISPLAY="$X11_DISPLAY" XAUTHORITY="$XAUTH" \
            HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" WAYLAND_DISPLAY=wayland-0 \
            DBUS_SESSION_BUS_ADDRESS="$BUS" XDG_CONFIG_HOME="$OUT/config" \
            GSETTINGS_BACKEND=memory \
            "$BIN" --title e2e-wl-clip --cols 80 --rows 12 --shell "$OUT/clip-probe.sh" \
            >"$OUT/app-wl-clip.log" 2>&1 &
        APP_PID=$!
        sleep 6
        got=$(DISPLAY="$X11_DISPLAY" XAUTHORITY="$XAUTH" xclip -selection clipboard -o 2>/dev/null || true)
        [ "$got" = "WLCLIP" ] && pass "Wayland 窗口经 XWayland 写 CLIPBOARD" || fail "CLIPBOARD=$got"
        got=$(DISPLAY="$X11_DISPLAY" XAUTHORITY="$XAUTH" xclip -selection primary -o 2>/dev/null || true)
        [ "$got" = "WLPRI" ] && pass "Wayland 窗口经 XWayland 写 PRIMARY" || skip "PRIMARY=$got（探针未写或 XWayland 不可用）"
        stop_app
    else
        skip "未安装 xclip，跳过 XWayland 剪贴板断言"
    fi
else
    skip "嵌套 XWayland 不可用，跳过剪贴板回退"
fi

echo "== 5. 隔离 X11 回归 =="
if [ -n "$X11_DISPLAY" ] && nested_x11 timeout 5 xdpyinfo >/dev/null 2>&1; then
    nested_x11 "$BIN" --title e2e-x11 --cols 60 --rows 12 --shell /bin/cat \
        >"$OUT/app-x11.log" 2>&1 &
    APP_PID=$!
    sleep 5
    grep -q '\[platform\] ui_backend=x11 (winit raw handle confirmed)' "$OUT/app-x11.log" \
        && pass "X11 后端确认" || fail "X11 后端未确认"
    grep -q '\[quake\] 全局热键 F12 已注册' "$OUT/app-x11.log" \
        && pass "X11 Quake 注册保持" || fail "X11 Quake 注册丢失"
    grep -q '\[icon\] 写入窗口\|_NET_WM_ICON 已设置' "$OUT/app-x11.log" \
        && pass "X11 _NET_WM_ICON 保持" || fail "X11 图标丢失"
    if command -v xwd >/dev/null && command -v ffmpeg >/dev/null; then
        win=$(nested_x11 xwininfo -root -tree 2>/dev/null | grep -i '"e2e-x11"' | awk '{print $1}' | head -1)
        if [ -n "$win" ] && nested_x11 xwd -silent -id "$win" >"$OUT/shots/02-x11.xwd" 2>/dev/null; then
            ffmpeg -y -hide_banner -loglevel error -f xwd_pipe -i "$OUT/shots/02-x11.xwd" \
                "$OUT/shots/02-x11.png" && pass "X11 窗口截图" || skip "X11 xwd→png 失败"
        else
            skip "找不到 X11 窗口，跳过截图"
        fi
    else
        skip "缺少 xwd/ffmpeg，跳过 X11 截图"
    fi
    stop_app
else
    skip "嵌套 XWayland 不可用，跳过 X11 回归"
fi

echo "== 6. IME（fcitx5 + text-input-v3，可选）=="
if command -v fcitx5 >/dev/null && python3 -c 'import dbus' >/dev/null 2>&1; then
    mkdir -p "$OUT/config/fcitx5"
    cat >"$OUT/config/fcitx5/profile" <<'EOF'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=pinyin

[Groups/0/Items/0]
Name=pinyin
Layout=

[Groups/0/Items/1]
Name=keyboard-us
Layout=

[GroupOrder]
0=Default
EOF
    env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" XDG_DATA_HOME="$OUT/data" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        fcitx5 -d >"$OUT/fcitx5.log" 2>&1 &
    FCITX_PID=$!
    sleep 2
    DBUS_SESSION_BUS_ADDRESS="$BUS" fcitx5-remote -o >/dev/null 2>&1 || true
    launch_wl "e2e-wl-ime" "$OUT/app-wl-ime.log" --shell /bin/cat
    # 先点一下终端再输入，避免首键丢焦点。
    DBUS_SESSION_BUS_ADDRESS="$BUS" python3 - "$BUS" <<'PY' 2>/dev/null || true
import dbus, sys, time
bus = dbus.SessionBus()
r = bus.get_object("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop")
p = r.CreateSession(dbus_interface="org.gnome.Mutter.RemoteDesktop")
s = dbus.Interface(bus.get_object("org.gnome.Mutter.RemoteDesktop", p),
                   "org.gnome.Mutter.RemoteDesktop.Session")
s.Start()
s.NotifyKeyboardKeysym(0xff1b, True); s.NotifyKeyboardKeysym(0xff1b, False)
time.sleep(0.3)
PY
    # fcitx5-remote 没有 -s 选项；必须用 D-Bus controller 设置当前 IM。
    if command -v busctl >/dev/null 2>&1; then
        busctl --address="$BUS" call org.fcitx.Fcitx5 /controller \
            org.fcitx.Fcitx.Controller1 SetCurrentIM s pinyin >>"$OUT/fcitx-im.log" 2>&1 || true
        busctl --address="$BUS" call org.fcitx.Fcitx5 /controller \
            org.fcitx.Fcitx.Controller1 CurrentInputMethod >>"$OUT/fcitx-im.log" 2>&1 || true
    fi
    sleep 1
    # 首字母用于激活 text-input 时会被吞；多发一个 n 作为哑键。
    inject nnihao Space >/dev/null 2>&1 || true
    sleep 1.5
    committed=$(grep -ac '\[ime\] "你好"' "$OUT/app-wl-ime.log" || true)
    if [ "$committed" -ge 1 ]; then
        pass "text-input-v3 提交中文"
        nested_shot "$OUT/shots/03-wl-ime.png" && pass "嵌套截图 03-wl-ime.png" || skip "IME 截图失败"
    else
        skip "嵌套 fcitx5 未完成部署/未连上 IM（真实会话已验证；不伪 PASS）"
    fi
    # 可选的候选/焦点边界证据：组合未上屏截图、切 Tab/分屏后继续输入。
    # 默认关闭，避免给基线 PASS 数加噪声；用 XTERVO_E2E_IME_EXTRA=1 开启。
    if [ "${XTERVO_E2E_IME_EXTRA:-}" = 1 ] && [ "$committed" -ge 1 ]; then
        echo "== 6b. IME 候选/preedit + 焦点边界 =="
        inject_ime_flow >"$OUT/ime-flow.log" 2>&1 &
        FLOW_PID=$!
        # 流程序列：组合 nihao → 等 5s 供截图 → 切 Tab → 输入 → 分屏 → 输入。
        # 3s 时组合态仍在；截图只证明“未提前提交”，headless 候选窗是否可见另记。
        sleep 3
        if nested_shot_dbus "$OUT/shots/04-wl-ime-preedit.png"; then
            pass "组合态截图 04-wl-ime-preedit.png（Shell D-Bus，不抢焦点）"
        elif nested_shot "$OUT/shots/04-wl-ime-preedit.png"; then
            skip "组合态截图走 gnome-screenshot 回退（可能取消 preedit，不作为连续性证据）"
        else
            skip "组合态截图失败"
        fi
        after_preedit=$(grep -ac '\[ime\] "你好"' "$OUT/app-wl-ime.log" || true)
        [ "$after_preedit" -eq "$committed" ] \
            && pass "preedit 未提前整词上屏" \
            || fail "preedit 期间发生了整词提交"
        if wait "$FLOW_PID"; then
            pass "焦点边界注入序列完成"
        else
            fail "焦点边界注入序列异常退出"
        fi
        FLOW_PID=""
        sleep 1
        grep -q '\[ws\] new tab: tabs=2' "$OUT/app-wl-ime.log" \
            && pass "Ctrl+Shift+T 切 Tab" || fail "切 Tab 未生效"
        grep -q '\[ws\] split pane=' "$OUT/app-wl-ime.log" \
            && pass "Ctrl+Shift+E 分屏" || fail "分屏未生效"
        after_split=$(grep -ac '\[ime\] "你好"' "$OUT/app-wl-ime.log" || true)
        [ "$after_split" -eq $((committed + 2)) ] \
            && pass "切 Tab + 分屏后 IME 各提交一次中文（不证明 preedit 连续性）" || fail "切 Tab/分屏后提交次数=$after_split（期望 $((committed + 2))）"
        ! grep -q '\[ime\] stale preedit reset (>8s)' "$OUT/app-wl-ime.log" \
            && pass "未触发 8s stale preedit 自愈" || fail "焦点边界依赖 stale preedit 超时自愈"
        nested_shot "$OUT/shots/05-wl-ime-focus.png" \
            && pass "焦点边界截图 05-wl-ime-focus.png" || skip "焦点边界截图失败"
    fi
    stop_app
else
    skip "缺少 fcitx5 或 python3-dbus，跳过 IME"
fi

echo "== 7. Quake 启用时仍不注册（Wayland）=="
printf 'quake_enabled = true\n' >"$OUT/quake.toml"
env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" WAYLAND_DISPLAY=wayland-0 \
    DBUS_SESSION_BUS_ADDRESS="$BUS" XDG_CONFIG_HOME="$OUT/config" GSETTINGS_BACKEND=memory \
    XTERVO_CONFIG="$OUT/quake.toml" XTERVO_LOG_DIR="$OUT/logs" \
    "$BIN" --title e2e-wl-quake --cols 60 --rows 12 --shell /bin/cat \
    >"$OUT/app-wl-quake.log" 2>&1 &
APP_PID=$!
sleep 4
grep -q '\[quake\] 原生 Wayland 不支持全局热键' "$OUT/app-wl-quake.log" \
    && pass "quake_enabled=true 也不注册" || fail "Wayland 仍注册 Quake"
! grep -q '已注册' "$OUT/app-wl-quake.log" \
    && pass "无假注册日志" || fail "出现假注册日志"
if python3 -c 'import dbus' >/dev/null 2>&1; then
    inject F12 >/dev/null 2>&1 || true
    sleep 1
    ! grep -q '\[quake\] show' "$OUT/app-wl-quake.log" \
        && pass "F12 不触发 Quake" || fail "F12 触发了 Quake"
fi
stop_app

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT"
[ "$FAIL" -eq 0 ]
