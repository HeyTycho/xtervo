#!/bin/bash
set -u
BIN=${XTERVO_BIN:-/tmp/xtervo-dnd-sway}
VPTR=${XTERVO_SWAY_VPTR:-/tmp/wlr_vptr}
OUT=${XTERVO_E2E_OUT:-/tmp/sway-dnd-e2e}
case "$OUT" in /*) ;; *) OUT=$(pwd)/"$OUT" ;; esac
PASS=0 FAIL=0 SKIP=0
pass(){ PASS=$((PASS+1)); echo "PASS: $*"; }
fail(){ FAIL=$((FAIL+1)); echo "FAIL: $*"; }
skip(){ SKIP=$((SKIP+1)); echo "SKIP: $*"; }
[ -x "$BIN" ] || { echo "missing bin $BIN"; exit 1; }
[ -x "$VPTR" ] || { echo "missing wlr_vptr $VPTR"; exit 1; }
for c in sway swaymsg wayland-info python3 grim; do command -v "$c" >/dev/null 2>&1 || { echo "SKIP: missing $c"; exit 0; }; done
rm -rf "$OUT"; mkdir -p "$OUT"/{rt,home,config,cache,data,state}
chmod 700 "$OUT/rt"
cat > "$OUT/sway.conf" <<'CONF'
xwayland disable
output HEADLESS-1 resolution 1280x800
default_border none
default_floating_border none
focus_follows_mouse no
CONF
SHELL_PID=""; APP_PID=""
cleanup(){ [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true; [ -n "${SHELL_PID:-}" ] && kill -- -"$SHELL_PID" 2>/dev/null || true; }
trap cleanup EXIT
setsid env -u DISPLAY -u WAYLAND_DISPLAY -u WAYLAND_SOCKET HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 WLR_HEADLESS_OUTPUTS=1 WLR_NO_HARDWARE_CURSORS=1 dbus-run-session -- bash -c "echo \$DBUS_SESSION_BUS_ADDRESS > '$OUT/bus.env'; exec sway -c '$OUT/sway.conf' -d" >"$OUT/sway.log" 2>&1 &
SHELL_PID=$!
for _ in $(seq 1 150); do ls "$OUT"/rt/wayland-* >/dev/null 2>&1 && [ -s "$OUT/bus.env" ] && break; sleep 0.1; done
WL=$(basename "$(ls "$OUT"/rt/wayland-* 2>/dev/null | head -1)"); BUS=$(cat "$OUT/bus.env" 2>/dev/null || true)
SWAYSOCK=$(ls "$OUT"/rt/sway-ipc.*.sock 2>/dev/null | head -1 || true)
export HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" WAYLAND_DISPLAY="$WL" DBUS_SESSION_BUS_ADDRESS="$BUS" XDG_CONFIG_HOME="$OUT/config" XDG_CACHE_HOME="$OUT/cache" XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" GSETTINGS_BACKEND=memory SWAYSOCK
[ -n "${WL:-}" ] && [ -n "$SWAYSOCK" ] || { echo "FAIL: sway not started"; exit 1; }
inject(){ /usr/bin/env -u DISPLAY /tmp/wlr_vptr; }
wait_log(){ local log=$1 pat=$2 timeout=${3:-5} i=0; while [ $i -lt $((timeout*5)) ]; do grep -qF "$pat" "$log" 2>/dev/null && return 0; sleep 0.2; i=$((i+1)); done; return 1; }
new_inst(){ local d; d=$(mktemp -d /tmp/swaydnd-inst.XXXXXX); chmod 700 "$d"; echo "$d"; }
launch_app(){ local name=$1 body=$2 inst=$3; local cfg="$OUT/$name.toml" log="$OUT/$name.log"; printf 'version = 1\ntheme = "auto"\n%s\n' "$body" >"$cfg"; : >"$log"; env -u DISPLAY XTERVO_CONFIG="$cfg" XTERVO_INSTANCE_DIR="$inst" XTERVO_SINGLE_INSTANCE=1 "$BIN" --title "wl-dnd-$name" --cols 80 --rows 20 --shell /bin/cat >"$log" 2>&1 & APP_PID=$!; for _ in $(seq 1 120); do grep -q 'READY TIMING' "$log" 2>/dev/null && return 0; sleep 0.2; done; return 1; }
stop_app(){ [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true; APP_PID=""; sleep 0.4; }
click_plus(){ local x=$1 y=$2; printf 'move %s %s\nsleep 150\ndown\nsleep 120\nup\nsleep 500\n' "$x" "$y" | inject; }
ensure_two_tabs(){ local log=$1 plus_x=$2 plus_y=$3; click_plus "$plus_x" "$plus_y"; wait_log "$log" 'tabs=2' 3 && return 0; sleep 0.5; click_plus "$plus_x" "$plus_y"; wait_log "$log" 'tabs=2' 3; }
float_window(){ # window 1 at (280,190) size 720x420
    swaymsg -q '[app_id="xtervo"] floating enable' 2>/dev/null || true
    swaymsg -q '[app_id="xtervo"] resize set 720 420' 2>/dev/null || true
    swaymsg -q '[app_id="xtervo"] move position 280 190' 2>/dev/null || true
    sleep 0.5
}
run_cross(){
    local name=cross log="$OUT/cross.log" inst
    inst=$(new_inst); echo "== case cross (sway tiled) =="
    launch_app "$name" 'wayland_tab_drag_out = "off"' "$inst" || { fail "cross: app not ready"; stop_app; rm -rf "$inst"; return; }
    wait_log "$log" '[dnd] handler window=window-1 installed=true' 3 || { skip "cross: no handler"; stop_app; rm -rf "$inst"; return; }
    ensure_two_tabs "$log" 185 17 || { skip "cross: plus failed"; stop_app; rm -rf "$inst"; return; }
    env -u DISPLAY XTERVO_CONFIG="$OUT/$name.toml" XTERVO_INSTANCE_DIR="$inst" XTERVO_SINGLE_INSTANCE=1 "$BIN" --window >"$OUT/cross-secondary.log" 2>&1 &
    wait_log "$log" 'in-process window created id=window-2' 8 && wait_log "$log" '[dnd] handler window=window-2 installed=true' 5 || { fail "cross: window-2 missing"; stop_app; rm -rf "$inst"; return; }
    sleep 0.8
    printf 'move 105 17\nsleep 200\ndown\nsleep 150\nmove 120 17\nsleep 120\nmove 200 40\nsleep 120\nmove 400 150\nsleep 150\nmove 600 250\nsleep 200\nmove 800 300\nsleep 250\nmove 1000 300\nsleep 300\nup\nsleep 800\n' | inject
    sleep 0.4
    grep -qF '[dnd] start source=window-1 tab_key=' "$log" && pass "cross: start" || fail "cross: no start"
    grep -qF '[dnd] target=window-2 enter' "$log" && pass "cross: enter window-2" || fail "cross: no enter"
    grep -qF '[dnd] drop target=window-2 source=window-1' "$log" && pass "cross: drop window-2" || fail "cross: no drop"
    grep -qF '[ui] moved tab into window=window-2 panes=2' "$log" && pass "cross: moved" || fail "cross: not moved"
    grep -qF '[dnd] source=window-1 finished' "$log" && pass "cross: finished" || fail "cross: no finished"
    stop_app; rm -rf "$inst"
}
run_float_case(){ # name mode expect_teardown require_native
    local name=$1 mode=$2 expect=$3 req=$4
    local log="$OUT/$name.log" inst
    inst=$(new_inst); echo "== case $name (mode=$mode native=$req) =="
    launch_app "$name" "$mode" "$inst" || { fail "$name: app not ready"; stop_app; rm -rf "$inst"; return; }
    wait_log "$log" '[dnd] handler window=window-1 installed=true' 3 || { [ "$req" = 1 ] && { skip "$name: no handler"; stop_app; rm -rf "$inst"; return; }; }
    float_window
    ensure_two_tabs "$log" 465 207 || { skip "$name: plus failed"; stop_app; rm -rf "$inst"; return; }
    if [ "$req" = 0 ]; then
        grep -qF '[dnd] handler window=window-1 installed=true enabled=false' "$log" && pass "$name: enabled=false" || fail "$name: enabled gate"
    fi
    printf 'move 385 207\nsleep 200\ndown\nsleep 150\nmove 410 207\nsleep 120\nmove 250 500\nsleep 200\nmove 60 700\nsleep 350\nup\nsleep 1000\n' | inject
    sleep 0.5
    if [ "$req" = 1 ]; then
        grep -qF '[dnd] start source=window-1 tab_key=' "$log" && pass "$name: start" || fail "$name: no start"
        grep -qF '[dnd] source=window-1 cancelled' "$log" && pass "$name: cancelled" || fail "$name: no cancelled"
    else
        ! grep -qF '[dnd] start ' "$log" && pass "$name: native off no start" || fail "$name: native started"
    fi
    if [ "$expect" = 1 ]; then
        wait_log "$log" '[ui] moved tab into window=window-2' 5 && pass "$name: tearoff moved" || fail "$name: no tearoff"
        grep -qF 'cancelled -> tear-off' "$log" && pass "$name: cancelled->tearoff" || fail "$name: no tearoff log"
    else
        if [ "$req" = 1 ]; then
            grep -qF 'cancelled -> no tear-off' "$log" && pass "$name: off no tearoff" || fail "$name: no off log"
        else
            grep -qF '[ui] wayland tab drop outside: no tear-off' "$log" && pass "$name: legacy no tearoff" || fail "$name: no legacy log"
        fi
        ! grep -qF 'in-process window created id=window-2' "$log" && pass "$name: no new window" || fail "$name: created window"
    fi
    stop_app; rm -rf "$inst"
}
run_roundtrip(){
    local log="$OUT/roundtrip.log" inst
    inst=$(new_inst); echo "== case roundtrip (floating) =="
    launch_app roundtrip 'wayland_tab_drag_out = "single"' "$inst" || { fail "roundtrip: app not ready"; stop_app; rm -rf "$inst"; return; }
    wait_log "$log" '[dnd] handler window=window-1 installed=true' 3 || { skip "roundtrip: no handler"; stop_app; rm -rf "$inst"; return; }
    float_window
    ensure_two_tabs "$log" 465 207 || { skip "roundtrip: plus failed"; stop_app; rm -rf "$inst"; return; }
    printf 'move 385 207\nsleep 200\ndown\nsleep 150\nmove 410 207\nsleep 120\nmove 250 500\nsleep 200\nmove 60 700\nsleep 300\nmove 400 300\nsleep 350\nup\nsleep 1000\n' | inject
    sleep 0.5
    grep -qF '[dnd] target=window-1 enter' "$log" && pass "roundtrip: enter" || fail "roundtrip: no enter"
    grep -qF '[dnd] drop target=window-1 same-window' "$log" && pass "roundtrip: same-window" || fail "roundtrip: no same-window"
    grep -qF '[dnd] source=window-1 finished' "$log" && pass "roundtrip: finished" || fail "roundtrip: no finished"
    ! grep -qF 'in-process window created id=window-2' "$log" && pass "roundtrip: no tearoff" || fail "roundtrip: tearoff"
    stop_app; rm -rf "$inst"
}
run_cross
run_roundtrip
run_float_case tearoff 'wayland_tab_drag_out = "single"' 1 1
run_float_case off 'wayland_tab_drag_out = "off"' 0 1
run_float_case disabled $'wayland_tab_drag_out = "off"\nwayland_native_tab_drag = false' 0 0
echo
echo "结果：PASS=$PASS FAIL=$FAIL SKIP=$SKIP"
echo "证据：$OUT"
[ "$FAIL" -eq 0 ]
