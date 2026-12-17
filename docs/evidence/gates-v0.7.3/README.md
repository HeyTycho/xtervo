# Gate evidence — v0.7.3 candidate (2026-12-17, code 72ced19)

Environment: Linux x86_64 sandbox; Mesa lavapipe
(`/usr/share/vulkan/icd.d/lvp_icd.x86_64.json`); WGPU30 llvmpipe/Vulkan;
JetBrains Mono / DejaVu / Noto CJK fonts; headless sway 1.9 + grim for L3.
Real hardware GPU device passthrough was unavailable in this sandbox; see
`docs/TEST_GATES.md` §7.

| Gate | Command | Result | Evidence |
|---|---|---|---|
| Docs/icons/fmt | `check_doc_links.py`, `check_docs_counts.py`, `check_settings_icons.py`, `cargo fmt --all -- --check` | PASS (32 icons unique, 46 enum defs) | — |
| Workspace tests | `cargo test --workspace --locked --offline -- --test-threads=1` | PASS; app 892 passed/2 ignored; core 193; render-wgpu lib 46; gpu_text 38; gpu_images 10+1 ignored; gpu_color_font_env 1; scene 13+12 | `workspace-tests-summary.txt` |
| GPU e2e (L2) | `scripts/e2e_gpu_native.sh` on Xvfb :77 | PASS: default GPU native_frames=29, image_uploads=1, JetBrainsMono pinned; CPU/GPU diff 4.627%/MAE0.456/IoU0.997; static rows 1/2/5/7 ink present; dynamic rows 0/23 present; opacity0/54/99 exact keys; bgimage `#ff0c0986` blend; fallback identical | `e2e_gpu_native.log`, `e2e_gpu_native_diff.txt`, `e2e_gpu_native_summary.txt` |
| Production GPU contract | `production_scene_builder_multi_step_partial_matches_full` (also under NVIDIA ICD attempt falls to GL/llvmpipe: no hardware device in sandbox) | PASS on llvmpipe/Vulkan | `workspace-tests-summary.txt` |
| X11 tear-off | `E2E_DISPLAY=:290 scripts/e2e_tab_tearoff.sh` | PASS: 2 windows, shell PID unchanged, source content retained | `x11_tearoff.log` |
| Multi-window GPU | `E2E_DISPLAY=:153 scripts/e2e_multi_window_gpu.sh` | PASS: present_windows [1,2]→[1], native_frames 8→10 | `multi_window_gpu.log` |
| Compositor alpha (L3) | `scripts/e2e_compositor_alpha.sh` in `xtervo-ime-sway:latest` container | PASS: opacity1 red/blue (13,17,23) diff=0; opacity0.54 red (124,9,12) / blue (7,9,129) diff=234 | `compositor_alpha.log` |
| Close confirmation | live Xvfb + WM_DELETE on single pane running `sleep 60` | logs `[ui] close requested ... running=1 confirm=true` + close confirm; window stayed open | `close_confirm_live.log` |
| GPU soak strict (2m, debug bin) | `SOAK_EXPECT_BACKEND=gpu-native SOAK_STRICT=1 DURATION=2m scripts/soak.sh` on Xvfb :143 | PASS (124s): adapter llvmpipe backend Vulkan; probes native_frames=[5,1337,2430]; tabs22/splits3/resize18/18; threads/FD unchanged; fatal=0; RSS +31.8 MiB WARN | `soak_gpu_2m_report.md`, `soak_gpu_2m_summary.json` |

Release workflow (`release.yml`) repeats critical gates on the same SHA and then
on the packaged `dist/xtervo-stripped` binary before allowing upload, including a
30m GPU-native strict soak; see `docs/TEST_GATES.md` §1/§2.7.

## Official v0.7.3 release verification (2026-12-17)

- Release workflow run: <https://github.com/HeyTycho/xtervo/actions/runs/49979149268>
  — all gates passed: `gate-tests` (workspace tests + GPU/X11 e2e),
  `gate-compositor` (headless sway transparency), `build` (signing optional /
  checksums / SHA-256 record), `package-gate` (packaged `dist/xtervo-stripped`
  GPU e2e + compositor + 30m strict GPU-native soak), `publish`.
- GitHub Release: <https://github.com/HeyTycho/xtervo/releases/tag/v0.7.3>
- Installed binary: `xtervo 0.7.3`, commit `6b9ef29aada4`,
  sha256 `968fb752282f683f11ba61996ad8742c95708d25eebf1606d8a12011f80500a8`
  (`SHA256SUMS` verified for tar.gz/deb/stripped).
