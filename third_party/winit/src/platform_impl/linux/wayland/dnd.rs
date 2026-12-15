//! Minimal Wayland drag-and-drop bridge (data source + destination) used by xtervo.
//!
//! winit 0.30 has no Wayland DnD. This module uses smithay-client-toolkit's
//! data_device_manager support, sharing winit's existing wl_display/seat/queue,
//! and exposes start/handler hooks through `platform::wayland::dnd`.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;

use ahash::AHashMap;
use sctk::compositor::SurfaceData;
use sctk::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use sctk::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use sctk::data_device_manager::data_source::{DataSourceHandler, DragSource};
use sctk::data_device_manager::{DataDeviceManagerState, ReadPipe};
use sctk::reexports::client::backend::ObjectId;
use sctk::reexports::client::globals::GlobalList;
use sctk::reexports::client::protocol::wl_data_device::WlDataDevice;
use sctk::reexports::client::protocol::wl_data_device_manager::DndAction;
use sctk::reexports::client::protocol::wl_data_source::WlDataSource;
use sctk::reexports::client::protocol::wl_seat::WlSeat;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::{Connection, Proxy, QueueHandle};

use crate::platform::wayland::dnd::{DndEvent, DndHandler, StartDragError};
use crate::platform_impl::wayland::state::WinitState;
use crate::platform_impl::wayland::{make_wid, WindowId};

const MAX_DND_PAYLOAD: usize = 64 * 1024;

struct PointerPress {
    seat_id: ObjectId,
    serial: u32,
    down: bool,
}

struct DragState {
    window_id: WindowId,
    #[allow(dead_code)]
    mime: String,
    payload: Vec<u8>,
    #[allow(dead_code)]
    source: DragSource,
    finished: bool,
}

#[derive(Clone)]
struct TargetState {
    window_id: WindowId,
    mime: String,
}

pub(crate) struct WinitDndShared {
    manager: Option<Arc<DataDeviceManagerState>>,
    devices: Mutex<AHashMap<ObjectId, DataDevice>>,
    pointer: Mutex<Option<PointerPress>>,
    sources: Mutex<AHashMap<ObjectId, DragState>>,
    target: Mutex<Option<TargetState>>,
}

impl WinitDndShared {
    pub(crate) fn new(
        globals: &GlobalList,
        qh: &QueueHandle<WinitState>,
        seats: &[WlSeat],
    ) -> Arc<Self> {
        let manager = DataDeviceManagerState::bind(globals, qh).ok().map(Arc::new);
        let mut devices = AHashMap::default();
        if let Some(manager) = manager.as_ref() {
            for seat in seats {
                let device = manager.get_data_device(qh, seat);
                devices.insert(seat.id(), device);
            }
        }
        Arc::new(Self {
            manager,
            devices: Mutex::new(devices),
            pointer: Mutex::new(None),
            sources: Mutex::new(AHashMap::default()),
            target: Mutex::new(None),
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
    ) -> Result<(), StartDragError> {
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
        {
            let mut sources = self.sources.lock().unwrap();
            sources.retain(|_, state| !state.finished);
        }
        let source = manager.create_drag_and_drop_source(qh, [mime.to_string()], DndAction::Move);
        {
            let devices = self.devices.lock().unwrap();
            let Some(device) = devices.get(&seat_id) else {
                return Err(StartDragError::Unsupported);
            };
            source.start_drag(device, surface, None, serial);
        }
        let key = source.inner().id();
        self.sources.lock().unwrap().insert(
            key,
            DragState {
                window_id,
                mime: mime.to_string(),
                payload: payload.to_vec(),
                source,
                finished: false,
            },
        );
        Ok(())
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

fn active_offer(state: &WinitState, device: &WlDataDevice) -> Option<DragOffer> {
    let devices = state.dnd.devices.lock().unwrap();
    let data_device = devices.values().find(|dd| dd.inner().id() == device.id())?;
    data_device.data().drag_offer()
}

impl DataDeviceHandler for WinitState {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        device: &WlDataDevice,
        x: f64,
        y: f64,
        surface: &WlSurface,
    ) {
        let Some(offer) = active_offer(self, device) else {
            return;
        };
        let window_id = surface_window_id(surface);
        let Some(mime) = window_mime(self, window_id) else {
            return;
        };
        if window_handler(self, window_id).is_none() {
            return;
        }
        let offered = offer.with_mime_types(|types| types.iter().any(|t| t == &mime));
        if !offered {
            return;
        }
        offer.accept_mime_type(offer.serial, Some(mime.clone()));
        offer.set_actions(DndAction::Move, DndAction::Move);
        *self.dnd.target.lock().unwrap() = Some(TargetState { window_id, mime });
        emit_dnd(self, window_id, DndEvent::Enter { x, y });
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _device: &WlDataDevice,
    ) {
        if let Some(target) = self.dnd.target.lock().unwrap().take() {
            emit_dnd(self, target.window_id, DndEvent::Leave);
        }
    }

    fn motion(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _device: &WlDataDevice,
        x: f64,
        y: f64,
    ) {
        if let Some(target) = self.dnd.target.lock().unwrap().clone() {
            emit_dnd(self, target.window_id, DndEvent::Motion { x, y });
        }
    }

    fn selection(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _device: &WlDataDevice,
    ) {
    }

    fn drop_performed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        device: &WlDataDevice,
    ) {
        let Some(target) = self.dnd.target.lock().unwrap().take() else {
            return;
        };
        let Some(offer) = active_offer(self, device) else {
            return;
        };
        let Some(handler) = window_handler(self, target.window_id) else {
            return;
        };
        let x = offer.x;
        let y = offer.y;
        let mime = target.mime.clone();
        let Ok(pipe) = offer.receive(mime) else {
            return;
        };
        let _ = thread::Builder::new()
            .name("winit-wayland-dnd-read".into())
            .spawn(move || {
                let data = read_pipe(pipe);
                offer.finish();
                handler(DndEvent::Drop { x, y, data });
            });
    }
}

fn read_pipe(pipe: ReadPipe) -> Vec<u8> {
    let mut data = Vec::new();
    let mut limited = pipe.take((MAX_DND_PAYLOAD as u64).saturating_add(1));
    let _ = limited.read_to_end(&mut data);
    if data.len() > MAX_DND_PAYLOAD {
        data.truncate(MAX_DND_PAYLOAD);
    }
    data
}

impl DataOfferHandler for WinitState {
    fn source_actions(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        offer: &mut DragOffer,
        _actions: DndAction,
    ) {
        offer.set_actions(DndAction::Move, DndAction::Move);
    }

    fn selected_action(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _offer: &mut DragOffer,
        _actions: DndAction,
    ) {
    }
}

impl DataSourceHandler for WinitState {
    fn accept_mime(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _source: &WlDataSource,
        _mime: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        source: &WlDataSource,
        _mime: String,
        mut fd: sctk::data_device_manager::WritePipe,
    ) {
        let payload = self
            .dnd
            .sources
            .lock()
            .unwrap()
            .get(&source.id())
            .map(|state| state.payload.clone());
        if let Some(payload) = payload {
            let _ = fd.write_all(&payload);
            let _ = fd.flush();
        }
    }

    fn cancelled(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        source: &WlDataSource,
    ) {
        let removed = self.dnd.sources.lock().unwrap().remove(&source.id());
        if let Some(state) = removed {
            emit_dnd(self, state.window_id, DndEvent::Cancelled);
        }
    }

    fn dnd_dropped(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _source: &WlDataSource,
    ) {
    }

    fn dnd_finished(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        source: &WlDataSource,
    ) {
        let window_id = {
            let mut sources = self.dnd.sources.lock().unwrap();
            if let Some(state) = sources.get_mut(&source.id()) {
                state.finished = true;
                Some(state.window_id)
            } else {
                None
            }
        };
        if let Some(window_id) = window_id {
            emit_dnd(self, window_id, DndEvent::Finished);
        }
    }

    fn action(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _source: &WlDataSource,
        _action: DndAction,
    ) {
    }
}

sctk::delegate_data_device!(WinitState);
