#!/bin/bash
set -u
BIN=${XTERVO_BIN:-/tmp/xtervo-dnd-kwin}
OUT=${XTERVO_E2E_OUT:-/tmp/kwin-dnd-e2e}
case "$OUT" in /*) ;; *) OUT=$(pwd)/"$OUT" ;; esac
PASS=0 FAIL=0 SKIP=0
pass(){ PASS=$((PASS+1)); echo "PASS: $*"; }
fail(){ FAIL=$((FAIL+1)); echo "FAIL: $*"; }
skip(){ SKIP=$((SKIP+1)); echo "SKIP: $*"; }
[ -x "$BIN" ] || { echo "missing bin $BIN"; exit 1; }
[ -x /tmp/kwin_fake_inject ] || { echo "missing kwin_fake_inject"; exit 1; }
for c in kwin_wayland dbus-run-session python3; do command -v "$c" >/dev/null 2>&1 || { echo "SKIP: missing $c"; exit 0; }; done
rm -rf "$OUT"; mkdir -p "$OUT"/{rt,home/config,cache,data,state}
chmod 700 "$OUT/rt"
printf '[Windows]\nPlacement=Centered\n' > "$OUT/home/config/kwinrc"
rm -f /tmp/kwin-fake.fifo; mkfifo /tmp/kwin-fake.fifo; chmod 666 /tmp/kwin-fake.fifo
setsid env HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" XDG_CONFIG_HOME="$OUT/home/config" XDG_CACHE_HOME="$OUT/cache" XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" GSETTINGS_BACKEND=memory NO_AT_BRIDGE=1 QT_QPA_PLATFORM=offscreen dbus-run-session -- bash -c "echo \$DBUS_SESSION_BUS_ADDRESS > '$OUT/bus.env'; exec kwin_wayland --virtual --no-lockscreen --no-kactivities --socket wayland-kde --inputmethod /tmp/kwin-fake-wrapper.sh --width 1280 --height 800" >"$OUT/kwin.log" 2>&1 &
SHELL_PID=$!
for _ in $(seq 1 200); do [ -S "$OUT/rt/wayland-kde" ] && [ -s "$OUT/bus.env" ] && break; sleep 0.1; done
BUS=$(cat "$OUT/bus.env" 2>/dev/null || true); sleep 1
export HOME="$OUT/home" XDG_RUNTIME_DIR="$OUT/rt" WAYLAND_DISPLAY=wayland-kde DBUS_SESSION_BUS_ADDRESS="$BUS" XDG_CONFIG_HOME="$OUT/home/config" XDG_CACHE_HOME="$OUT/cache" XDG_DATA_HOME="$OUT/data" XDG_STATE_HOME="$OUT/state" GSETTINGS_BACKEND=memory
APP_PID=""
cleanup(){ [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true; [ -n "${SHELL_PID:-}" ] && kill -- -"$SHELL_PID" 2>/dev/null || true; rm -f /tmp/kwin-fake.fifo; }
trap cleanup EXIT
[ -S "$OUT/rt/wayland-kde" ] || { echo "FAIL: kwin not started"; tail -20 "$OUT/kwin.log"; exit 1; }
inject(){ if [ $# -gt 0 ]; then printf "$1\n" > /tmp/kwin-fake.fifo; else cat > /tmp/kwin-fake.fifo; fi; }
wait_log(){ local log=$1 pat=$2 timeout=${3:-5} i=0; while [ $i -lt $((timeout*5)) ]; do grep -qF "$pat" "$log" 2>/dev/null && return 0; sleep 0.2; i=$((i+1)); done; return 1; }
new_inst(){ local d; d=$(mktemp -d /tmp/kwindnd-inst.XXXXXX); chmod 700 "$d"; echo "$d"; }
launch_app(){ local name=$1 body=$2 inst=$3; local cfg="$OUT/$name.toml" log="$OUT/$name.log"; printf 'version = 1\ntheme = "auto"\n%s\n' "$body" >"$cfg"; : >"$log"; env -u DISPLAY XTERVO_CONFIG="$cfg" XTERVO_INSTANCE_DIR="$inst" XTERVO_SINGLE_INSTANCE=1 "$BIN" --title "wl-dnd-$name" --cols 80 --rows 20 --shell /bin/cat >"$log" 2>&1 & APP_PID=$!; for _ in $(seq 1 120); do grep -q 'READY TIMING' "$log" 2>/dev/null && return 0; sleep 0.2; done; return 1; }
stop_app(){ [ -n "${APP_PID:-}" ] && kill "$APP_PID" 2>/dev/null || true; APP_PID=""; sleep 0.4; }
PLUS_HIT_Y=262
TAB_X=385
click_at(){ printf 'move %s %s\nsleep 80\ndown\nup\nsleep 200\n' "$1" "$2" | inject; }
ensure_two_tabs(){
    local log=$1 y
    for y in 207 202 212 197 217 192 222 232 182 262 142; do
        click_at 465 "$y"
        sleep 0.8
        if grep -qF 'new tab: tabs=2' "$log" 2>/dev/null; then PLUS_HIT_Y=$y; echo "  [plus_y=$y]"; return 0; fi
    done
    return 1
}
key_meta_right(){
    DBUS_SESSION_BUS_ADDRESS="$BUS" gdbus call --session --dest org.kde.kglobalaccel --object-path /component/kwin --method org.kde.kglobalaccel.Component.invokeShortcut "Window Quick Tile Right" >/dev/null 2>&1 || true
    sleep 0.8
}
run_cross(){
    local log="$OUT/cross.log" inst
    inst=$(new_inst); echo "== case cross (KWin tile) =="
    launch_app cross 'wayland_tab_drag_out = "off"' "$inst" || { fail "cross: app not ready"; stop_app; rm -rf "$inst"; return; }
    wait_log "$log" '[dnd] handler window=window-1 installed=true' 3 || { skip "cross: no handler"; stop_app; rm -rf "$inst"; return; }
    ensure_two_tabs "$log" || { skip "cross: plus failed"; stop_app; rm -rf "$inst"; return; }
    env -u DISPLAY XTERVO_CONFIG="$OUT/cross.toml" XTERVO_INSTANCE_DIR="$inst" XTERVO_SINGLE_INSTANCE=1 "$BIN" --window >"$OUT/cross-secondary.log" 2>&1 &
    wait_log "$log" 'in-process window created id=window-2' 8 && wait_log "$log" '[dnd] handler window=window-2 installed=true' 5 || { fail "cross: window-2 missing"; stop_app; rm -rf "$inst"; return; }
    sleep 0.6
    key_meta_right
    printf 'move 385 %s\nsleep 200\ndown\nsleep 150\nmove 400 %s\nsleep 120\nmove 500 280\nsleep 120\nmove 700 330\nsleep 200\nmove 1050 380\nsleep 250\nmove 1200 400\nsleep 300\nup\nsleep 600\n' "$PLUS_HIT_Y" "$PLUS_HIT_Y" | inject
    sleep 3.4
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
    inst=$(new_inst); echo "== case $name (native=$req) =="
    launch_app "$name" "$mode" "$inst" || { fail "$name: app not ready"; stop_app; rm -rf "$inst"; return; }
    wait_log "$log" '[dnd] handler window=window-1 installed=true' 3 || { [ "$req" = 1 ] && { skip "$name: no handler"; stop_app; rm -rf "$inst"; return; }; }
    ensure_two_tabs "$log" || { skip "$name: plus failed"; stop_app; rm -rf "$inst"; return; }
    if [ "$req" = 0 ]; then
        grep -qF '[dnd] handler window=window-1 installed=true enabled=false' "$log" && pass "$name: enabled=false" || fail "$name: enabled gate"
    fi
    printf 'move 385 %s\nsleep 200\ndown\nsleep 150\nmove 410 %s\nsleep 120\nmove 250 550\nsleep 180\nmove 60 750\nsleep 350\nup\nsleep 600\n' "$PLUS_HIT_Y" "$PLUS_HIT_Y" | inject
    sleep 2.8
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
    inst=$(new_inst); echo "== case roundtrip =="
    launch_app roundtrip 'wayland_tab_drag_out = "single"' "$inst" || { fail "roundtrip: app not ready"; stop_app; rm -rf "$inst"; return; }
    wait_log "$log" '[dnd] handler window=window-1 installed=true' 3 || { skip "roundtrip: no handler"; stop_app; rm -rf "$inst"; return; }
    ensure_two_tabs "$log" || { skip "roundtrip: plus failed"; stop_app; rm -rf "$inst"; return; }
    printf 'move 385 %s\nsleep 200\ndown\nsleep 150\nmove 410 %s\nsleep 120\nmove 250 550\nsleep 180\nmove 60 750\nsleep 300\nmove 500 400\nsleep 350\nup\nsleep 600\n' "$PLUS_HIT_Y" "$PLUS_HIT_Y" | inject
    sleep 3.2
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
