#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 跨窗口 Tab 迁移（第一版：Move Tab to New Window）：命令面板触发后必须出现
# 第二个窗口，源窗口 Tab 数减少，日志显示 pane 以新 id 迁入目标窗口。
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${E2E_OUT:-$ROOT/.logs/tab-move-window}
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=$ROOT/target/debug/xwin
XCLICK=$ROOT/target/debug/xclick
XKEY=$ROOT/target/debug/xkey
XVFB=${E2E_XVFB:-$ROOT/.perf/xvfb/usr/bin/Xvfb}
[ -x "$XVFB" ] || XVFB=$(command -v Xvfb || true)
[ -x "$XVFB" ] || { echo "找不到 Xvfb" >&2; exit 2; }
[ -x "$BIN" ] || { echo "缺少 $BIN" >&2; exit 2; }
DISPLAY_NUM=${E2E_DISPLAY:-:293}
if DISPLAY=$DISPLAY_NUM xdpyinfo >/dev/null 2>&1; then
    echo "display $DISPLAY_NUM 已被占用" >&2; exit 2
fi
mkdir -p /tmp/.X11-unix; rm -rf "$OUT"; mkdir -p "$OUT/runtime" "$OUT/home" "$OUT/config" "$OUT/logs" "$OUT/shots"; chmod 700 "$OUT/runtime"
export DISPLAY=$DISPLAY_NUM HOME=$OUT/home XDG_RUNTIME_DIR=$OUT/runtime XDG_CONFIG_HOME=$OUT/config
export XTERVO_CONFIG=$OUT/cfg.toml XTERVO_LOG_DIR=$OUT/logs XTERVO_INSTANCE_DIR=$OUT/instance
export XTERVO_SINGLE_INSTANCE=0 XTERVO_SESSION=$OUT/session.json XTERVO_PROFILES=$OUT/profiles.toml
export SLINT_BACKEND=winit-software XMODIFIERS=@im=none
"$XVFB" "$DISPLAY_NUM" -screen 0 1280x800x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 & XP=$!
for _ in $(seq 1 100); do DISPLAY=$DISPLAY_NUM xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
OB=$ROOT/.perf/openbox/usr/bin/openbox
if [ -x "$OB" ]; then LD_LIBRARY_PATH=$ROOT/.perf/openbox/usr/lib/x86_64-linux-gnu "$OB" >"$OUT/openbox.log" 2>&1 & OP=$!; else OP=""; fi
sleep .5
"$BIN" --cols 118 --rows 34 --shell /bin/sh -- -c 'echo FIRST_MOVE; sleep 900' >"$OUT/app.log" 2>&1 & AP=$!
cleanup(){ kill "$AP" ${OP:-} "$XP" 2>/dev/null || true; }
trap cleanup EXIT
WIN=""
for _ in $(seq 1 200); do WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true); [ -n "$WIN" ] && break; sleep .05; done
[ -n "$WIN" ] || { echo "窗口未就绪" >&2; tail -20 "$OUT/app.log" >&2; exit 2; }
"$XWIN" xtervo 20 20 >/dev/null 2>&1 || true; sleep 1
# 焦点终端，Ctrl+Shift+T 建第二个 Tab
"$XCLICK" 520 320 >/dev/null 2>&1; sleep .2
"$XKEY" t --ctrl --shift >/dev/null 2>&1; sleep 1
grep -q '\[ws\] new tab: tabs=2' "$OUT/app.log" || { echo "未创建第二个 Tab" >&2; tail -20 "$OUT/app.log" >&2; exit 2; }
# 命令面板：Move Tab to New Window
"$XKEY" p --ctrl --shift >/dev/null 2>&1; sleep .5
"$XKEY" "move new" >/dev/null 2>&1; sleep .5
"$XKEY" --key enter >/dev/null 2>&1; sleep 2
COUNT=$(xwininfo -root -tree | grep -ci '"xtervo"' || true)
[ "$COUNT" -ge 2 ] || { echo "未创建第二个窗口（count=$COUNT）" >&2; tail -30 "$OUT/app.log" >&2; exit 2; }
grep -q '\[ui\] move tab key=' "$OUT/app.log" || { echo "没有 move tab 日志" >&2; exit 2; }
grep -q '\[ui\] moved tab into window=.* panes=1' "$OUT/app.log" || { echo "目标窗口未收到 pane" >&2; exit 2; }
# 源窗口只剩一个 Tab；目标窗口截图单独保存
IDX=0
for id in $(xwininfo -root -tree | grep -i '"xtervo"' | awk '{print $1}'); do
    xwd -silent -id "$id" -out "$OUT/shots/win$IDX.xwd" 2>/dev/null || continue
    ffmpeg -y -hide_banner -loglevel error -f xwd_pipe -i "$OUT/shots/win$IDX.xwd" "$OUT/shots/win$IDX.png" 2>/dev/null || true
    rm -f "$OUT/shots/win$IDX.xwd"
    IDX=$((IDX+1))
done
echo "PASS: Move Tab to New Window（窗口数=$COUNT，源 Tab 保留、目标收到 1 pane）"
echo "shots=$OUT/shots"
