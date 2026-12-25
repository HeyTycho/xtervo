//! Native Wayland CLIPBOARD / PRIMARY selection text bridge.
//!
//! This uses winit's existing raw `wl_data_device_manager` v3 binding and
//! `wl_data_device` objects (`wl_data_device.set_selection`), plus
//! `wp_primary_selection_unstable_v1` when the compositor advertises it. No
//! `ext-/wlr-data-control` global is required, so it works on GNOME/Mutter 46.
//!
//! Safety/lifecycle properties:
//! - input serials are tracked per seat from keyboard and pointer events; a
//!   clipboard set/clear without a recent valid serial fails closed;
//! - local selections serialize through shared state (multi-window safe):
//!   replacing or clearing a source destroys the old source exactly once;
//! - selection offers are kept alive until replaced/cleared; stale offers are
//!   destroyed and their MIME metadata removed;
//! - source pipe writes run on helper threads with a deadline; destination
//!   reads are non-blocking, bounded to 1 MiB and <= 500 ms;
//! - only UTF-8 text MIME types are ever offered/accepted here.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ahash::AHashMap;
use rustix::pipe::{self, PipeFlags};
use sctk::globals::GlobalData;
use sctk::reexports::client::backend::ObjectId;
use sctk::reexports::client::globals::GlobalList;
use sctk::reexports::client::protocol::wl_data_device::WlDataDevice;
use sctk::reexports::client::protocol::wl_data_device_manager::WlDataDeviceManager;
use sctk::reexports::client::protocol::wl_data_offer::WlDataOffer;
use sctk::reexports::client::protocol::wl_data_source::WlDataSource;
use sctk::reexports::client::protocol::wl_seat::WlSeat;
use sctk::reexports::client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use sctk::reexports::protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_device_v1::{
        self, ZwpPrimarySelectionDeviceV1,
    },
    zwp_primary_selection_offer_v1::{self, ZwpPrimarySelectionOfferV1},
    zwp_primary_selection_source_v1::{
        self, ZwpPrimarySelectionSourceV1,
    },
};

use crate::platform::wayland::clipboard::{
    preferred_text_mime, ClipboardError, ClipboardKind, TEXT_MIME_TYPES,
};
use crate::platform_impl::wayland::dnd::{
    read_pipe_bounded_max, write_pipe_bounded_timeout, PipeReadError, WinitDndShared,
};
use crate::platform_impl::wayland::state::WinitState;

pub(crate) const MAX_CLIPBOARD_PAYLOAD: usize = 1024 * 1024;
pub(crate) const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(500);
const CLIPBOARD_WRITE_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy)]
struct SerialRecord {
    serial: u32,
    seq: u64,
}

#[derive(Default, Clone)]
struct SeatInputSerials {
    keyboard: Option<SerialRecord>,
    pointer: Option<SerialRecord>,
}

struct LocalClipboardSource {
    id: ObjectId,
    source: WlDataSource,
    payload: Vec<u8>,
}

struct LocalPrimarySource {
    id: ObjectId,
    source: ZwpPrimarySelectionSourceV1,
    payload: Vec<u8>,
}

struct PrimaryDeviceRuntime {
    device: ZwpPrimarySelectionDeviceV1,
    pending_offer: Option<ZwpPrimarySelectionOfferV1>,
    selection_offer: Option<ZwpPrimarySelectionOfferV1>,
}

struct ClipboardRuntime {
    next_seq: u64,
    serials: AHashMap<ObjectId, SeatInputSerials>,
    clipboard_source: Option<LocalClipboardSource>,
    primary_source: Option<LocalPrimarySource>,
    primary_devices: AHashMap<ObjectId, PrimaryDeviceRuntime>,
    primary_offers: AHashMap<ObjectId, Vec<String>>,
}

pub(crate) struct WinitClipboardShared {
    /// Existing winit `wl_data_device_manager` (v3) binding, shared with DnD.
    manager: Option<WlDataDeviceManager>,
    /// `wp_primary_selection_device_manager_v1`, if advertised. GNOME/Mutter
    /// does not advertise it; wlroots/KWin generally do.
    primary_manager: Option<ZwpPrimarySelectionDeviceManagerV1>,
    /// Seat id -> winit's `wl_data_device` handle for that seat.
    seat_devices: AHashMap<ObjectId, WlDataDevice>,
    /// Seat id -> `zwp_primary_selection_device_v1` object id.
    primary_seat_devices: AHashMap<ObjectId, ObjectId>,
    runtime: Mutex<ClipboardRuntime>,
}

impl WinitClipboardShared {
    pub(crate) fn new(
        globals: &GlobalList,
        qh: &QueueHandle<WinitState>,
        seats: &[WlSeat],
        manager: Option<WlDataDeviceManager>,
        seat_devices: AHashMap<ObjectId, WlDataDevice>,
    ) -> Arc<Self> {
        let primary_manager: Option<ZwpPrimarySelectionDeviceManagerV1> =
            globals.bind(qh, 1..=1, GlobalData).ok();
        let mut primary_devices = AHashMap::new();
        let mut primary_seat_devices = AHashMap::new();
        if let Some(primary_manager) = primary_manager.as_ref() {
            for seat in seats {
                let device: ZwpPrimarySelectionDeviceV1 = primary_manager.get_device(seat, qh, ());
                let device_id = device.id();
                primary_seat_devices.insert(seat.id(), device_id.clone());
                primary_devices.insert(
                    device_id,
                    PrimaryDeviceRuntime {
                        device,
                        pending_offer: None,
                        selection_offer: None,
                    },
                );
            }
        }
        Arc::new(Self {
            manager,
            primary_manager,
            seat_devices,
            primary_seat_devices,
            runtime: Mutex::new(ClipboardRuntime {
                next_seq: 1,
                serials: AHashMap::default(),
                clipboard_source: None,
                primary_source: None,
                primary_devices,
                primary_offers: AHashMap::default(),
            }),
        })
    }

    pub(crate) fn note_keyboard_serial(&self, seat: &WlSeat, serial: u32) {
        self.note_serial(seat, serial, true);
    }

    pub(crate) fn note_pointer_serial(&self, seat: &WlSeat, serial: u32) {
        self.note_serial(seat, serial, false);
    }

    fn note_serial(&self, seat: &WlSeat, serial: u32, keyboard: bool) {
        if serial == 0 {
            return;
        }
        let mut runtime = self.runtime.lock().unwrap();
        let seq = runtime.next_seq;
        runtime.next_seq = runtime.next_seq.saturating_add(1);
        let record = SerialRecord { serial, seq };
        let entry = runtime.serials.entry(seat.id()).or_default();
        if keyboard {
            entry.keyboard = Some(record);
        } else {
            entry.pointer = Some(record);
        }
    }

    fn latest_seat_id(&self) -> Option<ObjectId> {
        let runtime = self.runtime.lock().unwrap();
        runtime
            .serials
            .iter()
            .flat_map(|(seat, serials)| {
                [serials.keyboard, serials.pointer]
                    .into_iter()
                    .flatten()
                    .map(move |record| (record.seq, seat.clone()))
            })
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, seat)| seat)
    }

    fn serial_for_seat_with_device(&self, primary: bool) -> Option<(ObjectId, u32)> {
        let runtime = self.runtime.lock().unwrap();
        let mut best: Option<(u64, ObjectId, u32)> = None;
        for (seat, serials) in &runtime.serials {
            let has_device = if primary {
                self.primary_seat_devices.contains_key(seat)
            } else {
                self.seat_devices.contains_key(seat)
            };
            if !has_device {
                continue;
            }
            for record in [serials.keyboard, serials.pointer].into_iter().flatten() {
                if best.as_ref().is_none_or(|(seq, _, _)| record.seq > *seq) {
                    best = Some((record.seq, seat.clone(), record.serial));
                }
            }
        }
        best.map(|(_, seat, serial)| (seat, serial))
    }

    pub(crate) fn set_text(
        &self,
        kind: ClipboardKind,
        qh: &QueueHandle<WinitState>,
        text: &str,
        conn: &Connection,
    ) -> Result<(), ClipboardError> {
        let payload = text.as_bytes().to_vec();
        validate_clipboard_payload(&payload)?;
        match kind {
            ClipboardKind::Clipboard => self.set_clipboard_text(qh, payload, conn),
            ClipboardKind::Primary => self.set_primary_text(qh, payload, conn),
        }
    }

    fn set_clipboard_text(
        &self,
        qh: &QueueHandle<WinitState>,
        payload: Vec<u8>,
        conn: &Connection,
    ) -> Result<(), ClipboardError> {
        let Some(manager) = self.manager.as_ref() else {
            return Err(ClipboardError::Unsupported);
        };
        let Some((seat_id, serial)) = self.serial_for_seat_with_device(false) else {
            return Err(ClipboardError::NoSerial);
        };
        let Some(device) = self.seat_devices.get(&seat_id) else {
            return Err(ClipboardError::Unsupported);
        };
        let source: WlDataSource = manager.create_data_source(qh, ());
        for mime in TEXT_MIME_TYPES {
            source.offer(mime.to_string());
        }
        let source_id = source.id();
        let old = {
            let mut runtime = self.runtime.lock().unwrap();
            runtime.clipboard_source.replace(LocalClipboardSource {
                id: source_id.clone(),
                source: source.clone(),
                payload,
            })
        };
        // Make the new source current before destroying the previous one so
        // the compositor never treats source destruction as unsetting the
        // selection while the new source is pending.
        device.set_selection(Some(&source), serial);
        if let Some(old) = old {
            old.source.destroy();
        }
        if conn.flush().is_err() {
            self.drop_clipboard_source_if(&source_id);
            return Err(ClipboardError::Wayland);
        }
        Ok(())
    }

    fn set_primary_text(
        &self,
        qh: &QueueHandle<WinitState>,
        payload: Vec<u8>,
        conn: &Connection,
    ) -> Result<(), ClipboardError> {
        let Some(manager) = self.primary_manager.as_ref() else {
            return Err(ClipboardError::Unsupported);
        };
        let Some((seat_id, serial)) = self.serial_for_seat_with_device(true) else {
            return Err(ClipboardError::NoSerial);
        };
        let Some(device_id) = self.primary_seat_devices.get(&seat_id) else {
            return Err(ClipboardError::Unsupported);
        };
        let device = {
            let runtime = self.runtime.lock().unwrap();
            runtime
                .primary_devices
                .get(device_id)
                .map(|dev| dev.device.clone())
        }
        .ok_or(ClipboardError::Unsupported)?;
        let source: ZwpPrimarySelectionSourceV1 = manager.create_source(qh, ());
        for mime in TEXT_MIME_TYPES {
            source.offer(mime.to_string());
        }
        let source_id = source.id();
        let old = {
            let mut runtime = self.runtime.lock().unwrap();
            runtime.primary_source.replace(LocalPrimarySource {
                id: source_id.clone(),
                source: source.clone(),
                payload,
            })
        };
        device.set_selection(Some(&source), serial);
        if let Some(old) = old {
            old.source.destroy();
        }
        if conn.flush().is_err() {
            self.drop_primary_source_if(&source_id);
            return Err(ClipboardError::Wayland);
        }
        Ok(())
    }

    pub(crate) fn clear(
        &self,
        kind: ClipboardKind,
        dnd: &WinitDndShared,
        conn: &Connection,
    ) -> Result<(), ClipboardError> {
        match kind {
            ClipboardKind::Clipboard => self.clear_clipboard_selection(dnd, conn),
            ClipboardKind::Primary => self.clear_primary_selection(conn),
        }
    }

    fn clear_clipboard_selection(
        &self,
        dnd: &WinitDndShared,
        conn: &Connection,
    ) -> Result<(), ClipboardError> {
        let Some(_manager) = self.manager.as_ref() else {
            return Err(ClipboardError::Unsupported);
        };
        let Some((seat_id, serial)) = self.serial_for_seat_with_device(false) else {
            return Err(ClipboardError::NoSerial);
        };
        let Some(device) = self.seat_devices.get(&seat_id) else {
            return Err(ClipboardError::Unsupported);
        };
        let old = self.runtime.lock().unwrap().clipboard_source.take();
        // Unset the selection while the source is still valid; destroying the
        // active source first lets compositors keep/recreate a stale offer.
        device.set_selection(None, serial);
        if let Some(old) = old {
            old.source.destroy();
        }
        dnd.clear_selection_offers();
        if conn.flush().is_err() {
            return Err(ClipboardError::Wayland);
        }
        Ok(())
    }

    fn clear_primary_selection(&self, conn: &Connection) -> Result<(), ClipboardError> {
        let Some(_manager) = self.primary_manager.as_ref() else {
            return Err(ClipboardError::Unsupported);
        };
        let Some((seat_id, serial)) = self.serial_for_seat_with_device(true) else {
            return Err(ClipboardError::NoSerial);
        };
        let Some(device_id) = self.primary_seat_devices.get(&seat_id) else {
            return Err(ClipboardError::Unsupported);
        };
        let device = {
            let runtime = self.runtime.lock().unwrap();
            runtime
                .primary_devices
                .get(device_id)
                .map(|dev| dev.device.clone())
        }
        .ok_or(ClipboardError::Unsupported)?;
        let (old, offers) = {
            let mut runtime = self.runtime.lock().unwrap();
            let old = runtime.primary_source.take();
            let mut offers = Vec::new();
            for dev in runtime.primary_devices.values_mut() {
                if let Some(offer) = dev.selection_offer.take() {
                    offers.push(offer);
                }
            }
            for offer in &offers {
                runtime.primary_offers.remove(&offer.id());
            }
            (old, offers)
        };
        device.set_selection(None, serial);
        if let Some(old) = old {
            old.source.destroy();
        }
        for offer in offers {
            offer.destroy();
        }
        if conn.flush().is_err() {
            return Err(ClipboardError::Wayland);
        }
        Ok(())
    }

    pub(crate) fn get_text(
        &self,
        kind: ClipboardKind,
        dnd: &WinitDndShared,
        conn: &Connection,
    ) -> Result<Option<String>, ClipboardError> {
        match kind {
            ClipboardKind::Clipboard => self.get_clipboard_text(dnd, conn),
            ClipboardKind::Primary => self.get_primary_text(conn),
        }
    }

    fn get_clipboard_text(
        &self,
        dnd: &WinitDndShared,
        conn: &Connection,
    ) -> Result<Option<String>, ClipboardError> {
        if self.manager.is_none() {
            return Err(ClipboardError::Unsupported);
        }
        // Same-process roundtrip: the UI thread would otherwise block waiting
        // for its own Send event to be dispatched by the event loop.
        let local_payload = {
            let runtime = self.runtime.lock().unwrap();
            runtime.clipboard_source.as_ref().map(|src| src.payload.clone())
        };
        if let Some(payload) = local_payload {
            return bytes_to_text(payload).map(Some);
        }
        let preferred = self.latest_seat_id();
        let Some((offer, mimes)) = dnd.current_selection_offer(preferred.as_ref()) else {
            return Ok(None);
        };
        let Some(mime) = preferred_text_mime(&mimes) else {
            return Ok(None);
        };
        read_offer_text(&offer, mime, conn).map(Some)
    }

    fn get_primary_text(&self, conn: &Connection) -> Result<Option<String>, ClipboardError> {
        if self.primary_manager.is_none() {
            return Err(ClipboardError::Unsupported);
        }
        let preferred = self.latest_seat_id();
        let (local_payload, offer_and_mimes) = {
            let runtime = self.runtime.lock().unwrap();
            let local = runtime.primary_source.as_ref().map(|src| src.payload.clone());
            let mut found = None;
            if let Some(seat_id) = preferred.as_ref() {
                if let Some(device_id) = self.primary_seat_devices.get(seat_id) {
                    if let Some(dev) = runtime.primary_devices.get(device_id) {
                        if let Some(offer) = dev.selection_offer.as_ref() {
                            let mimes = runtime
                                .primary_offers
                                .get(&offer.id())
                                .cloned()
                                .unwrap_or_default();
                            found = Some((offer.clone(), mimes));
                        }
                    }
                }
            }
            if found.is_none() {
                for dev in runtime.primary_devices.values() {
                    if let Some(offer) = dev.selection_offer.as_ref() {
                        let mimes = runtime
                            .primary_offers
                            .get(&offer.id())
                            .cloned()
                            .unwrap_or_default();
                        found = Some((offer.clone(), mimes));
                        break;
                    }
                }
            }
            (local, found)
        };
        if let Some(payload) = local_payload {
            return bytes_to_text(payload).map(Some);
        }
        let Some((offer, mimes)) = offer_and_mimes else {
            return Ok(None);
        };
        let Some(mime) = preferred_text_mime(&mimes) else {
            return Ok(None);
        };
        let (read_fd, write_fd) = pipe::pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)
            .map_err(|_| ClipboardError::ReadFailed)?;
        offer.receive(mime.to_string(), write_fd.as_fd());
        drop(write_fd);
        if conn.flush().is_err() {
            return Err(ClipboardError::Wayland);
        }
        let data =
            read_pipe_bounded_max(&read_fd, MAX_CLIPBOARD_PAYLOAD, CLIPBOARD_READ_TIMEOUT)
                .map_err(map_pipe_error)?;
        bytes_to_text(data).map(Some)
    }

    pub(crate) fn write_clipboard_source(&self, source: &WlDataSource, fd: OwnedFd) {
        let src_id = source.id();
        let payload = {
            let runtime = self.runtime.lock().unwrap();
            runtime
                .clipboard_source
                .as_ref()
                .filter(|src| src.id == src_id)
                .map(|src| src.payload.clone())
        };
        if let Some(payload) = payload {
            spawn_clipboard_write(payload, fd);
        }
    }

    pub(crate) fn cancel_clipboard_source(&self, source: &WlDataSource) {
        let old = {
            let mut runtime = self.runtime.lock().unwrap();
            if runtime
                .clipboard_source
                .as_ref()
                .is_some_and(|src| src.id == source.id())
            {
                runtime.clipboard_source.take()
            } else {
                None
            }
        };
        if let Some(old) = old {
            old.source.destroy();
        }
    }

    fn drop_clipboard_source_if(&self, source_id: &ObjectId) {
        let old = {
            let mut runtime = self.runtime.lock().unwrap();
            if runtime
                .clipboard_source
                .as_ref()
                .is_some_and(|src| &src.id == source_id)
            {
                runtime.clipboard_source.take()
            } else {
                None
            }
        };
        if let Some(old) = old {
            old.source.destroy();
        }
    }

    fn drop_primary_source_if(&self, source_id: &ObjectId) {
        let old = {
            let mut runtime = self.runtime.lock().unwrap();
            if runtime
                .primary_source
                .as_ref()
                .is_some_and(|src| &src.id == source_id)
            {
                runtime.primary_source.take()
            } else {
                None
            }
        };
        if let Some(old) = old {
            old.source.destroy();
        }
    }

    fn write_primary_source(&self, source: &ZwpPrimarySelectionSourceV1, fd: OwnedFd) {
        let src_id = source.id();
        let payload = {
            let runtime = self.runtime.lock().unwrap();
            runtime
                .primary_source
                .as_ref()
                .filter(|src| src.id == src_id)
                .map(|src| src.payload.clone())
        };
        if let Some(payload) = payload {
            spawn_clipboard_write(payload, fd);
        }
    }

    fn cancel_primary_source(&self, source: &ZwpPrimarySelectionSourceV1) {
        let old = {
            let mut runtime = self.runtime.lock().unwrap();
            if runtime
                .primary_source
                .as_ref()
                .is_some_and(|src| src.id == source.id())
            {
                runtime.primary_source.take()
            } else {
                None
            }
        };
        if let Some(old) = old {
            old.source.destroy();
        }
    }

    fn primary_data_offer(
        &self,
        device: &ZwpPrimarySelectionDeviceV1,
        offer: ZwpPrimarySelectionOfferV1,
    ) {
        let mut to_destroy = Vec::new();
        {
            let mut runtime = self.runtime.lock().unwrap();
            runtime.primary_offers.insert(offer.id(), Vec::new());
            match runtime.primary_devices.get_mut(&device.id()) {
                Some(dev) => {
                    if let Some(old) = dev.pending_offer.replace(offer) {
                        runtime.primary_offers.remove(&old.id());
                        to_destroy.push(old);
                    }
                }
                None => {
                    runtime.primary_offers.remove(&offer.id());
                    to_destroy.push(offer);
                }
            }
        }
        for old in to_destroy {
            old.destroy();
        }
    }

    fn primary_selection_event(
        &self,
        device: &ZwpPrimarySelectionDeviceV1,
        id: Option<ZwpPrimarySelectionOfferV1>,
    ) {
        let mut to_destroy: Vec<ZwpPrimarySelectionOfferV1> = Vec::new();
        let mut push_unique = |offer: ZwpPrimarySelectionOfferV1| {
            if !to_destroy
                .iter()
                .any(|old: &ZwpPrimarySelectionOfferV1| old.id() == offer.id())
            {
                to_destroy.push(offer);
            }
        };
        {
            let mut runtime = self.runtime.lock().unwrap();
            match runtime.primary_devices.get_mut(&device.id()) {
                Some(dev) => {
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
                                if pending.id() != new_id {
                                    push_unique(pending);
                                }
                            }
                            dev.selection_offer = Some(new_offer);
                        }
                        None => {
                            if let Some(old) = old_selection {
                                push_unique(old);
                            }
                            if let Some(pending) = pending {
                                push_unique(pending);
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
            for offer in &to_destroy {
                runtime.primary_offers.remove(&offer.id());
            }
        }
        for offer in to_destroy {
            offer.destroy();
        }
    }

    fn primary_offer_mime(
        &self,
        offer: &ZwpPrimarySelectionOfferV1,
        mime_type: String,
    ) {
        let mut runtime = self.runtime.lock().unwrap();
        if let Some(mimes) = runtime.primary_offers.get_mut(&offer.id()) {
            mimes.push(mime_type);
        }
    }
}

fn validate_clipboard_payload(payload: &[u8]) -> Result<(), ClipboardError> {
    if payload.len() > MAX_CLIPBOARD_PAYLOAD {
        Err(ClipboardError::PayloadTooLarge)
    } else {
        Ok(())
    }
}

fn bytes_to_text(data: Vec<u8>) -> Result<String, ClipboardError> {
    String::from_utf8(data).map_err(|_| ClipboardError::InvalidData)
}

fn map_pipe_error(error: PipeReadError) -> ClipboardError {
    match error {
        PipeReadError::Timeout => ClipboardError::Timeout,
        PipeReadError::TooLarge => ClipboardError::PayloadTooLarge,
        PipeReadError::Io => ClipboardError::ReadFailed,
    }
}

fn read_offer_text(
    offer: &WlDataOffer,
    mime: &str,
    conn: &Connection,
) -> Result<String, ClipboardError> {
    let (read_fd, write_fd) = pipe::pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)
        .map_err(|_| ClipboardError::ReadFailed)?;
    offer.receive(mime.to_string(), write_fd.as_fd());
    drop(write_fd);
    if conn.flush().is_err() {
        return Err(ClipboardError::Wayland);
    }
    let data = read_pipe_bounded_max(&read_fd, MAX_CLIPBOARD_PAYLOAD, CLIPBOARD_READ_TIMEOUT)
        .map_err(map_pipe_error)?;
    bytes_to_text(data)
}

fn spawn_clipboard_write(payload: Vec<u8>, fd: OwnedFd) {
    if validate_clipboard_payload(&payload).is_err() {
        return;
    }
    let _ = thread::Builder::new()
        .name("winit-wayland-clipboard-write".into())
        .spawn(move || {
            let _ = write_pipe_bounded_timeout(&fd, &payload, CLIPBOARD_WRITE_TIMEOUT);
        });
}

impl Dispatch<ZwpPrimarySelectionDeviceManagerV1, GlobalData, WinitState> for WinitState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpPrimarySelectionDeviceManagerV1,
        _event: <ZwpPrimarySelectionDeviceManagerV1 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, (), WinitState> for WinitState {
    event_created_child!(WinitState, ZwpPrimarySelectionDeviceV1, [
        0 => (ZwpPrimarySelectionOfferV1, ())
    ]);

    fn event(
        state: &mut Self,
        device: &ZwpPrimarySelectionDeviceV1,
        event: <ZwpPrimarySelectionDeviceV1 as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_device_v1::Event::DataOffer { offer } => {
                state.clipboard.primary_data_offer(device, offer);
            }
            zwp_primary_selection_device_v1::Event::Selection { id } => {
                state.clipboard.primary_selection_event(device, id);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPrimarySelectionOfferV1, (), WinitState> for WinitState {
    fn event(
        state: &mut Self,
        offer: &ZwpPrimarySelectionOfferV1,
        event: <ZwpPrimarySelectionOfferV1 as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            state.clipboard.primary_offer_mime(offer, mime_type);
        }
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, (), WinitState> for WinitState {
    fn event(
        state: &mut Self,
        source: &ZwpPrimarySelectionSourceV1,
        event: <ZwpPrimarySelectionSourceV1 as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_source_v1::Event::Send { mime_type: _, fd } => {
                state.clipboard.write_primary_source(source, fd);
            }
            zwp_primary_selection_source_v1::Event::Cancelled => {
                state.clipboard.cancel_primary_source(source);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_payload_limit_is_bounded() {
        assert!(validate_clipboard_payload(b"").is_ok());
        assert!(validate_clipboard_payload(&vec![b'a'; MAX_CLIPBOARD_PAYLOAD]).is_ok());
        assert_eq!(
            validate_clipboard_payload(&vec![b'a'; MAX_CLIPBOARD_PAYLOAD + 1]),
            Err(ClipboardError::PayloadTooLarge)
        );
    }

    #[test]
    fn invalid_utf8_payload_is_rejected() {
        assert_eq!(bytes_to_text(vec![0xff, 0xfe]), Err(ClipboardError::InvalidData));
        assert_eq!(bytes_to_text(b"ok".to_vec()), Ok("ok".to_string()));
    }

    #[test]
    fn clipboard_read_timeout_is_bounded() {
        assert!(CLIPBOARD_READ_TIMEOUT <= Duration::from_millis(500));
        let (read_fd, write_fd) =
            pipe::pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK).expect("pipe");
        let start = std::time::Instant::now();
        let result = read_pipe_bounded_max(
            &read_fd,
            MAX_CLIPBOARD_PAYLOAD,
            Duration::from_millis(80),
        );
        assert_eq!(result, Err(PipeReadError::Timeout));
        // Writer end stays open, so only the deadline ends the read.
        assert!(start.elapsed() < Duration::from_millis(600));
        drop(write_fd);
    }
}
