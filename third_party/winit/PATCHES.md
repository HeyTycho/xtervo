# Local patches to winit 0.30.13

This directory vendors winit 0.30.13 (Apache-2.0, see `LICENSE`) with a local
Wayland-only drag-and-drop bridge added by xtervo:

- `src/platform/wayland.rs`: public `dnd` module (`DndEvent`,
  `WindowExtWaylandDragAndDrop`, `set_dnd_handler`, `start_tab_drag`);
- `src/platform_impl/linux/wayland/dnd.rs`: raw wayland-client v3
  `wl_data_device` source + destination bridge (bounded non-blocking pipe I/O,
  per-device target state, no sctk data-device ownership cycles);
- `src/platform_impl/linux/wayland/state.rs`, `window/mod.rs`,
  `seat/pointer/mod.rs`, `mod.rs`: shared state, per-window handler, pointer
  press/release serial capture, and wiring.

The X11 backend is unchanged. Upstream copyright and license notices are
preserved in the vendored source and `LICENSE`. These modifications are
Copyright (c) 2026 xtervo contributors and are provided under the same
Apache-2.0 license as winit.
