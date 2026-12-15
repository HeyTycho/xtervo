//! Minimal Wayland drag-and-drop bridge (raw wayland-client, v3 only).
//!
//! winit 0.30 has no Wayland DnD. This module binds `wl_data_device_manager`
//! version 3 directly on winit's existing connection/queue, avoiding sctk's
//! data-device ownership cycle, and exposes source/destination hooks through
//! `platform::wayland::dnd`. All pipe I/O is non-blocking and time-bounded.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ahash::AHashMap;
use rustix::event::{PollFd, PollFlags};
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
use sctk::reexports::client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};

use crate::platform::wayland::dnd::{DndEvent, DndHandler, StartDragError};
use crate::platform_impl::wayland::state::WinitState;
use crate::platform_impl::wayland::{make_wid, WindowId};

const MAX_DND_PAYLOAD: usize = 64 * 1024;
const PIPE_TIMEOUT: Duration = Duration::from_millis(1500);

struct PointerPress {
    seat_id: ObjectId,
    serial: u32,
    down: bool,
}

struct DragState {
    window_id: WindowId,
    drag_id: u64,
    payload: Vec<u8>,
    source: WlDataSource,
    finished: bool,
}

#[derive(Clone)]
struct TargetState {
    window_id: WindowId,
    mime: String,
}

struct DeviceRuntime {
    device: WlDataDevice,
    drag_offer: Option<WlDataOffer>,
    pending_offer: Option<WlDataOffer>,
    target: Option<TargetState>,
    last_x: f64,
    last_y: f64,
}

#[derive(Default)]
struct OfferMeta {
    mimes: Vec<String>,
}

pub(crate) struct WinitDndShared {
    manager: Option<WlDataDeviceManager>,
    seat_devices: AHashMap<ObjectId, ObjectId>,
    devices: Mutex<AHashMap<ObjectId, DeviceRuntime>>,
    offers: Mutex<AHashMap<ObjectId, OfferMeta>>,
    pointer: Mutex<Option<PointerPress>>,
    sources: Mutex<AHashMap<ObjectId, DragState>>,
    next_drag_id: AtomicU64,
}

impl WinitDndShared {
    pub(crate) fn new(
        globals: &GlobalList,
        qh: &QueueHandle<WinitState>,
        seats: &[WlSeat],
    ) -> Arc<Self> {
        // Only protocol version 3 has dnd_finished/cancelled semantics we rely on.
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
            pointer: Mutex::new(None),
            sources: Mutex::new(AHashMap::default()),
            next_drag_id: AtomicU64::new(1),
        })
    }

    pub(crate) fn set_pointer(&self, seat: &WlSeat, serial: u32, down: bool) {
        let mut pointer = self.pointer.lock().unwrap();
        if down {
            *pointer = Some(PointerPress { seat_id: seat.id(), serial, down: true });
        } else if let Some(press) = pointer.as_mut() {
            if press.seat_id == seat.id() {
                press.down = false;
            }
        }
    }

    pub(crate) fn start_drag(
        &self,
        window_id: WindowId,
        surface: &WlSurface,
        qh: &QueueHandle<WinitState>,
        mime: &str,
        payload: &[u8],
    ) -> Result<u64, StartDragError> {
        let Some(manager) = self.manager.as_ref() else {
            return Err(StartDragError::Unsupported);
        };
        if payload.len() > MAX_DND_PAYLOAD {
            return Err(StartDragError::PayloadTooLarge);
        }
        let (seat_id, serial) = {
            let pointer = self.pointer.lock().unwrap();
            let press = pointer.as_ref().ok_or(StartDragError::NoPointerButton)?;
            if !press.down {
                return Err(StartDragError::NoPointerButton);
            }
            (press.seat_id.clone(), press.serial)
        };
        let Some(device_id) = self.seat_devices.get(&seat_id).cloned() else {
            return Err(StartDragError::Unsupported);
        };
        // Prune finished sources from earlier drags (destroy their protocol objects).
        let stale: Vec<WlDataSource> = {
            let mut sources = self.sources.lock().unwrap();
            let keys: Vec<ObjectId> = sources
                .iter()
                .filter(|(_, state)| state.finished)
                .map(|(key, _)| key.clone())
                .collect();
            keys.into_iter()
                .filter_map(|key| sources.remove(&key).map(|state| state.source))
                .collect()
        };
        for source in stale {
            source.destroy();
        }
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
                window_id,
                drag_id,
                payload: payload.to_vec(),
                source,
                finished: false,
            },
        );
        Ok(drag_id)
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

pub(crate) fn emit_dnd(state: &WinitState, window_id: WindowId, event: DndEvent) {
    if let Some(handler) = window_handler(state, window_id) {
        handler(event);
    }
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

fn destroy_source(source: &WlDataSource) {
    source.destroy();
}

fn write_pipe_bounded(fd: &OwnedFd, payload: &[u8]) -> bool {
    let deadline = Instant::now() + PIPE_TIMEOUT;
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

fn read_pipe_bounded(fd: &OwnedFd) -> Result<Vec<u8>, ()> {
    let deadline = Instant::now() + PIPE_TIMEOUT;
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(());
        }
        let wait_ms = (deadline - now).as_millis().clamp(1, 100) as i32;
        let mut fds = [PollFd::from_borrowed_fd(fd.as_fd(), PollFlags::IN)];
        match rustix::event::poll(&mut fds, wait_ms) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(()),
        }
        let revents = fds[0].revents();
        if revents.intersects(PollFlags::ERR | PollFlags::NVAL) {
            return Err(());
        }
        match rustix::io::read(fd.as_fd(), &mut buf) {
            Ok(0) => return Ok(data),
            Ok(n) => {
                if data.len().saturating_add(n) > MAX_DND_PAYLOAD {
                    return Err(());
                }
                data.extend_from_slice(&buf[..n]);
            }
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
            Err(_) => return Err(()),
        }
    }
}

impl Dispatch<WlDataDeviceManager, GlobalData, WinitState> for WinitState {
    fn event(
        _state: &mut Self,
        _proxy: &WlDataDeviceManager,
        _event: <WlDataDeviceManager as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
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
        _conn: &Connection,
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
                let accepted_mime = if window_enabled(state, window_id) {
                    window_mime(state, window_id).filter(|_| window_handler(state, window_id).is_some())
                } else {
                    None
                };
                let meta_mimes = id.as_ref().and_then(|offer| {
                    state.dnd.offers.lock().unwrap().get(&offer.id()).map(|meta| meta.mimes.clone())
                });
                let accepted = accepted_mime.filter(|mime| {
                    meta_mimes
                        .as_ref()
                        .is_some_and(|mimes| mimes.iter().any(|m| m == mime))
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
                        if let Some(mime) = accepted {
                            offer.accept(serial, Some(mime.clone()));
                            offer.set_actions(DndAction::Move, DndAction::Move);
                            dev.target = Some(TargetState { window_id, mime });
                        }
                    }
                    old.filter(|old| id_for_old.as_ref() != Some(old))
                };
                if let Some(old) = old_drag {
                    destroy_offer(&old, &state.dnd);
                }
                if dev_target_has_window(state, &device_id, window_id) {
                    emit_dnd(state, window_id, DndEvent::Enter { x, y });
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
                    emit_dnd(state, target.window_id, DndEvent::Leave);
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
                    emit_dnd(state, target.window_id, DndEvent::Motion { x, y });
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
                    if let Some(handler) = window_handler(state, target.window_id) {
                        handler(DndEvent::Failed { drag_id: None });
                    }
                    return;
                };
                let handler = window_handler(state, target.window_id);
                let Some(handler) = handler else {
                    destroy_offer(&offer, &state.dnd);
                    return;
                };
                let (read_fd, write_fd) = match pipe::pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) {
                    Ok(pipe) => pipe,
                    Err(_) => {
                        destroy_offer(&offer, &state.dnd);
                        handler(DndEvent::Failed { drag_id: None });
                        return;
                    }
                };
                offer.receive(target.mime.clone(), write_fd.as_fd());
                drop(write_fd);
                offer.finish();
                destroy_offer(&offer, &state.dnd);
                let failure_handler = handler.clone();
                let spawn = thread::Builder::new()
                    .name("winit-wayland-dnd-read".into())
                    .spawn(move || {
                        match read_pipe_bounded(&read_fd) {
                            Ok(data) => handler(DndEvent::Drop { x, y, data }),
                            Err(()) => handler(DndEvent::Failed { drag_id: None }),
                        }
                    });
                if spawn.is_err() {
                    failure_handler(DndEvent::Failed { drag_id: None });
                }
            }
            wl_data_device::Event::Selection { id } => {
                let (pending, drag_offer_id) = {
                    let mut devices = state.dnd.devices.lock().unwrap();
                    devices.get_mut(&device_id).map_or((None, None), |dev| {
                        (
                            dev.pending_offer.take(),
                            dev.drag_offer.as_ref().map(Proxy::id),
                        )
                    })
                };
                let mut to_destroy = Vec::new();
                if let Some(id) = id {
                    if drag_offer_id.as_ref() != Some(&id.id()) {
                        to_destroy.push(id);
                    }
                }
                if let Some(pending) = pending {
                    if drag_offer_id.as_ref() != Some(&pending.id())
                        && to_destroy.iter().all(|offer: &WlDataOffer| offer.id() != pending.id())
                    {
                        to_destroy.push(pending);
                    }
                }
                for offer in to_destroy {
                    destroy_offer(&offer, &state.dnd);
                }
            }
            _ => {}
        }
    }
}

fn dev_target_has_window(state: &WinitState, device_id: &ObjectId, window_id: WindowId) -> bool {
    state
        .dnd
        .devices
        .lock()
        .unwrap()
        .get(device_id)
        .and_then(|dev| dev.target.as_ref())
        .is_some_and(|target| target.window_id == window_id)
}

impl Dispatch<WlDataOffer, (), WinitState> for WinitState {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: <WlDataOffer as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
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
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type: _, fd } => {
                let payload = {
                    let sources = state.dnd.sources.lock().unwrap();
                    sources.get(&source.id()).map(|state| {
                        (
                            state.payload.clone(),
                            state.window_id,
                            state.drag_id,
                        )
                    })
                };
                let Some((payload, window_id, drag_id)) = payload else {
                    return;
                };
                let handler = window_handler(state, window_id);
                let _ = thread::Builder::new()
                    .name("winit-wayland-dnd-write".into())
                    .spawn(move || {
                        let ok = write_pipe_bounded(&fd, &payload);
                        if !ok {
                            if let Some(handler) = handler {
                                handler(DndEvent::Failed { drag_id: Some(drag_id) });
                            }
                        }
                    });
            }
            wl_data_source::Event::Cancelled => {
                let removed = state.dnd.sources.lock().unwrap().remove(&source.id());
                if let Some(drag) = removed {
                    destroy_source(&drag.source);
                    emit_dnd(state, drag.window_id, DndEvent::Cancelled { drag_id: drag.drag_id });
                }
            }
            wl_data_source::Event::DndDropPerformed => {}
            wl_data_source::Event::DndFinished => {
                let info = {
                    let mut sources = state.dnd.sources.lock().unwrap();
                    if let Some(drag) = sources.get_mut(&source.id()) {
                        drag.finished = true;
                        Some((drag.window_id, drag.drag_id))
                    } else {
                        None
                    }
                };
                if let Some((window_id, drag_id)) = info {
                    emit_dnd(state, window_id, DndEvent::Finished { drag_id });
                }
            }
            _ => {}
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
        let payload = b"xtervo-tab-drag-v1\npayload";
        let writer = thread::spawn(move || write_pipe_bounded(&write_fd, payload));
        let data = read_pipe_bounded(&read_fd).expect("bounded read");
        assert!(writer.join().unwrap());
        assert_eq!(data, payload);

        // 超过 64 KiB 上限必须失败，而不是截断后当成功。
        let (read_fd, write_fd) = test_pipe(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK);
        let big = vec![b'a'; MAX_DND_PAYLOAD + 16];
        let writer = thread::spawn(move || write_pipe_bounded(&write_fd, &big));
        assert!(read_pipe_bounded(&read_fd).is_err());
        let _ = writer.join();
    }

    #[test]
    fn bounded_pipe_times_out_and_does_not_block() {
        let (read_fd, write_fd) = test_pipe(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK);
        // No reader consumes -> writer times out and closes its fd.
        let start = Instant::now();
        let ok = write_pipe_bounded(&write_fd, &vec![b'x'; MAX_DND_PAYLOAD]);
        assert!(!ok);
        assert!(start.elapsed() < PIPE_TIMEOUT + Duration::from_secs(1));
        drop(write_fd);
        drop(read_fd);

        // Open write end with no data -> reader times out (no Drop event).
        let (read_fd, write_fd) = test_pipe(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK);
        let start = Instant::now();
        assert!(read_pipe_bounded(&read_fd).is_err());
        assert!(start.elapsed() < PIPE_TIMEOUT + Duration::from_secs(1));
        drop(write_fd);
    }
}
