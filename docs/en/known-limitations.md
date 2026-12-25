# Known limitations

These are the current known limitations. xtervo has only been tested on Ubuntu 22.04
and 24.04 so far; other distributions and desktops are unverified. For workarounds, see
[Keyboard shortcuts](shortcuts.md) and [FAQ](faq.md).

## Rendering and GPU

Terminal glyph rasterization is still CPU-based (fontdue), but uses double-buffered
persistent frames: `Image` is only a refcount clone, with no per-frame full
`SharedPixelBuffer` copy; it uses GPU-native Scene compositing on Skia/WGPU30 when
available, otherwise Skia/CPU or `winit-software`. The GPU glyph atlas is a 4-page
1024² R8 texture array (4 MiB, `XTERVO_ATLAS_PAGES=1..=8`); pages fill sequentially and
a full page recycles the LRU page not referenced by the current frame. A full reset
happens only when visible glyphs occupy every page; if even that does not fit, the
frame falls back instead of dropping glyphs. A 2026-12-25 evaluation found no per-frame
CPU glyph raster bottleneck (glyphs rasterize only on atlas misses and stay resident;
see `docs/GPU_GLYPH_RASTER_EVALUATION.md`). Force the renderer with `SLINT_BACKEND=...`
or `XTERVO_GPU_NATIVE=0`. Real NVIDIA GPU frame-rate/latency data is still waiting for
user re-testing.

GPU-native translucent default backgrounds (`background_opacity < 100%`) are emitted as
straight-alpha RGBA with opaque glyphs/AA edges, inline images, selection/search fills,
color emoji and explicit cell backgrounds; theme/opacity changes force a full repaint.
Fractional HiDPI GPU targets use the physical size of the logical grid (60x16 @ 1.5 =>
810x456, not 840x464), and inline Sixel/IIP images scale by `scale_factor` (64x6 @ 1.5 =>
96x9). If `WGPU_ADAPTER_NAME` has no match or selects a non-display GPU on hybrid
Wayland, preflight logs the reason and falls back to CPU/Skia instead of panicking.

## Tabs and splits

Tabs can be reordered by dragging (a drop indicator shows the target gap).
Splits support divider dragging, double-clicking a pane handle to maximize/restore,
and dragging a handle onto another pane to swap. X11 supports dragging a tab out to
create a window and dropping it into another xtervo window; native Wayland supports
same-process cross-window tab DnD via the minimal vendored winit `wl_data_device`
patch (`docs/WAYLAND_DND_DECISION.md`); `wayland_tab_drag_out` controls tear-off.
The `xdg_toplevel_drag_v1` follow-pointer behavior is not wired (compositor decides
new-window position). `Ctrl+Shift+PageUp` / `Ctrl+Shift+PageDown` also move tabs.

## Drag and drop

External file drops work on X11 and native Wayland. The Wayland `wl_data_device`
bridge accepts only `text/uri-list` and fail-closed parses local `file://` URIs
(64 KiB total / 256 paths / 4096-byte path caps; rejects HTTP, remote hosts, malformed
encoding, NUL, query/fragment); hover uses window-local coordinates and routes through
`drop_files_into_pane` (read-only panes ignored). Invalid or non-`text/uri-list` offers
are destroyed without a drop. The visual bell respects GNOME's reduced-motion setting
(`org.gnome.desktop.interface enable-animations`); other desktops default to animating.

## Window position, size, and Quake mode

On X11, window position and size are managed by the app layer. Native Wayland does not
allow clients to set global positions, so `set_position` is a no-op and full Quake
positioning/dropdown/always-on-top/unminimize is unavailable. xtervo probes
`org.freedesktop.portal.GlobalShortcuts`: GNOME/Mutter 46 lacks that portal, so startup
and Settings explicitly report Quake unavailable with no XWayland grab or fake
registration; when the portal is available it binds the shortcut and on activation only
requests window attention/activation. Layer-shell, `xdg_toplevel_drag_v1` and runtime
window icons remain protocol/compositor boundaries (`docs/WAYLAND_ADAPTATION.md` §8).
Wayland session snapshots only store the size (`position_known=false`), so they never
pollute the next X11 restore with `(0,0)`.

## Clipboard and PRIMARY

Clipboard/PRIMARY works on X11 and native Wayland: the vendored winit `wl_data_device`
selection bridge supports text set/get/clear with bounded pipe reads (1 MiB / 500 ms)
and `zwp_primary_selection_device_manager_v1` when the compositor advertises it;
native failures fall back to arboard/XWayland and a readable reason is logged once.
Set/clear require a recent Wayland input serial (`NoSerial` otherwise); image clipboard
still uses arboard/XWayland (unavailable on pure Wayland without `DISPLAY`, logged
once), and unfocused pure-Wayland paste may have no selection offer until focused.

## Window icon

X11 uses the runtime `_NET_WM_ICON` property. On Wayland, the installed
`xtervo.desktop` is associated with `app_id=xtervo`, and no icon is written at runtime.

## Fonts and emoji

Installed monospace font families can be selected from Settings (bundled JetBrains
Mono/DejaVu fallbacks); Chinese automatically falls back to WenQuanYi Micro Hei /
Droid / Noto CJK. Color emoji are enabled by default (Noto Color Emoji CBDT/CBLC/sbix;
disable with `XTERVO_COLOR_EMOJI=0`). Opt-in primary ASCII ligature shaping is available
on GPU (`XTERVO_GPU_LIGATURES=1`) and CPU (`XTERVO_CPU_LIGATURES=1`). COLR v0/v1,
bounded OpenType `SVG ` glyphs (plain/gzip, bounded embedded PNG/JPEG/GIF/WebP
`data:image` raster images) and bounded plain `<text>/<tspan>` are supported using a
single local mono font from `discover_font_path()` (no system scan/network; <=256 chars,
<=64 text elements, <=512 laid-out glyphs; textPath/tref/altGlyph/external hrefs/CSS
imports rejected). COLR v1 negative normalized radial radii now follow the spec
(truncate at radius 0; Pad interpolated, Repeat/Reflect shifted, degenerate/unsafe
geometry fails closed) and default variation-axis instances are correct; arbitrary
non-default axis instances, external resources/textPath, and GPU non-PNG sbix
(JPEG/TIFF) still fall back to monochrome/placeholder. See `docs/FONT_FALLBACK.md`.

## Input methods (IME)

X11 uses winit's XIM (fcitx5 / ibus); native Wayland uses text-input-v3. Chinese input
has been tested with GNOME 46 + fcitx5 (pinyin); other compositors and IMEs still need
matrix testing. More Wayland limitations and verification details are in
[`docs/WAYLAND_ADAPTATION.md`](https://github.com/HeyTycho/xtervo/blob/main/docs/WAYLAND_ADAPTATION.md).

## Themes

- Following the system theme uses GNOME `gsettings monitor` when available and also
  polls `xdg-desktop-portal` `org.freedesktop.appearance color-scheme`; if neither
  yields a value it falls back to `gtk-theme` / `COLORFGBG` one-shot detection.
- Custom theme files are hot-reloaded (2s directory poll with write debounce); editing
  a theme file no longer requires a restart.

## Settings

Settings exposes font family, weight, line height, letter spacing, render scale and
font size controls. Search results focus the exact control (input/switch/stepper/
segmented) or scroll/highlight the row/card; the Tab focus chain is implemented.
Dynamic list rows still require Tab; read-only path/socket rows highlight without
stealing keyboard focus. The legacy modal presents the same controls in a different
presentation.

## Session restore

Session snapshots restore layout, geometry, title, cwd, profile association, and pinned
tabs, but not running processes. Screen/scrollback contents are off by default; with
`restore_scrollback=true` a clean exit/manual restart saves bounded per-pane visible
screen + history (0–2000 lines) into session v3 (gzip+base64), restored before PTY
output; corrupt per-leaf history only drops that pane. Budgets: 512 KiB compressed /
8 MiB decompressed per leaf, 1,000,000 cells per session, 32 MiB session/.bak file and
32 MiB restore decode budget; Unix files are 0600 but stored as plaintext (a design
proposal only exists in `docs/SESSION_ENCRYPTION_PROPOSAL.md`). With
`restore_session_on_startup=true`, layout autosave runs every 2s; `autosave_scrollback=true`
(Settings -> Terminal -> Behavior; effective only with `restore_scrollback &&
restore_session_on_startup`) adds a bounded background scrollback capture every 15s
without overlapping layout writes. SIGKILL restores the latest safe snapshot via the
running marker; save failures (ENOSPC/permissions) log and preserve session/.bak.
SSH/Serial/Telnet tabs keep title/layout/cwd and fall back to a plain shell by default;
opt-in `restore_connect_profiles=true` reconnects through the existing launch path
(Serial/Telnet failures fall back; SSH requires StrictHostKeyChecking ask/yes/true,
a non-revoked known_hosts entry, known proxy jump keys and non-interactive credentials;
otherwise it logs and falls back without startup modal dialogs).

## SSH, Serial, and Telnet profiles

By default these profiles are not reconnected by session restore: they are restored as
a plain shell with tab title, layout and cwd preserved to avoid making connections at
startup. Setting `restore_connect_profiles=true` (Settings -> Terminal -> Behavior;
startup/restore-time setting) opts into fail-closed reconnect as described above.

## Tab pinning

Tab pin means "pin to the left pinned area", not "always on top". Order can still be
changed within the pinned group; normal drags cannot cross into the unpinned group.
Cross-window tab drag follows X11/Wayland rules above.

## Profile appearance overrides

Profile appearance overrides are per-pane "pins": after a profile sets them, global
font-size, theme, and cursor changes do not refresh that pane. Clearing the profile
field and opening a new tab returns to inheritance.

## Packaging and updates

The repository ships tar.gz/.deb, `scripts/install-release.sh` (curl | sh with
SHA-256 verification), an AppImage build script with pinned appimagetool/type2
runtime versions, and AUR/Homebrew packaging files. Release artifacts optionally
support detached GPG signatures (`SHA256SUMS.asc`), and the installer can verify a
pinned public key/fingerprint; signing is disabled by default until maintainers
configure a key. A Flatpak manifest with committed `cargo-sources.json` (pinned
generator) and a pinned prebuilt Skia source exists under `packaging/flatpak/`.
`scripts/test_flatpak_build.sh` builds it locally in a Docker container
(flatpak-builder 1.4.4 with `org.freedesktop.Platform/Sdk/rust-stable` 25.08),
installs from the local repo, and verifies `flatpak run --command=xtervo ...
--version`, host-shell execution via `flatpak-spawn --host` (plus the
`XTERVO_FLATPAK_SANDBOX_SHELL=1` fallback), `FLATPAK_ID`-based Wayland app_id, and
an Xvfb first-frame smoke with default Font paths. `scripts/build_flatpak_bundle.sh`
exports `dist/xtervo-<version>-x86_64.flatpak`. The Flatpak is **not yet submitted
to Flathub** (no release CI or self-hosted `.flatpakrepo`).
Local verification (`scripts/test_release_local.sh`) covers reproducible AppImage
builds, clean-container AppImage/tar/.deb runs, and the offline `install-release.sh`
lifecycle. AUR and Homebrew are **not published yet**, and the AppImage is **not
uploaded to a release**. Explicit CLI auto-update is available (`xtervo --check-update`,
`xtervo --update` / `--check-update --install`): it checks the GitHub release API,
downloads into a private temp directory, always verifies SHA-256, enforces `gpgv`
verification when a pinned key/fingerprint is configured, and only runs the verified
package's `install.sh --prefix` (preserving previous-version rollback). There is no
silent/background updater or update UI. Panics also write a bounded, redacted local
crash report under the state crash directory; nothing is uploaded and there is no
"send report" button (`--diagnose` and `xtervo diag crash` expose it); crash upload is
not implemented. A Snap manifest (`packaging/snap/snapcraft.yaml`, static validation
only; not packed/published) and APT repository generator (`scripts/build_apt_repo.sh`,
local Packages/Release/optional GPG signing tests; no hosting/signing key) are provided.
Default-on release signing is still not implemented. Upgrades go through the new
tarball's `install.sh` or a new `.deb`; rollback uses `install.sh --rollback`. See
[Installation](installation.md), the
[platform support matrix](https://github.com/HeyTycho/xtervo/blob/main/docs/PLATFORM_SUPPORT.md)
and [`packaging/README.md`](https://github.com/HeyTycho/xtervo/blob/main/packaging/README.md).
