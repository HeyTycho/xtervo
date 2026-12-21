#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# X11 Tab 拖出即时预览浮窗 e2e：
#   1. 指针离开源窗口，无需松手就出现独立 override-redirect 预览窗（不裁剪在源窗内）；
#   2. 预览窗跟随根指针移动、有入场缩放入场动画；
#   3. 拖回源窗口，预览窗消失，松手不产生 tear-off；
#   4. 拖到已有 xtervo 窗口上，预览模式切为 merge，松手合并；
#   5. 拖到窗口外，预览模式 tear-off，松手创建新窗口且预览窗清理；
#   6. 拖拽中 Esc 取消，预览窗清理、不创建/移动窗口。
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
OUT=${E2E_OUT:-$ROOT/.logs/tab-drag-preview}
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=${XWIN_BIN:-$ROOT/target/debug/xwin}
XVFB=${E2E_XVFB:-$ROOT/.perf/xvfb/usr/bin/Xvfb}
[ -x "$XVFB" ] || XVFB=$(command -v Xvfb || true)
[ -x "$XVFB" ] || { echo "找不到 Xvfb" >&2; exit 2; }
for f in "$BIN" "$XWIN"; do [ -x "$f" ] || { echo "缺少 $f（先构建 debug 二进制）" >&2; exit 2; }; done
command -v xdpyinfo xwininfo xprop xwd >/dev/null || { echo "缺少 X11 工具" >&2; exit 2; }
D=${E2E_DISPLAY:-:298}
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
export OUT_DIR="$OUT"
"$XVFB" $D -screen 0 1900x1000x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 & XP=$!
for _ in $(seq 1 100); do DISPLAY=$D xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
OB=$ROOT/.perf/openbox/usr/bin/openbox
if [ -x "$OB" ]; then LD_LIBRARY_PATH=$ROOT/.perf/openbox/usr/lib/x86_64-linux-gnu "$OB" >"$OUT/openbox.log" 2>&1 & OP=$!; else OP=""; fi
sleep .4
"$BIN" --cols 80 --rows 24 --shell /bin/sh -- -c 'echo PREVIEW_FIRST; exec /bin/sh' >"$OUT/app.log" 2>&1 & AP=$!
cleanup(){ kill "$AP" ${OP:-} "$XP" 2>/dev/null || true; }; trap cleanup EXIT
W1=""
for _ in $(seq 1 200); do W1=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true); [ -n "$W1" ] && break; sleep .05; done
[ -n "$W1" ] || { echo "窗口未就绪" >&2; tail -30 "$OUT/app.log" >&2; exit 2; }
for _ in $(seq 1 100); do [ -S "$OUT/live.sock" ] && break; sleep .05; done
"$XWIN" "$W1" 40 40 >/dev/null 2>&1 || true; sleep .6
# 第二个 Tab（窗口 1）+ 第二个窗口（窗口 2），左右并排。
python3 - "$OUT/live.sock" <<'PY'
import json, socket, sys
def call(cmd,args):
    s=socket.socket(socket.AF_UNIX); s.settimeout(4); s.connect(sys.argv[1])
    s.sendall((json.dumps({"id":1,"token":"t","cmd":cmd,"args":args})+"\n").encode())
    r=json.loads(s.makefile().readline()); s.close(); return r
assert call("new_tab",{"window_id":1})["ok"]
assert call("new_window",{})["ok"]
PY
sleep 1.0
W2=""
for _ in $(seq 1 100); do W2=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | awk '{print $1}' | grep -vxF "$W1" | head -1 || true); [ -n "$W2" ] && break; sleep .05; done
[ -n "$W2" ] || { echo "第二窗口未出现" >&2; exit 2; }
"$XWIN" "$W2" 1100 40 >/dev/null 2>&1 || true
"$XWIN" "$W1" 40 40 >/dev/null 2>&1 || true
"$XWIN" "$W1" >/dev/null 2>&1 || true; sleep .7
export W1 W2
python3 - <<'PY'
import ctypes, ctypes.util, json, os, re, socket, subprocess, sys, time
DISP=os.environ.get('DISPLAY',':298').encode()
W1=os.environ['W1']; W2=os.environ['W2']
SOCK=os.path.join(os.environ['XTERVO_DIAG_SOCKET'])
x11=ctypes.CDLL(ctypes.util.find_library('X11')); xtst=ctypes.CDLL(ctypes.util.find_library('Xtst'))
x11.XOpenDisplay.restype=ctypes.c_void_p; x11.XOpenDisplay.argtypes=[ctypes.c_char_p]
x11.XSetInputFocus.argtypes=[ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
x11.XStringToKeysym.restype=ctypes.c_ulong; x11.XStringToKeysym.argtypes=[ctypes.c_char_p]
x11.XKeysymToKeycode.restype=ctypes.c_ubyte; x11.XKeysymToKeycode.argtypes=[ctypes.c_void_p, ctypes.c_ulong]
d=x11.XOpenDisplay(DISP); assert d
def flush(): x11.XFlush(ctypes.c_void_p(d)); time.sleep(0.01)
def move(x,y):
    xtst.XTestFakeMotionEvent(ctypes.c_void_p(d), -1, int(x), int(y), 0); flush(); time.sleep(0.012)
def move_steps(x1,y1,x2,y2,steps=14):
    for i in range(1,steps+1):
        t=i/steps; move(x1+(x2-x1)*t, y1+(y2-y1)*t)
def press_button(): xtst.XTestFakeButtonEvent(ctypes.c_void_p(d),1,1,0); flush(); time.sleep(0.05)
def release_button(): xtst.XTestFakeButtonEvent(ctypes.c_void_p(d),1,0,0); flush(); time.sleep(0.05)
def press_escape():
    x11.XSetInputFocus(ctypes.c_void_p(d), int(W1,16), 2, 0); x11.XFlush(ctypes.c_void_p(d)); time.sleep(0.05)
    kc=x11.XKeysymToKeycode(ctypes.c_void_p(d), x11.XStringToKeysym(b'Escape'))
    xtst.XTestFakeKeyEvent(ctypes.c_void_p(d), kc, 1, 0); flush(); time.sleep(0.03)
    xtst.XTestFakeKeyEvent(ctypes.c_void_p(d), kc, 0, 0); flush()
def run(cmd):
    return subprocess.run(cmd, capture_output=True, text=True, timeout=5).stdout
def win_geom(xid):
    out=run(['xwininfo','-id',xid])
    try:
        x=int(re.search(r'Absolute upper-left X:\s+(-?\d+)',out).group(1))
        y=int(re.search(r'Absolute upper-left Y:\s+(-?\d+)',out).group(1))
        w=int(re.search(r'Width:\s+(\d+)',out).group(1))
        h=int(re.search(r'Height:\s+(\d+)',out).group(1))
        return x,y,w,h
    except Exception:
        return None
def preview_info():
    out=run(['xwininfo','-root','-tree'])
    m=re.search(r'(0x[0-9a-f]+) "xtervo-drag-preview"', out)
    if not m: return None
    xid=m.group(1); g=win_geom(xid)
    if not g: return None
    prop=run(['xprop','-id',xid,'_XTERVO_DRAG_MODE'])
    mode=''
    mm=re.search(r'_XTERVO_DRAG_MODE\(STRING\) = "([^"]+)"', prop)
    if mm: mode=mm.group(1)
    return {'xid':xid,'geo':g,'mode':mode}
def wait_preview(timeout=1.2):
    end=time.time()+timeout
    while time.time()<end:
        p=preview_info()
        if p: return p
        time.sleep(0.015)
    return None
def preview_gone(timeout=0.8):
    end=time.time()+timeout
    while time.time()<end:
        if preview_info() is None: return True
        time.sleep(0.02)
    return False
def mcp_list():
    s=socket.socket(socket.AF_UNIX); s.settimeout(4); s.connect(SOCK)
    s.sendall((json.dumps({"id":1,"token":"t","cmd":"list","args":{}})+"\n").encode())
    r=json.loads(s.makefile().readline()); s.close(); return r["data"]["windows"]
def windows_count():
    return len([l for l in run(['xwininfo','-root','-tree']).splitlines() if '"xtervo"' in l])
def tab_counts():
    return {w['window_id']: w['tabs'] for w in mcp_list()}
g1=win_geom(W1); g2=win_geom(W2)
assert g1 and g2, (g1,g2)
wx,wy,ww,wh=g1
print(f'[setup] W1={W1} at {g1}, W2={W2} at {g2}')
TAB2=(wx+200, wy+16)
tab2x,tab2y=TAB2
hover=None
try:
    # ---- 1) 拖出源窗口：无需松手立即出现独立预览窗、动画放大、跟随指针 ----
    move(tab2x,tab2y); press_button()
    move_steps(tab2x,tab2y,930,150,steps=16)
    hover=(930,150)
    p=wait_preview(1.0)
    assert p is not None, '拖出源窗口后未出现独立预览窗'
    first_w=p['geo'][2]
    time.sleep(0.35)
    p_late=preview_info(); assert p_late is not None, '预览窗提前消失'
    px,py,pw,ph=p_late['geo']
    assert pw >= 240 and ph >= 58, f'预览窗最终尺寸异常 {p_late["geo"]}'
    assert first_w <= pw, f'缩放入场动画未增长: first={first_w} later={pw}'
    assert px > wx+ww, f'预览窗仍在源窗口内/未越过右边界: preview_x={px} source_right={wx+ww}'
    assert p_late['mode']=='tear-off', f'拖动模式应为 tear-off，实际 {p_late}'
    print(f'[1] preview outside source: xid={p["xid"]} geo={p_late["geo"]} first_w={first_w} mode={p_late["mode"]}')
    # 跟随指针
    move_steps(930,150,1000,190,steps=8); hover=(1000,190); time.sleep(0.18)
    p_move=preview_info(); assert p_move is not None
    assert p_move['geo'][0] != px or p_move['geo'][1] != py, f'预览窗未跟随指针: {px},{py} -> {p_move["geo"]}'
    print(f'[1b] preview follows pointer: {p_late["geo"]} -> {p_move["geo"]}')
    # ---- 2) 拖回源窗口：预览消失，松手不 tear-off ----
    move_steps(1000,190,wx+300,wy+300,steps=14); hover=(wx+300,wy+300); time.sleep(0.2)
    assert preview_gone(0.8), '拖回源窗口后预览窗未消失'
    release_button(); hover=None; time.sleep(0.5)
    assert windows_count()==2, f'拖回源窗口松手不应新建窗口: {windows_count()}'
    tc=tab_counts(); assert tc.get(1)==2 and tc.get(2)==1, f'拖回源窗口后 tab 数异常: {tc}'
    print(f'[2] return to source hides preview, no tearoff, tabs={tc}')
    # ---- 3) Esc 取消：预览窗清理，松手不移动/不新建 ----
    move(tab2x,tab2y); press_button()
    move_steps(tab2x,tab2y,930,150,steps=14); hover=(930,150)
    assert wait_preview(1.0) is not None, 'Esc 场景预览窗未出现'
    press_escape(); time.sleep(0.35)
    assert preview_gone(0.8), 'Esc 取消后预览窗未清理'
    release_button(); hover=None; time.sleep(0.5)
    tc=tab_counts(); assert windows_count()==2 and tc.get(1)==2 and tc.get(2)==1, f'Esc 取消后状态异常: windows={windows_count()} tabs={tc}'
    assert '[ui] tab drag cancelled' in open(os.path.join(os.environ['OUT_DIR'],'app.log'),errors='ignore').read(), '日志缺少 tab drag cancelled'
    print('[3] Esc cancels drag and removes preview')
    # ---- 4) 拖到已有 xtervo 窗口：预览 merge 提示，松手合并 ----
    move(tab2x,tab2y); press_button()
    move_steps(tab2x,tab2y,1400,300,steps=20); hover=(1400,300)
    p=wait_preview(1.0); assert p is not None, '拖到目标窗口时预览窗未出现'
    time.sleep(0.25); p=preview_info(); assert p is not None
    assert p['mode']=='merge', f'目标窗口上预览模式应为 merge，实际 {p}'
    print(f'[4] merge hint active: geo={p["geo"]} mode={p["mode"]}')
    release_button(); hover=None
    end=time.time()+1.5
    while time.time()<end and tab_counts().get(2)!=2: time.sleep(0.05)
    assert preview_gone(0.8), '合并后预览窗未清理'
    tc=tab_counts(); assert windows_count()==2 and tc.get(1)==1 and tc.get(2)==2, f'合并后状态异常: windows={windows_count()} tabs={tc}'
    print(f'[4b] dropped onto existing window and merged, tabs={tc}')
    # ---- 5) 从窗口 2 拖出到窗口外：预览 tear-off，松手新建窗口 ----
    # 窗口 2 现在有 2 个 tab；第一个是原 Terminal 1，第二个是刚拖入的 tab（active）。
    w2x,w2y,_,_=win_geom(W2)
    # 激活窗口 2（点击其标题栏区域外不会移动 tab）——直接按第二个 tab。
    import ctypes as ct
    move(w2x+200, w2y+16); press_button()
    move_steps(w2x+200, w2y+16, 900, 720, steps=18); hover=(900,720)
    p=wait_preview(1.0); assert p is not None, '窗口外拖出时预览窗未出现'
    time.sleep(0.25); p=preview_info(); assert p is not None
    assert p['mode']=='tear-off', f'窗口外拖出模式应为 tear-off，实际 {p}'
    assert p['geo'][0] > 0 and p['geo'][1] < 950, f'预览窗位置异常 {p["geo"]}'
    print(f'[5] tearoff preview active: geo={p["geo"]} mode={p["mode"]}')
    release_button(); hover=None
    end=time.time()+2.0
    while time.time()<end and windows_count()!=3: time.sleep(0.05)
    assert windows_count()==3, f'窗口外松手应新建窗口（当前 {windows_count()}）'
    assert preview_gone(0.8), 'tear-off 后预览窗未清理'
    print('[5b] tearoff created window, preview cleaned')
finally:
    try: release_button()
    except Exception: pass
print('PASS: Tab drag preview window e2e')
PY
