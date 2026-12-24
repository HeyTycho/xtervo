#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# XTERVO_GPU_NATIVE=1 vertical-slice acceptance on an isolated Xvfb display.
#
# Runs real app processes on one isolated Xvfb display:
#   1. cpu        - SLINT_BACKEND=winit-software, CPU terminal framebuffer
#   2. gpu        - default GPU-native path (no XTERVO_GPU_NATIVE override;
#                   SLINT_WGPU_CPU=1 by default for llvmpipe; set
#                   XTERVO_E2E_FORCE_CPU_ADAPTER=0 + NVIDIA/AMD ICD for hardware)
#   3. fallback   - GPU requested but no WGPU device, must stay CPU
#   4. opacity0 / opacity54 / opacity99 - GPU-native translucent default
#                   background produces exact premultiplied snapshot alpha/color
#                   (github-dark #0d1117)
#   5. bgimage    - red SVG wallpaper + opacity=0.5 must blend through the
#                   GPU-native translucent pane
#
# Then diffs the terminal region of take_snapshot() between CPU and GPU
# (screen threshold + per-static-row ink + dynamic-row presence + exact Sixel
# pixel/upload checks), verifies the raw RGBA readback is opaque, and checks
# GPU logs for draw calls / atlas uploads / frame counters / pinned font.
#
# Never uses the user's :1 display. Defaults to :77 and refuses a busy display.
#
# Usage:
#   XTERVO_BIN=target/debug/xtervo scripts/e2e_gpu_native.sh
#   XTERVO_BIN=/abs/path/xtervo DISPLAY_NUM=:78 scripts/e2e_gpu_native.sh
#
# Output: $XTERVO_GPU_NATIVE_OUT (default <workspace>/target/gpu-native-e2e)
#   cpu/ gpu/ fallback/  app.log + snap.before.ppm
#   gpu/offscreen-*.ppm + .rgba   direct GPU target readback (alpha evidence)
#   summary.txt / diff.txt / *.png
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "$root"

display="${DISPLAY_NUM:-:77}"
if [[ "$display" == ":1" || "$display" == ":1.0" ]]; then
    echo "refusing to use the user's :1 display" >&2
    exit 2
fi
if [[ ! "$display" =~ ^:[0-9]+$ ]]; then
    echo "DISPLAY_NUM must look like :77 (got '$display')" >&2
    exit 2
fi
if [[ -e "/tmp/.X11-unix/X${display#:}" ]]; then
    echo "display $display is already in use; refusing to touch it" >&2
    exit 2
fi

mkdir -p /tmp/.X11-unix 2>/dev/null || true
out="${XTERVO_GPU_NATIVE_OUT:-$root/target/gpu-native-e2e}"
rm -rf "$out"
mkdir -p "$out"/{cpu,gpu,fallback,opacity0,opacity54,opacity99,bgimage,config,cache}

bin="${XTERVO_BIN:-$root/target/debug/xtervo}"
if [[ ! -x "$bin" ]]; then
    echo "XTERVO_BIN=$bin is not executable; build it first (cargo build -p xtervo-app --bin xtervo)" >&2
    exit 2
fi

# Worktrees do not carry the gitignored .tmp-gpu-agent/.perf downloads;
# resolve them from the main worktree root as well.
common_root="$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")"
xvfb="${XTERVO_XVFB:-}"
if [[ -z "$xvfb" ]]; then
    for candidate in \
        "$(command -v Xvfb 2>/dev/null || true)" \
        "$root/.xvfb-local/usr/bin/Xvfb" \
        "$root/.perf/xvfb/usr/bin/Xvfb" \
        "$root/.tmp-gpu-agent/xvfb/usr/bin/Xvfb" \
        "$common_root/.xvfb-local/usr/bin/Xvfb" \
        "$common_root/.perf/xvfb/usr/bin/Xvfb" \
        "$common_root/.tmp-gpu-agent/xvfb/usr/bin/Xvfb"; do
        if [[ -n "$candidate" && -x "$candidate" ]]; then
            xvfb="$candidate"
            break
        fi
    done
fi
if [[ -z "$xvfb" ]]; then
    echo "Xvfb not found: install it or set XTERVO_XVFB" >&2
    exit 2
fi

cat >"$out/fixture.sh" <<'FIXTURE'
#!/bin/sh
printf '\033[2J\033[H\033[?25l'
printf '\033[1;97mXTERVO GPU NATIVE FIXTURE\033[0m\n'
printf 'ascii: The quick brown fox 0123456789\n'
printf '\033[31mred\033[0m \033[42mgreen-bg\033[0m \033[4munderline\033[0m \033[2mdim\033[0m \033[8mhidden\033[0m\n'
printf 'CJK: \344\275\240\345\245\275\344\270\226\347\225\214 \346\227\245\346\234\254\350\252\236\n'
printf 'symbols: \342\230\203 \342\230\205 \342\231\245\n'
printf '\033[41m  RED-BG  \033[0m \033[44m  BLUE-BG  \033[0m END\n'
# 80x6 solid red Sixel: one below-text image, parsed after the first frame.
printf '\033Pq#0;2;100;0;0#0~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~\033\\'
printf '\nIMAGE-AFTER\n'
sleep 1
# 稀疏 TUI 更新：只改第 1 行与第 24 行，中间行保持不动。旧版 GPU-native
# 按分离 damage rect 过滤文字、却按外接矩形清屏，会逐步擦掉中间静态行。
i=0
while [ "$i" -lt 60 ]; do
    printf '\033[1;1H\033[1;97mTOP-FRAME-%03d sparse-update\033[K' "$i"
    printf '\033[24;1H\033[2;37mBOTTOM-STATUS-%03d static-gap-lines\033[K' "$i"
    i=$((i + 1))
    sleep 0.05
done
printf '\033[1;1H\033[1;97mTOP-FINAL sparse-update\033[K'
printf '\033[24;1H\033[2;37mBOTTOM-FINAL static-gap-lines\033[K'
sleep 300
FIXTURE
chmod +x "$out/fixture.sh"

"$xvfb" "$display" -screen 0 1600x900x24 -nolisten tcp >"$out/xvfb.log" 2>&1 &
xvfb_pid=$!
cleanup() {
    kill "$xvfb_pid" 2>/dev/null || true
    wait "$xvfb_pid" 2>/dev/null || true
}
trap cleanup EXIT

for _ in $(seq 1 100); do
    DISPLAY="$display" xdpyinfo >/dev/null 2>&1 && break
    if ! kill -0 "$xvfb_pid" 2>/dev/null; then
        echo "Xvfb exited before becoming ready; log: $out/xvfb.log" >&2
        exit 3
    fi
    sleep 0.1
done
DISPLAY="$display" xdpyinfo >/dev/null 2>&1 || {
    echo "Xvfb on $display did not become ready; log: $out/xvfb.log" >&2
    exit 3
}

run_app() {
    local mode="$1"
    shift
    mkdir -p "$out/$mode" "$out/$mode/runtime" "$out/$mode/state"
    chmod 700 "$out/$mode/runtime"
    local cpu_adapter=()
    if [ "${XTERVO_E2E_FORCE_CPU_ADAPTER:-1}" != "0" ]; then
        cpu_adapter=(SLINT_WGPU_CPU=1)
    fi
    set +e
    env -u SLINT_BACKEND -u XTERVO_GPU -u XTERVO_GPU_NATIVE -u SLINT_WGPU_CPU \
        DISPLAY="$display" "${cpu_adapter[@]}" \
        XTERVO_CONFIG="$out/config/cfg-$mode.toml" \
        XTERVO_LOG_DIR="$out/$mode" \
        XTERVO_SINGLE_INSTANCE=0 \
        XTERVO_SESSION="$out/$mode/session.json" \
        XDG_CONFIG_HOME="$out/config" \
        XDG_DATA_HOME="$out/config" \
        XDG_CACHE_HOME="$out/cache" \
        XDG_RUNTIME_DIR="$out/$mode/runtime" \
        XDG_STATE_HOME="$out/$mode/state" \
        "$@" \
        timeout 60 "$bin" --shell "$out/fixture.sh" --cols 80 --rows 24 \
        --title "gpu-native-$mode" >"$out/$mode/app.log" 2>&1
    local rc=$?
    set -e
    if [[ $rc -ne 0 ]]; then
        echo "app mode=$mode exited rc=$rc; app.log tail:" >&2
        tail -60 "$out/$mode/app.log" >&2 || true
        exit 4
    fi
}

# 非对称主题（github-dark bg=#0d1117）用于发现 R/B 通道互换；所有路径
# 都使用同一主题，稀疏更新循环结束后再在 15s 统一快照（内容确定）。
for mode in cpu gpu fallback; do
    printf 'version = 1\ntheme = "github-dark"\nfont_family = "JetBrains Mono"\nbackground_opacity = 1.0\n' \
        >"$out/config/cfg-$mode.toml"
done
printf 'version = 1\ntheme = "github-dark"\nfont_family = "JetBrains Mono"\nbackground_opacity = 0.54\n' \
    >"$out/config/cfg-opacity54.toml"
printf 'version = 1\ntheme = "github-dark"\nfont_family = "JetBrains Mono"\nbackground_opacity = 0.0\n' \
    >"$out/config/cfg-opacity0.toml"
printf 'version = 1\ntheme = "github-dark"\nfont_family = "JetBrains Mono"\nbackground_opacity = 0.99\n' \
    >"$out/config/cfg-opacity99.toml"
cat >"$out/config/bg.svg" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#ff0000"/></svg>
SVG
printf 'version = 1\ntheme = "github-dark"\nfont_family = "JetBrains Mono"\nbackground_image = "%s/config/bg.svg"\nbackground_opacity = 0.5\nbackground_dim = 0.0\n' "$out" \
    >"$out/config/cfg-bgimage.toml"

echo "running CPU baseline on isolated display $display"
run_app cpu SLINT_BACKEND=winit-software XTERVO_GPU_SNAPSHOT_DELAY_MS=15000 \
    XTERVO_GPU_SNAPSHOT="$out/cpu/snap" XTERVO_GPU_SNAPSHOT_EXIT=1

echo "running default GPU-native path (no XTERVO_GPU_NATIVE override; WGPU30)"
# llvmpipe can take ~2.5s to present its first WGPU frame; give the imported
# texture time to be sampled before take_snapshot.
run_app gpu XTERVO_GPU_NATIVE_DEBUG=1 \
    XTERVO_GPU_SNAPSHOT_DELAY_MS=15000 \
    XTERVO_GPU_NATIVE_DUMP="$out/gpu/offscreen" \
    XTERVO_GPU_SNAPSHOT="$out/gpu/snap" XTERVO_GPU_SNAPSHOT_EXIT=1

echo "running failure path (GPU requested, no WGPU device)"
run_app fallback XTERVO_GPU_NATIVE=1 SLINT_BACKEND=winit-software \
    XTERVO_GPU_SNAPSHOT_DELAY_MS=15000 \
    XTERVO_GPU_SNAPSHOT="$out/fallback/snap" XTERVO_GPU_SNAPSHOT_EXIT=1

for spec in "opacity0 0" "opacity54 54" "opacity99 99"; do
    set -- $spec
    echo "running $1 with GPU-native translucent default background"
    run_app "$1" XTERVO_GPU_NATIVE=1 \
        XTERVO_GPU_SNAPSHOT_DELAY_MS=15000 \
        XTERVO_GPU_SNAPSHOT="$out/$1/snap" XTERVO_GPU_SNAPSHOT_EXIT=1
done

echo "running background image + opacity=50% (GPU-native translucent pane)"
run_app bgimage XTERVO_GPU_NATIVE=1 \
    XTERVO_GPU_SNAPSHOT_DELAY_MS=15000 \
    XTERVO_GPU_SNAPSHOT="$out/bgimage/snap" XTERVO_GPU_SNAPSHOT_EXIT=1

fail=0
fail_msg() { echo "FAIL: $*" >&2; fail=1; }

# --- GPU path must be real and counted -------------------------------------
gpu_snapshot_line=$(grep -h "\[gpu-snapshot\] path=.*gpu/snap" "$out/gpu/app.log" || true)
[[ -n "$gpu_snapshot_line" ]] || fail_msg "GPU run has no take_snapshot log line"

native_frames=$(sed -n 's/.*gpu_native_frames=\([0-9]*\).*/\1/p' <<<"$gpu_snapshot_line" | head -1)
native_draws=$(sed -n 's/.* draw_calls=\([0-9]*\).*/\1/p' <<<"$gpu_snapshot_line" | head -1)
native_nonbg=$(sed -n 's/.* nonbg=\([0-9]*\).*/\1/p' <<<"$gpu_snapshot_line" | head -1)
# 慢的 2-core runner 上 llvmpipe 会合并稀疏更新（实测 3 帧也能到最终状态）；
# 这里只要求至少有首帧+一次更新，静态行/动态行墨迹与 partial-vs-full 契约负责兜底。
if [[ -z "${native_frames:-}" || "$native_frames" -lt 2 ]]; then
    fail_msg "GPU run produced too few GPU-native frames for sparse updates (gpu_native_frames=${native_frames:-missing})"
fi
# 非对称主题背景 #0d1117 必须原样到达 GPU（R/B 互换会变成 #ff0d1117 对应像素）。
if ! grep -q "top=#ff17110d" <<<"$gpu_snapshot_line"; then
    fail_msg "GPU snapshot background is not github-dark #0d1117 (R/B swap?): $gpu_snapshot_line"
fi
cpu_snapshot_line=$(grep -h "\[gpu-snapshot\] path=.*cpu/snap" "$out/cpu/app.log" || true)
if ! grep -q "top=#ff17110d" <<<"$cpu_snapshot_line"; then
    fail_msg "CPU snapshot background is not github-dark #0d1117: $cpu_snapshot_line"
fi
if [[ -z "${native_draws:-}" || "$native_draws" -lt 1 ]]; then
    fail_msg "GPU run reported no draw calls"
fi
if [[ -z "${native_nonbg:-}" || "$native_nonbg" -lt 1000 ]]; then
    fail_msg "GPU snapshot is effectively empty (nonbg=${native_nonbg:-missing})"
fi
grep -q "\[gpu-native\] pane=.*draw_calls=" "$out/gpu/app.log" || \
    fail_msg "GPU run has no [gpu-native] frame log"
grep -q 'JetBrainsMono' "$out/gpu/app.log" || \
    fail_msg "GPU run did not load pinned test font JetBrainsMono"
grep -Eq '(^| )image_quads=1( |$)' "$out/gpu/app.log" || \
    fail_msg "GPU Scene did not compose the Frame.images Sixel quad"
grep -Eq '(^| )image_uploads_total=1( |$)' "$out/gpu/app.log" || \
    fail_msg "GPU image registry did not upload the source exactly once"
# Cumulative registry uploads (snapshot line), independent of which frame
# happens to be the last one.
gpu_snapshot_line=$(grep -h "\[gpu-snapshot\] path=.*gpu/snap" "$out/gpu/app.log" || true)
native_image_uploads=$(sed -n 's/.* image_uploads=\([0-9]*\).*/\1/p' <<<"$gpu_snapshot_line" | head -1)
if [[ -z "${native_image_uploads:-}" || "$native_image_uploads" != "1" ]]; then
    fail_msg "GPU image registry reported cumulative uploads=${native_image_uploads:-missing} (want exactly 1)"
fi
grep -q "gpu-native\] 失败" "$out/gpu/app.log" && \
    fail_msg "GPU run reported an unexpected failure fallback"

# Direct offscreen readback: PPM + raw RGBA (alpha proof)
rgba=$(find "$out/gpu" -maxdepth 1 -name 'offscreen-*.ppm.rgba' | head -1)
if [[ -z "$rgba" ]]; then
    fail_msg "no raw RGBA readback artifact (XTERVO_GPU_NATIVE_DUMP)"
else
    alpha=$(python3 - "$rgba" <<'PY'
import sys
from pathlib import Path
data = Path(sys.argv[1]).read_bytes()
alphas = data[3::4]
print(f"min={min(alphas)} max={max(alphas)} non255={sum(a != 255 for a in alphas)} count={len(alphas)}")
PY
)
    echo "offscreen alpha: $alpha" | tee "$out/alpha.txt"
    grep -q "min=255 max=255 non255=0" "$out/alpha.txt" || \
        fail_msg "GPU target has non-opaque pixels: $alpha"
fi

# --- Failure path must stay CPU, not fake GPU ------------------------------
if grep -q "\[gpu-native\] pane=" "$out/fallback/app.log"; then
    fail_msg "fallback run claimed GPU-native frames without a WGPU device"
fi
if grep -q "gpu_native_frames=[1-9]" "$out/fallback/app.log"; then
    fail_msg "fallback snapshot reported GPU-native frames"
fi

# --- opacity matrix (0 / 0.54 / 0.99) must use GPU-native -------------------
# github-dark bg=#0d1117; expected Slint-premultiplied RGBA keys computed from
# the same rounding as Slint's rgba_to_premultiplied_rgba.
for spec in "opacity0 #00000000" "opacity54 #8a0c0907" "opacity99 #fc17110d"; do
    set -- $spec
    mode=$1; expected=$2
    opacity_snap=$(grep -h "\[gpu-snapshot\] path=.*$mode/snap" "$out/$mode/app.log" || true)
    if [[ -z "$opacity_snap" ]]; then
        fail_msg "$mode run has no take_snapshot log line"
        continue
    fi
    opacity_frames=$(sed -n 's/.*gpu_native_frames=\([0-9]*\).*/\1/p' <<<"$opacity_snap" | head -1)
    if [[ -z "${opacity_frames:-}" || "$opacity_frames" -lt 1 ]]; then
        fail_msg "$mode run did not produce GPU-native frames: $opacity_snap"
    fi
    if ! grep -q "\[gpu-native\] pane=" "$out/$mode/app.log"; then
        fail_msg "$mode run has no [gpu-native] pane frame log"
    fi
    if grep -q "gpu-native\] 失败" "$out/$mode/app.log"; then
        fail_msg "$mode run unexpectedly fell back from GPU-native"
    fi
    if ! grep -q "top=$expected" <<<"$opacity_snap"; then
        fail_msg "$mode snapshot top != expected $expected: $opacity_snap"
    fi
    opacity_nonbg=$(sed -n 's/.* nonbg=\([0-9]*\).*/\1/p' <<<"$opacity_snap" | head -1)
    if [[ -z "${opacity_nonbg:-}" || "$opacity_nonbg" -lt 1000 ]]; then
        fail_msg "$mode snapshot terminal content appears empty (nonbg=${opacity_nonbg:-missing})"
    fi
done

# --- background image + opacity: GPU-native pane must blend over the image ---
bgimage_snap=$(grep -h "\[gpu-snapshot\] path=.*bgimage/snap" "$out/bgimage/app.log" || true)
if [[ -z "$bgimage_snap" ]]; then
    fail_msg "bgimage run has no take_snapshot log line"
else
    bgimage_frames=$(sed -n 's/.*gpu_native_frames=\([0-9]*\).*/\1/p' <<<"$bgimage_snap" | head -1)
    if [[ -z "${bgimage_frames:-}" || "$bgimage_frames" -lt 1 ]]; then
        fail_msg "bgimage run did not produce GPU-native frames: $bgimage_snap"
    fi
    if ! grep -q "\[gpu-native\] pane=" "$out/bgimage/app.log"; then
        fail_msg "bgimage run has no [gpu-native] pane frame log"
    fi
    if grep -q "gpu-native\] 失败" "$out/bgimage/app.log"; then
        fail_msg "bgimage run unexpectedly fell back from GPU-native"
    fi
    if ! python3 - "$bgimage_snap" <<'PY'
import sys
line = sys.argv[1]
key = line.split("top=#", 1)[1].split()[0].strip()
v = int(key, 16)
r, g, b, a = v & 0xff, (v >> 8) & 0xff, (v >> 16) & 0xff, (v >> 24) & 0xff
# solid red SVG behind 50% github-dark terminal background: expected blend is
# ~rgb(134,9,12); reject both pure red (pane missing) and opaque github-dark.
ok = a == 0xff and 110 <= r <= 170 and 0 <= g <= 40 and 0 <= b <= 40
print(f"bgimage_top: #{key} r={r} g={g} b={b} a={a} ok={ok}")
sys.exit(0 if ok else 1)
PY
    then
        fail_msg "background image did not blend through transparent terminal pane: $bgimage_snap"
    fi
fi

# --- Pixel diff (terminal region only; tab bar excluded) -------------------
if ! python3 - "$out" <<'PY' | tee "$out/diff.txt"
import re
import struct
import sys
import zlib
from pathlib import Path

out = Path(sys.argv[1])

def read_ppm(path):
    data = path.read_bytes()
    assert data[:2] == b"P6", f"{path} is not binary PPM"
    fields = []
    i = 2
    while len(fields) < 3:
        while i < len(data) and data[i:i+1].isspace():
            i += 1
        j = i
        while j < len(data) and not data[j:j+1].isspace():
            j += 1
        fields.append(int(data[i:j]))
        i = j
    i += 1
    w, h, _ = fields
    return w, h, data[i:i + w * h * 3]

def write_png(path, w, h, rgb):
    raw = b"".join(b"\x00" + rgb[y*w*3:(y+1)*w*3] for y in range(h))
    def chunk(tag, payload):
        body = struct.pack(">I", len(payload)) + tag + payload
        return body + struct.pack(">I", zlib.crc32(tag + payload) & 0xffffffff)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 6))
        + chunk(b"IEND", b"")
    )

def red_pixels(rgb):
    return sum(
        1 for k in range(0, len(rgb), 3)
        if rgb[k] > 180 and rgb[k+1] < 90 and rgb[k+2] < 90
    )

def terminal_geometry(gpu_log_path, w, h):
    text = gpu_log_path.read_text(errors="replace")
    m = re.search(r"\[gpu-native\].*?target=(\d+)x(\d+)", text)
    if not m:
        raise SystemExit("FAIL: cannot parse terminal target geometry from gpu app.log")
    term_w, term_h = int(m.group(1)), int(m.group(2))
    if term_w != w or term_h > h or term_h <= 0:
        raise SystemExit(
            f"FAIL: terminal geometry {term_w}x{term_h} incompatible with snapshot {w}x{h}"
        )
    return h - term_h, term_h

def region_stats(cpu, gpu, top):
    w, h = cpu[0], cpu[1]
    a, b = cpu[2], gpu[2]
    total = diff = sum_abs = over8 = 0
    ink_a = ink_b = ink_both = 0
    for y in range(top, h):
        row = y * w * 3
        for x in range(w):
            i = row + x * 3
            pa, pb = a[i:i+3], b[i:i+3]
            d = abs(pa[0]-pb[0]) + abs(pa[1]-pb[1]) + abs(pa[2]-pb[2])
            total += 1
            sum_abs += d
            diff += d != 0
            over8 += d > 8
            ca = sum(pa) < 390
            cb = sum(pb) < 390
            ink_a += ca
            ink_b += cb
            ink_both += ca and cb
    iou = ink_both / max(1, ink_a + ink_b - ink_both)
    return {
        "w": w, "h": h - top, "total": total, "diff": diff,
        "ratio": diff / total, "mae": sum_abs / (total * 3), "over8": over8,
        "ink_cpu": ink_a, "ink_gpu": ink_b, "ink_iou": iou,
    }

def row_ink(rgb, w, h, top, term_h, row, rows=24):
    bg = (13, 17, 23)
    cell_h = term_h / rows
    y0 = top + int(row * cell_h)
    y1 = top + int((row + 1) * cell_h)
    count = 0
    for y in range(y0, min(y1, h)):
        base = y * w * 3
        for x in range(w):
            i = base + x * 3
            if (
                abs(rgb[i] - bg[0])
                + abs(rgb[i + 1] - bg[1])
                + abs(rgb[i + 2] - bg[2])
                > 30
            ):
                count += 1
    return count

cpu = read_ppm(out / "cpu/snap.before.ppm")
gpu = read_ppm(out / "gpu/snap.before.ppm")
fallback = read_ppm(out / "fallback/snap.before.ppm")
if cpu[:2] != gpu[:2] or cpu[:2] != fallback[:2]:
    print(f"FAIL: snapshot sizes differ cpu={cpu[:2]} gpu={gpu[:2]} fallback={fallback[:2]}")
    sys.exit(1)
top, term_h = terminal_geometry(out / "gpu/app.log", cpu[0], cpu[1])

write_png(out / "cpu.png", cpu[0], cpu[1], cpu[2])
write_png(out / "gpu.png", gpu[0], gpu[1], gpu[2])
write_png(out / "fallback.png", fallback[0], fallback[1], fallback[2])

red_cpu = red_pixels(cpu[2])
red_gpu = red_pixels(gpu[2])
print(f"sixel_red_pixels: cpu={red_cpu} gpu={red_gpu}")
stats = region_stats(cpu, gpu, top)
print(
    "terminal_diff: "
    f"size={stats['w']}x{stats['h']} differing={stats['diff']} "
    f"ratio={stats['ratio']:.4%} mae={stats['mae']:.3f} "
    f"pixels_over_8={stats['over8']} ink_cpu={stats['ink_cpu']} "
    f"ink_gpu={stats['ink_gpu']} ink_iou={stats['ink_iou']:.3f}"
)
fb = region_stats(cpu, fallback, top)
print(
    "fallback_vs_cpu: "
    f"differing={fb['diff']} ratio={fb['ratio']:.4%} mae={fb['mae']:.3f}"
)


ok = True
if stats["ratio"] > 0.05:
    print(f"FAIL: GPU vs CPU terminal differs on {stats['ratio']:.2%} pixels (>5%)")
    ok = False
if stats["mae"] > 2.0:
    print(f"FAIL: GPU vs CPU terminal MAE {stats['mae']:.3f} > 2.0")
    ok = False
if stats["ink_iou"] < 0.70:
    print(f"FAIL: GPU vs CPU ink IoU {stats['ink_iou']:.3f} < 0.70")
    ok = False
if fb["ratio"] > 0.01:
    print(f"FAIL: software failure-path snapshot differs from CPU on {fb['ratio']:.2%} pixels")
    ok = False
# The red Sixel block is 80x6 = 480 px. github-dark's ANSI red background is
# darker than the threshold below, so only the pure-red Sixel (minus any
# overlap) is counted; CPU and GPU must both draw it.
if red_cpu < 300:
    print(f"FAIL: CPU baseline did not draw the red Sixel image ({red_cpu} red pixels)")
    ok = False
if red_gpu < 300:
    print(f"FAIL: GPU path did not draw the red Sixel image ({red_gpu} red pixels)")
    ok = False
if abs(red_cpu - red_gpu) > max(300, red_cpu // 3):
    print(f"FAIL: GPU/CPU Sixel image pixels differ too much (cpu={red_cpu} gpu={red_gpu})")
    ok = False
# Static-row ink: full-screen IoU can hide one wiped row; require each known
# static row to keep comparable ink, and final top/bottom rows to be present.
for row in (1, 2, 5, 7):
    ci = row_ink(cpu[2], cpu[0], cpu[1], top, term_h, row)
    gi = row_ink(gpu[2], gpu[0], gpu[1], top, term_h, row)
    print(f"static_row[{row}]: ink_cpu={ci} ink_gpu={gi}")
    if ci < 50:
        print(f"FAIL: CPU static row {row} has too little ink ({ci})")
        ok = False
    if gi < ci * 0.5 or gi > ci * 1.8:
        print(f"FAIL: GPU static row {row} ink {gi} differs from CPU {ci}")
        ok = False
for row in (0, 23):
    ci = row_ink(cpu[2], cpu[0], cpu[1], top, term_h, row)
    gi = row_ink(gpu[2], gpu[0], gpu[1], top, term_h, row)
    print(f"dynamic_row[{row}]: ink_cpu={ci} ink_gpu={gi}")
    if ci < 50 or gi < 50:
        print(f"FAIL: dynamic row {row} missing (fixture not synced?) cpu={ci} gpu={gi}")
        ok = False
sys.exit(0 if ok else 1)
PY
then
    fail=1
fi

{
    echo "display=$display"
    echo "bin=$bin"
    echo "gpu_snapshot=$gpu_snapshot_line"
    echo "native_frames=$native_frames native_draw_calls=$native_draws nonbg=$native_nonbg"
    echo "artifacts=$out"
} | tee "$out/summary.txt"

if [[ $fail -ne 0 ]]; then
    echo "FAIL gpu-native e2e (artifacts: $out)" >&2
    exit 1
fi
echo "PASS gpu-native e2e: CPU/GPU/fallback snapshots + counters + alpha (artifacts: $out)"
