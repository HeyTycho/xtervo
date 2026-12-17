#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# X11 Tab 拖回合并：把 Tab 拖出成新窗口后，新窗口只剩 1 个 Tab；
# 再把这个单 Tab 拖回原窗口，必须合并成功（PTY 不重启、空源窗口关闭、窗口数回到 1）。
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${E2E_OUT:-$ROOT/.logs/tab-merge-back}
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=${XWIN_BIN:-$ROOT/target/debug/xwin}
XCLICK=${XCLICK_BIN:-$ROOT/target/debug/xclick}
XVFB=${E2E_XVFB:-$ROOT/.perf/xvfb/usr/bin/Xvfb}
[ -x "$XVFB" ] || XVFB=$(command -v Xvfb || true)
[ -x "$XVFB" ] || { echo "找不到 Xvfb" >&2; exit 2; }
for f in "$BIN" "$XWIN" "$XCLICK"; do [ -x "$f" ] || { echo "缺少 $f（先构建 debug 二进制）" >&2; exit 2; }; done
D=${E2E_DISPLAY:-:293}
if DISPLAY=$D xdpyinfo >/dev/null 2>&1; then echo "display $D 被占用" >&2; exit 2; fi
mkdir -p /tmp/.X11-unix
rm -rf "$OUT"; mkdir -p "$OUT"/{runtime,home,config,logs,shots}; chmod 700 "$OUT/runtime"
cat >"$OUT/cfg.toml" <<'EOF'
version = 1
mcp_enabled = true
mcp_read = true
mcp_tabs = true
EOF
export DISPLAY=$D HOME=$OUT/home XDG_RUNTIME_DIR=$OUT/runtime XDG_CONFIG_HOME=$OUT/config
export XTERVO_CONFIG=$OUT/cfg.toml XTERVO_LOG_DIR=$OUT/logs XTERVO_INSTANCE_DIR=$OUT/inst
export XTERVO_DIAG_SOCKET=$OUT/live.sock XTERVO_DIAG_TOKEN=t XTERVO_DIAG_ALLOW_WRITE=1 XTERVO_DIAG_ALLOW_DESTRUCTIVE=1
export XTERVO_SINGLE_INSTANCE=0 XTERVO_SESSION=$OUT/session.json XTERVO_PROFILES=$OUT/profiles.toml
export SLINT_BACKEND=winit-software XMODIFIERS=@im=none
mcp() { python3 -c 'import json,socket,sys
s=socket.socket(socket.AF_UNIX); s.settimeout(4); s.connect(sys.argv[1])
s.sendall((json.dumps({"id":1,"token":sys.argv[2],"cmd":sys.argv[3],"args":json.loads(sys.argv[4])})+"\n").encode())
print(s.makefile().readline().strip()); s.close()' "$@"; }
"$XVFB" $D -screen 0 1600x1000x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 & XP=$!
for _ in $(seq 1 100); do DISPLAY=$D xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
OB=$ROOT/.perf/openbox/usr/bin/openbox
if [ -x "$OB" ]; then LD_LIBRARY_PATH=$ROOT/.perf/openbox/usr/lib/x86_64-linux-gnu "$OB" >"$OUT/openbox.log" 2>&1 & OP=$!; else OP=""; fi
sleep .4
"$BIN" --cols 80 --rows 24 --shell /bin/sh -- -c 'echo TEAR_FIRST; exec /bin/sh' >"$OUT/app.log" 2>&1 & AP=$!
cleanup(){ kill "$AP" ${OP:-} "$XP" 2>/dev/null || true; }; trap cleanup EXIT
W=""
for _ in $(seq 1 200); do W=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true); [ -n "$W" ] && break; sleep .05; done
[ -n "$W" ] || { echo "窗口未就绪" >&2; exit 2; }
for _ in $(seq 1 100); do [ -S "$OUT/live.sock" ] && break; sleep .05; done
"$XWIN" "$W" 20 20 >/dev/null 2>&1 || true; sleep .6
mcp "$OUT/live.sock" t new_tab '{"window_id":1}' >/dev/null
sleep .6
grep -q '\[ws\] new tab: tabs=2' "$OUT/app.log" || { echo "未创建第二个 Tab" >&2; exit 2; }
LIST_BEFORE=$(mcp "$OUT/live.sock" t list '{}')
MOVE_ID=$(python3 -c 'import json,sys; d=json.load(sys.stdin); ps=sorted(p["pane_id"] for w in d["data"]["windows"] for p in w["panes"]); print(ps[-1])' <<<"$LIST_BEFORE")
[ -n "$MOVE_ID" ] || { echo "拿不到 pane id" >&2; exit 2; }
mcp "$OUT/live.sock" t run "{\"window_id\":1,\"pane_id\":$MOVE_ID,\"command\":\"echo MERGE_PID=\$\$\"}" >/dev/null
sleep .4
BEFORE_TEXT=$(mcp "$OUT/live.sock" t output "{\"window_id\":1,\"pane_id\":$MOVE_ID}")
PID_BEFORE=$(python3 -c 'import json,re,sys; t=json.load(sys.stdin)["data"]["text"]; m=re.findall(r"MERGE_PID=(\d+)",t); print(m[-1] if m else "")' <<<"$BEFORE_TEXT")
[ -n "$PID_BEFORE" ] || { echo "拿不到迁移前 shell PID" >&2; exit 2; }
eval "$(xwininfo -id "$W" | awk '/Absolute upper-left X/{print "WX="$NF} /Absolute upper-left Y/{print "WY="$NF} /Width:/{print "WW="$2} /Height:/{print "WH="$2}')"
TAB2_X=$((WX + 200)); TAB2_Y=$((WY + 16))
XCLICK_HOLD_MS=700 "$XCLICK" "$TAB2_X" "$TAB2_Y" drag 5 "$TAB2_Y" >/dev/null 2>&1
sleep 2
grep -q '\[ui\] tab tear-off from=1' "$OUT/app.log" || { echo "未触发 tear-off" >&2; tail -30 "$OUT/app.log" >&2; exit 2; }
NEW_W=""
for _ in $(seq 1 50); do
    NEW_W=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | awk '{print $1}' | grep -vxF "$W" | head -1 || true)
    [ -n "$NEW_W" ] && break; sleep .1
done
[ -n "$NEW_W" ] || { echo "tear-off 后找不到新窗口" >&2; exit 2; }
"$XWIN" "$W" 20 20 >/dev/null 2>&1 || true
"$XWIN" "$NEW_W" 820 20 >/dev/null 2>&1 || true
sleep .8
"$XWIN" "$NEW_W" >/dev/null 2>&1 || true; sleep .4
eval "$(xwininfo -id "$NEW_W" | awk '/Absolute upper-left X/{print "NX="$NF} /Absolute upper-left Y/{print "NY="$NF}')"
COUNT_BEFORE=$(xwininfo -root -tree 2>/dev/null | grep -ci '"xtervo"' || true)
[ "$COUNT_BEFORE" -ge 2 ] || { echo "窗口数异常: $COUNT_BEFORE" >&2; exit 2; }
SRC_TAB_X=$((NX + 100)); SRC_TAB_Y=$((NY + 16))
DST_X=$((WX + 300)); DST_Y=$((WY + 200))
XCLICK_HOLD_MS=700 "$XCLICK" "$SRC_TAB_X" "$SRC_TAB_Y" drag "$DST_X" "$DST_Y" >/dev/null 2>&1
sleep 2
COUNT=$(xwininfo -root -tree 2>/dev/null | grep -ci '"xtervo"' || true)
if [ "$COUNT" -ne 1 ]; then
    echo "FAIL: 单 Tab 拖回后窗口数应为 1（实际 $COUNT）" >&2
    grep -aE 'tab drop|moved tab|closed|last-tab|drag' "$OUT/app.log" | tail -30 >&2
    exit 1
fi
grep -q '\[ui\] tab drop into window=window-1' "$OUT/app.log" || { echo "FAIL: 未命中目标窗口" >&2; grep -aE 'tab drop|drag' "$OUT/app.log" | tail -20 >&2; exit 1; }
grep -q '\[ui\] moved tab into window=window-1' "$OUT/app.log" || { echo "FAIL: 未执行移动" >&2; tail -30 "$OUT/app.log" >&2; exit 1; }
LIST_AFTER=$(mcp "$OUT/live.sock" t list '{}')
python3 -c 'import json,sys; d=json.load(sys.stdin); ws=d["data"]["windows"]; assert len(ws)==1, ws; w=ws[0]; assert w["window_id"]==1 and w["tabs"]==2, w; pid=int(sys.argv[1]); assert any(p["pane_id"]==pid for p in w["panes"]), w' "$MOVE_ID" <<<"$LIST_AFTER" || { echo "FAIL: 合并后窗口/Tab/pane 状态不对" >&2; echo "$LIST_AFTER" >&2; exit 1; }
mcp "$OUT/live.sock" t run "{\"window_id\":1,\"pane_id\":$MOVE_ID,\"command\":\"echo MERGED_OK=\$\$\"}" >/dev/null
sleep .5
AFTER_TEXT=$(mcp "$OUT/live.sock" t output "{\"window_id\":1,\"pane_id\":$MOVE_ID}")
python3 -c 'import json,re,sys; t=json.load(sys.stdin)["data"]["text"]; assert "MERGED_OK" in t, t[-500:]; m=re.findall(r"MERGED_OK=(\d+)",t); assert m and m[-1]==sys.argv[1], (t[-500:], sys.argv[1])' "$PID_BEFORE" <<<"$AFTER_TEXT" || { echo "FAIL: 合并后 PTY 输出/PID 未保持" >&2; exit 1; }
echo "PASS: 单 Tab tear-off 窗口拖回原窗口合并（窗口数=1，tabs=2，shell PID=$PID_BEFORE 未重启）"
