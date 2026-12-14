#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# X11 + fcitx5（XIM）IME 回归。
#
# 边界：X11 走 winit 的 XIM，不是 Wayland text-input-v3；它只能作为 X11
# 回归行，不能替代 TERM-016 的 Wayland 验收（见 AGENTS.md / 事故复盘）。
#
# 无 DRM 的 headless 机器上必须显式 `SLINT_BACKEND=winit-software`：
# 请求 WGPU/Skia 但没有 /dev/dri 时，窗口可能根本创建不出来，测到的是
# 渲染后端失败而不是 IME。脚本会断言 requested/actual renderer 都是
# winit-software，并用 xwininfo 证明窗口已 map。
#
# 用法：
#   ./scripts/e2e_x11_ime.sh
#   XTERVO_BIN=/path/to/xtervo XTERVO_E2E_OUT=/tmp/e2e-x11 ./scripts/e2e_x11_ime.sh
#   XTERVO_X11_DISPLAY=97 ./scripts/e2e_x11_ime.sh
#   XTERVO_X11_IME=rime ./scripts/e2e_x11_ime.sh   # fcitx5-rime/luna_pinyin 行
#
# 默认输入法 pinyin（fcitx5-chinese-addons）；XTERVO_X11_IME=rime 需要
# fcitx5-rime 与 luna_pinyin 数据。两条共享同一私有配置目录隔离方式，
# 不读写真实 ~/.config/fcitx5；RIME 模式下私有 XDG_DATA_HOME 写
# default.custom.yaml 固定 schema_list=luna_pinyin。
#
# 依赖：Xvfb、xdotool、xwininfo、xdpyinfo、scrot、dbus-run-session、busctl、
#       fcitx5 + fcitx5-chinese-addons（pinyin）或 fcitx5-rime + librime-data（rime）。
set -u

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${XTERVO_BIN:-$ROOT/target/release/xtervo}"
OUT="${XTERVO_E2E_OUT:-$ROOT/.logs/e2e-x11-ime}"
IME="${XTERVO_X11_IME:-pinyin}"
case "$IME" in pinyin|rime) ;; *)
    echo "FAIL: XTERVO_X11_IME 只支持 pinyin|rime（当前：$IME）"
    exit 2
    ;;
esac
case "$OUT" in /*) ;; *) OUT="$ROOT/$OUT" ;; esac
case "$BIN" in /*) ;; *) BIN="$ROOT/$BIN" ;; esac

# 独立 dbus session：不碰真实用户的 fcitx/剪贴板。
# SSH 登录环境通常已有 XDG/DBUS（systemd --user），不能只看变量是否为空；
# 用显式标记强制重新进入 dbus-run-session。
if [ "${XTERVO_X11_DBUS_ISOLATED:-}" != 1 ] && command -v dbus-run-session >/dev/null 2>&1; then
    export XTERVO_X11_DBUS_ISOLATED=1
    exec dbus-run-session -- "$0" "$@"
fi

FAILED=0
pass() { echo "PASS: $*"; }
fail() { FAILED=$((FAILED + 1)); echo "FAIL: $*"; }

[ -x "$BIN" ] || { echo "FAIL: 缺少可执行文件 $BIN"; exit 1; }
for c in Xvfb xdotool xwininfo xdpyinfo scrot fcitx5 fcitx5-remote busctl dbus-run-session; do
    command -v "$c" >/dev/null 2>&1 || { echo "SKIP: 缺少 $c"; exit 2; }
done
if [ "$IME" = rime ]; then
    if [ ! -f /usr/share/fcitx5/addon/rime.conf ] \
        || [ ! -f /usr/share/rime-data/luna_pinyin.schema.yaml ]; then
        echo "SKIP: 缺少 fcitx5-rime addon 或 /usr/share/rime-data/luna_pinyin.schema.yaml"
        exit 2
    fi
fi

# 选一个空闲 display；显式 XTERVO_X11_DISPLAY 优先。
pick_display() {
    local n
    for n in "${XTERVO_X11_DISPLAY:-}" $(seq 99 -1 90); do
        [ -n "$n" ] || continue
        [ -e "/tmp/.X11-unix/X$n" ] && continue
        [ -e "/tmp/.X$n-lock" ] && continue
        echo "$n"
        return 0
    done
    return 1
}
DISPLAY_NUM=$(pick_display) || { echo "SKIP: 找不到空闲 X display"; exit 2; }
export DISPLAY=":$DISPLAY_NUM"
export XMODIFIERS=@im=fcitx GTK_IM_MODULE=fcitx QT_IM_MODULE=fcitx
# 关键：headless 无 DRM，禁止隐式请求 WGPU/Skia。
export SLINT_BACKEND=winit-software

rm -rf "$OUT"
mkdir -p "$OUT"/{home,config/fcitx5,cache,data,logs,shots,rt,instance,data/fcitx5/rime}
chmod 700 "$OUT/rt"
export HOME="$OUT/home" XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_RUNTIME_DIR="$OUT/rt"

APP=""
FCITX=""
XVFB=""
cleanup() {
    [ -n "$APP" ] && kill "$APP" 2>/dev/null || true
    [ -n "$FCITX" ] && kill "$FCITX" 2>/dev/null || true
    if [ -n "$XVFB" ]; then
        kill "$XVFB" 2>/dev/null || true
    fi
}
trap cleanup EXIT

echo "== 1. Xvfb + fcitx5 =="
Xvfb ":$DISPLAY_NUM" -screen 0 1280x800x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVFB=$!
for _ in $(seq 1 100); do
    DISPLAY=":$DISPLAY_NUM" xdpyinfo >/dev/null 2>&1 && break
    sleep 0.1
done
DISPLAY=":$DISPLAY_NUM" xdpyinfo >"$OUT/xdpyinfo.txt" 2>&1 \
    || { echo "FAIL: Xvfb 未就绪"; exit 1; }
pass "Xvfb :$DISPLAY_NUM 就绪"

if [ "$IME" = rime ]; then
    cat >"$OUT/data/fcitx5/rime/default.custom.yaml" <<'EOF'
patch:
  schema_list:
    - schema: luna_pinyin
EOF
fi
cat >"$OUT/config/fcitx5/profile" <<EOF
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=$IME

[Groups/0/Items/0]
Name=$IME
Layout=

[Groups/0/Items/1]
Name=keyboard-us
Layout=

[GroupOrder]
0=Default
EOF
fcitx5 >"$OUT/fcitx5.log" 2>&1 &
FCITX=$!
# 先等我们的 fcitx5 真正拿到 session bus 名字，再碰 fcitx5-remote：
# 提前调用会触发 D-Bus activation，起第二个 fcitx 并抢走名字/输入法状态。
for _ in $(seq 1 150); do
    busctl --address="$DBUS_SESSION_BUS_ADDRESS" status org.fcitx.Fcitx5 >/dev/null 2>&1 && break
    sleep 0.1
done
for _ in $(seq 1 100); do
    grep -q 'Loaded addon xim' "$OUT/fcitx5.log" 2>/dev/null && break
    sleep 0.1
done
grep -q 'Loaded addon xim' "$OUT/fcitx5.log" \
    && pass "fcitx5 XIM addon 已加载" || fail "fcitx5 未加载 XIM addon"
# fcitx5-remote 没有 -s；用 D-Bus controller 选输入法（必须指定私有 bus，
# busctl --user 会连到 systemd 用户 bus，改不到这个隔离 session）。
if [ "$IME" = rime ]; then
    RIME_READY=0
    for _ in $(seq 1 150); do
        busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
            org.fcitx.Fcitx.Controller1 SetCurrentIM s rime >>"$OUT/fcitx5.log" 2>&1 || true
        SCHEMAS=$(busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /rime \
            org.fcitx.Fcitx.Rime1 ListAllSchemas 2>&1 || true)
        if printf '%s\n' "$SCHEMAS" | grep -q 'luna_pinyin'; then
            RIME_READY=1
            break
        fi
        sleep 0.1
    done
    printf '%s\n' "${SCHEMAS:-}" >"$OUT/rime-schemas.txt"
    if [ "$RIME_READY" -ne 1 ]; then
        echo "SKIP: RIME 未加载或 schema 列表不含 luna_pinyin（见 $OUT/fcitx5.log / rime-schemas.txt）"
        exit 2
    fi
    pass "fcitx5 已加载 Rime addon，schema 列表含 luna_pinyin"
    if [ ! -s "$OUT/data/fcitx5/rime/build/luna_pinyin.prism.bin" ] \
        && [ ! -s /usr/share/rime-data/build/luna_pinyin.prism.bin ]; then
        echo "SKIP: RIME luna_pinyin 数据未就绪"
        exit 2
    fi
    pass "RIME luna_pinyin 数据就绪"
else
    if command -v busctl >/dev/null 2>&1; then
        busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
            org.fcitx.Fcitx.Controller1 SetCurrentIM s pinyin >>"$OUT/fcitx5.log" 2>&1 || true
        busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
            org.fcitx.Fcitx.Controller1 CurrentInputMethod >>"$OUT/fcitx5.log" 2>&1 || true
    fi
fi
fcitx5-remote -o >/dev/null 2>&1 || true
sleep 1

echo "== 2. 启动 xtervo（winit-software，XIM）=="
XTERVO_INSTANCE_DIR="$OUT/instance" XTERVO_SINGLE_INSTANCE=0 \
    XTERVO_IME_LOG=1 XTERVO_KEYLOG=1 \
    XTERVO_CONFIG="$OUT/config/xtervo/config.toml" XTERVO_LOG_DIR="$OUT/logs" \
    "$BIN" --title e2e-x11-ime --cols 80 --rows 20 --shell /bin/cat \
    >"$OUT/app.log" 2>&1 &
APP=$!

for _ in $(seq 1 150); do
    grep -q 'READY TIMING' "$OUT/app.log" 2>/dev/null && break
    sleep 0.1
done
grep -q 'READY TIMING' "$OUT/app.log" \
    && pass "X11 启动 READY" || { fail "X11 未 READY"; tail -30 "$OUT/app.log"; exit 1; }

grep -q 'requested_backend=winit-software' "$OUT/app.log" \
    && pass "显式请求 winit-software" || fail "未显式请求 winit-software"
grep -q 'actual_renderer=winit-software' "$OUT/app.log" \
    && pass "实际 renderer=winit-software（不依赖 WGPU/DRM）" \
    || fail "实际 renderer 不是 winit-software（headless 可能无窗口）"
for _ in $(seq 1 100); do
    grep -q '\[platform\] ui_backend=x11 (winit raw handle confirmed)' "$OUT/app.log" && break
    sleep 0.1
done
grep -q '\[platform\] ui_backend=x11 (winit raw handle confirmed)' "$OUT/app.log" \
    && pass "winit X11 raw handle 确认" || fail "未确认 X11 后端"

echo "== 3. 窗口必须真实出现 =="
WID=""
for _ in $(seq 1 100); do
    WID=$(xdotool search --name '^e2e-x11-ime$' 2>/dev/null | head -1 || true)
    [ -n "$WID" ] && break
    sleep 0.1
done
if [ -z "$WID" ]; then
    fail "找不到 e2e-x11-ime 窗口"
    exit 1
fi
xwininfo -id "$WID" >"$OUT/xwininfo.txt" 2>&1 || true
grep -q 'Map State: IsViewable' "$OUT/xwininfo.txt" \
    && pass "窗口 $WID Map State=IsViewable" \
    || fail "窗口 $WID 未 map（见 xwininfo.txt）"
grep -E 'Absolute upper-left X|Absolute upper-left Y|Width:|Height:' "$OUT/xwininfo.txt" | tr '\n' ' '
echo

yield_focus() {
    xdotool windowfocus --sync "$WID" 2>/dev/null \
        || xdotool windowactivate --sync "$WID" 2>/dev/null \
        || xdotool windowfocus "$WID" 2>/dev/null || true
}
yield_focus
for _ in $(seq 1 100); do
    grep -q '\[focus\] window-1 focused=true' "$OUT/app.log" && break
    sleep 0.1
done
grep -q '\[focus\] window-1 focused=true' "$OUT/app.log" \
    && pass "窗口获得焦点（XIM 需要）" || fail "窗口未获得焦点"

echo "== 4. XIM 组合/上屏 =="
# XIM input context 的首次按键会被激活流程吃掉；先用 F13（应用不绑定）
# 激活，避免 nihao 变成 ihao。F13 本身会被应用写进 PTY（UTF-8 工件），
# 但不会插入可见拼音；证据文件会标出这行字节。
xdotool key F13
sleep 0.5
if [ "$IME" = rime ]; then
    # XIM input context 在首次按键（F13）后才建立；此时确认确实在跑 RIME/luna_pinyin。
    for _ in $(seq 1 50); do
        busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
            org.fcitx.Fcitx.Controller1 SetCurrentIM s rime >>"$OUT/fcitx5.log" 2>&1 || true
        {
            printf 'CurrentInputMethod: '
            busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
                org.fcitx.Fcitx.Controller1 CurrentInputMethod 2>&1 || true
            printf 'fcitx5-remote -n: '
            fcitx5-remote -n 2>&1 || true
            echo
            printf 'Rime1.GetCurrentSchema: '
            busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /rime \
                org.fcitx.Fcitx.Rime1 GetCurrentSchema 2>&1 || true
            printf 'Rime1.IsAsciiMode: '
            busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /rime \
                org.fcitx.Fcitx.Rime1 IsAsciiMode 2>&1 || true
        } >"$OUT/rime-state.txt" 2>&1 || true
        if grep -q '"rime"' "$OUT/rime-state.txt" \
            && grep -q '"luna_pinyin"' "$OUT/rime-state.txt"; then
            break
        fi
        sleep 0.1
    done
    if grep -q '"rime"' "$OUT/rime-state.txt" \
        && grep -q '"luna_pinyin"' "$OUT/rime-state.txt"; then
        pass "当前输入法=rime，schema=luna_pinyin"
    else
        echo "SKIP: RIME 未在 XIM 上下文中激活（见 $OUT/rime-state.txt；不伪 PASS）"
        exit 2
    fi
fi
xdotool type --delay 120 nihao
sleep 1.2
# 先截组合态（未按空格）。XIM 下候选窗由 fcitx5 的 X11 classicui 绘制。
# 用 scrot 而不是 gnome-screenshot：后者会抢焦点，导致 preedit 在截图时被提交。
scrot -o "$OUT/shots/x11-preedit.png" >/dev/null 2>&1 || true
[ -s "$OUT/shots/x11-preedit.png" ] \
    && pass "组合态截图 x11-preedit.png" || fail "组合态截图失败"
if grep -q '\[ime\] "你好"' "$OUT/app.log"; then
    fail "空格前就整词上屏（无法证明候选态）"
else
    pass "空格前未整词上屏"
fi
xdotool key space
sleep 2
scrot -o "$OUT/shots/x11-ime.png" >/dev/null 2>&1 || true

grep -q '\[ime\] "你好"' "$OUT/app.log" \
    && pass "X11 XIM 提交 你好" || fail "没有 [ime] \"你好\""
grep -q '\[send\] pane=1 flags=0 modify=0 bytes=\[228, 189, 160, 229, 165, 189\]' "$OUT/app.log" \
    && pass "PTY 收到 UTF-8 e4 bd a0 e5 a5 bd" || fail "PTY 字节不匹配"
grep -q '\[ime\] spot .* x11=true' "$OUT/app.log" \
    && pass "候选点 x11=true" || fail "候选点未标记 x11=true"
[ -s "$OUT/shots/x11-ime.png" ] \
    && pass "上屏截图 x11-ime.png" || fail "上屏截图失败"
if [ "$IME" = rime ]; then
    if grep -aE '\[send\].*bytes=\[110, 105, 104, 97, 111\]' "$OUT/app.log"; then
        fail "裸拼音 nihao 被写进 PTY"
    else
        pass "裸拼音未写进 PTY"
    fi
    {
        printf 'CurrentInputMethod: '
        busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /controller \
            org.fcitx.Fcitx.Controller1 CurrentInputMethod 2>&1 || true
        printf 'fcitx5-remote -n: '
        fcitx5-remote -n 2>&1 || true
        echo
        printf 'Rime1.GetCurrentSchema: '
        busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.fcitx.Fcitx5 /rime \
            org.fcitx.Fcitx.Rime1 GetCurrentSchema 2>&1 || true
    } >"$OUT/rime-state-after.txt" 2>&1 || true
    if grep -q '"rime"' "$OUT/rime-state-after.txt" \
        && grep -q '"luna_pinyin"' "$OUT/rime-state-after.txt"; then
        pass "提交后当前输入法仍为 rime，schema=luna_pinyin"
    else
        fail "提交后 RIME 状态漂移（见 rime-state-after.txt）"
    fi
fi

echo
if [ "$FAILED" -eq 0 ]; then
    echo "结果：PASS（X11 XIM ${IME}；不是 Wayland text-input-v3 验收）"
    echo "证据：$OUT"
    exit 0
fi
echo "结果：FAIL=$FAILED（证据：$OUT）"
exit 1
