#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Wayland + GNOME 46 + fcitx5 RIME (luna_pinyin) 的独立 IME 行。
#
# 与 e2e_wayland_phase1.sh 的 fcitx5 pinyin 行、e2e_wayland_ibus.sh 的 ibus
# 行分开：RIME 走 fcitx5-rime/librime 引擎，不能拿 pinyin/ibus 的 PASS 代替。
# 本脚本只验证 Wayland text-input-v3 提交与 PTY UTF-8 字节；X11 XIM RIME 是
# 另一条回归行（scripts/e2e_x11_ime.sh XTERVO_X11_IME=rime），不是本行的替代。
#
# 隔离策略：
#   - 私有 dbus-run-session + 私有 HOME/XDG_CONFIG_HOME/XDG_DATA_HOME；
#   - 私有 fcitx5 profile 只选 rime（+ keyboard-us），不读写真实 ~/.config/fcitx5；
#   - 私有 RIME 用户目录写 default.custom.yaml，固定 schema_list=luna_pinyin；
#   - 不安装/卸载系统包；fcitx5-rime 与 RIME 数据需预先存在于 guest；
#   - gnome-shell --headless --wayland --no-x11 虚拟显示器，只注入/截图。
#
# 不伪 PASS：缺少 fcitx5-rime/luna_pinyin 数据，或 RIME 未能成为当前输入法 /
# luna_pinyin 未部署完成时，脚本以 SKIP（exit 2）退出并保留原始日志。
#
# 用法：
#   ./scripts/e2e_wayland_rime.sh
#   XTERVO_BIN=/tmp/xtervo XTERVO_E2E_OUT=/tmp/e2e-wl-rime ./scripts/e2e_wayland_rime.sh
#
# 依赖：gnome-shell(46+)、dbus-run-session、fcitx5、fcitx5-rime、librime-data、
#       luna_pinyin schema 数据、python3-dbus、gnome-screenshot、busctl。
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD
BIN=${XTERVO_BIN:-target/debug/xtervo}
OUT=${XTERVO_E2E_OUT:-.logs/e2e-wl-rime}
case "$OUT" in /*) ;; *) OUT="$ROOT/$OUT" ;; esac
VIRTUAL=${XTERVO_E2E_MONITOR:-1280x800}
[ -x "$BIN" ] || { echo "SKIP: 缺少可执行文件 $BIN"; exit 2; }
case "$BIN" in /*) ;; *) BIN="$ROOT/$BIN" ;; esac

PASS=0 FAIL=0 SKIP=0
pass() { PASS=$((PASS + 1)); echo "PASS: $*"; }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $*"; }
skip() { SKIP=$((SKIP + 1)); echo "SKIP: $*"; }

for c in gnome-shell dbus-run-session fcitx5 fcitx5-remote gnome-screenshot busctl; do
    command -v "$c" >/dev/null 2>&1 || { echo "SKIP: 缺少 $c"; exit 2; }
done
python3 -c 'import dbus' >/dev/null 2>&1 || { echo "SKIP: 缺少 python3-dbus"; exit 2; }

# RIME 插件/数据缺失时直接 SKIP；不尝试用 pinyin 冒充 RIME。
if [ ! -f /usr/share/fcitx5/addon/rime.conf ] \
    || [ ! -f /usr/share/rime-data/luna_pinyin.schema.yaml ]; then
    echo "SKIP: 缺少 fcitx5-rime addon 或 /usr/share/rime-data/luna_pinyin.schema.yaml"
    exit 2
fi

rm -rf "$OUT"
mkdir -p "$OUT"/{rt,home,config/fcitx5,config/xtervo,cache,data/fcitx5/rime,state,logs,shots,instance}
chmod 700 "$OUT/rt"
export GSETTINGS_BACKEND=memory

cat >"$OUT/config/fcitx5/profile" <<'EOF'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=rime

[Groups/0/Items/0]
Name=rime
Layout=

[Groups/0/Items/1]
Name=keyboard-us
Layout=

[GroupOrder]
0=Default
EOF

# 固定 luna_pinyin，避免默认 schema_list 顺序/版本变化让候选 1 不是“你好”。
cat >"$OUT/data/fcitx5/rime/default.custom.yaml" <<'EOF'
patch:
  schema_list:
    - schema: luna_pinyin
EOF

NESTED_PID=""
APP_PID=""
FCITX_PID=""
cleanup() {
    [ -n "${APP_PID:-}" ] && kill_tree "$APP_PID"
    [ -n "${FCITX_PID:-}" ] && kill "$FCITX_PID" 2>/dev/null || true
    if [ -n "${NESTED_PID:-}" ]; then
        kill -- -"$NESTED_PID" 2>/dev/null || kill "$NESTED_PID" 2>/dev/null || true
    fi
}
trap cleanup EXIT

kill_tree() { # <pid>
    local pid=$1
    [ -n "$pid" ] || return 0
    kill -- -"$pid" 2>/dev/null || true
    if command -v pkill >/dev/null 2>&1; then
        pkill -TERM -P "$pid" 2>/dev/null || true
    fi
    kill "$pid" 2>/dev/null || true
}

nested() {
    setsid env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
        WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
        XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
        XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
        GSETTINGS_BACKEND=memory "$@"
}

echo "== 1. headless GNOME + fcitx5-rime =="
setsid env HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
    XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
    GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 LIBGL_ALWAYS_SOFTWARE=1 \
    GALLIUM_DRIVER=llvmpipe \
    dbus-run-session -- bash -c \
    "echo \"\$DBUS_SESSION_BUS_ADDRESS\" > '$OUT/bus.env'; \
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

# 前台启动 fcitx5，便于准确 kill；不写真实用户 fcitx5/RIME 配置。
env -u DISPLAY HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
    XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
    WAYLAND_DISPLAY=wayland-0 DBUS_SESSION_BUS_ADDRESS="$BUS" \
    GSETTINGS_BACKEND=memory \
    fcitx5 >"$OUT/fcitx5.log" 2>&1 &
FCITX_PID=$!
for _ in $(seq 1 150); do
    busctl --address="$BUS" status org.fcitx.Fcitx5 >/dev/null 2>&1 && break
    sleep 0.1
done
if ! busctl --address="$BUS" status org.fcitx.Fcitx5 >"$OUT/fcitx5-bus.txt" 2>&1; then
    fail "fcitx5 未注册到私有 session bus"
    tail -30 "$OUT/fcitx5.log" || true
    echo "证据：$OUT"
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 1
fi
pass "fcitx5 已注册私有 session bus"

# 等 fcitx5 完成 profile/addon 初始化；bus 名字一出现就查会和启动赛跑。
sleep 1
# 通过 D-Bus controller 选 rime（fcitx5-remote 没有 -s；busctl --user 会连错 bus）。
busctl --address="$BUS" call org.fcitx.Fcitx5 /controller \
    org.fcitx.Fcitx.Controller1 SetCurrentIM s rime >>"$OUT/fcitx-im.log" 2>&1 || true
RIME_LOADED=0
for _ in $(seq 1 150); do
    if grep -q 'Loaded addon rime' "$OUT/fcitx5.log" 2>/dev/null; then
        RIME_LOADED=1
        break
    fi
    busctl --address="$BUS" call org.fcitx.Fcitx5 /controller \
        org.fcitx.Fcitx.Controller1 SetCurrentIM s rime >>"$OUT/fcitx-im.log" 2>&1 || true
    sleep 0.1
done
if [ "$RIME_LOADED" -ne 1 ]; then
    echo "SKIP: fcitx5 未加载 rime addon（不伪 PASS）"
    tail -40 "$OUT/fcitx5.log" || true
    echo "证据：$OUT（fcitx5.log / fcitx-im.log）"
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 2
fi
pass "fcitx5 已加载 Rime addon"

SCHEMAS=$(busctl --address="$BUS" call org.fcitx.Fcitx5 /rime \
    org.fcitx.Fcitx.Rime1 ListAllSchemas 2>&1 || true)
printf '%s\n' "$SCHEMAS" >"$OUT/rime-schemas.txt"
if ! grep -q 'luna_pinyin' "$OUT/rime-schemas.txt"; then
    echo "SKIP: RIME schema 列表不含 luna_pinyin（${SCHEMAS:-empty}；不伪 PASS）"
    echo "证据：$OUT（rime-schemas.txt / fcitx5.log）"
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 2
fi
pass "RIME schema 列表含 luna_pinyin"

# 等 luna_pinyin 编译产物（系统预编译或用户目录）；不把“addon 已加载”直接当可用。
DEPLOYED=0
for _ in $(seq 1 300); do
    if { [ -s "$OUT/data/fcitx5/rime/build/luna_pinyin.prism.bin" ] \
        || [ -s /usr/share/rime-data/build/luna_pinyin.prism.bin ]; } \
        && { [ -s "$OUT/data/fcitx5/rime/build/luna_pinyin.table.bin" ] \
        || [ -s /usr/share/rime-data/build/luna_pinyin.table.bin ]; }; then
        DEPLOYED=1
        break
    fi
    sleep 0.2
done
if [ "$DEPLOYED" -ne 1 ]; then
    echo "SKIP: RIME luna_pinyin 数据未就绪（不伪 PASS）"
    find "$OUT/data/fcitx5/rime" -maxdepth 3 -type f 2>/dev/null | sort >"$OUT/rime-files.txt" || true
    tail -40 "$OUT/fcitx5.log" || true
    echo "证据：$OUT（rime-files.txt / fcitx5.log）"
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 2
fi
sleep 1
pass "RIME luna_pinyin 数据就绪"

echo "== 2. Wayland 启动 =="
XTERVO_INSTANCE_DIR="$OUT/instance" XTERVO_SINGLE_INSTANCE=0 \
    XTERVO_IME_LOG=1 XTERVO_KEYLOG=1 \
    XTERVO_CONFIG="$OUT/config/xtervo/config.toml" XTERVO_LOG_DIR="$OUT/logs" \
    nested "$BIN" --title e2e-wl-rime --cols 80 --rows 20 --shell /bin/cat \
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

echo "== 3. text-input-v3 提交（RIME luna_pinyin）=="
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
    time.sleep(0.12)
time.sleep(0.8)
s.NotifyKeyboardKeysym(0x20, True); s.NotifyKeyboardKeysym(0x20, False)  # space
time.sleep(2)
PY

# 落盘 RIME/激活证据，便于独立复核“跑的是 RIME 而不是 pinyin”。
{
    printf 'CurrentInputMethod: '
    busctl --address="$BUS" call org.fcitx.Fcitx5 /controller \
        org.fcitx.Fcitx.Controller1 CurrentInputMethod 2>&1 || true
    printf 'fcitx5-remote -n: '
    env HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" DBUS_SESSION_BUS_ADDRESS="$BUS" \
        fcitx5-remote -n 2>&1 || true
    echo
    printf 'Rime1.GetCurrentSchema: '
    busctl --address="$BUS" call org.fcitx.Fcitx5 /rime \
        org.fcitx.Fcitx.Rime1 GetCurrentSchema 2>&1 || true
    printf 'Rime1.IsAsciiMode: '
    busctl --address="$BUS" call org.fcitx.Fcitx5 /rime \
        org.fcitx.Fcitx.Rime1 IsAsciiMode 2>&1 || true
} >"$OUT/ime-state.txt" 2>&1 || true
find "$OUT/data/fcitx5/rime" -maxdepth 3 -type f 2>/dev/null | sort >"$OUT/rime-files.txt" || true
if [ -f "$OUT/data/fcitx5/rime/rime.log" ]; then
    tail -80 "$OUT/data/fcitx5/rime/rime.log" >"$OUT/rime-log-tail.txt" || true
fi
grep -q '"rime"' "$OUT/ime-state.txt" \
    && pass "提交后当前输入法仍为 rime" || fail "提交后输入法漂移"
grep -q '"luna_pinyin"' "$OUT/ime-state.txt" \
    && pass "RIME 当前 schema=luna_pinyin" || fail "RIME 当前 schema 不是 luna_pinyin"

commits=$(grep -ac '\[ime\] "你好"' "$OUT/app.log" || true)
[ "$commits" -eq 1 ] \
    && pass "RIME text-input-v3 恰好提交一次 你好" \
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

nested timeout 25 gnome-screenshot -f "$OUT/shots/rime-ime.png" >/dev/null 2>&1 || true
[ -s "$OUT/shots/rime-ime.png" ] \
    && pass "提交截图 rime-ime.png" || skip "RIME 提交截图失败"

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT"
[ "$FAIL" -eq 0 ]
