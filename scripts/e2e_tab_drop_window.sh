#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# X11 跨窗口拖入：两个窗口并排，把源窗口第二个 Tab 拖到目标窗口内松手；
# 必须仍是 2 个窗口，目标已有 Tab 保留，源 PTY 以新 pane id 迁入（panes=2）。
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${E2E_OUT:-$ROOT/.logs/tab-drop-window}
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=$ROOT/target/debug/xwin; XCLICK=$ROOT/target/debug/xclick
XVFB=${E2E_XVFB:-$ROOT/.perf/xvfb/usr/bin/Xvfb}
[ -x "$XVFB" ] || XVFB=$(command -v Xvfb || true)
[ -x "$XVFB" ] || { echo "找不到 Xvfb" >&2; exit 2; }
D=${E2E_DISPLAY:-:288}
if DISPLAY=$D xdpyinfo >/dev/null 2>&1; then echo "display $D 被占用" >&2; exit 2; fi
mkdir -p /tmp/.X11-unix
rm -rf "$OUT"; mkdir -p "$OUT"/{runtime,home,config,logs,shots}; chmod 700 "$OUT/runtime"
cat >"$OUT/cfg.toml" <<'EOF'
version = 1
mcp_enabled = true
mcp_read = true
mcp_tabs = true
mcp_input = true
EOF
export DISPLAY=$D HOME=$OUT/home XDG_RUNTIME_DIR=$OUT/runtime XDG_CONFIG_HOME=$OUT/config
export XTERVO_CONFIG=$OUT/cfg.toml XTERVO_LOG_DIR=$OUT/logs XTERVO_INSTANCE_DIR=$OUT/inst
export XTERVO_SINGLE_INSTANCE=0 XTERVO_SESSION=$OUT/session.json XTERVO_PROFILES=$OUT/profiles.toml
export XTERVO_DIAG_SOCKET=$OUT/live.sock XTERVO_DIAG_TOKEN=t
export XTERVO_DIAG_ALLOW_WRITE=1 XTERVO_DIAG_ALLOW_DESTRUCTIVE=1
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
"$BIN" --cols 80 --rows 24 --shell /bin/sh -- -c 'echo DROP_FIRST; exec /bin/sh' >"$OUT/app.log" 2>&1 & AP=$!
cleanup(){ kill "$AP" ${OP:-} "$XP" 2>/dev/null || true; }; trap cleanup EXIT
W=""
for _ in $(seq 1 200); do W=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true); [ -n "$W" ] && break; sleep .05; done
[ -n "$W" ] || { echo "窗口未就绪" >&2; exit 2; }
for _ in $(seq 1 100); do [ -S "$OUT/live.sock" ] && break; sleep .05; done
mcp "$OUT/live.sock" t new_window '{}'
sleep 1
mcp "$OUT/live.sock" t new_tab '{"window_id":2}'
sleep 1
LIST_BEFORE=$(mcp "$OUT/live.sock" t list '{}')
MOVE_ID=$(python3 -c 'import json,sys; d=json.load(sys.stdin); ps=sorted(p["pane_id"] for w in d["data"]["windows"] if w["window_id"]==2 for p in w["panes"]); print(ps[-1])' <<<"$LIST_BEFORE")
SOURCE_ID=$(python3 -c 'import json,sys; d=json.load(sys.stdin); ps=sorted(p["pane_id"] for w in d["data"]["windows"] if w["window_id"]==2 for p in w["panes"]); print(ps[0])' <<<"$LIST_BEFORE")
[ -n "$MOVE_ID" ] || { echo "拿不到 pane id" >&2; exit 2; }
# 记录迁移前真实 shell PID；迁移后必须仍是同一个 PID。
mcp "$OUT/live.sock" t run "{\"window_id\":2,\"pane_id\":$MOVE_ID,\"command\":\"echo SHELL_PID_BEFORE=\$\$\"}" >/dev/null
sleep .4
BEFORE_TEXT=$(mcp "$OUT/live.sock" t output "{\"window_id\":2,\"pane_id\":$MOVE_ID}")
PID_BEFORE=$(python3 -c 'import json,re,sys; t=json.load(sys.stdin)["data"]["text"]; m=re.findall(r"SHELL_PID_BEFORE=(\d+)",t); print(m[-1] if m else "")' <<<"$BEFORE_TEXT")
[ -n "$PID_BEFORE" ] || { echo "迁移前拿不到 shell PID" >&2; exit 2; }
IDS=($(xwininfo -root -tree | grep -i '"xtervo"' | awk '{print $1}'))
[ ${#IDS[@]} -ge 2 ] || { echo "未创建第二窗口" >&2; exit 2; }
# 新窗口（window-2）作为源放左侧；window-1 目标放右侧。
"$XWIN" "${IDS[0]}" 20 20 >/dev/null 2>&1
"$XWIN" "${IDS[1]}" 760 20 >/dev/null 2>&1; sleep .5
"$XWIN" "${IDS[0]}" >/dev/null 2>&1; sleep .3
"$XCLICK" 300 300 >/dev/null 2>&1; sleep .2
# 源第二个 Tab 标签中心约 (210,36)；拖到右侧目标窗口内 (800,300)。
XCLICK_HOLD_MS=1200 "$XCLICK" 210 36 drag 800 300 >/dev/null 2>&1 & DP=$!
wait $DP || true; sleep 2
COUNT=$(xwininfo -root -tree | grep -ci '"xtervo"' || true)
[ "$COUNT" -eq 2 ] || { echo "拖入后窗口数应仍为 2（实际 $COUNT）" >&2; tail -30 "$OUT/app.log" >&2; exit 2; }
grep -q '\[ui\] tab drop into window=' "$OUT/app.log" || { echo "未命中已有窗口" >&2; exit 2; }
grep -q '\[ui\] moved tab into window=.* panes=2 tabs=\[("Terminal 1", 1), ("Terminal 2", 1)\]' "$OUT/app.log" || { echo "目标 Tab/PTY 未正确保留" >&2; grep -a "moved tab" "$OUT/app.log" >&2; exit 2; }
# 内容/路由验收：同一 PaneId 迁移后仍能产生新输出；源剩余 pane 仍保留自己的标记。
LIST_AFTER=$(mcp "$OUT/live.sock" t list '{}')
python3 -c 'import json,sys; d=json.load(sys.stdin); pid=int(sys.argv[1]); assert any(p["pane_id"]==pid for w in d["data"]["windows"] if w["window_id"]==1 for p in w["panes"]), d' "$MOVE_ID" <<<"$LIST_AFTER" || { echo "迁移 pane id 不在目标窗口" >&2; exit 2; }
mcp "$OUT/live.sock" t run "{\"window_id\":1,\"pane_id\":$MOVE_ID,\"command\":\"echo AFTER_MOVE_\$\$\"}" >/dev/null
sleep .5
OUT_TEXT=$(mcp "$OUT/live.sock" t output "{\"window_id\":1,\"pane_id\":$MOVE_ID}")
python3 -c 'import json,sys; t=json.load(sys.stdin)["data"]["text"]; assert "AFTER_MOVE" in t, t[-500:]' <<<"$OUT_TEXT" || { echo "迁移 pane 未产生新输出" >&2; exit 2; }
mcp "$OUT/live.sock" t run "{\"window_id\":1,\"pane_id\":$MOVE_ID,\"command\":\"echo SHELL_PID_AFTER=\$\$\"}" >/dev/null
sleep .4
AFTER_PID_TEXT=$(mcp "$OUT/live.sock" t output "{\"window_id\":1,\"pane_id\":$MOVE_ID}")
PID_AFTER=$(python3 -c 'import json,re,sys; t=json.load(sys.stdin)["data"]["text"]; m=re.findall(r"SHELL_PID_AFTER=(\d+)",t); print(m[-1] if m else "")' <<<"$AFTER_PID_TEXT")
[ -n "$PID_AFTER" ] && [ "$PID_BEFORE" = "$PID_AFTER" ] || { echo "迁移前后 shell PID 不一致 before=$PID_BEFORE after=$PID_AFTER" >&2; exit 2; }
SRC_TEXT=$(mcp "$OUT/live.sock" t output "{\"window_id\":2,\"pane_id\":$SOURCE_ID}")
python3 -c 'import json,sys; t=json.load(sys.stdin)["data"]["text"]; assert "DROP_FIRST" in t, t[-500:]' <<<"$SRC_TEXT" || { echo "源剩余 pane 内容丢失" >&2; exit 2; }
xwd -silent -id "${IDS[1]}" -out "$OUT/shots/target-after.xwd" 2>/dev/null && ffmpeg -y -hide_banner -loglevel error -f xwd_pipe -i "$OUT/shots/target-after.xwd" "$OUT/shots/target-after.png" 2>/dev/null || true
rm -f "$OUT/shots/target-after.xwd"
echo "PASS: Tab 拖入已有窗口（2 窗口、目标原 Tab 保留、shell PID=$PID_AFTER 未重启、源内容保留）"
echo "shots=$OUT/shots"
