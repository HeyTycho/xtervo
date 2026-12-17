#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Compositor transparency gate: headless sway renders the real window over two
# solid backdrops; grim captures output pixels. opacity=1.0 must look identical
# over both backdrops; opacity=0.54 must blend both backdrops through the
# terminal background (catches opaque Slint parent/window or ignored alpha).
#
# Requirements: sway (wlroots), swaymsg, grim, dbus-run-session, python3.
# Local container example (headless sway image):
#   docker run --rm --security-opt seccomp=unconfined -w /w -v "$PWD:/w" \
#     xtervo-ime-sway:latest ./scripts/e2e_compositor_alpha.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
BIN=${XTERVO_BIN:-$ROOT/target/debug/xtervo}
OUT=${ALPHA_E2E_OUT:-$ROOT/target/compositor-alpha-e2e}
[[ -x "$BIN" ]] || { echo "missing executable XTERVO_BIN=$BIN" >&2; exit 2; }
for c in sway swaymsg grim dbus-run-session python3; do
    command -v "$c" >/dev/null 2>&1 || { echo "missing required tool: $c (fail closed)" >&2; exit 2; }
done
rm -rf "$OUT"
mkdir -p "$OUT"/{rt,home,config,cache,data,state,shots}
chmod 700 "$OUT/rt"

cat >"$OUT/sway.conf" <<'CONF'
xwayland disable
output HEADLESS-1 resolution 900x700
default_border none
default_floating_border none
focus_follows_mouse no
CONF

SWAY_ENV=(
    HOME="$OUT/home"
    XDG_RUNTIME_DIR="$OUT/rt"
    XDG_CONFIG_HOME="$OUT/config"
    XDG_CACHE_HOME="$OUT/cache"
    XDG_DATA_HOME="$OUT/data"
    XDG_STATE_HOME="$OUT/state"
    GSETTINGS_BACKEND=memory
    NO_AT_BRIDGE=1
    WLR_BACKENDS=headless
    WLR_RENDERER=pixman
    WLR_LIBINPUT_NO_DEVICES=1
    WLR_HEADLESS_OUTPUTS=1
    WLR_NO_HARDWARE_CURSORS=1
)
APP_PID=""
SWAY_PID=""
cleanup() {
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null || true
    [ -n "$SWAY_PID" ] && kill "$SWAY_PID" 2>/dev/null || true
    wait 2>/dev/null || true
}
trap cleanup EXIT

env -u DISPLAY -u WAYLAND_DISPLAY -u WAYLAND_SOCKET "${SWAY_ENV[@]}" \
    dbus-run-session -- sway --unsupported-gpu -c "$OUT/sway.conf" -d \
    >"$OUT/sway.log" 2>&1 &
SWAY_PID=$!
for _ in $(seq 1 150); do
    ls "$OUT"/rt/wayland-* >/dev/null 2>&1 && ls "$OUT"/rt/sway-ipc.*.sock >/dev/null 2>&1 && break
    if ! kill -0 "$SWAY_PID" 2>/dev/null; then
        echo "sway exited before ready; log:" >&2; tail -30 "$OUT/sway.log" >&2; exit 3
    fi
    sleep 0.1
done
WL=$(basename "$(ls "$OUT"/rt/wayland-* 2>/dev/null | head -1)")
SWAYSOCK=$(ls "$OUT"/rt/sway-ipc.*.sock 2>/dev/null | head -1 || true)
[[ -n "$WL" && -n "$SWAYSOCK" ]] || { echo "sway did not become ready" >&2; tail -30 "$OUT/sway.log" >&2; exit 3; }

export HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" WAYLAND_DISPLAY="$WL" \
    XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" \
    XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" SWAYSOCK

swaymsg output HEADLESS-1 bg "#ff0000" solid_color >/dev/null
swaymsg output HEADLESS-1 bg "#0000ff" solid_color >/dev/null

png_pixel() {
    python3 - "$1" <<'PY'
import struct, sys, zlib
data = open(sys.argv[1], "rb").read()
assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
pos = 8; idat = b""; w = h = ctype = None
while pos < len(data):
    ln = struct.unpack(">I", data[pos:pos+4])[0]
    tag = data[pos+4:pos+8]; payload = data[pos+8:pos+8+ln]; pos += 12 + ln
    if tag == b"IHDR":
        w, h, depth, ctype, _, _, interlace = struct.unpack(">IIBBBBB", payload)
        assert depth == 8 and interlace == 0, (depth, interlace)
    elif tag == b"IDAT":
        idat += payload
    elif tag == b"IEND":
        break
raw = zlib.decompress(idat)
bpp = {2: 3, 6: 4, 0: 1}[ctype]
stride = w * bpp
rows = []
prev = bytearray(stride)
p = 0
for _y in range(h):
    f = raw[p]; p += 1
    cur = bytearray(raw[p:p+stride]); p += stride
    for i in range(stride):
        a = cur[i-bpp] if i >= bpp else 0
        b = prev[i]
        c = prev[i-bpp] if i >= bpp else 0
        if f == 1: cur[i] = (cur[i] + a) & 255
        elif f == 2: cur[i] = (cur[i] + b) & 255
        elif f == 3: cur[i] = (cur[i] + ((a + b) >> 1)) & 255
        elif f == 4:
            pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2*c)
            pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
            cur[i] = (cur[i] + pr) & 255
    rows.append(cur); prev = cur
x, y = 0, 0
px = rows[y]
if ctype == 6: r, g, b, a = px[0:4]
elif ctype == 2: r, g, b = px[0:3]; a = 255
else: r = g = b = px[0]; a = 255
print(f"{r} {g} {b} {a}")
PY
}

sample() {
    local x=$1 y=$2 out=$3
    grim -g "$x,$y 1x1" "$out" >/dev/null 2>&1
    png_pixel "$out"
}

run_case() {
    local name=$1 opacity=$2 bg=$3 color=$4
    swaymsg output HEADLESS-1 bg "$color" solid_color >/dev/null
    sleep 0.25
    cat >"$OUT/cfg-$name.toml" <<CFG
version = 1
theme = "github-dark"
font_size = 13
background_opacity = $opacity
background_image = ""
CFG
    local log="$OUT/$name.log"
    env -u DISPLAY XTERVO_CPU=1 SLINT_BACKEND=${ALPHA_E2E_SLINT_BACKEND:-winit-skia} \
        XTERVO_CONFIG="$OUT/cfg-$name.toml" \
        XTERVO_INSTANCE_DIR="$OUT/inst-$name" XTERVO_SINGLE_INSTANCE=0 \
        XTERVO_LOG_DIR="$OUT/logs-$name" \
        "$BIN" --title "alpha-$name" --cols 80 --rows 24 \
        --shell /bin/sh -- -c 'printf "alpha-test\n"; sleep 120' >"$log" 2>&1 &
    APP_PID=$!
    local title_filter="[title=\"alpha-$name\"]"
    local wid=""
    for _ in $(seq 1 100); do
        wid=$(swaymsg -t get_tree 2>/dev/null | python3 -c '
import json,sys
d=json.load(sys.stdin)
def walk(n):
    if n.get("name")==sys.argv[1] and n.get("type") in ("con", "floating_con") and n.get("rect",{}).get("width",0)>200:
        print(n.get("rect",{}).get("x"), n.get("rect",{}).get("y"), n.get("rect",{}).get("width"), n.get("rect",{}).get("height"))
        raise SystemExit(0)
    for c in n.get("nodes",[])+n.get("floating_nodes",[]): walk(c)
try: walk(d)
except SystemExit: pass
' "alpha-$name" 2>/dev/null || true)
        [ -n "$wid" ] && break
        kill -0 "$APP_PID" 2>/dev/null || { echo "app exited early ($name)" >&2; tail -20 "$log" >&2; return 1; }
        sleep 0.15
    done
    [ -n "$wid" ] || { echo "window not found for $name" >&2; tail -20 "$log" >&2; return 1; }
    swaymsg "[title=\"alpha-$name\"] floating enable" >/dev/null 2>&1 || true
    swaymsg "[title=\"alpha-$name\"] resize set 700 430" >/dev/null 2>&1 || true
    swaymsg "[title=\"alpha-$name\"] move position 100 100" >/dev/null 2>&1 || true
    sleep 1.5
    read -r wx wy ww wh <<<"$(swaymsg -t get_tree 2>/dev/null | python3 -c '
import json,sys
d=json.load(sys.stdin)
def walk(n):
    if n.get("name")==sys.argv[1] and n.get("type") in ("con", "floating_con") and n.get("rect",{}).get("width",0)>200:
        r=n.get("rect",{}); print(r.get("x",0), r.get("y",0), r.get("width",0), r.get("height",0)); raise SystemExit(0)
    for c in n.get("nodes",[])+n.get("floating_nodes",[]): walk(c)
try: walk(d)
except SystemExit: pass
' "alpha-$name" | head -1)"
    [ -n "${ww:-}" ] && [ "$ww" -gt 200 ] && [ "$wh" -gt 150 ] || { echo "window geometry invalid for $name: '$wx $wy $ww $wh'" >&2; swaymsg -t get_tree > "$OUT/tree-debug.json" 2>&1 || true; python3 -c 'import json,sys
try:
 d=json.load(open(sys.argv[1]))
except Exception as e:
 print("tree-read-error",e); raise SystemExit
def walk(n):
 if n.get("name") or n.get("app_id"): print(repr(n.get("name")), repr(n.get("app_id")), n.get("type"), n.get("rect"))
 for c in n.get("nodes",[])+n.get("floating_nodes",[]): walk(c)
walk(d)' "$OUT/tree-debug.json" >&2; tail -20 "$log" >&2; return 1; }
    local sx=$((wx + ww * 3 / 4))
    local sy=$((wy + wh / 2))
    local ptr="#ff0000"; [ "$bg" = blue ] && ptr="#0000ff"
    # Verify the compositor backdrop itself at top-left outside the floating window.
    read -r br bgc bb ba <<<"$(sample 10 10 "$OUT/shots/$name-backdrop.png")"
    read -r r g b a <<<"$(sample "$sx" "$sy" "$OUT/shots/$name-pane.png")"
    echo "$r $g $b $a" >"$OUT/$name-pane.txt"
    echo "PASS sample: $name opacity=$opacity bg=$bg backdrop=($br,$bgc,$bb) pane=($r,$g,$b,$a) at $sx,$sy"
    if [ "$bg" = red ]; then
        [[ "$br" -gt 200 && "$bgc" -lt 60 && "$bb" -lt 60 ]] || { echo "FAIL: red backdrop not visible ($br,$bgc,$bb)" >&2; return 1; }
    else
        [[ "$bb" -gt 200 && "$br" -lt 60 && "$bgc" -lt 60 ]] || { echo "FAIL: blue backdrop not visible ($br,$bgc,$bb)" >&2; return 1; }
    fi
    kill "$APP_PID" 2>/dev/null || true; wait "$APP_PID" 2>/dev/null || true; APP_PID=""
}

run_case opaque-red 1.0 red "#ff0000"
run_case opaque-blue 1.0 blue "#0000ff"
run_case alpha-red 0.54 red "#ff0000"
run_case alpha-blue 0.54 blue "#0000ff"

read -r or_ og ob oa <<<"$(cat "$OUT/opaque-red-pane.txt")"
read -r or2 og2 ob2 oa2 <<<"$(cat "$OUT/opaque-blue-pane.txt")"
read -r ar ag ab aa <<<"$(cat "$OUT/alpha-red-pane.txt")"
read -r ab2 ag2 ab3 aa2 <<<"$(cat "$OUT/alpha-blue-pane.txt")"

python3 - "$or_ $og $ob" "$or2 $og2 $ob2" "$ar $ag $ab" "$ab2 $ag2 $ab3" <<'PY'
import sys
def parse(s): return tuple(int(x) for x in s.split()[:3])
op_r, op_b, al_r, al_b = map(parse, sys.argv[1:5])
opaque_diff = sum(abs(a-b) for a,b in zip(op_r, op_b))
assert opaque_diff <= 2, f"opacity=1.0 differs across backdrops: red={op_r} blue={op_b} diff={opaque_diff}"
# theme bg #0d1117 opaque (~13,17,23); reject transparent/blank capture.
assert 0 <= op_r[0] <= 40 and 0 <= op_r[1] <= 40 and 0 <= op_r[2] <= 50, f"opaque pane pixel not github-dark: {op_r}"
blend_diff = sum(abs(a-b) for a,b in zip(al_r, al_b))
assert blend_diff >= 120, f"opacity=0.54 did not blend backdrops: red-bg={al_r} blue-bg={al_b} diff={blend_diff}"
assert al_r[0] > 70 and al_r[2] < 60, f"opacity=0.54 over red not reddish: {al_r}"
assert al_b[2] > 70 and al_b[0] < 60, f"opacity=0.54 over blue not bluish: {al_b}"
print(f"PASS compositor alpha: opaque={op_r} diff={opaque_diff}; alpha54 red-bg={al_r} blue-bg={al_b} diff={blend_diff}")
PY
echo "PASS compositor alpha e2e (artifacts: $OUT)"
