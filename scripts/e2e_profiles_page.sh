#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 配置页布局 e2e：设置 → 配置页必须能看到并点中「新建配置」按钮。
#
# 回归背景：Workspaces 卡片曾经被写成 Profiles 页 Flickable 的第二个子元素
# （2026-11-18 引入），和「配置」卡片同一坐标叠压，把配置列表、默认配置信息、
# 新建/管理/导入/导出按钮全部盖住 —— 用户看到的就是“没有新建配置选项”。
# 修复把 Workspaces 卡片移进 Profiles 页的 VerticalLayout。
#
# 只使用隔离 Xvfb；只 kill 本脚本启动的 Xvfb/OpenBox/xtervo；不碰 :1。
#
# 用法：
#   cargo build -p xtervo-app --bin xtervo --bin xwin --bin xclick --bin xkey
#   ./scripts/e2e_profiles_page.sh
#
# 环境变量：E2E_BIN、E2E_OUT、E2E_DISPLAY、XTERVO_PERF_DIR、E2E_XVFB_BIN。
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=${E2E_OUT:-$ROOT/.logs/profiles-page}
DISPLAY_NUM=${E2E_DISPLAY:-:$((280 + $$ % 10))}

BIN=${E2E_BIN:-$ROOT/target/debug/xtervo}
XWIN=${E2E_XWIN:-$ROOT/target/debug/xwin}
XCLICK=${E2E_XCLICK:-$ROOT/target/debug/xclick}
XKEY=${E2E_XKEY:-$ROOT/target/debug/xkey}
for f in "$BIN" "$XWIN" "$XCLICK"; do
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

# 源码级断言（这条才是抓“卡片叠压”的关键）：Workspaces 卡片必须放在配置页的
# profiles-layout 里；一旦被写成 Flickable 的第二个子元素，就会以同一坐标叠在
# 「配置」卡片上，把列表和新建/管理/导入/导出按钮整块盖住（只是不可见，点击
# 事件仍可能穿透到下面，所以纯点击断言抓不住）。
python3 - <<'PYCHECK'
import sys
src = open('crates/app/ui/main.slint', encoding='utf-8').read()

def block_after(marker):
    i = src.index(marker)
    j = src.index('{', i)
    depth = 0
    k = j
    in_str = False
    esc = False
    in_line = False
    in_block = False
    while k < len(src):
        c = src[k]
        n = src[k + 1] if k + 1 < len(src) else ''
        if in_line:
            if c == '\n':
                in_line = False
        elif in_block:
            if c == '*' and n == '/':
                in_block = False
                k += 1
        elif in_str:
            if esc:
                esc = False
            elif c == '\\':
                esc = True
            elif c == '"':
                in_str = False
        elif c == '/' and n == '/':
            in_line = True
            k += 1
        elif c == '/' and n == '*':
            in_block = True
            k += 1
        elif c == '"':
            in_str = True
        elif c == '{':
            depth += 1
        elif c == '}':
            depth -= 1
            if depth == 0:
                return src[j:k + 1]
        k += 1
    sys.exit('FAIL: profiles-layout 大括号不配平')

prof = block_after('profiles-layout := VerticalLayout {')
if 'Workspaces' not in prof:
    sys.exit('FAIL: Workspaces 卡片不在 profiles-layout 内，会与「配置」卡片叠压')
print('PASS: 源码结构 OK（Workspaces 卡片在 profiles-layout 内）')
PYCHECK

echo "== 启动 Xvfb $DISPLAY_NUM =="
"$XVFB_BIN" "$DISPLAY_NUM" -screen 0 1600x1000x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 &
XVFB_PID=$!
for _ in $(seq 1 100); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.05; done
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb 启动失败：$OUT/xvfb.log" >&2; exit 2; }
if [ -x "$OPENBOX" ]; then
    LD_LIBRARY_PATH=$OPENBOX_LIB "$OPENBOX" >"$OUT/openbox.log" 2>&1 &
    OB_PID=$!
    sleep 0.6
fi

cat > "$OUT/cfg.toml" <<'CFG'
theme = "gruvbox-dark"
font_size = 15
language = "zh"
confirm_close = false
desktop_notifications = false
CFG
# 固定两条配置，页面里的「新建配置」按钮位置才是确定的。
cat > "$OUT/profiles.toml" <<'TOML'
version = 1
next_id = 3

[[profiles]]
id = 1
name = "Local"
kind = "local"

[[profiles]]
id = 2
name = "SerialTest"
kind = "serial"
serial_port = "/dev/ttyUSB0"
baud = 115200
TOML
cat > "$OUT/shell.sh" <<'SHELL'
#!/bin/sh
printf 'READY\n'
while IFS= read -r line; do printf 'OUT:%s\n' "$line"; done
SHELL
chmod +x "$OUT/shell.sh"

XTERVO_CONFIG="$OUT/cfg.toml" XTERVO_PROFILES="$OUT/profiles.toml" \
    "$BIN" --cols 120 --rows 34 --title xtervo --shell /bin/sh -- "$OUT/shell.sh" >"$OUT/app.log" 2>&1 &
APP_PID=$!
WIN=""
for _ in $(seq 1 200); do
    WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true)
    [ -n "$WIN" ] && break
    sleep 0.05
done
[ -n "$WIN" ] || fail "找不到 xtervo 窗口"
"$XWIN" xtervo 10 10 >/dev/null 2>&1 || true
sleep 1.2
WIN=$(xwininfo -root -tree | grep -i '"xtervo"' | head -1 | awk '{print $1}')
read -r AX AY W H < <(xwininfo -id "$WIN" | awk '
    /Absolute upper-left X/{x=$NF} /Absolute upper-left Y/{y=$NF}
    /Width:/{w=$2} /Height:/{h=$2} END{print x, y, w, h}')
echo "  window=$WIN ${W}x${H} at $AX,$AY"
[ "$W" = "1080" ] && [ "$H" = "780" ] || fail "窗口尺寸 ${W}x${H} 与坐标假定（1080x780）不符"

click() { "$XCLICK" $((AX + $1)) $((AY + $2)) 1 >/dev/null 2>&1; sleep 0.5; }
shot() {
    xwd -silent -id "$WIN" -out "$OUT/$1.xwd"
    ffmpeg -y -hide_banner -loglevel error -f xwd_pipe -i "$OUT/$1.xwd" "$OUT/$1.png"
    rm -f "$OUT/$1.xwd"
}

echo "== 打开 设置 → 配置 =="
click $((W - 118)) 16          # 齿轮
sleep 0.6
click 64 322                   # 左侧导航「配置」
sleep 0.6
shot 01-profiles-page

echo "== 点「新建配置」：应打开配置表单 =="
before=$(grep -c '打开新建表单' "$OUT/app.log" || true)
click 448 278                  # 「新建配置」按钮中心（1080x780，两条配置时）
sleep 0.3
after=$(grep -c '打开新建表单' "$OUT/app.log" || true)
[ "$after" -gt "$before" ] || fail "点「新建配置」没有打开表单（按钮被叠压/不可点）"
shot 02-profile-form
ok "配置页可见且「新建配置」可点"

echo "OK: $OUT"
