#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Debian 12 headless sway (1.7 / wlroots 0.15.1) + fcitx5 pinyin (Wayland)
# 的独立 IME 行。验证文本经 sway 的 zwp_text_input_manager_v3 +
# zwp_input_method_manager_v2 进入 fcitx5，并以 text-input-v3 commit 回应用。
#
# 隔离策略：
#   - 私有 dbus-run-session、私有 HOME/XDG_RUNTIME_DIR/XDG_CONFIG_HOME/
#     XDG_CACHE_HOME/XDG_DATA_HOME/XDG_STATE_HOME；
#   - 私有 fcitx5 profile 只选 pinyin（+ keyboard-us），不读写 guest 真实
#     ~/.config/fcitx5 或 ~/.local/share/fcitx5；
#   - sway 配置 xwayland disable，全程不依赖 X11/XWayland/XIM；
#   - 注入使用 wtype 的 zwp_virtual_keyboard_manager_v1（向合成的 seat0 键盘
#     注入事件，再经 sway 的 input-method 路径到 fcitx5）。不把 wtype 直接
#     当“提交成功”证据：脚本同时断言 fcitx5 的 input-method 键盘抓取与
#     commit_string("你好")、sway 的 text-input committed update、应用的
#     winit Wayland IME 日志与 PTY UTF-8 字节。若纯 wtype 绕过 IME、应用只
#     收到裸键，则判 SKIP（exit 2）而不是 PASS。
#   - 注：本 guest 内核无 CONFIG_INPUT_UINPUT 且无 /dev/uinput，ydotool 无法
#     工作，且 headless sway 只有 headless 后端；因此本 harness 不声称
#     覆盖 evdev/uinput/物理键盘。证据目录中的 environment.txt/injection
#     说明此限制。焦点边界（失焦/回焦）在本 guest 的 sway 1.7/wlroots
#     0.15.1 上完成一次 IME 提交后会触发 libwlroots.so.10 segfault，另见
#     docs/IME_MATRIX.md 第 16 行，不在本脚本默认流程内（避免弄崩合成器）。
#
# 不伪 PASS：缺少 sway/wlroots/fcitx5/fcitx5-waylandim/wtype、合成器未广播
# text-input-v3 或 input-method-v2、pinyin 未激活时，以 SKIP（exit 2）退出并
# 保留日志；注入路径绕过 IME 时同样 SKIP。
#
# 用法：
#   ./scripts/e2e_wayland_sway.sh
#   XTERVO_BIN=/tmp/xtervo-sway XTERVO_E2E_OUT=/tmp/e2e-wl-sway \
#     ./scripts/e2e_wayland_sway.sh
#   # 额外抓应用/输入法的 Wayland 协议调试日志（体积较大，用于签收证据）：
#   XTERVO_E2E_WAYLAND_DEBUG=1 XTERVO_BIN=/tmp/xtervo-sway \
#     XTERVO_E2E_OUT=/tmp/e2e-wl-sway-debug ./scripts/e2e_wayland_sway.sh
#
# 依赖：sway(1.7+)、wayland-utils(wayland-info)、fcitx5 + fcitx5-pinyin
#       (waylandim addon)、busctl、wtype、grim。
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD
BIN=${XTERVO_BIN:-target/debug/xtervo}
OUT=${XTERVO_E2E_OUT:-.logs/e2e-wl-sway}
case "$OUT" in /*) ;; *) OUT="$ROOT/$OUT" ;; esac
VIRTUAL=${XTERVO_E2E_MONITOR:-1280x800}
WAYLAND_DEBUG_EXTRA=${XTERVO_E2E_WAYLAND_DEBUG:-0}
[ -x "$BIN" ] || { echo "SKIP: 缺少可执行文件 $BIN"; exit 2; }
case "$BIN" in /*) ;; *) BIN="$ROOT/$BIN" ;; esac

PASS=0 FAIL=0 SKIP=0
pass() { PASS=$((PASS + 1)); echo "PASS: $*"; }
fail() { FAIL=$((FAIL + 1)); echo "FAIL: $*"; }
skip() { SKIP=$((SKIP + 1)); echo "SKIP: $*"; }

for c in sway swaymsg wayland-info fcitx5 fcitx5-remote busctl wtype grim; do
    command -v "$c" >/dev/null 2>&1 || { echo "SKIP: 缺少 $c"; exit 2; }
done
# fcitx5 必须有 Wayland input-method 前端和中文 pinyin 引擎。
for f in /usr/share/fcitx5/addon/waylandim.conf /usr/share/fcitx5/addon/pinyin.conf; do
    [ -f "$f" ] || { echo "SKIP: 缺少 $f；不把 XIM/XWayland 当成 Wayland IME"; exit 2; }
done

rm -rf "$OUT"
mkdir -p "$OUT"/{rt,home,config/fcitx5,config/xtervo,cache,data,state,logs,shots,instance}
chmod 700 "$OUT/rt"

cat >"$OUT/sway.conf" <<EOF
xwayland disable
output HEADLESS-1 resolution $VIRTUAL
focus_follows_mouse no
EOF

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

SWAY_PID=""
APP_PID=""
FCITX_PID=""
cleanup() {
    set +e
    for p in "$APP_PID" "$FCITX_PID"; do
        [ -n "$p" ] || continue
        pkill -TERM -P "$p" 2>/dev/null
        kill "$p" 2>/dev/null
    done
    if [ -n "$SWAY_PID" ]; then
        kill -- -"$SWAY_PID" 2>/dev/null || kill "$SWAY_PID" 2>/dev/null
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

wayland_socket() {
    local f
    for f in "$OUT"/rt/wayland-*; do
        [ -S "$f" ] && { printf '%s\n' "$f"; return 0; }
    done
    return 1
}

wait_count_gt() { # <log> <fixed-pattern> <base-count>
    local log=$1 pat=$2 base=$3 i=0 cur
    while [ "$i" -lt 100 ]; do
        cur=$(grep -acF -- "$pat" "$log" 2>/dev/null || true)
        [ "${cur:-0}" -gt "$base" ] && return 0
        sleep 0.1
        i=$((i + 1))
    done
    return 1
}

echo "== 1. 环境与协议侦察 =="
{
    echo "date: $(date -Is)"
    echo "guest: $(. /etc/os-release 2>/dev/null; echo "${PRETTY_NAME:-unknown}") kernel=$(uname -r)"
    echo "sway: $(sway --version 2>&1 | head -1)"
    echo "wlroots-pkg: $(dpkg-query -W -f='${Version}' libwlroots10 2>/dev/null || true)"
    echo "fcitx5: $(fcitx5 --version 2>&1 | head -1)"
    echo "wayland-utils: $(dpkg-query -W -f='${Version}' wayland-utils 2>/dev/null || true)"
    echo "wtype: $(dpkg-query -W -f='${Version}' wtype 2>/dev/null || true)"
    echo "grim: $(dpkg-query -W -f='${Version}' grim 2>/dev/null || true)"
    echo "binary-version: $("$BIN" --version 2>&1 | tr '\n' ' ')"
    echo "binary-sha256: $(sha256sum "$BIN" | awk '{print $1}')"
    echo "/dev/uinput: $([ -e /dev/uinput ] && echo present || echo missing)"
    if [ -r "/boot/config-$(uname -r)" ]; then
        echo "CONFIG_INPUT_UINPUT: $(grep -E '^CONFIG_INPUT_UINPUT=' "/boot/config-$(uname -r)" || echo 'not set/absent')"
    fi
} >"$OUT/environment.txt" 2>&1 || true

setsid env -u DISPLAY -u WAYLAND_DISPLAY -u WAYLAND_SOCKET \
    HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" \
    XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" \
    GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 \
    WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
    WLR_HEADLESS_OUTPUTS=1 WLR_NO_HARDWARE_CURSORS=1 \
    dbus-run-session -- bash -c \
    "echo \"\$DBUS_SESSION_BUS_ADDRESS\" > '$OUT/bus.env'; \
     exec sway -c '$OUT/sway.conf' -d" \
    >"$OUT/sway.log" 2>&1 &
SWAY_PID=$!

WL_SOCK=""
for _ in $(seq 1 150); do
    WL_SOCK=$(wayland_socket 2>/dev/null || true)
    [ -n "$WL_SOCK" ] && [ -s "$OUT/bus.env" ] && break
    sleep 0.1
done
if [ -z "$WL_SOCK" ] || [ ! -s "$OUT/bus.env" ]; then
    echo "FAIL: headless sway 启动失败，见 $OUT/sway.log" >&2
    tail -30 "$OUT/sway.log" >&2 || true
    exit 1
fi

export XDG_RUNTIME_DIR="$OUT/rt"
export WAYLAND_DISPLAY="$(basename "$WL_SOCK")"
export DBUS_SESSION_BUS_ADDRESS="$(cat "$OUT/bus.env")"
export HOME="$OUT/home"
export XDG_CONFIG_HOME="$OUT/config"
export XDG_CACHE_HOME="$OUT/cache"
export XDG_DATA_HOME="$OUT/data"
export XDG_STATE_HOME="$OUT/state"
export GSETTINGS_BACKEND=memory
SWAYSOCK=""
for _ in $(seq 1 50); do
    SWAYSOCK=$(ls "$OUT"/rt/sway-ipc.*.sock 2>/dev/null | head -1 || true)
    [ -n "$SWAYSOCK" ] && break
    sleep 0.1
done
[ -n "$SWAYSOCK" ] && export SWAYSOCK
pass "headless sway 启动（display=$WAYLAND_DISPLAY，wlroots=$(dpkg-query -W -f='${Version}' libwlroots10 2>/dev/null || echo unknown)）"

if ! wayland-info >"$OUT/wayland-info.txt" 2>"$OUT/wayland-info.err"; then
    fail "wayland-info 无法连接 sway Wayland display"
    cat "$OUT/wayland-info.err" >&2 || true
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    echo "证据：$OUT"
    exit 1
fi
for iface in zwp_text_input_manager_v3 zwp_input_method_manager_v2 zwp_virtual_keyboard_manager_v1; do
    if grep -aqF "interface: '$iface'" "$OUT/wayland-info.txt"; then
        pass "wayland-info 广播 $iface"
    else
        echo "SKIP: sway 未广播 $iface（不把 XIM/XWayland/裸键注入当成 Wayland IME）"
        echo "证据：$OUT/wayland-info.txt"
        echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
        exit 2
    fi
done

echo "== 2. fcitx5 pinyin（私有 profile）=="
# fcitx5 的 WAYLAND_DEBUG 体积小（只含 input-method/preedit 协议），始终保留
# 作为“按键确实经过 sway input-method-v2 -> fcitx5 -> commit_string”的直接证据。
env -u DISPLAY WAYLAND_DEBUG=1 \
    fcitx5 --verbose 'default=4,key_trace=5' >"$OUT/fcitx5.log" 2>&1 &
FCITX_PID=$!
for _ in $(seq 1 150); do
    busctl --address="$DBUS_SESSION_BUS_ADDRESS" status org.fcitx.Fcitx5 >/dev/null 2>&1 && break
    sleep 0.1
done
if ! busctl --address="$DBUS_SESSION_BUS_ADDRESS" status org.fcitx.Fcitx5 >"$OUT/fcitx5-bus.txt" 2>&1; then
    fail "fcitx5 未注册到私有 session bus"
    tail -30 "$OUT/fcitx5.log" >&2 || true
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    echo "证据：$OUT"
    exit 1
fi
pass "fcitx5 已注册私有 session bus"

ADDONS_OK=0
for _ in $(seq 1 200); do
    if grep -aq 'Loaded addon waylandim' "$OUT/fcitx5.log" \
        && grep -aq 'Loaded addon pinyin' "$OUT/fcitx5.log"; then
        ADDONS_OK=1
        break
    fi
    sleep 0.1
done
if [ "$ADDONS_OK" -ne 1 ]; then
    echo "SKIP: fcitx5 未加载 waylandim/pinyin addon（不伪 PASS）"
    tail -40 "$OUT/fcitx5.log" || true
    echo "证据：$OUT/fcitx5.log"
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 2
fi
pass "fcitx5 已加载 waylandim + pinyin addon"

# fcitx5 5.0 在尚无 input context 时 fcitx5-remote -n 为空；这里只断言私有
# profile 已写 DefaultIM=pinyin，等应用连接后再复核运行时当前输入法。
if grep -qx 'DefaultIM=pinyin' "$OUT/config/fcitx5/profile"; then
    pass "私有 fcitx5 profile DefaultIM=pinyin"
else
    fail "私有 fcitx5 profile 未设置 DefaultIM=pinyin"
fi

echo "== 3. sway 上启动 xtervo + 注入 nihao + 空格 =="
APP_WL_DEBUG=()
if [ "$WAYLAND_DEBUG_EXTRA" = 1 ]; then
    APP_WL_DEBUG=(WAYLAND_DEBUG=1)
fi
env -u DISPLAY "${APP_WL_DEBUG[@]}" SLINT_BACKEND=winit-software \
    XTERVO_INSTANCE_DIR="$OUT/instance" XTERVO_SINGLE_INSTANCE=0 \
    XTERVO_IME_LOG=1 XTERVO_KEYLOG=1 \
    XTERVO_CONFIG="$OUT/config/xtervo/config.toml" XTERVO_LOG_DIR="$OUT/logs" \
    "$BIN" --title e2e-wl-sway --cols 80 --rows 20 --shell /bin/cat \
    >"$OUT/app.log" 2>&1 &
APP_PID=$!
for _ in $(seq 1 150); do
    grep -aq 'READY TIMING' "$OUT/app.log" 2>/dev/null && break
    sleep 0.1
done
if ! grep -aq 'READY TIMING' "$OUT/app.log"; then
    fail "xtervo 在 sway 上未 READY"
    tail -30 "$OUT/app.log" >&2 || true
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    echo "证据：$OUT"
    exit 1
fi
pass "xtervo 在 sway Wayland 上 READY"

for _ in $(seq 1 100); do
    grep -aq '\[platform\] ui_backend=wayland (winit raw handle confirmed)' "$OUT/app.log" && break
    sleep 0.1
done
grep -aq '\[platform\] ui_backend=wayland (winit raw handle confirmed)' "$OUT/app.log" \
    && pass "winit raw handle 确认 Wayland" || fail "未确认 Wayland 后端"
grep -aq 'actual_renderer=winit-software' "$OUT/app.log" \
    && pass "渲染路径 actual_renderer=winit-software" || fail "渲染路径不是 winit-software"
grep -aq '\[ime\] spot .* x11=false' "$OUT/app.log" \
    && pass "候选点 x11=false" || fail "候选点未标记 x11=false"

swaymsg -t get_tree >"$OUT/sway-tree-initial.txt" 2>&1 || true
grep -aq '"app_id": "xtervo"' "$OUT/sway-tree-initial.txt" \
    && pass "sway IPC 识别 app_id=xtervo 窗口" || fail "sway 树中找不到 xtervo"
for _ in $(seq 1 100); do
    grep -aqF '[focus] window-1 focused=true' "$OUT/app.log" && break
    sleep 0.1
done
grep -aqF '[focus] window-1 focused=true' "$OUT/app.log" \
    && pass "xtervo 获得 sway 焦点" || fail "xtervo 未获得焦点"
sleep 1

IM_NAME=""
for _ in $(seq 1 50); do
    IM_NAME=$(fcitx5-remote -n 2>/dev/null || true)
    [ "$IM_NAME" = "pinyin" ] && break
    busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
        org.fcitx.Fcitx.Controller1 SetCurrentIM s pinyin >>"$OUT/fcitx-im.log" 2>&1 || true
    sleep 0.1
done
IM_STATE=$(fcitx5-remote 2>/dev/null || true)
{
    echo "fcitx5-remote -n: $IM_NAME"
    echo "fcitx5-remote: $IM_STATE"
    printf 'Controller1.CurrentInputMethod: '
    busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
        org.fcitx.Fcitx.Controller1 CurrentInputMethod 2>&1 || true
    echo "profile DefaultIM: $(grep -E '^DefaultIM=' "$OUT/config/fcitx5/profile" || true)"
} >"$OUT/ime-state.txt"
if [ "$IM_NAME" != "pinyin" ]; then
    echo "SKIP: 应用连接后当前输入法不是 pinyin（实际：${IM_NAME:-empty}；不伪 PASS）"
    cat "$OUT/ime-state.txt" || true
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 2
fi
pass "应用连接后当前输入法=pinyin（fcitx5-remote state=${IM_STATE:-?}）"
sleep 1

# wtype 的虚拟键盘加入/移除 seat0 时，sway 会短暂重绑 text-input 焦点；
# 首个键作为哑键被吃掉，所以前导多一个 n（与 GNOME 行的 nnihao 相同思路），
# 一次 wtype 调用发完整串 + 空格，避免多次建/拆虚拟键盘打断组合态。
wtype -d 120 "nnihao " >"$OUT/wtype.log" 2>&1 || fail "wtype 注入失败"
sleep 2

commits=$(grep -acF '[ime] "你好"' "$OUT/app.log" || true)
if [ "${commits:-0}" -eq 1 ]; then
    pass "text-input-v3 恰好提交一次 你好"
else
    fail "提交次数=${commits:-0}（期望 1；检查是否被裸键绕过或残留 preedit）"
fi
bytes_line='[send] pane=1 flags=0 modify=0 bytes=[228, 189, 160, 229, 165, 189]'
send_count=$(grep -acF '[send]' "$OUT/app.log" || true)
if grep -aqF "$bytes_line" "$OUT/app.log"; then
    pass "PTY 收到 UTF-8 e4 bd a0 e5 a5 bd"
else
    fail "PTY 字节不匹配"
fi
if [ "${send_count:-0}" -eq 1 ]; then
    pass "仅一次 PTY 提交，裸拼音/哑键未写进 PTY"
else
    fail "[send] 次数=${send_count:-0}（期望 1；可能裸键/哑键写入 PTY）"
fi
if grep -aqE '\[send\].*bytes=\[(110|105), ' "$OUT/app.log"; then
    fail "检测到裸 ASCII 键写入 PTY"
else
    pass "裸拼音未写进 PTY"
fi

# 证明 wtype 不是绕过 IME：fcitx5 经 compositor 的 input-method-v2 键盘抓取
# 收到按键，并通过 input-method-v2 commit_string("你好") 提交。
if grep -aqE 'zwp_input_method_keyboard_grab_v2@[0-9]+\.key\(' "$OUT/fcitx5.log"; then
    pass "fcitx5 经 input-method-v2 键盘抓取收到按键"
else
    fail "fcitx5 日志缺少 input-method-v2 keyboard grab 按键事件"
fi
fcitx_commits=$(grep -acE 'zwp_input_method_v2@[0-9]+\.commit_string\("你好"\)' "$OUT/fcitx5.log" || true)
if [ "${fcitx_commits:-0}" -eq 1 ]; then
    pass "fcitx5 input-method-v2 commit_string(\"你好\") 恰好一次"
else
    fail "fcitx5 commit_string(\"你好\") 次数=${fcitx_commits:-0}（期望 1）"
fi
grep -aq 'Loaded addon waylandim' "$OUT/fcitx5.log" \
    && pass "fcitx5 Wayland input-method 前端已加载" || fail "fcitx5 waylandim 未加载"
grep -aq 'Text input committed update' "$OUT/sway.log" \
    && pass "sway text_input.c 记录 committed update" || fail "sway 日志无 text-input 提交"
if grep -aqE 'KeyEvent: Key\(n states=0\)' "$OUT/fcitx5.log" \
    && grep -aqE 'KeyEvent: Key\(space states=0\)' "$OUT/fcitx5.log"; then
    pass "fcitx5 key_trace 收到 n/i/h/a/o/space（IME 真实处理按键）"
else
    fail "fcitx5 key_trace 未收到按键序列"
fi

# 若 wtype 唯一效果只是把裸键送进应用且 fcitx5 从未收到按键，则按约定 SKIP。
if [ "${commits:-0}" -eq 0 ] \
    && ! grep -aqE 'zwp_input_method_keyboard_grab_v2@[0-9]+\.key\(|KeyEvent: Key\(' "$OUT/fcitx5.log"; then
    echo "SKIP: wtype 虚拟键盘绕过 IME（fcitx5 未收到 input-method 按键）；不伪 PASS"
    echo "证据：$OUT（app.log / fcitx5.log / sway.log）"
    echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
    exit 2
fi

grim "$OUT/shots/sway-fcitx5-commit.png" >/dev/null 2>&1 || true
if [ -s "$OUT/shots/sway-fcitx5-commit.png" ] \
    && [ "$(stat -c%s "$OUT/shots/sway-fcitx5-commit.png")" -gt 10000 ]; then
    pass "提交截图 sway-fcitx5-commit.png"
else
    fail "提交截图失败"
fi

echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT"
[ "$FAIL" -eq 0 ]
