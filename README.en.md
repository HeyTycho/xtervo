<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/lockup-dark.png">
    <img src="assets/lockup-light.png" width="360" alt="xtervo">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/HeyTycho/xtervo/actions/workflows/ci.yml"><img src="https://github.com/HeyTycho/xtervo/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/HeyTycho/xtervo/releases"><img src="https://img.shields.io/github/v/release/HeyTycho/xtervo?display_name=tag" alt="Release"></a>
  <img src="https://img.shields.io/badge/license-GPL--3.0-blue.svg" alt="License">
  <img src="https://img.shields.io/badge/platform-Linux%20x86__64-lightgrey" alt="Platform">
</p>

<p align="center"><b>A native, lightweight, GPU-accelerated modern terminal.</b><br>
<sub>Rust + Slint · 56–81 ms startup · 56 MB idle RSS</sub></p>

<p align="center"><sub><a href="README.md">简体中文</a> · <b>English</b>
&nbsp;|&nbsp; Docs: <a href="https://heytycho.github.io/xtervo/">中文</a> ·
<a href="https://heytycho.github.io/xtervo/en/">English</a></sub></p>

<p align="center">
<a href="#installation"><b>Install</b></a> &nbsp;·&nbsp;
<a href="#core-design"><b>Core design</b></a> &nbsp;·&nbsp;
<a href="#architecture-comparison"><b>Architecture comparison</b></a> &nbsp;·&nbsp;
<a href="#performance-measured-2026-12-04"><b>Performance</b></a> &nbsp;·&nbsp;
<a href="#documentation"><b>Documentation</b></a>
</p>

<p align="center"><img src="docs/images/demo.gif" width="860" alt="xtervo demo: colored output, htop, split panes, command palette, context menu"></p>

> **Upstream & attribution**: xtervo uses the upstream **Alacritty** terminal library
> `alacritty_terminal` 0.26.1 (Apache-2.0) as its VT parsing and terminal-state core,
> with two small local patches maintained in `vendor/alacritty_terminal` (stable RowId
> and xterm mouse-mode reset compatibility; see
> [`docs/ALACRITTY_ROW_ID.md`](docs/ALACRITTY_ROW_ID.md)). The Slint UI, renderer and
> image pipeline, PTY/session management, workspaces, SSH/SFTP/Serial, profiles,
> plugins and MCP are implemented independently by xtervo. xtervo is not a wrapper or
> GUI fork of Alacritty, but its terminal-emulation core is built on the Alacritty
> project; thanks to upstream and its contributors.

## Core design

- **A native GPU image pipeline** — Sixel, Kitty and iTerm2 images enter the **GPU Scene**
  and composite with text; click for the lightbox, wheel-zoom and pan without tearing
  the scrollback.
- **A remote workflow that works out of the box** — SSH (russh, ProxyJump / port
  forwarding), SFTP (overwrite confirmation / recursive delete / mode·size·mtime
  columns), Serial (DTR/RTS/CTS) and Telnet are profiles, not external GUI tools.
- **CJK and IME as first-class citizens** — CJK fallback fonts, color emoji, fcitx5/ibus;
  the candidate window is anchored to the **Frame viewport cursor** (X11 XIM spot /
  Wayland text-input-v3 rectangle), following the viewport while scrolling history.
- **Built to be scripted and verified** — stable command IDs, Plugin API v3 and MCP live
  tools; 800 tests, a four-distro CI matrix, e2e and 2m/15m soak reports, and
  post-mortems in-tree.

## Themes

16 built-in themes; the default is **Gruvbox Dark** (dark) / **Gruvbox Light** (light), with `theme = "auto"` following the system:

![xtervo built-in themes: Gruvbox Dark (default), Gruvbox Light, Catppuccin Mocha, One Dark, GitHub Dark, Dracula, Tokyo Night, Nord, Kanagawa Wave, Catppuccin Macchiato/Frappe/Latte, Solarized Light/Dark, Yaru Light/Dark](docs/images/themes.png)

Switch in Settings → Appearance → Color scheme, or set `theme = "catppuccin-mocha"` in the config; custom TOML themes are supported too.

## Capabilities

**Terminal core**

- VT220 / xterm compatibility: wide characters and CJK, emoji ZWJ sequences, combining
  characters, 24-bit color, alternate screen, mouse reporting (1000/1002/1003/1006)
- Inline images: Sixel, iTerm2 IIP (OSC 1337), Kitty graphics (source crop and placement)
- Search (case-sensitive/regex), double-click word selection, triple-click line
  selection, copy/paste with bracketed paste, URL and file-path clicking
- Scrollback and scrollbar, in-screen zoom (`Ctrl+±`), Shell Integration
  (OSC 133/7: command boundaries, exit status, current directory)
- Keyboard: kitty keyboard protocol, multi-stage shortcuts, Caps/Num Lock state,
  IME candidate window anchored to the real cursor

**Workspace**

- Tabs (rename/undo, MRU stack, close-range shortcuts, session restore) + splits
  (drag to rearrange, zoom, confirmation for dangerous broadcast input)
- Named workspaces: save the current split layout and restore it later
  (`workspace.save` / `workspace.open`)
- Sidebar (profiles, status pill), command palette (`Ctrl+Shift+P`), hotkey settings
- Multi-window: several windows in one process, close confirmation, layout restore
  after exit

**Connections and plugins** (optional; works as a plain local terminal without them)

- Profiles: local shell (multiple profiles in one window), SSH, Serial, Telnet;
  startup failures and disconnects are visible
- SSH: system `ssh` path + **official plugin POC** (`Backend::Plugin` transport seam);
  known_hosts, port forwarding, ProxyJump
- Plugin API v3: external processes + JSON-RPC; commands/hotkeys/`when` contexts,
  status bar, declarative panels and settings, context-menu decoration points
- Vault: encrypted credentials and SSH password askpass; MCP: live control and offline
  diagnostics over a Unix socket

**Reliability**

- Session snapshots (atomic write + `.bak` fallback), unclean-exit detection,
  consecutive-crash counter, safe mode (plugins are not loaded after ≥3 unclean exits)
- Memory gates: 2m/15m soak baselines with RSS/PSS, thread and FD tracking; release
  packages come with checksums

## Interaction preview

### Drag tabs, split panes, resize, swap

![Dynamic operations: drag tabs to reorder, split panes, drag dividers, double-click to maximize, drag to swap panes](docs/images/demo-dynamic.gif)

Drag tabs to reorder · split right/down · drag dividers to resize · double-click a pane handle to maximize/restore · drag a handle onto another pane to swap.

### Find: highlight everything, jump match by match

![Find: Ctrl+Shift+F, case/regex toggles, all matches highlighted, Enter jumps](docs/images/demo-search.gif)

`Ctrl+Shift+F` highlights every match as you type, with case/regex toggles, a
`match n / total` counter, and Enter / Shift+Enter to jump.

### Inline images: Sixel / Kitty / iTerm2

![Inline images: a Kitty-protocol image displayed inside the terminal, composited on the GPU](docs/images/demo-image.gif)

The image above is written straight into the PTY with the **Kitty protocol**
(`kitty_img.py`); the same pipeline accepts Sixel and iTerm2. Images join the GPU Scene
and are composited with text, not overlaid as a separate window. Click an image to open
the lightbox (Ctrl+click, or a plain click when the app does not report mouse), with
zoom and pan.

## Architecture comparison

| Capability | Common practice | xtervo |
|---|---|---|
| Inline images | Sixel only, or none; images are separate windows/overlays | Sixel / Kitty / iTerm2 all enter the **GPU Scene** and composite with text; click lightbox, wheel zoom |
| Connections | SSH/SFTP/serial assembled from external tools or plugins | SSH (russh, ProxyJump/forwards), SFTP (overwrite confirmation/recursive delete/metadata columns), Serial (DTR/RTS/CTS), Telnet are **built-in profiles** |
| IME | Candidate window near a window corner or at a fixed position | Anchored to the **Frame viewport cursor**: X11 XIM spot at the cell bottom, Wayland text-input-v3 rectangle; follows the viewport while scrolling |
| Automation | Send keys / take screenshots | Stable command IDs + **Plugin API v3** (process host + narrow WASM) + **MCP live tools** (`mcp.sock`) |
| Verifiability | Mostly unit tests | **800 tests**, a four-distro CI matrix, e2e scripts, 2m/15m soak reports and post-mortems in-tree |
| Runtime | Electron/WebView, or heavy C/C++ deps | Rust + Slint, single process; automatic software fallback without a GPU; 56–81 ms startup (measured with software rendering) |

## AI-native engineering

The project was built end-to-end by **DeepSeek + DeepSeek Harness**: code, tests, docs
and post-mortems are agent-generated, while humans own the goals, acceptance and release
decisions. 20 days, 780+ commits, 800+ tests, a four-distro CI matrix, 2m/15m soak runs
and IME/render post-mortems are all in the repository. The [verification
handbook](docs/VERIFICATION.md) records how to reproduce each gate; the [mainline
status](docs/MAINLINE_STATUS.md) and [feature matrix](docs/FEATURE_MATRIX.md) separate
implemented, partial and unverified work.

## Performance (measured 2026-12-04)

Ubuntu 22.04 · Intel i7-14700 · **software rendering (Xvfb / winit-software)** · release build:

| Metric | Value | Notes |
|---|---|---|
| Startup to first frame (ready) | **56–81 ms** | 4 cold starts, `READY TIMING total_us` |
| Idle RSS (1 pane) | **56 MB** | VmRSS; VmHWM 58 MB |
| RSS after 400k scrollback lines | **66 MB** | `seq 1 400000`; VmHWM 67 MB |
| Threads / FDs | **14 / 22** | `/proc/<pid>/status`, `/proc/<pid>/fd` |
| PTY echo pipeline | **p50 198 µs / p99 2.0 ms** | 600 samples |
| Key-to-screen probe | **p50 20.1 ms / p99 20.2 ms** | software rendering, includes the ~20 ms frame cadence; not an end-to-end optical latency claim |

Measurement conditions and reproduction commands: [docs/PERFORMANCE.md](docs/PERFORMANCE.md).
GPU-path frame stats live in the `[gpu-native] cpu_us=` log lines and are not part of this table.

## Installation

### From a release

Prebuilt artifacts are published on [GitHub Releases](https://github.com/HeyTycho/xtervo/releases):

| Artifact | Purpose |
|---|---|
| `xtervo-<version>-linux-x86_64.tar.gz` | Extract and run `install.sh`; installs to `~/.local` by default, `--prefix` overrides |
| `xtervo_<version>-1_amd64.deb` | Debian / Ubuntu package; `apt install ./...deb` resolves dependencies |
| `SHA256SUMS` | SHA-256 checksums for the downloaded artifacts |
| `SHA256SUMS.asc` | Optional detached GPG signature for `SHA256SUMS` (only when the release is signed) |

```bash
# fastest: fetch the latest release, verify sha256, install into ~/.local
curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh | sh

# optional: pin the release public key (and a 40-hex fingerprint) to require a
# valid signature; with a key configured, an unsigned release is rejected.
# env must reach the sh on the right side of the pipe, not curl.
curl -fsSL https://raw.githubusercontent.com/HeyTycho/xtervo/main/scripts/install-release.sh |
  env XTERVO_GPG_KEY_FILE=/path/release-signing-key.asc \
      XTERVO_GPG_FINGERPRINT=<40-hex-fingerprint> sh

# verify what you downloaded (only files present in the directory)
sha256sum -c --ignore-missing SHA256SUMS
# if you have the signature: gpg --verify SHA256SUMS.asc SHA256SUMS

# option 1: tar.gz (default prefix ~/.local)
tar xzf xtervo-<version>-linux-x86_64.tar.gz
./xtervo-<version>-linux-x86_64/install.sh

# option 2: .deb
sudo apt install ./xtervo_<version>-1_amd64.deb
```

Artifacts are named after the build architecture: x86_64 maps to `amd64` in `.deb`,
aarch64 maps to `arm64`.

### Build from source

Ubuntu / Debian build dependencies:

```bash
sudo apt install build-essential pkg-config cmake ninja-build ca-certificates curl libudev-dev \
  libxkbcommon-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev \
  libgl1-mesa-dev libegl1-mesa-dev libfontconfig1-dev libfreetype6-dev
```

```bash
git clone https://github.com/HeyTycho/xtervo.git
cd xtervo
cargo build --release -p xtervo-app
./target/release/xtervo --cols 120 --rows 32
```

By default Cargo uses `~/.cargo`. If that directory is read-only (sandbox/CI), point it
inside the repository instead:

```bash
export CARGO_HOME=$PWD/.cargo
```

Runtime: Linux (X11 or native Wayland; XWayland fallback supported), Rust 1.92+, Slint 1.18.
With `/dev/dri` xtervo uses the GPU (Skia); otherwise it falls back to `winit-software`.

### Packaging and install scripts

```bash
./scripts/package.sh                  # → dist/ (binary + tar.gz + .deb + SHA256)
./scripts/install.sh                  # install to $PREFIX (default ~/.local)
./scripts/install.sh --rollback       # roll back to the previous version
./scripts/test_packaging.sh           # package + clean-prefix install + upgrade/rollback/uninstall
./scripts/test_release_local.sh       # local release smoke: AppImage + offline installer + Docker container + Flatpak metadata
./scripts/test_flatpak_build.sh       # local Flatpak Docker build + host shell + Xvfb smoke
./scripts/build_flatpak_bundle.sh     # export dist/xtervo-<version>-x86_64.flatpak
```

See [`docs/RELEASING.md`](docs/RELEASING.md) and [`packaging/README.md`](packaging/README.md)
for the release process and reproducible-build details.

## Usage

Start `xtervo`. Configuration and profiles live in `~/.config/xtervo/`
(`config.toml`, `profiles.toml`, `workspaces.toml`); logs and state live in
`~/.local/state/xtervo/`.

Common shortcuts (all rebindable in Settings → Keys):

| Action | Shortcut |
|---|---|
| Command palette | `Ctrl+Shift+P` |
| New / close tab | `Ctrl+Shift+T` / `Ctrl+Shift+W` (`Ctrl+W` is left to the shell for word deletion) |
| Previous / next tab | `Ctrl+PageUp` / `Ctrl+PageDown` |
| Move tab left / right | `Ctrl+Shift+PageUp` / `Ctrl+Shift+PageDown` |
| Tabs 1–10 | `Alt+1` … `Alt+9` / `Alt+0` |
| Split right / down | `Ctrl+Shift+E` / `Ctrl+Shift+D` |
| Copy / paste | `Ctrl+Shift+C` / `Ctrl+Shift+V` |
| Find | `Ctrl+Shift+F` |
| Sidebar | `Ctrl+Shift+B` |
| Zoom / restore pane | `Ctrl+Shift+M` |
| Zoom in/out / reset | `Ctrl+=` `Ctrl+-` / `Ctrl+0` |
| Fullscreen | `F11` |

Other entry points: `xtervo --restore` restores the previous layout;
`xtervo diag env|snapshot|trace` provides offline diagnostics; MCP control is documented
in [`docs/MCP.md`](docs/MCP.md).

## Documentation

The detailed documentation lives in **[`docs/README.md`](docs/README.md)** (Chinese
index); an English index with one-line descriptions is available at
**[`docs/README.en.md`](docs/README.en.md)**. Most design documents are currently
written in Chinese — English translations are welcome.

- Getting started: [architecture](docs/ARCHITECTURE.md) · [product principles & roadmap](docs/PRODUCT_PRINCIPLES.md) · [UI design](docs/UI_DESIGN.md)
- Guides: [plugin installation](docs/PLUGIN_INSTALL.md) · [plugin API v3](docs/PLUGIN_V3.md) · [SSH/SFTP](docs/SSH_SFTP.md) · [Vault](docs/VAULT.md) · [MCP](docs/MCP.md) · [diagnostics](docs/DIAGNOSTICS.md) · [soak](docs/SOAK.md)
- Design & internals: [transport plugins](docs/PLUGIN_TRANSPORT.md) · [workspace shell](docs/WORKSPACE_SHELL.md) · [image compositing](docs/IMAGE_COMPOSITING.md) · [multi-window](docs/MULTI_WINDOW_ARCHITECTURE.md)
- Rights & evidence: [protecting works and free evidence bundle](docs/PROTECTING_WORKS.md) (Chinese)
- Status & reports: [feature matrix](docs/FEATURE_MATRIX.md) · [closure report](docs/CLOSURE.md) · [scope review](docs/SCOPE_REVIEW.md) · [performance](docs/PERFORMANCE.md) · [mainline status](docs/MAINLINE_STATUS.md)
- Archive: [docs/archive/](docs/archive/) (historical reports and one-off analyses)

## Development

```bash
cargo test -p xtervo-core                 # core unit tests + VT contract
cargo test -p xtervo-app --bin xtervo      # app unit tests
./scripts/selfcheck.sh                   # build + tests + startup budget (RUN_IME=1 adds a CJK smoke test)
./scripts/soak.sh                        # 2m/15m memory gate (DURATION=15m)
python3 scripts/e2e_split_repaint.py      # pixel-level split repaint e2e
python3 scripts/check_docs_counts.py     # documentation count reconciliation (before release)
python3 scripts/check_doc_links.py       # relative-link check for docs
```

Development rules are in [`AGENTS.md`](AGENTS.md) (large tasks after 18:00; every change
needs a failing test or evidence; long gates at 2m/15m/30m). Contribution process:
[CONTRIBUTING.md](CONTRIBUTING.md) (English: [CONTRIBUTING.en.md](CONTRIBUTING.en.md)).
Changelog: [`CHANGELOG.md`](CHANGELOG.md).

- In-app: brand icon on the left of the tab bar, settings title icon
  (`assets/icon-small.png`).
- Window/taskbar icon: `_NET_WM_ICON` is written directly by the Rust side
  (`assets/icon-64.rgba`), because Slint's built-in `Window.icon` ends up as an empty
  property in this environment.

## Known limitations

> As of 2026-12-25, **3 of the original 7 remaining limitations are done**
> (settings control-level focus, multi-page atlas, session v3 scrollback/screen
> restore). **Three remain partial**: shaping + COLR/SVG (shaping is opt-in; COLR v0/v1,
> a bounded SVG subset including embedded raster images and bounded `<text>` are
> supported; external resources, arbitrary variable-axis instances and non-PNG sbix
> remain fallback, see `docs/FONT_FALLBACK.md`), the IME matrix (Ubuntu KVM Wayland
> fcitx5 pinyin/RIME/ibus + Debian X11 verified; a 2026-12-25 host GNOME 46 Wayland
> re-run passed fcitx5 pinyin, RIME/ibus skipped because host data packages are missing;
> other rows unverified), and release (local packaging/container/signature and Flatpak
> local Docker build/smoke verification done; Snap manifest, APT repo script, explicit
> auto-update CLI and local crash reports are implemented; account upload/publishing
> and a real signing key are not done). Native Wayland cross-window tab DnD, native
> clipboard/PRIMARY and external `text/uri-list` file drops are implemented via a
> minimal vendored winit 0.30.13 patch (no Slint changes; see
> `docs/WAYLAND_DND_DECISION.md` and `docs/WAYLAND_ADAPTATION.md` for boundaries).
> New on 2026-12-25: opt-in periodic scrollback autosave, fractional-HiDPI GPU target
> and Sixel scaling fixes, hybrid-GPU panic-free fallback, COLR v1 negative radial
> radii and bounded SVG `<text>`, and GlobalShortcuts portal probing. Other bullets
> below are platform boundaries or implemented behavior, not TODOs.

- Terminal glyph rasterization is still CPU-based (fontdue), but uses double-buffered
  persistent frames: `Image` is only a refcount clone, no per-frame full
  `SharedPixelBuffer` copy; Skia still uploads the frame as a texture before compositing.
  With `/dev/dri` it uses Skia/GL by default; without DRM or if no GPU API is confirmed
  within 1s it falls back to `winit-software`. The GPU glyph atlas is a 4-page 1024²
  R8 texture array by default (4 MiB, up from the single-page 1 MiB; tune with
  `XTERVO_ATLAS_PAGES=1..=8`): pages fill sequentially and a full page recycles the
  least-recently-used page not referenced by the current frame. A full reset happens
  only when one frame's visible glyphs occupy every page; if even that does not fit,
  the frame falls back instead of silently dropping glyphs. Non-opaque default
  backgrounds (`background_opacity < 100%`) stay on the GPU-native path: default
  background pixels are emitted as straight-alpha RGBA (theme RGB unchanged, rounded
  opacity alpha), while glyphs/AA edges, inline images, selection/search fills, color
  emoji and explicit cell backgrounds stay opaque (alpha=255); theme/opacity changes
  force a full repaint. Translucent panes use one extra offscreen RGBA target and one
  damage-scissored finalize pass. A 2026-12-25 evaluation found glyphs are rasterized on
  CPU only on atlas misses and stay resident; post-first-frame cursor/damage frames do
  not rasterize glyphs, so no full GPU glyph-rasterizer rewrite was made (see
  `docs/GPU_GLYPH_RASTER_EVALUATION.md`). Fractional HiDPI GPU-native targets now use the
  physical size of the logical grid (60x16 @ 1.5 => 810x456, not 840x464) and inline
  Sixel/IIP images scale by `scale_factor` (64x6 @ 1.5 => 96x9). If a requested
  `WGPU_ADAPTER_NAME` has no match or selects a non-display GPU on hybrid Wayland,
  preflight logs the reason and falls back to CPU/Skia instead of panicking. Real NVIDIA
  GPU frame-rate/latency data is still waiting for user re-testing.
- Tabs can be reordered by dragging (a drop indicator shows the target gap). Splits
  support divider dragging, double-clicking a pane handle to maximize/restore, and
  dragging a handle onto another pane to swap. X11 supports dragging a tab out to
  create a new window and dropping it into another xtervo window (PTY/runtime moves,
  existing tabs are preserved). Native Wayland cross-window tab DnD is implemented
  via a minimal vendored winit 0.30.13 patch (`third_party/winit`, no Slint changes):
  `wl_data_device` source/destination, `wayland_native_tab_drag = true` by default,
  and same-process tab drops reuse the Move Tab transaction without restarting PTYs.
  `wayland_tab_drag_out = "off"` (default) / `"single"` / `"always"` still controls
  tear-off on drop outside all windows. See `docs/WAYLAND_DND_DECISION.md` for the
  e2e evidence and boundaries (same-process only; Esc and drop-outside share
  `cancelled`; `xdg_toplevel_drag_v1` follow-pointer not wired). Set
  `wayland_native_tab_drag = false` to fall back to the old approximation; the tab
  context menu / command palette `Move Tab to New Window` remains available.
  (Ctrl+Shift+PageUp/PageDown also moves tabs.)
- External file drops work on X11 and native Wayland: the `third_party/winit`
  `wl_data_device` bridge accepts only `text/uri-list` and fail-closed parses local
  `file://` URIs (64 KiB / 256 paths / 4096-byte path cap; rejects HTTP, remote hosts,
  malformed encoding, NUL, query/fragment). Hover uses window-local coordinates and
  routes through the existing `drop_files_into_pane` path (read-only panes ignored);
  invalid or non-`text/uri-list` offers are destroyed without a drop. The visual bell
  respects GNOME's reduced-motion setting (`org.gnome.desktop.interface
  enable-animations`); other desktops default to animating.
- Window position/size: X11 is managed by the app layer; native Wayland does not allow
  clients to set global positions, so `set_position` is a no-op. Quake mode on native
  Wayland probes `org.freedesktop.portal.GlobalShortcuts`; GNOME/Mutter 46 lacks that
  portal so startup/settings explicitly report Quake unavailable with no fake grab or
  show log. When the portal is available, xtervo binds the shortcut and on activation
  requests window attention/activation only (Wayland full Quake positioning/dropdown/
  always-on-top/unminimize is not claimed; `xdg_toplevel_drag_v1`, layer-shell and
  runtime window icons remain protocol/compositor boundaries). Wayland session snapshots
  only store the size (`position_known=false`), so they never pollute the next X11
  restore with `(0,0)`.
- Clipboard/PRIMARY: X11 uses X11 selection; native Wayland uses `wl_data_device`
  selection offers with bounded pipe reads (1 MiB / 500 ms) and
  `zwp_primary_selection_device_manager_v1` when advertised. Set/clear require a recent
  Wayland input serial (`NoSerial` otherwise); failures fall back to arboard/XWayland,
  and a readable reason is logged once. Image clipboard still uses arboard/XWayland
  (unavailable on pure Wayland without `DISPLAY`, logged once); unfocused pure-Wayland
  paste may have no selection offer until focused; compositors without primary-selection
  protocol fall back as well.
- Window icon: X11 uses runtime `_NET_WM_ICON`; Wayland associates the installed
  `xtervo.desktop` with `app_id=xtervo`, and no icon is written at runtime.
- Terminal fonts can be chosen from installed monospace families; the bundled
  JetBrains Mono and DejaVu are fallbacks. Chinese automatically falls back to
  WenQuanYi Micro Hei / Droid / Noto CJK. Color emoji are enabled by default (Noto
  Color Emoji CBDT/CBLC/sbix; disable with `XTERVO_COLOR_EMOJI=0`). Opt-in primary
  ASCII ligature shaping is available on GPU (`XTERVO_GPU_LIGATURES=1`) and CPU
  (`XTERVO_CPU_LIGATURES=1`), default off. COLR v0/v1, a bounded OpenType `SVG `
  table subset, and CBDT/CBLC/sbix PNG color glyphs are supported (GPU uses a
  lazy separate RGBA color atlas, 8 MiB total by default). SVG `<image>` supports
  bounded embedded data-URL raster images (PNG/JPEG/GIF/WebP: ≤64 KiB decoded per
  image, ≤128 KiB total, ≤64 images, ≤65536 px edge, pixel area charged to the 8M
  budget; external/relative hrefs, malformed/oversized payloads and SVG-inside-SVG
  remain rejected/fallback). Bounded plain SVG `<text>/<tspan>` is supported using a
  single in-memory local mono font from `discover_font_path()` (no system font scan or
  network; <=256 chars, <=64 text elements, <=512 laid-out glyphs; textPath/tref/
  altGlyph/external hrefs/CSS imports/mixed text+image rejected). COLR v1 negative
  normalized radial radii now follow the spec (truncate at radius 0; Pad interpolated,
  Repeat/Reflect shifted, degenerate/unsafe geometry fails closed), and default
  variable-axis instances are handled correctly, but arbitrary non-default axis
  instances remain unsupported. GPU non-PNG sbix (JPEG/TIFF) still falls back to
  monochrome; external resources/textPath remain boundaries (see
  `docs/FONT_FALLBACK.md`).
- IME: X11 uses winit's XIM (fcitx5 / ibus); native Wayland uses text-input-v3. Chinese
  input has been tested with GNOME 46 + fcitx5 (pinyin); fcitx5 RIME (luna_pinyin),
  ibus-libpinyin and X11 fcitx5 XIM (pinyin/RIME) have also been regressed separately.
  Debian 12 headless sway 1.7 (wlroots 0.15.1) + fcitx5 pinyin also passed a
  text-input-v3 commit in a KVM guest (synthetic wtype virtual-keyboard injection only;
  real evdev/uinput/physical input and focus-boundary SKIP items are in
  `docs/IME_MATRIX.md`). A 2026-12-25 host GNOME 46 Wayland headless rerun
  (`e2e_wayland_phase1.sh`, pure Wayland without DISPLAY) passed 15/0/2 including
  fcitx5 pinyin text-input-v3; RIME skipped because the host lacks
  `/usr/share/rime-data/luna_pinyin.schema.yaml` and ibus-libpinyin is not installed on
  this host. Uncovered rows such as Wayland candidate-window visibility and
  Settings focus edges are listed in `docs/IME_MATRIX.md`; other compositors/IMEs still
  need matrix testing. More Wayland limitations and verification details are in
  `docs/WAYLAND_ADAPTATION.md`.
- Theme following the system uses GNOME `gsettings monitor` when available and also
  polls `xdg-desktop-portal` `org.freedesktop.appearance color-scheme` (cross-desktop,
  5s interval); if neither yields a value it falls back to `gtk-theme` / `COLORFGBG`
  one-shot detection.
- Custom theme files in the user themes directory are hot-reloaded (2s directory poll
  with write debounce); editing a theme file no longer requires a restart. Plugin
  Theme Packs are refreshed with the theme registry.
- Settings exposes font family, weight, line height, letter spacing, render scale and
  font size controls. Search results focus the exact control
  (input/switch/stepper/segmented) or scroll/highlight the row/card; the Tab focus
  chain is implemented. Dynamic list rows still require Tab; read-only path and socket
  rows highlight without stealing keyboard focus.
- Session snapshots restore layout/geometry/title/cwd/profile association and pinned
  tabs, but not running processes. Screen/scrollback contents are off by default;
  enabling "Restore scrollback and screen" (`restore_scrollback=true`) makes a clean
  exit save each pane's visible screen plus bounded history (0–2000 lines, 500 by
  default) into session v3 as gzip+base64, restored before any PTY output. The
  snapshot and its `.bak` are unencrypted on disk (and may contain secrets); a design
  proposal only exists in `docs/SESSION_ENCRYPTION_PROPOSAL.md`, no encryption product
  code yet. With `restore_session_on_startup=true` layout autosave runs every 2s
  (never blocking the UI); setting `autosave_scrollback=true` (Settings -> Terminal ->
  Behavior; effective only when `restore_scrollback && restore_session_on_startup`)
  adds a bounded background scrollback capture every 15s that respects the existing
  cell/compression/32 MiB budgets, never overlaps layout writes, and uses atomic writes;
  a SIGKILL restores the latest safe snapshot via the running marker, while save
  failures (ENOSPC/permissions) log and keep the previous session/.bak. Unclean exits
  are detected via the running marker and restored. Session v3 stores geometry/
  maximized/active_tab/tabs for all windows plus the optional per-pane scrollback; a
  corrupt primary falls back to the previous `.bak`. SSH/Serial/Telnet tabs keep their
  title/layout/cwd and fall back to a plain shell by default; see the opt-in reconnect
  toggle below.
- Session restore keeps SSH/Serial/Telnet profiles as a plain shell by default. Set
  `restore_connect_profiles = true` (Settings → Terminal → Behavior → "Reconnect remote
  profiles on restore"; startup/restore-time setting) to let restored SSH/Serial/Telnet
  panes reconnect through the existing launch path. Serial/Telnet launch failures fall
  back to a plain shell. SSH reconnects only fail-closed: the effective
  `StrictHostKeyChecking` must be `ask`/`yes`/`true`, known_hosts must contain a
  matching non-revoked key, proxy jumps need known host keys, and credentials
  (agent/password/encrypted key passphrase) must be obtainable non-interactively
  (unlocked Vault where needed); otherwise the pane falls back to a plain shell with a
  reason log and startup never opens Vault/askpass/host-key modal dialogs.
- Tab pin means “pin to the left pinned area”, not “always on top”. Tabs can be
  reordered within their group and dragged across the pinned/unpinned boundary
  (the tab is pinned/unpinned accordingly); cross-window drag follows the X11/
  Wayland rules above.
- Profile appearance overrides are per-pane “pins”: after a profile sets them, global
  font-size/theme/cursor changes do not refresh that pane; clearing the profile field
  and opening a new tab returns to inheritance.
- Packaging/release: the repo ships tar.gz/.deb, `scripts/install-release.sh`
  (curl | sh with SHA-256 verification), an AppImage build script, and AUR/Homebrew
  packaging files. Release artifacts optionally support detached GPG signatures
  (`SHA256SUMS.asc`; disabled by default, and `install-release.sh` can verify a
  pinned public key/fingerprint). A Flatpak manifest with locally validated
  AppStream metainfo lives in `packaging/flatpak/`; local Docker verification
  builds it with Flatpak host-shell (`flatpak-spawn --host`) and `FLATPAK_ID` app-id
  support plus a default-font Xvfb GUI smoke, and `scripts/build_flatpak_bundle.sh`
  exports `dist/xtervo-<version>-x86_64.flatpak`. It is **not yet published on
  Flathub**. Local verification covers reproducible AppImage builds and clean-container
  runs, clean-container tar/.deb install/upgrade/rollback/uninstall, and the offline
  `install-release.sh` flow (`scripts/test_release_local.sh`). AUR and Homebrew are
  **not published yet**, and the AppImage is **not uploaded to a release**.
  Explicit CLI auto-update is available (`xtervo --check-update`, `xtervo --update` /
  `--check-update --install`): it verifies SHA-256, enforces `gpgv` verification when a
  pinned key/fingerprint is configured, extracts into a private temp dir and only runs
  the verified package's `install.sh --prefix`, preserving rollback; there is no
  background/silent updater or update UI (offline regression:
  `scripts/test_update_local.sh`). Panics write a bounded redacted local crash report
  (0600, <=128 KiB, newest 5; never uploaded) with a next-start notice, `--diagnose`
  and `xtervo diag crash`; crash upload is not implemented. Snap manifest
  (`packaging/snap/`, static validation only; no `snapcraft pack` run/publish) and APT
  repository generator (`scripts/build_apt_repo.sh`, local Packages/Release/GPG
  verification tests; no signing key/hosting/upload) are implemented. Release signing
  is implemented but off by default; real release upload/download and signing-key
  acceptance still need maintainer accounts/keys. Upgrades go through the new tar's
  `install.sh` or a new `.deb`; rollback uses `install.sh --rollback`.
  Platform matrix: [`docs/PLATFORM_SUPPORT.md`](docs/PLATFORM_SUPPORT.md). See
  [`packaging/README.md`](packaging/README.md).

## Feedback and feature requests

- Bugs, feature requests, and usability feedback are welcome in
  [Issues](https://github.com/HeyTycho/xtervo/issues).
- For security issues, do not open a public issue; report privately as described in
  [SECURITY.md](SECURITY.md) (English: [SECURITY.en.md](SECURITY.en.md)).
- Please include: `xtervo --version`, distribution and desktop (X11 / Wayland), steps to
  reproduce, and relevant logs (`~/.local/state/xtervo/logs/`). Issues that reproduce
  reliably are fixed first.
- xtervo has only been tested on Ubuntu 22.04 / 24.04. Reports from other systems are
  welcome; fixes are scheduled by reproducibility.
- The most useful verification help right now: real physical Wayland sessions (including
  candidate UI) with fcitx5/RIME or other IMEs, non-GNOME desktops, and rendering/memory
  data on different GPUs/drivers.

## License

GPL-3.0-only, see [`LICENSE`](LICENSE). Third-party components and trademark notices are
in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and
[`docs/LICENSING.md`](docs/LICENSING.md).

## Acknowledgements and trademarks

- **Alacritty**: the terminal-emulation core uses its
  [`alacritty_terminal`](https://github.com/alacritty/alacritty) library (Apache-2.0);
  copyright and the full license text are in
  [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and
  [`vendor/alacritty_terminal/LICENSE-APACHE`](vendor/alacritty_terminal/LICENSE-APACHE).
  Thanks to the Alacritty project and contributors.
- **Tabby / Terminus**: interaction and product decisions were informed by Tabby and other modern terminals;
xtervo does not aim to replace Tabby, clone it pixel-for-pixel, or be plugin-compatible.
xtervo is not affiliated with, sponsored by, or endorsed by the authors of Tabby /
Terminus. “Tabby” is a trademark of its owner; it is mentioned only for feature
reference and interoperability notes. No Tabby code or artwork is included.
