//! Minimal Wayland drag-and-drop bridge (raw wayland-client, v3 only).
//!
//! winit 0.30 has no Wayland DnD. This module binds `wl_data_device_manager`
//! version 3 directly on winit's existing connection/queue and exposes
//! source/destination hooks through `platform::wayland::dnd`.
//!
//! Safety/lifecycle properties:
//! - no sctk data-device ownership cycles (raw proxies, user data `()`);
//! - destination offers are accepted only when their per-drag MIME matches a
//!   currently active local source drag; the matched local `drag_id` travels
//!   with the destination event so xterxo can bind a one-shot transaction;
//! - source pipe writes force `O_NONBLOCK` and run on a helper thread with a
//!   1500 ms deadline; destination reads are non-blocking, 64 KiB-capped and
//!   time-bounded; `finish()` is only sent after a successful read;
//! - source events use a handler captured at drag start, so closing the source
//!   window cannot strand cleanup events; pointer presses are tracked per
//!   window/seat/origin rather than as one global gesture.

use std::collections::VecDeque;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ahash::AHashMap;
use calloop::channel::Sender;
use rustix::event::{PollFd, PollFlags};
use rustix::fs::OFlags;
use rustix::pipe::{self, PipeFlags};
use sctk::compositor::SurfaceData;
use sctk::globals::GlobalData;
use sctk::reexports::client::backend::ObjectId;
use sctk::reexports::client::globals::GlobalList;
use sctk::reexports::client::protocol::wl_data_device::{self, WlDataDevice};
use sctk::reexports::client::protocol::wl_data_device_manager::{
    DndAction, WlDataDeviceManager,
};
use sctk::reexports::client::protocol::wl_data_offer::{self, WlDataOffer};
use sctk::reexports::client::protocol::wl_data_source::{self, WlDataSource};
use sctk::reexports::client::protocol::wl_seat::WlSeat;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::{event_created_child, Dispatch, Proxy, QueueHandle};

use crate::platform::wayland::dnd::{
    parse_text_uri_list, DndEvent, DndHandler, FileDropEvent, FileDropHandler, StartDragError,
};
use crate::platform_impl::wayland::state::WinitState;
use crate::platform_impl::wayland::{make_wid, WindowId};

const MAX_DND_PAYLOAD: usize = 64 * 1024;
const PIPE_TIMEOUT: Duration = Duration::from_millis(1500);
const FILE_DROP_MIME: &str = "text/uri-list";

struct PointerPress {
    serial: u32,
    down: bool,
    seq: u64,
}

#[derive(Clone)]
struct UiPointerSnapshot {
    seat: ObjectId,
    /// Left-button press serial that was current when this pointer event was
    /// queued (None when no left press was down at generation time).
    serial: Option<u32>,
}

struct DragState {
    drag_id: u64,
    device_id: ObjectId,
    mime: String,
    payload: Vec<u8>,
    source: WlDataSource,
    handler: Option<DndHandler>,
}

#[derive(Clone)]
enum TargetKind {
    /// Local xtervo tab-drag transaction; carries the matched source drag id.
    TabDrag { source_drag_id: u64 },
    /// External file-manager drag offering `text/uri-list`.
    FileDrop,
}

#[derive(Clone)]
struct TargetState {
    window_id: WindowId,
    mime: String,
    kind: TargetKind,
}

struct DeviceRuntime {
    device: WlDataDevice,
    drag_offer: Option<WlDataOffer>,
    pending_offer: Option<WlDataOffer>,
    /// Current CLIPBOARD selection offer. Kept alive until a new selection
    /// arrives (or selection is cleared), exactly like the protocol requires.
    selection_offer: Option<WlDataOffer>,
    target: Option<TargetState>,
    last_x: f64,
    last_y: f64,
}

#[derive(Default)]
struct OfferMeta {
    mimes: Vec<String>,
}

pub(crate) enum DndCompletion {
    ReadDone {
        drop_id: u64,
        result: Result<Vec<u8>, ()>,
    },
}

enum PendingDropKind {
    TabDrag {
        source_drag_id: u64,
        target_handler: Option<DndHandler>,
    },
    FileDrop {
        handler: Option<FileDropHandler>,
    },
}

struct PendingDrop {
    offer: WlDataOffer,
    target_window_id: WindowId,
    x: f64,
    y: f64,
    kind: PendingDropKind,
}

pub(crate) struct WinitDndShared {
    manager: Option<WlDataDeviceManager>,
    seat_devices: AHashMap<ObjectId, ObjectId>,
    devices: Mutex<AHashMap<ObjectId, DeviceRuntime>>,
    offers: Mutex<AHashMap<ObjectId, OfferMeta>>,
    pointer: Mutex<AHashMap<(WindowId, ObjectId), PointerPress>>,
    pointer_activity: Mutex<AHashMap<WindowId, (ObjectId, u64)>>,
    ui_pointer_activity: Mutex<AHashMap<WindowId, UiPointerSnapshot>>,
    ui_pointer_queues: Mutex<AHashMap<WindowId, VecDeque<UiPointerSnapshot>>>,
    pointer_seq: AtomicU64,
    sources: Mutex<AHashMap<ObjectId, DragState>>,
    pending_drops: Mutex<AHashMap<u64, PendingDrop>>,
    completion_tx: Sender<DndCompletion>,
    next_drag_id: AtomicU64,
    next_drop_id: AtomicU64,
}

impl WinitDndShared {
    pub(crate) fn new(
        globals: &GlobalList,
        qh: &QueueHandle<WinitState>,
        seats: &[WlSeat],
        completion_tx: Sender<DndCompletion>,
    ) -> Arc<Self> {
        // Version 3 is required for dnd_finished/cancelled semantics.
        let manager: Option<WlDataDeviceManager> = globals.bind(qh, 3..=3, GlobalData).ok();
        let mut seat_devices = AHashMap::default();
        let mut devices = AHashMap::default();
        if let Some(manager) = manager.as_ref() {
            for seat in seats {
                let device: WlDataDevice = manager.get_data_device(seat, qh, ());
                let device_id = device.id();
                seat_devices.insert(seat.id(), device_id.clone());
                devices.insert(
                    device_id,
                    DeviceRuntime {
                        device,
                        drag_offer: None,
                        pending_offer: None,
                        selection_offer: None,
                        target: None,
                        last_x: 0.0,
                        last_y: 0.0,
                    },
                );
            }
        }
        Arc::new(Self {
            manager,
            seat_devices,
            devices: Mutex::new(devices),
            offers: Mutex::new(AHashMap::default()),
            pointer: Mutex::new(AHashMap::default()),
            pointer_activity: Mutex::new(AHashMap::default()),
            ui_pointer_activity: Mutex::new(AHashMap::default()),
            ui_pointer_queues: Mutex::new(AHashMap::default()),
            pointer_seq: AtomicU64::new(1),
            sources: Mutex::new(AHashMap::default()),
            pending_drops: Mutex::new(AHashMap::default()),
            completion_tx,
            next_drag_id: AtomicU64::new(1),
            next_drop_id: AtomicU64::new(1),
        })
    }

    pub(crate) fn set_pointer(
        &self,
        window_id: WindowId,
        seat: &WlSeat,
        serial: u32,
        down: bool,
    ) {
        let key = (window_id, seat.id());
        let mut pointer = self.pointer.lock().unwrap();
        if down {
            let seq = self.pointer_seq.fetch_add(1, Ordering::Relaxed);
            pointer.insert(key, PointerPress { serial, down: true, seq });
        } else if let Some(press) = pointer.get_mut(&key) {
            press.down = false;
        }
    }

    pub(crate) fn note_pointer_activity(&self, window_id: WindowId, seat: &WlSeat) {
        let seq = self.pointer_seq.fetch_add(1, Ordering::Relaxed);
        self.pointer_activity
            .lock()
            .unwrap()
            .insert(window_id, (seat.id(), seq));
    }

    /// Record the seat and current left-press serial for a pointer WindowEvent
    /// about to be queued for the UI. The snapshot cannot be overwritten by a
    /// later release/re-press arriving in the same Wayland batch.
    pub(crate) fn record_ui_pointer_event(&self, window_id: WindowId, seat: &WlSeat) {
        let snapshot = {
            let pointer = self.pointer.lock().unwrap();
            let serial = pointer
                .get(&(window_id, seat.id()))
                .filter(|press| press.down)
                .map(|press| press.serial);
            UiPointerSnapshot { seat: seat.id(), serial }
        };
        self.ui_pointer_queues
            .lock()
            .unwrap()
            .entry(window_id)
            .or_default()
            .push_back(snapshot);
    }

    /// Called by the winit event loop right before a pointer WindowEvent is
    /// delivered to the application; this is the seat/serial the UI is
    /// reacting to.
    pub(crate) fn note_ui_pointer_event_delivered(&self, window_id: WindowId) {
        let snapshot = self
            .ui_pointer_queues
            .lock()
            .unwrap()
            .get_mut(&window_id)
            .and_then(|queue| queue.pop_front());
        if let Some(snapshot) = snapshot {
            self.ui_pointer_activity.lock().unwrap().insert(window_id, snapshot);
        }
    }

    pub(crate) fn remove_window(&self, window_id: WindowId) {
        self.pointer.lock().unwrap().retain(|(wid, _), _| *wid != window_id);
        self.pointer_activity.lock().unwrap().remove(&window_id);
        self.ui_pointer_activity.lock().unwrap().remove(&window_id);
        self.ui_pointer_queues.lock().unwrap().remove(&window_id);
    }

    pub(crate) fn start_drag(
        &self,
        window_id: WindowId,
        surface: &WlSurface,
        qh: &QueueHandle<WinitState>,
        mime: &str,
        payload: &[u8],
        handler: Option<DndHandler>,
    ) -> Result<u64, StartDragError> {
        let Some(manager) = self.manager.as_ref() else {
            return Err(StartDragError::Unsupported);
        };
        if payload.len() > MAX_DND_PAYLOAD {
            return Err(StartDragError::PayloadTooLarge);
        }
        let (seat_id, serial) = {
            let ui_snapshot = self.ui_pointer_activity.lock().unwrap().get(&window_id).cloned();
            let raw_seat = self
                .pointer_activity
                .lock()
                .unwrap()
                .get(&window_id)
                .map(|(seat, _)| seat.clone());
            let pointer = self.pointer.lock().unwrap();
            if let Some(snapshot) = ui_snapshot {
                // The UI is reacting to a specific pointer event. Only its
                // snapshotted serial is valid; never borrow a later press.
                let serial = snapshot.serial.ok_or(StartDragError::NoPointerButton)?;
                let press = pointer
                    .get(&(window_id, snapshot.seat.clone()))
                    .ok_or(StartDragError::NoPointerButton)?;
                if !press.down || press.serial != serial {
                    return Err(StartDragError::NoPointerButton);
                }
                (snapshot.seat, serial)
            } else {
                let preferred = raw_seat.and_then(|seat| {
                    pointer
                        .get(&(window_id, seat.clone()))
                        .filter(|press| press.down)
                        .map(|press| (seat, press.serial))
                });
                preferred
                    .or_else(|| {
                        pointer
                            .iter()
                            .filter(|((wid, _), press)| *wid == window_id && press.down)
                            .max_by_key(|(_, press)| press.seq)
                            .map(|((_, seat), press)| (seat.clone(), press.serial))
                    })
                    .ok_or(StartDragError::NoPointerButton)?
            }
        };
        let Some(device_id) = self.seat_devices.get(&seat_id).cloned() else {
            return Err(StartDragError::Unsupported);
        };
        let drag_id = self.next_drag_id.fetch_add(1, Ordering::Relaxed);
        let source: WlDataSource = manager.create_data_source(qh, ());
        source.offer(mime.to_string());
        source.set_actions(DndAction::Move);
        {
            let devices = self.devices.lock().unwrap();
            let Some(device) = devices.get(&device_id) else {
                source.destroy();
                return Err(StartDragError::Unsupported);
            };
            device.device.start_drag(Some(&source), surface, None, serial);
        }
        let key = source.id();
        self.sources.lock().unwrap().insert(
            key,
            DragState {
                drag_id,
                device_id: device_id.clone(),
                mime: mime.to_string(),
                payload: payload.to_vec(),
                source,
                handler,
            },
        );
        Ok(drag_id)
    }

    pub(crate) fn manager(&self) -> Option<WlDataDeviceManager> {
        self.manager.clone()
    }

    /// Clone the per-seat data device handles so the clipboard bridge can issue
    /// `set_selection` on the same `wl_data_device` objects winit already owns.
    pub(crate) fn data_devices_by_seat(&self) -> AHashMap<ObjectId, WlDataDevice> {
        let devices = self.devices.lock().unwrap();
        self.seat_devices
            .iter()
            .filter_map(|(seat, device_id)| {
                devices.get(device_id).map(|dev| (seat.clone(), dev.device.clone()))
            })
            .collect()
    }

    /// Snapshot the active CLIPBOARD selection offer and its advertised MIMEs.
    /// Prefers `preferred_seat` (the seat of the most recent input event).
    pub(crate) fn current_selection_offer(
        &self,
        preferred_seat: Option<&ObjectId>,
    ) -> Option<(WlDataOffer, Vec<String>)> {
        let devices = self.devices.lock().unwrap();
        let offers = self.offers.lock().unwrap();
        let find = |dev: &DeviceRuntime| -> Option<(WlDataOffer, Vec<String>)> {
            let offer = dev.selection_offer.as_ref()?;
            let mimes = offers
                .get(&offer.id())
                .map(|meta| meta.mimes.clone())
                .unwrap_or_default();
            Some((offer.clone(), mimes))
        };
        if let Some(seat) = preferred_seat {
            if let Some(device_id) = self.seat_devices.get(seat) {
                if let Some(dev) = devices.get(device_id) {
                    if let Some(found) = find(dev) {
                        return Some(found);
                    }
                }
            }
        }
        devices.values().find_map(find)
    }

    /// Destroy cached CLIPBOARD selection offers after an explicit clear.
    pub(crate) fn clear_selection_offers(&self) {
        let mut old = Vec::new();
        {
            let mut devices = self.devices.lock().unwrap();
            for dev in devices.values_mut() {
                if let Some(offer) = dev.selection_offer.take() {
                    old.push(offer);
                }
            }
        }
        for offer in old {
            destroy_offer(&offer, self);
        }
    }
}

pub(crate) fn window_handler(state: &WinitState, window_id: WindowId) -> Option<DndHandler> {
    let requests = state.window_requests.borrow();
    requests.get(&window_id).and_then(|requests| requests.dnd_handler())
}

pub(crate) fn window_mime(state: &WinitState, window_id: WindowId) -> Option<String> {
    let requests = state.window_requests.borrow();
    requests.get(&window_id).and_then(|requests| requests.dnd_mime())
}

pub(crate) fn window_enabled(state: &WinitState, window_id: WindowId) -> bool {
    let requests = state.window_requests.borrow();
    requests
        .get(&window_id)
        .is_some_and(|requests| requests.dnd_enabled())
}

pub(crate) fn window_file_drop_handler(
    state: &WinitState,
    window_id: WindowId,
) -> Option<FileDropHandler> {
    let requests = state.window_requests.borrow();
    requests
        .get(&window_id)
        .and_then(|requests| requests.file_drop_handler())
}

pub(crate) fn window_file_drop_enabled(state: &WinitState, window_id: WindowId) -> bool {
    let requests = state.window_requests.borrow();
    requests.get(&window_id).is_some_and(|requests| {
        requests.file_drop_enabled() && requests.file_drop_handler().is_some()
    })
}

fn emit_to(handler: Option<DndHandler>, event: DndEvent) {
    if let Some(handler) = handler {
        handler(event);
    }
}

fn emit_file_drop_to(handler: Option<FileDropHandler>, event: FileDropEvent) {
    if let Some(handler) = handler {
        handler(event);
    }
}

fn emit_file_drop(state: &WinitState, window_id: WindowId, event: FileDropEvent) {
    emit_file_drop_to(window_file_drop_handler(state, window_id), event);
}

fn emit_dnd(state: &WinitState, window_id: WindowId, event: DndEvent) {
    emit_to(window_handler(state, window_id), event);
}

fn surface_window_id(surface: &WlSurface) -> WindowId {
    let parent = surface
        .data::<SurfaceData>()
        .and_then(|data| data.parent_surface())
        .unwrap_or(surface);
    make_wid(parent)
}

fn destroy_offer(offer: &WlDataOffer, shared: &WinitDndShared) {
    shared.offers.lock().unwrap().remove(&offer.id());
    offer.destroy();
}

fn remove_source(shared: &WinitDndShared, source_id: &ObjectId) -> Option<DragState> {
    let state = shared.sources.lock().unwrap().remove(source_id)?;
    state.source.destroy();
    Some(state)
}

/// Remove the local source drag matching `drag_id`, destroy its source, and
/// return its stored handler. Used by transfer-failure paths to terminate the
/// transaction without relying on a later compositor event.
fn fail_source_drag(shared: &WinitDndShared, drag_id: u64) -> Option<DndHandler> {
    let key = {
        let sources = shared.sources.lock().unwrap();
        sources
            .iter()
            .find(|(_, state)| state.drag_id == drag_id)
            .map(|(key, _)| key.clone())
    };
    let state = key.and_then(|key| remove_source(shared, &key))?;
    state.handler
}

pub(crate) fn write_pipe_bounded_timeout(
    fd: &OwnedFd,
    payload: &[u8],
    timeout: Duration,
) -> bool {
    // The FD comes from the destination client; force non-blocking ourselves so
    // a blocking descriptor can never stall the write helper past the deadline.
    let flags = match rustix::fs::fcntl_getfl(fd.as_fd()) {
        Ok(flags) => flags | OFlags::NONBLOCK,
        Err(_) => return false,
    };
    if rustix::fs::fcntl_setfl(fd.as_fd(), flags).is_err() {
        return false;
    }
    let deadline = Instant::now() + timeout;
    let mut offset = 0usize;
    while offset < payload.len() {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let wait_ms = (deadline - now).as_millis().clamp(1, 100) as i32;
        let mut fds = [PollFd::from_borrowed_fd(fd.as_fd(), PollFlags::OUT)];
        match rustix::event::poll(&mut fds, wait_ms) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return false,
        }
        if fds[0]
            .revents()
            .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
        {
            return false;
        }
        match rustix::io::write(fd.as_fd(), &payload[offset..]) {
            Ok(0) => return false,
            Ok(n) => offset += n,
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
            Err(_) => return false,
        }
    }
    true
}

fn write_pipe_bounded(fd: &OwnedFd, payload: &[u8]) -> bool {
    write_pipe_bounded_timeout(fd, payload, PIPE_TIMEOUT)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipeReadError {
    Timeout,
    TooLarge,
    Io,
}

pub(crate) fn read_pipe_bounded_max(
    fd: &OwnedFd,
    max_len: usize,
    timeout: Duration,
) -> Result<Vec<u8>, PipeReadError> {
    let deadline = Instant::now() + timeout;
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(PipeReadError::Timeout);
        }
        let wait_ms = (deadline - now).as_millis().clamp(1, 100) as i32;
        let mut fds = [PollFd::from_borrowed_fd(fd.as_fd(), PollFlags::IN)];
        match rustix::event::poll(&mut fds, wait_ms) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(PipeReadError::Io),
        }
        let revents = fds[0].revents();
        if revents.intersects(PollFlags::ERR | PollFlags::NVAL) {
            return Err(PipeReadError::Io);
        }
        match rustix::io::read(fd.as_fd(), &mut buf) {
            Ok(0) => return Ok(data),
            Ok(n) => {
                if data.len().saturating_add(n) > max_len {
                    return Err(PipeReadError::TooLarge);
                }
                data.extend_from_slice(&buf[..n]);
            }
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
            Err(_) => return Err(PipeReadError::Io),
        }
    }
}

fn read_pipe_bounded(fd: &OwnedFd) -> Result<Vec<u8>, ()> {
    read_pipe_bounded_max(fd, MAX_DND_PAYLOAD, PIPE_TIMEOUT).map_err(|_| ())
}

fn spawn_write_payload(
    state: &WinitState,
    source: &WlDataSource,
    fd: OwnedFd,
) -> bool {
    let info = {
        let sources = state.dnd.sources.lock().unwrap();
        sources.get(&source.id()).map(|drag| drag.payload.clone())
    };
    let Some(payload) = info else {
        return false;
    };
    // The write fd closes when this helper exits (success or failure). The
    // destination validates the received bytes against the exact source
    // payload, so a partial/failed write can never be confirmed as success.
    let _ = thread::Builder::new()
        .name("winit-wayland-dnd-write".into())
        .spawn(move || {
            let _ = write_pipe_bounded(&fd, &payload);
        });
    true
}

impl Dispatch<WlDataDeviceManager, GlobalData, WinitState> for WinitState {
    fn event(
        _state: &mut Self,
        _proxy: &WlDataDeviceManager,
        _event: <WlDataDeviceManager as Proxy>::Event,
        _data: &GlobalData,
        _conn: &sctk::reexports::client::Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDevice, (), WinitState> for WinitState {
    event_created_child!(WinitState, WlDataDevice, [
        0 => (WlDataOffer, ())
    ]);

    fn event(
        state: &mut Self,
        device: &WlDataDevice,
        event: <WlDataDevice as Proxy>::Event,
        _data: &(),
        conn: &sctk::reexports::client::Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let device_id = device.id();
        match event {
            wl_data_device::Event::DataOffer { id } => {
                state
                    .dnd
                    .offers
                    .lock()
                    .unwrap()
                    .insert(id.id(), OfferMeta::default());
                let old = {
                    let mut devices = state.dnd.devices.lock().unwrap();
                    devices.get_mut(&device_id).and_then(|dev| {
                        let old = dev.pending_offer.replace(id.clone());
                        old.filter(|old| {
                            old.id() != id.id()
                                && dev.drag_offer.as_ref().map(Proxy::id) != Some(old.id())
                        })
                    })
                };
                if let Some(old) = old {
                    destroy_offer(&old, &state.dnd);
                }
            }
            wl_data_device::Event::Enter { serial, surface, x, y, id } => {
                let window_id = surface_window_id(&surface);
                let prefix = if window_enabled(state, window_id) {
                    window_mime(state, window_id).filter(|_| window_handler(state, window_id).is_some())
                } else {
                    None
                };
                let file_drop_enabled = window_file_drop_enabled(state, window_id);
                // Accept either a matching local tab-drag offer (per-drag MIME
                // bound to an active local source) or an external file offer
                // that advertises exactly `text/uri-list`. Never accept
                // arbitrary MIME types.
                let accepted: Option<(String, TargetKind)> = id.as_ref().and_then(|offer| {
                    let mimes = state
                        .dnd
                        .offers
                        .lock()
                        .unwrap()
                        .get(&offer.id())
                        .map(|meta| meta.mimes.clone())?;
                    if let Some(prefix) = prefix.as_ref() {
                        let sources = state.dnd.sources.lock().unwrap();
                        for mime in &mimes {
                            if !mime.starts_with(prefix) {
                                continue;
                            }
                            if let Some(drag) = sources
                                .values()
                                .find(|drag| drag.mime == *mime && drag.device_id == device_id)
                            {
                                return Some((
                                    mime.clone(),
                                    TargetKind::TabDrag { source_drag_id: drag.drag_id },
                                ));
                            }
                        }
                    }
                    if file_drop_enabled && mimes.iter().any(|mime| mime == FILE_DROP_MIME) {
                        return Some((FILE_DROP_MIME.to_string(), TargetKind::FileDrop));
                    }
                    None
                });
                let id_for_old = id.clone();
                let old_drag = {
                    let mut devices = state.dnd.devices.lock().unwrap();
                    let Some(dev) = devices.get_mut(&device_id) else {
                        return;
                    };
                    dev.last_x = x;
                    dev.last_y = y;
                    dev.target = None;
                    let old = dev.drag_offer.take();
                    if let Some(offer) = id {
                        if dev.pending_offer.as_ref().is_some_and(|pending| pending == &offer) {
                            dev.pending_offer = None;
                        }
                        dev.drag_offer = Some(offer.clone());
                        if let Some((mime, kind)) = accepted {
                            offer.accept(serial, Some(mime.clone()));
                            match &kind {
                                TargetKind::TabDrag { .. } => {
                                    offer.set_actions(DndAction::Move, DndAction::Move);
                                }
                                TargetKind::FileDrop => {
                                    offer.set_actions(DndAction::Copy, DndAction::Copy);
                                }
                            }
                            dev.target = Some(TargetState { window_id, mime, kind });
                        }
                    }
                    old.filter(|old| id_for_old.as_ref() != Some(old))
                };
                if let Some(old) = old_drag {
                    destroy_offer(&old, &state.dnd);
                }
                let accepted_here = state
                    .dnd
                    .devices
                    .lock()
                    .unwrap()
                    .get(&device_id)
                    .and_then(|dev| dev.target.clone())
                    .filter(|target| target.window_id == window_id);
                if let Some(target) = accepted_here {
                    match target.kind {
                        TargetKind::TabDrag { .. } => {
                            emit_dnd(state, window_id, DndEvent::Enter { x, y });
                        }
                        TargetKind::FileDrop => {
                            emit_file_drop(state, window_id, FileDropEvent::Hover { x, y });
                        }
                    }
                }
            }
            wl_data_device::Event::Leave => {
                let (target, offer) = {
                    let mut devices = state.dnd.devices.lock().unwrap();
                    devices.get_mut(&device_id).map_or((None, None), |dev| {
                        (dev.target.take(), dev.drag_offer.take())
                    })
                };
                if let Some(offer) = offer {
                    destroy_offer(&offer, &state.dnd);
                }
                if let Some(target) = target {
                    match target.kind {
                        TargetKind::TabDrag { .. } => {
                            emit_dnd(state, target.window_id, DndEvent::Leave);
                        }
                        TargetKind::FileDrop => {
                            emit_file_drop(state, target.window_id, FileDropEvent::Leave);
                        }
                    }
                }
            }
            wl_data_device::Event::Motion { time: _, x, y } => {
                let target = {
                    let mut devices = state.dnd.devices.lock().unwrap();
                    devices.get_mut(&device_id).and_then(|dev| {
                        dev.last_x = x;
                        dev.last_y = y;
                        dev.target.clone()
                    })
                };
                if let Some(target) = target {
                    match target.kind {
                        TargetKind::TabDrag { .. } => {
                            emit_dnd(state, target.window_id, DndEvent::Motion { x, y });
                        }
                        TargetKind::FileDrop => {
                            emit_file_drop(
                                state,
                                target.window_id,
                                FileDropEvent::Motion { x, y },
                            );
                        }
                    }
                }
            }
            wl_data_device::Event::Drop => {
                let (target, offer, x, y) = {
                    let mut devices = state.dnd.devices.lock().unwrap();
                    let Some(dev) = devices.get_mut(&device_id) else {
                        return;
                    };
                    (dev.target.take(), dev.drag_offer.take(), dev.last_x, dev.last_y)
                };
                let Some(target) = target else {
                    if let Some(offer) = offer {
                        destroy_offer(&offer, &state.dnd);
                    }
                    return;
                };
                let Some(offer) = offer else {
                    match target.kind {
                        TargetKind::TabDrag { .. } => {
                            emit_to(
                                window_handler(state, target.window_id),
                                DndEvent::Failed { drag_id: None },
                            );
                        }
                        TargetKind::FileDrop => {
                            emit_file_drop(state, target.window_id, FileDropEvent::Failed);
                        }
                    }
                    return;
                };
                match target.kind {
                    TargetKind::TabDrag { source_drag_id } => {
                        let Some(handler) = window_handler(state, target.window_id) else {
                            destroy_offer(&offer, &state.dnd);
                            let _ = conn.flush();
                            let failed_handler = fail_source_drag(&state.dnd, source_drag_id);
                            emit_to(
                                failed_handler,
                                DndEvent::Failed { drag_id: Some(source_drag_id) },
                            );
                            return;
                        };
                        let (read_fd, write_fd) =
                            match pipe::pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) {
                                Ok(pipe) => pipe,
                                Err(_) => {
                                    destroy_offer(&offer, &state.dnd);
                                    let failed_handler =
                                        fail_source_drag(&state.dnd, source_drag_id);
                                    emit_to(
                                        failed_handler.or(Some(handler)),
                                        DndEvent::Failed { drag_id: Some(source_drag_id) },
                                    );
                                    return;
                                }
                            };
                        offer.receive(target.mime.clone(), write_fd.as_fd());
                        drop(write_fd);
                        let drop_id = state.dnd.next_drop_id.fetch_add(1, Ordering::Relaxed);
                        let target_handler_outer = handler.clone();
                        state.dnd.pending_drops.lock().unwrap().insert(
                            drop_id,
                            PendingDrop {
                                offer: offer.clone(),
                                target_window_id: target.window_id,
                                x,
                                y,
                                kind: PendingDropKind::TabDrag {
                                    source_drag_id,
                                    target_handler: Some(handler),
                                },
                            },
                        );
                        let tx = state.dnd.completion_tx.clone();
                        let spawn = thread::Builder::new()
                            .name("winit-wayland-dnd-read".into())
                            .spawn(move || {
                                let result = read_pipe_bounded(&read_fd);
                                let _ = tx.send(DndCompletion::ReadDone { drop_id, result });
                            });
                        if spawn.is_err() {
                            state.dnd.pending_drops.lock().unwrap().remove(&drop_id);
                            destroy_offer(&offer, &state.dnd);
                            let _ = conn.flush();
                            let failed_handler = fail_source_drag(&state.dnd, source_drag_id);
                            emit_to(
                                failed_handler.or(Some(target_handler_outer)),
                                DndEvent::Failed { drag_id: Some(source_drag_id) },
                            );
                        }
                    }
                    TargetKind::FileDrop => {
                        let Some(handler) = window_file_drop_handler(state, target.window_id)
                        else {
                            destroy_offer(&offer, &state.dnd);
                            let _ = conn.flush();
                            return;
                        };
                        let (read_fd, write_fd) =
                            match pipe::pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) {
                                Ok(pipe) => pipe,
                                Err(_) => {
                                    destroy_offer(&offer, &state.dnd);
                                    let _ = conn.flush();
                                    emit_file_drop_to(
                                        Some(handler),
                                        FileDropEvent::Failed,
                                    );
                                    return;
                                }
                            };
                        offer.receive(FILE_DROP_MIME.to_string(), write_fd.as_fd());
                        drop(write_fd);
                        let drop_id = state.dnd.next_drop_id.fetch_add(1, Ordering::Relaxed);
                        let handler_outer = handler.clone();
                        state.dnd.pending_drops.lock().unwrap().insert(
                            drop_id,
                            PendingDrop {
                                offer: offer.clone(),
                                target_window_id: target.window_id,
                                x,
                                y,
                                kind: PendingDropKind::FileDrop { handler: Some(handler) },
                            },
                        );
                        let tx = state.dnd.completion_tx.clone();
                        let spawn = thread::Builder::new()
                            .name("winit-wayland-filedrop-read".into())
                            .spawn(move || {
                                let result = read_pipe_bounded(&read_fd);
                                let _ = tx.send(DndCompletion::ReadDone { drop_id, result });
                            });
                        if spawn.is_err() {
                            state.dnd.pending_drops.lock().unwrap().remove(&drop_id);
                            destroy_offer(&offer, &state.dnd);
                            let _ = conn.flush();
                            emit_file_drop_to(Some(handler_outer), FileDropEvent::Failed);
                        }
                    }
                }
            }
            wl_data_device::Event::Selection { id } => {
                let mut to_destroy: Vec<WlDataOffer> = Vec::new();
                let mut push_unique = |offer: WlDataOffer| {
                    if !to_destroy.iter().any(|old: &WlDataOffer| old.id() == offer.id()) {
                        to_destroy.push(offer);
                    }
                };
                {
                    let mut devices = state.dnd.devices.lock().unwrap();
                    match devices.get_mut(&device_id) {
                        Some(dev) => {
                            let drag_offer_id = dev.drag_offer.as_ref().map(Proxy::id);
                            let old_selection = dev.selection_offer.take();
                            let pending = dev.pending_offer.take();
                            match id {
                                Some(new_offer) => {
                                    let new_id = new_offer.id();
                                    if let Some(old) = old_selection {
                                        if old.id() != new_id {
                                            push_unique(old);
                                        }
                                    }
                                    if let Some(pending) = pending {
                                        if pending.id() != new_id
                                            && drag_offer_id.as_ref() != Some(&pending.id())
                                        {
                                            push_unique(pending);
                                        }
                                    }
                                    if drag_offer_id.as_ref() != Some(&new_id) {
                                        dev.selection_offer = Some(new_offer);
                                    }
                                    // Never alias the active drag offer as a
                                    // selection offer; destroying one later would
                                    // invalidate the other. If a faulty compositor
                                    // sends it as selection, simply ignore it.
                                }
                                None => {
                                    if let Some(old) = old_selection {
                                        if drag_offer_id.as_ref() != Some(&old.id()) {
                                            push_unique(old);
                                        }
                                    }
                                    if let Some(pending) = pending {
                                        if drag_offer_id.as_ref() != Some(&pending.id()) {
                                            push_unique(pending);
                                        }
                                    }
                                }
                            }
                        }
                        None => {
                            if let Some(id) = id {
                                push_unique(id);
                            }
                        }
                    }
                }
                // Destroy stale offers only after releasing the devices lock.
                for offer in to_destroy {
                    destroy_offer(&offer, &state.dnd);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataOffer, (), WinitState> for WinitState {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: <WlDataOffer as Proxy>::Event,
        _data: &(),
        _conn: &sctk::reexports::client::Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            if let Some(meta) = state.dnd.offers.lock().unwrap().get_mut(&offer.id()) {
                meta.mimes.push(mime_type);
            }
        }
    }
}

impl Dispatch<WlDataSource, (), WinitState> for WinitState {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: <WlDataSource as Proxy>::Event,
        _data: &(),
        conn: &sctk::reexports::client::Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type: _, fd } => {
                let is_drag_source = state
                    .dnd
                    .sources
                    .lock()
                    .unwrap()
                    .contains_key(&source.id());
                if is_drag_source {
                    let _ = spawn_write_payload(state, source, fd);
                } else {
                    state.clipboard.write_clipboard_source(source, fd);
                }
            }
            wl_data_source::Event::Cancelled => {
                if let Some(drag) = remove_source(&state.dnd, &source.id()) {
                    let aborting_local_drop = state.abort_pending_for_drag(drag.drag_id, conn);
                    let event = if aborting_local_drop {
                        // A local target already received the Drop; cancellation
                        // is a transfer failure, not "dropped outside" tear-off.
                        DndEvent::Failed { drag_id: Some(drag.drag_id) }
                    } else {
                        DndEvent::Cancelled { drag_id: drag.drag_id }
                    };
                    emit_to(drag.handler, event);
                } else {
                    state.clipboard.cancel_clipboard_source(source);
                }
            }
            wl_data_source::Event::DndFinished => {
                if let Some(drag) = remove_source(&state.dnd, &source.id()) {
                    emit_to(drag.handler, DndEvent::Finished { drag_id: drag.drag_id });
                }
            }
            wl_data_source::Event::DndDropPerformed => {}
            wl_data_source::Event::Target { mime_type: _ } => {}
            wl_data_source::Event::Action { .. } => {}
            _ => {}
        }
    }
}

impl WinitState {
    pub(crate) fn abort_pending_for_drag(
        &mut self,
        drag_id: u64,
        conn: &sctk::reexports::client::Connection,
    ) -> bool {
        let pending: Vec<PendingDrop> = {
            let mut drops = self.dnd.pending_drops.lock().unwrap();
            let keys: Vec<u64> = drops
                .iter()
                .filter(|(_, p)| {
                    matches!(
                        &p.kind,
                        PendingDropKind::TabDrag { source_drag_id, .. }
                            if *source_drag_id == drag_id
                    )
                })
                .map(|(k, _)| *k)
                .collect();
            keys.into_iter().filter_map(|key| drops.remove(&key)).collect()
        };
        let had_pending = !pending.is_empty();
        for drop in pending {
            self.dnd.offers.lock().unwrap().remove(&drop.offer.id());
            drop.offer.destroy();
        }
        if had_pending {
            let _ = conn.flush();
        }
        had_pending
    }

    pub(crate) fn handle_dnd_completion(&mut self, completion: DndCompletion) {
        match completion {
            DndCompletion::ReadDone { drop_id, result } => {
                let Some(pending) = self.dnd.pending_drops.lock().unwrap().remove(&drop_id) else {
                    return;
                };
                let offer = pending.offer;
                let connection = self.connection.clone();
                match pending.kind {
                    PendingDropKind::TabDrag {
                        source_drag_id,
                        target_handler,
                    } => {
                        let target_alive =
                            window_handler(self, pending.target_window_id).is_some();
                        let expected = self
                            .dnd
                            .sources
                            .lock()
                            .unwrap()
                            .values()
                            .find(|drag| drag.drag_id == source_drag_id)
                            .map(|drag| drag.payload.clone());
                        let success = match (&result, &expected) {
                            (Ok(data), Some(payload)) => target_alive && data == payload,
                            _ => false,
                        };
                        if success {
                            let Ok(data) = result else { return };
                            let target_handler =
                                window_handler(self, pending.target_window_id)
                                    .or(target_handler);
                            self.dnd.offers.lock().unwrap().remove(&offer.id());
                            offer.finish();
                            offer.destroy();
                            if let Some(connection) = connection.as_ref() {
                                let _ = connection.flush();
                            }
                            emit_to(
                                target_handler,
                                DndEvent::Drop {
                                    x: pending.x,
                                    y: pending.y,
                                    data,
                                    source_drag_id,
                                },
                            );
                        } else {
                            let source_handler = fail_source_drag(&self.dnd, source_drag_id);
                            self.dnd.offers.lock().unwrap().remove(&offer.id());
                            // No finish on failure: destroying the offer cancels
                            // the source protocol-side so Move data is not acknowledged.
                            offer.destroy();
                            if let Some(connection) = connection.as_ref() {
                                let _ = connection.flush();
                            }
                            if let Some(source_handler) = source_handler {
                                source_handler(DndEvent::Failed {
                                    drag_id: Some(source_drag_id),
                                });
                            } else {
                                emit_to(
                                    target_handler,
                                    DndEvent::Failed { drag_id: None },
                                );
                            }
                        }
                    }
                    PendingDropKind::FileDrop { handler } => {
                        let target_alive =
                            window_file_drop_handler(self, pending.target_window_id).is_some();
                        let parsed = match (&result, target_alive) {
                            (Ok(data), true) => parse_text_uri_list(data).ok(),
                            _ => None,
                        };
                        if let Some(paths) = parsed {
                            let target_handler =
                                window_file_drop_handler(self, pending.target_window_id)
                                    .or(handler);
                            self.dnd.offers.lock().unwrap().remove(&offer.id());
                            offer.finish();
                            offer.destroy();
                            if let Some(connection) = connection.as_ref() {
                                let _ = connection.flush();
                            }
                            emit_file_drop_to(
                                target_handler,
                                FileDropEvent::Drop {
                                    x: pending.x,
                                    y: pending.y,
                                    paths,
                                },
                            );
                        } else {
                            self.dnd.offers.lock().unwrap().remove(&offer.id());
                            // Fail closed: malformed/oversized/non-file URI lists
                            // are not acknowledged and never reach the drop path.
                            offer.destroy();
                            if let Some(connection) = connection.as_ref() {
                                let _ = connection.flush();
                            }
                            let target_handler =
                                window_file_drop_handler(self, pending.target_window_id)
                                    .or(handler);
                            emit_file_drop_to(target_handler, FileDropEvent::Failed);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pipe(flags: PipeFlags) -> (OwnedFd, OwnedFd) {
        pipe::pipe_with(flags).expect("pipe")
    }

    #[test]
    fn bounded_pipe_roundtrip_and_limit() {
        let (read_fd, write_fd) = test_pipe(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK);
        let payload: &[u8] = b"xtervo-tab-drag-v1\npayload";
        let writer = thread::spawn(move || write_pipe_bounded(&write_fd, payload));
        let data = read_pipe_bounded(&read_fd).expect("bounded read");
        assert!(writer.join().unwrap());
        assert_eq!(data, payload);

        let (read_fd, write_fd) = test_pipe(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK);
        let big = vec![b'a'; MAX_DND_PAYLOAD + 16];
        let writer = thread::spawn(move || write_pipe_bounded(&write_fd, &big));
        assert!(read_pipe_bounded(&read_fd).is_err());
        let _ = writer.join();
    }

    #[test]
    fn blocking_write_fd_is_made_nonblocking_and_times_out() {
        // Pipe without NONBLOCK: write_pipe_bounded must set O_NONBLOCK itself.
        let (read_fd, write_fd) = test_pipe(PipeFlags::CLOEXEC);
        let start = Instant::now();
        // Larger than the default pipe buffer without a reader; deadline bounds it.
        let ok = write_pipe_bounded(&write_fd, &vec![b'x'; MAX_DND_PAYLOAD + 16]);
        assert!(!ok);
        assert!(start.elapsed() < PIPE_TIMEOUT + Duration::from_secs(1));
        drop(read_fd);
        drop(write_fd);

        let (read_fd, write_fd) = test_pipe(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK);
        let start = Instant::now();
        assert!(read_pipe_bounded(&read_fd).is_err());
        assert!(start.elapsed() < PIPE_TIMEOUT + Duration::from_secs(1));
        drop(write_fd);
    }
}
