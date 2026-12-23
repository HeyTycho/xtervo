#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Quake 模式 e2e（X11）：
#   1. 默认热键是 super+t；关闭时不注册/不抢占 super+t；
#   2. config 热更新启用后立即注册热键（无需重启）；
#   3. super+t 显示（顶部居中 70%×50%）→ 再按最小化隐藏 → 再按恢复；
#   4. 最小化隐藏态禁用 Quake：释放热键、恢复进入前几何并取消最小化；
#   5. 热更新换热键 super+t → F11 立即生效，旧键不再触发。
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
OUT=${E2E_OUT:-$ROOT/.logs/quake-mode}
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
XWIN=${XWIN_BIN:-$ROOT/target/debug/xwin}
XVFB=${E2E_XVFB:-$ROOT/.perf/xvfb/usr/bin/Xvfb}
[ -x "$XVFB" ] || XVFB=$(command -v Xvfb || true)
[ -x "$XVFB" ] || { echo "找不到 Xvfb" >&2; exit 2; }
for f in "$BIN" "$XWIN"; do [ -x "$f" ] || { echo "缺少 $f（先构建 debug 二进制）" >&2; exit 2; }; done
command -v xdpyinfo xwininfo xprop >/dev/null || { echo "缺少 X11 工具" >&2; exit 2; }
D=${E2E_DISPLAY:-:286}
if DISPLAY=$D xdpyinfo >/dev/null 2>&1; then echo "display $D 被占用" >&2; exit 2; fi
mkdir -p /tmp/.X11-unix
rm -rf "$OUT"; mkdir -p "$OUT"/{runtime,home,config,logs}; chmod 700 "$OUT/runtime"
CFG="$OUT/cfg.toml"
cat >"$CFG" <<'EOF'
version = 1
theme = "gruvbox-dark"
font_size = 15
language = "zh"
confirm_close = false
desktop_notifications = false
quake_enabled = false
quake_width = 0.7
quake_height = 0.5
EOF
cat >"$OUT/shell.sh" <<'EOF'
#!/bin/sh
printf 'QUAKE_READY\n'
while IFS= read -r line; do printf 'OUT:%s\n' "$line"; done
EOF
chmod +x "$OUT/shell.sh"
export DISPLAY=$D HOME=$OUT/home XDG_RUNTIME_DIR=$OUT/runtime XDG_CONFIG_HOME=$OUT/config
export XTERVO_CONFIG=$CFG XTERVO_LOG_DIR=$OUT/logs XTERVO_INSTANCE_DIR=$OUT/inst
export XTERVO_SINGLE_INSTANCE=0 XTERVO_SESSION=$OUT/session.json XTERVO_PROFILES=$OUT/profiles.toml
export SLINT_BACKEND=winit-software XMODIFIERS=@im=none
"$XVFB" $D -screen 0 1600x900x24 -ac -nolisten tcp >"$OUT/xvfb.log" 2>&1 & XP=$!
for _ in $(seq 1 100); do DISPLAY=$D xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
OB=$ROOT/.perf/openbox/usr/bin/openbox
if [ -x "$OB" ]; then LD_LIBRARY_PATH=$ROOT/.perf/openbox/usr/lib/x86_64-linux-gnu "$OB" >"$OUT/openbox.log" 2>&1 & OP=$!; else OP=""; fi
sleep .5
"$BIN" --cols 80 --rows 24 --title xtervo --shell /bin/sh -- "$OUT/shell.sh" >"$OUT/app.log" 2>&1 & AP=$!
cleanup(){ kill "$AP" ${OP:-} "$XP" 2>/dev/null || true; }; trap cleanup EXIT
WIN=""
for _ in $(seq 1 200); do WIN=$(xwininfo -root -tree 2>/dev/null | grep -i '"xtervo"' | head -1 | awk '{print $1}' || true); [ -n "$WIN" ] && break; sleep .05; done
[ -n "$WIN" ] || { echo "窗口未就绪" >&2; tail -30 "$OUT/app.log" >&2; exit 2; }
"$XWIN" xtervo 40 50 >/dev/null 2>&1 || true
sleep 1.0
read -r IW IH IX IY < <(xwininfo -id "$WIN" | awk '
  /Absolute upper-left X/{x=$NF} /Absolute upper-left Y/{y=$NF}
  /Width:/{w=$2} /Height:/{h=$2} END{print w, h, x, y}')
echo "[setup] win=$WIN ${IW}x${IH} at $IX,$IY"
log_count(){ grep -aFc "$1" "$OUT/app.log" 2>/dev/null || true; }
wait_log(){ local pat=$1 min=${2:-1}; for _ in $(seq 1 80); do [ "$(log_count "$pat")" -ge "$min" ] && return 0; sleep .05; done; echo "等待日志超时: $pat" >&2; tail -30 "$OUT/app.log" >&2; return 1; }
geom(){ xwininfo -id "$WIN" 2>/dev/null | awk '/Absolute upper-left X/{x=$NF} /Absolute upper-left Y/{y=$NF} /Width:/{w=$2} /Height:/{h=$2} END{print w, h, x, y}'; }
set_quake_cfg(){ python3 - "$CFG" "$1" "$2" <<'PY'
import pathlib, re, sys
p=pathlib.Path(sys.argv[1]); s=p.read_text()
key,val=sys.argv[2],sys.argv[3]
pat=re.compile(rf'(?m)^{key}\s*=.*$')
if pat.search(s):
    s=pat.sub(f'{key} = {val}', s, count=1)
else:
    s=s.rstrip()+f'\n{key} = {val}\n'
p.write_text(s)
PY
}
press_key(){ python3 - "$1" <<'PY'
import ctypes,ctypes.util,os,sys,time
key=sys.argv[1].encode()
x11=ctypes.CDLL(ctypes.util.find_library('X11')); xt=ctypes.CDLL(ctypes.util.find_library('Xtst'))
x11.XOpenDisplay.restype=ctypes.c_void_p; x11.XOpenDisplay.argtypes=[ctypes.c_char_p]
x11.XStringToKeysym.restype=ctypes.c_ulong; x11.XStringToKeysym.argtypes=[ctypes.c_char_p]
x11.XKeysymToKeycode.restype=ctypes.c_ubyte; x11.XKeysymToKeycode.argtypes=[ctypes.c_void_p,ctypes.c_ulong]
d=x11.XOpenDisplay(os.environ['DISPLAY'].encode())
kc=x11.XKeysymToKeycode(ctypes.c_void_p(d), x11.XStringToKeysym(key))
xt.XTestFakeKeyEvent(ctypes.c_void_p(d),kc,1,0); x11.XFlush(ctypes.c_void_p(d)); time.sleep(.06)
xt.XTestFakeKeyEvent(ctypes.c_void_p(d),kc,0,0); x11.XFlush(ctypes.c_void_p(d)); time.sleep(.05)
PY
}
press_super_t(){ python3 - <<'PY'
import ctypes,ctypes.util,os,time
x11=ctypes.CDLL(ctypes.util.find_library('X11')); xt=ctypes.CDLL(ctypes.util.find_library('Xtst'))
x11.XOpenDisplay.restype=ctypes.c_void_p; x11.XOpenDisplay.argtypes=[ctypes.c_char_p]
x11.XStringToKeysym.restype=ctypes.c_ulong; x11.XStringToKeysym.argtypes=[ctypes.c_char_p]
x11.XKeysymToKeycode.restype=ctypes.c_ubyte; x11.XKeysymToKeycode.argtypes=[ctypes.c_void_p,ctypes.c_ulong]
d=x11.XOpenDisplay(os.environ['DISPLAY'].encode())
def kc(name): return x11.XKeysymToKeycode(ctypes.c_void_p(d), x11.XStringToKeysym(name.encode()))
def key(k,down): xt.XTestFakeKeyEvent(ctypes.c_void_p(d),k,1 if down else 0,0); x11.XFlush(ctypes.c_void_p(d)); time.sleep(.05)
sup=kc('Super_L'); t=kc('t')
key(sup,True); key(t,True); key(t,False); key(sup,False); time.sleep(.05)
PY
}
# ---- 1) 关闭状态：super+t 不触发，也不占用 ----
wait_log '[quake] disabled; global hotkey not registered' 1
press_super_t; sleep .35
[ "$(log_count '[quake] show')" -eq 0 ] || { echo "FAIL: 禁用时 super+t 触发了 show" >&2; exit 1; }
[ "$(geom)" = "$IW $IH $IX $IY" ] || { echo "FAIL: 禁用时 super+t 改变了窗口几何: $(geom)" >&2; exit 1; }
echo "[1] disabled: super+t ignored, geometry unchanged"
# ---- 2) 热更新启用：立即注册 ----
set_quake_cfg quake_enabled true
wait_log '[quake] 全局热键 super+t 已注册' 1
echo "[2] hot-reload enable registered default super+t without restart"
# ---- 3) super+t 显示 → 几何为顶部居中 1120x450@240,0 ----
press_super_t; wait_log '[quake] show 1120x450 at 240,0' 1
sleep .25
[ "$(geom)" = "1120 450 240 0" ] || { echo "FAIL: Quake 几何异常: $(geom)（期望 1120 450 240 0）" >&2; exit 1; }
echo "[3] super+t show: $(geom)"
# ---- 4) super+t 隐藏（最小化）→ 再按恢复 ----
press_super_t; wait_log '[quake] hide (minimized)' 1; sleep .2
kill -0 "$AP" 2>/dev/null || { echo "FAIL: Quake 隐藏后进程退出" >&2; exit 1; }
press_super_t; wait_log '[quake] show 1120x450 at 240,0' 2; sleep .25
[ "$(geom)" = "1120 450 240 0" ] || { echo "FAIL: 恢复后几何异常: $(geom)" >&2; exit 1; }
echo "[4] super+t hide(process alive) + restore ok"
# ---- 5) 最小化隐藏态禁用：释放热键、取消最小化并恢复原几何 ----
press_super_t; wait_log '[quake] hide (minimized)' 2; sleep .2
set_quake_cfg quake_enabled false
wait_log '[quake] 全局热键 super+t 已释放' 1
sleep .35
G=$(geom)
[ "$G" = "$IW $IH $IX $IY" ] || { echo "FAIL: 禁用 Quake 未恢复原几何/最小化: $(geom)（期望 $IW $IH $IX $IY）" >&2; exit 1; }
MAP=$(xwininfo -id "$WIN" | awk -F': ' '/Map State/{print $2}')
[ "$MAP" = "IsViewable" ] || { echo "FAIL: 禁用 Quake 后窗口不可见: Map State=$MAP" >&2; exit 1; }
BEFORE=$(log_count '[quake] show'); press_super_t; sleep .35
[ "$(log_count '[quake] show')" -eq "$BEFORE" ] || { echo "FAIL: 禁用后 super+t 仍触发 Quake" >&2; exit 1; }
echo "[5] disable while minimized restored $G and released super+t"
# ---- 6) 热更新换键 super+t → F11：旧键不再触发，新键生效 ----
set_quake_cfg quake_hotkey '"F11"'; set_quake_cfg quake_enabled true
wait_log '[quake] 全局热键 F11 已注册' 1
BEFORE=$(log_count '[quake] show'); press_super_t; sleep .3
[ "$(log_count '[quake] show')" -eq "$BEFORE" ] || { echo "FAIL: 换键后旧 super+t 仍触发" >&2; exit 1; }
press_key F11; wait_log '[quake] show 1120x450 at 240,0' 3; sleep .2
echo "[6] hotkey switch super+t -> F11 live ok"
echo "PASS: Quake mode e2e"
