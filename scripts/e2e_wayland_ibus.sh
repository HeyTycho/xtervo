#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Wayland + GNOME 46 + ibus-libpinyin 的独立 IME 行。
#
# 与 e2e_wayland_phase1.sh 的 fcitx5 行分开：fcitx5 走自己的
# input-method-v1/text-input 前端，ibus 走 GNOME Shell 的 IBus 集成。
# 两条路径独立，不能用一个的 PASS 代替另一个。
#
# 隔离策略：
#   - 私有 dbus-run-session + 私有 XDG_CONFIG_HOME；
#   - 用 GSettings keyfile backend 写 input-sources，不碰真实 dconf；
#   - gnome-shell --headless --no-x11 的虚拟显示器；
#   - 只截图/注入，不创建宿主窗口。
#
# 已知限制：headless 下 ibus panel 被 gnome-shell 以 `--panel disable`
# 启动，候选/预编辑窗口不可见；本脚本只断言 text-input-v3 提交与字节，
# 不把“没有候选窗”伪造成 PASS。
#
# 用法：
#   ./scripts/e2e_wayland_ibus.sh
#   XTERVO_BIN=/tmp/xtervo XTERVO_E2E_OUT=/tmp/e2e-wl-ibus ./scripts/e2e_wayland_ibus.sh
#
# 依赖：gnome-shell(46+)、dbus-run-session、ibus、ibus-libpinyin、
#       python3-dbus、gnome-screenshot、busctl。
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD
BIN=${XTERVO_BIN:-target/debug/xtervo}
OUT=${XTERVO_E2E_OUT:-.logs/e2e-wl-ibus}
case "$OUT" in /*) ;; *) OUT="$ROOT/$OUT" ;; esac
VIRTUAL=${XTERVO_E2E_MONITOR:-1280x800}
[ -x "$BIN" ] || { echo "SKIP: 缺少可执行文件 $BIN"; exit 2; }
case "$BIN" in /*) ;; *) BIN="$ROOT/$BIN" ;; esac

PASS=0 FAIL=0 SKIP=0
pass() { PASS=$((PASS + 1)); echo "PASS: $*"; }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $*"; }
skip() { SKIP=$((SKIP + 1)); echo "SKIP: $*"; }

for c in gnome-shell dbus-run-session ibus ibus-daemon gnome-screenshot busctl; do
    command -v "$c" >/dev/null 2>&1 || { echo "SKIP: 缺少 $c"; exit 2; }
done
python3 -c 'import dbus' >/dev/null 2>&1 || { echo "SKIP: 缺少 python3-dbus"; exit 2; }

rm -rf "$OUT"
mkdir -p "$OUT"/{rt,home,config,cache,data,state,logs,shots,instance}
chmod 700 "$OUT/rt"

# keyfile backend 让 3 个进程共享输入源配置；memory backend 是进程私有的，
# gnome-shell 看不到我们写的 source，会退化回 xkb。
export GSETTINGS_BACKEND=keyfile
export XDG_CONFIG_HOME="$OUT/config"
gsettings set org.gnome.desktop.input-sources sources \
    "[('ibus', 'libpinyin'), ('xkb', 'us')]"
gsettings set org.gnome.desktop.input-sources mru-sources \
    "[('ibus', 'libpinyin'), ('xkb', 'us')]"
gsettings set org.gnome.desktop.input-sources current 0
gsettings set org.freedesktop.ibus.general preload-engines "['libpinyin']"
gsettings set org.freedesktop.ibus.general use-global-engine true
gsettings set org.freedesktop.ibus.general enable-by-default true
gsettings get org.gnome.desktop.input-sources sources >"$OUT/input-sources.txt"
gsettings get org.freedesktop.ibus.general preload-engines >"$OUT/preload-engines.txt"

NESTED_PID=""
APP_PID=""
cleanup() {
    if [ -n "${BUS:-}" ]; then
        DBUS_SESSION_BUS_ADDRESS="$BUS" timeout 5 ibus exit >/dev/null 2>&1 || true
    fi
    [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "${NESTED_PID:-}" ] && kill -- -"$NESTED_PID" 2>/dev/null \
        || kill "$NESTED_PID" 2>/dev/null || true
}
trap cleanup EXIT

echo "== 1. headless GNOME + ibus-daemon =="
setsid env HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
    XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
    GSETTINGS_BACKEND=keyfile NO_AT_BRIDGE=1 LIBGL_ALWAYS_SOFTWARE=1 \
    GALLIUM_DRIVER=llvmpipe \
    dbus-run-session -- bash -c \
    "echo \"\$DBUS_SESSION_BUS_ADDRESS\" > '$OUT/bus.env'; \
     ibus-daemon -dr -s >'$OUT/ibus.log' 2>&1; \
     exec gnome-shell --headless --wayland --no-x11 --virtual-monitor $VIRTUAL" \
    >"$OUT/gnome-shell.log" 2>&1 &
NESTED_PID=$!
for _ in $(seq 1 300); do
    [ -S "$OUT/rt/wayland-0" ] && [ -s "$OUT/bus.env" ] && break
    sleep 0.2
done
if [ ! -S "$OUT/rt/wayland-0" ] || [ ! -s "$OUT/bus.env" ]; then
    echo "FAIL: headless Mutter 启动失败，见 $OUT/gnome-shell.log" >&2
    tail -20 "$OUT/gnome-shell.log" >&2 || true
    exit 1
fi
BUS=$(cat "$OUT/bus.env")
export DBUS_SESSION_BUS_ADDRESS="$BUS"
sleep 1
pass "headless Mutter + 私有 session bus"

# 等 ibus 的 libpinyin engine 真正可查询；只看到进程不等于 engine 可用。
ENGINE=""
for _ in $(seq 1 150); do
    ENGINE=$(timeout 5 ibus engine 2>/dev/null | tr -d '\r' || true)
    [ "$ENGINE" = "libpinyin" ] && break
    sleep 0.2
done
if [ "$ENGINE" != "libpinyin" ]; then
    skip "ibus 当前 engine=${ENGINE:-none}，未进入 libpinyin（不伪 PASS）"
    echo "证据：$OUT（ibus.log / gnome-shell.log）"
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 2
fi
pass "ibus engine=libpinyin"
grep -q 'libpinyin' "$OUT/input-sources.txt" \
    && pass "input-sources 包含 ibus/libpinyin" || fail "input-sources 没写进 keyfile"
ibus list-engine 2>/dev/null | grep -q 'libpinyin' \
    && pass "ibus 能列出 libpinyin engine" || fail "ibus 未注册 libpinyin"

echo "== 2. Wayland 启动 =="
nested() {
    setsid env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" GSETTINGS_BACKEND=keyfile "$@"
}
XTERVO_INSTANCE_DIR="$OUT/instance" XTERVO_SINGLE_INSTANCE=0 \
    XTERVO_IME_LOG=1 XTERVO_KEYLOG=1 \
    nested "$BIN" --title e2e-wl-ibus --cols 80 --rows 20 --shell /bin/cat \
    >"$OUT/app.log" 2>&1 &
APP_PID=$!
for _ in $(seq 1 150); do
    grep -q 'READY TIMING' "$OUT/app.log" 2>/dev/null && break
    sleep 0.1
done
grep -q 'READY TIMING' "$OUT/app.log" \
    && pass "Wayland 启动 READY" || { fail "Wayland 未 READY"; tail -30 "$OUT/app.log"; exit 1; }
for _ in $(seq 1 100); do
    grep -q '\[platform\] ui_backend=wayland (winit raw handle confirmed)' "$OUT/app.log" && break
    sleep 0.1
done
grep -q '\[platform\] ui_backend=wayland (winit raw handle confirmed)' "$OUT/app.log" \
    && pass "winit raw handle 确认 Wayland" || fail "未确认 Wayland 后端"
sleep 3

echo "== 3. text-input-v3 提交 =="
nested python3 - <<'PY'
import dbus, time
bus = dbus.SessionBus()
r = bus.get_object("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop")
p = r.CreateSession(dbus_interface="org.gnome.Mutter.RemoteDesktop")
s = dbus.Interface(bus.get_object("org.gnome.Mutter.RemoteDesktop", p),
                   "org.gnome.Mutter.RemoteDesktop.Session")
s.Start()
time.sleep(0.4)
# 激活 text-input，并吸收 session Start 的首次按键丢失。
s.NotifyKeyboardKeysym(0xffca, True); s.NotifyKeyboardKeysym(0xffca, False)  # F13
time.sleep(0.2)
s.NotifyKeyboardKeysym(0xff1b, True); s.NotifyKeyboardKeysym(0xff1b, False)  # Esc
time.sleep(0.4)
for ch in "nihao":
    s.NotifyKeyboardKeysym(ord(ch), True)
    s.NotifyKeyboardKeysym(ord(ch), False)
    time.sleep(0.1)
s.NotifyKeyboardKeysym(0x20, True); s.NotifyKeyboardKeysym(0x20, False)  # space
time.sleep(2)
PY

commits=$(grep -ac '\[ime\] "你好"' "$OUT/app.log" || true)
[ "$commits" -eq 1 ] \
    && pass "ibus text-input-v3 恰好提交一次 你好" \
    || fail "提交次数=$commits（期望 1；>1 说明有残留 preedit）"
grep -q '\[send\] pane=1 flags=0 modify=0 bytes=\[228, 189, 160, 229, 165, 189\]' "$OUT/app.log" \
    && pass "PTY 收到 UTF-8 e4 bd a0 e5 a5 bd" || fail "PTY 字节不匹配"
grep -q '\[ime\] spot .* x11=false' "$OUT/app.log" \
    && pass "候选点 x11=false" || fail "候选点未标记 x11=false"
if grep -aE '\[send\].*bytes=\[110, 105, 104, 97, 111\]' "$OUT/app.log"; then
    fail "裸拼音 nihao 被写进 PTY"
else
    pass "裸拼音未写进 PTY"
fi

nested timeout 25 gnome-screenshot -f "$OUT/shots/ibus-ime.png" >/dev/null 2>&1 || true
[ -s "$OUT/shots/ibus-ime.png" ] \
    && pass "提交截图 ibus-ime.png" || skip "ibus 提交截图失败"

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT"
[ "$FAIL" -eq 0 ]
