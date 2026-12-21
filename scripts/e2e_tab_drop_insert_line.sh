#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# 跨窗口拖入插入竖线 e2e：
#   1. 拖到目标窗口第一个 Tab 右半区 → 目标点亮右侧竖线 gap=1，松手插到其后；
#   2. 拖到目标窗口第一个 Tab 左半区 → 目标点亮左侧竖线 gap=0，松手插到其前；
#   3. 跨窗口悬停日志、合并结果与源/目标 Tab 顺序正确。
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
OUT=${E2E_OUT:-$ROOT/.logs/tab-drop-insert-line}
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=${XWIN_BIN:-$ROOT/target/debug/xwin}
XVFB=${E2E_XVFB:-$ROOT/.perf/xvfb/usr/bin/Xvfb}
[ -x "$XVFB" ] || XVFB=$(command -v Xvfb || true)
[ -x "$XVFB" ] || { echo "找不到 Xvfb" >&2; exit 2; }
for f in "$BIN" "$XWIN"; do [ -x "$f" ] || { echo "缺少 $f" >&2; exit 2; }; done
command -v xdpyinfo xwininfo >/dev/null || { echo "缺少 X11 工具" >&2; exit 2; }
D=${E2E_DISPLAY:-:293}
if DISPLAY=$D xdpyinfo >/dev/null 2>&1; then echo "display $D 被占用" >&2; exit 2; fi
mkdir -p /tmp/.X11-unix
rm -rf "$OUT"; mkdir -p "$OUT"/{runtime,home,config,logs}; chmod 700 "$OUT/runtime"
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
"$XVFB" $D -screen 0 1800x900x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 & XP=$!
for _ in $(seq 1 100); do DISPLAY=$D xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
OB=$ROOT/.perf/openbox/usr/bin/openbox
if [ -x "$OB" ]; then LD_LIBRARY_PATH=$ROOT/.perf/openbox/usr/lib/x86_64-linux-gnu "$OB" >"$OUT/openbox.log" 2>&1 & OP=$!; else OP=""; fi
sleep .4
"$BIN" --cols 80 --rows 24 --shell /bin/sh -- -c 'echo INSERT_LINE_FIRST; exec /bin/sh' >"$OUT/app.log" 2>&1 & AP=$!
cleanup(){ kill "$AP" ${OP:-} "$XP" 2>/dev/null || true; }; trap cleanup EXIT
W1=""
for _ in $(seq 1 200); do W1=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true); [ -n "$W1" ] && break; sleep .05; done
[ -n "$W1" ] || { echo "窗口未就绪" >&2; tail -30 "$OUT/app.log" >&2; exit 2; }
for _ in $(seq 1 100); do [ -S "$OUT/live.sock" ] && break; sleep .05; done
"$XWIN" "$W1" 40 40 >/dev/null 2>&1 || true; sleep .6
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
"$XWIN" "$W2" 1000 40 >/dev/null 2>&1 || true
"$XWIN" "$W1" 40 40 >/dev/null 2>&1 || true
"$XWIN" "$W1" >/dev/null 2>&1 || true; sleep .7
export W1 W2
python3 - <<'PY'
import ctypes, ctypes.util, hashlib, json, os, re, socket, subprocess, time
DISP=os.environ.get('DISPLAY',':293').encode()
W1=os.environ['W1']; W2=os.environ['W2']
SOCK=os.environ['XTERVO_DIAG_SOCKET']
LOG=os.path.join(os.environ['OUT_DIR'],'app.log')
x11=ctypes.CDLL(ctypes.util.find_library('X11')); xtst=ctypes.CDLL(ctypes.util.find_library('Xtst'))
x11.XOpenDisplay.restype=ctypes.c_void_p; x11.XOpenDisplay.argtypes=[ctypes.c_char_p]
d=x11.XOpenDisplay(DISP); assert d
# XFixes 读取光标图像：验证拖拽悬停目标 Tab 时鼠标仍保持默认箭头（不被
# ResizeHandle 改成左右/斜向双箭头）。
xfixes_name=ctypes.util.find_library('Xfixes')
xfixes=ctypes.CDLL(xfixes_name) if xfixes_name else None
class XFixesCursorImage(ctypes.Structure):
    _fields_=[('x',ctypes.c_short),('y',ctypes.c_short),('width',ctypes.c_ushort),
              ('height',ctypes.c_ushort),('xhot',ctypes.c_ushort),('yhot',ctypes.c_ushort),
              ('cursor_serial',ctypes.c_ulong),('pixels',ctypes.POINTER(ctypes.c_ulong)),
              ('atom',ctypes.c_ulong),('name',ctypes.c_char_p)]
if xfixes:
    xfixes.XFixesGetCursorImage.restype=ctypes.POINTER(XFixesCursorImage)
    xfixes.XFixesGetCursorImage.argtypes=[ctypes.c_void_p]
def cursor_image():
    if not xfixes: return None
    ptr=xfixes.XFixesGetCursorImage(ctypes.c_void_p(d))
    if not ptr: return None
    img=ptr.contents
    raw=b''.join(int(img.pixels[i]).to_bytes(8,'little') for i in range(img.width*img.height))
    return (img.width,img.height,hashlib.sha256(raw).hexdigest())
def flush(): x11.XFlush(ctypes.c_void_p(d)); time.sleep(0.01)
def move(x,y):
    xtst.XTestFakeMotionEvent(ctypes.c_void_p(d), -1, int(x), int(y), 0); flush(); time.sleep(0.012)
def move_steps(x1,y1,x2,y2,steps=16):
    for i in range(1,steps+1):
        t=i/steps; move(x1+(x2-x1)*t, y1+(y2-y1)*t)
def press_button(): xtst.XTestFakeButtonEvent(ctypes.c_void_p(d),1,1,0); flush(); time.sleep(0.05)
def release_button(): xtst.XTestFakeButtonEvent(ctypes.c_void_p(d),1,0,0); flush(); time.sleep(0.05)
def run(cmd): return subprocess.run(cmd, capture_output=True, text=True, timeout=5).stdout
def win_geom(xid):
    out=run(['xwininfo','-id',xid])
    return (int(re.search(r'Absolute upper-left X:\s+(-?\d+)',out).group(1)),
            int(re.search(r'Absolute upper-left Y:\s+(-?\d+)',out).group(1)),
            int(re.search(r'Width:\s+(\d+)',out).group(1)),
            int(re.search(r'Height:\s+(\d+)',out).group(1)))
def mcp_list():
    s=socket.socket(socket.AF_UNIX); s.settimeout(4); s.connect(SOCK)
    s.sendall((json.dumps({"id":1,"token":"t","cmd":"list","args":{}})+"\n").encode())
    r=json.loads(s.makefile().readline()); s.close(); return r['data']['windows']
def tab_counts(): return {w['window_id']: w['tabs'] for w in mcp_list()}
def log_text(): return open(LOG, errors='ignore').read()
def log_since(off): return log_text()[off:]
g1=win_geom(W1); g2=win_geom(W2)
print(f'[setup] W1={W1} at {g1}, W2={W2} at {g2}')
w1x,w1y,_,_=g1; w2x,w2y,w2w,w2h=g2
tab2=(w1x+200, w1y+16)
# 目标 TabBar 第一 Tab 右半区：本地 x 取 145（→ gap=1，竖线在第一 Tab 右侧）
right_hover=(w2x+145, w2y+16)
# 目标 TabBar 第一 Tab 左半区：本地 x 取 70（→ gap=0，竖线在第一 Tab 左侧）
left_hover=(w2x+70, w2y+16)
try:
    # ---- 1) 右半区：gap=1，插到第一 Tab 之后 ----
    off=len(log_text())
    move(*tab2); time.sleep(0.12)
    cursor_before=cursor_image()
    press_button()
    move_steps(*tab2,*right_hover,steps=18); time.sleep(0.4)
    newlog=log_since(off)
    assert 'tab external drop gap=1 window=window-2' in newlog, f'悬停目标 Tab 右半区未点亮 gap=1:\n{newlog}'
    if cursor_before is not None:
        cursor_drag=cursor_image()
        assert cursor_drag==cursor_before, f'拖拽悬停目标 Tab 时鼠标指针变了: {cursor_before} -> {cursor_drag}'
        print(f'[1] right-half hover lights gap=1 line; cursor unchanged {cursor_drag[:2]}')
    else:
        print('[1] right-half hover lights gap=1 line')
    release_button()
    end=time.time()+1.5
    while time.time()<end and tab_counts().get(2)!=2: time.sleep(0.05)
    tc=tab_counts(); assert tc.get(1)==1 and tc.get(2)==2, f'第一次合并 tab 数异常: {tc}'
    line=[l for l in log_text().splitlines() if 'moved tab into window=window-2' in l][-1]
    titles=re.findall(r'\("([^"]+)", \d+\)', line)
    assert titles==['Terminal 1','Terminal 2'], f'gap=1 插入顺序错误: {titles}'
    print(f'[1b] gap=1 inserted after first tab: tabs={titles}')
    # ---- 2) 左半区：gap=0，插到第一 Tab 之前 ----
    # 源窗口 1 现在只有 1 个 Tab，再建一个作为拖拽源。
    def mcp_new_tab():
        s=socket.socket(socket.AF_UNIX); s.settimeout(4); s.connect(SOCK)
        s.sendall((json.dumps({"id":1,"token":"t","cmd":"new_tab","args":{"window_id":1}})+"\n").encode())
        r=json.loads(s.makefile().readline()); s.close(); assert r['ok'], r
    mcp_new_tab(); time.sleep(.5)
    assert tab_counts().get(1)==2, f'源窗口补 Tab 失败: {tab_counts()}'
    off=len(log_text())
    move(*tab2); press_button()
    move_steps(*tab2,*left_hover,steps=18); time.sleep(0.4)
    newlog=log_since(off)
    assert 'tab external drop gap=0 window=window-2' in newlog, f'悬停目标 Tab 左半区未点亮 gap=0:\n{newlog}'
    if cursor_before is not None:
        cursor_left=cursor_image()
        assert cursor_left==cursor_before, f'拖拽悬停目标 Tab 左半区时鼠标指针变了: {cursor_left}'
    print('[2] left-half hover lights gap=0 line')
    release_button()
    end=time.time()+1.5
    while time.time()<end and tab_counts().get(2)!=3: time.sleep(0.05)
    tc=tab_counts(); assert tc.get(1)==1 and tc.get(2)==3, f'第二次合并 tab 数异常: {tc}'
    line=[l for l in log_text().splitlines() if 'moved tab into window=window-2' in l][-1]
    titles=re.findall(r'\("([^"]+)", \d+\)', line)
    assert len(titles)==3, f'gap=0 插入后 Tab 数异常: {titles}'
    assert titles[0] != 'Terminal 1' and titles[1:] == ['Terminal 1','Terminal 2'], \
        f'gap=0 应插到第一 Tab 之前，实际顺序: {titles}'
    print(f'[2b] gap=0 inserted before first tab: tabs={titles}')
finally:
    try: release_button()
    except Exception: pass
print('PASS: cross-window drop insertion line e2e')
PY
