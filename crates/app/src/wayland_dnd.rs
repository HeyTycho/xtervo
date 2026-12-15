// SPDX-License-Identifier: GPL-3.0-only
//! 原生 Wayland 跨窗口 Tab 拖拽（patched winit `wl_data_device` bridge）。
//!
//! 只传同进程的 `source WindowId + tab_key` 小 token；活 PTY 不序列化、不重启。
//! source 的 `Finished` 表示已有 destination 接收（迁移由目标窗口 Drop 完成）；
//! `Cancelled`（拖出窗口外释放/取消）继续按 `wayland_tab_drag_out` 策略决定是否
//! tear-off。`wayland_native_tab_drag = false` 时完全走旧路径。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use slint::winit_030::winit::platform::wayland::dnd::{
    DndEvent, DndHandler, WindowExtWaylandDragAndDrop,
};
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;

use crate::platform::{self, UiBackend};
use crate::runtime::{self, WindowId};
use crate::AppState;

/// 同进程 xtervo 窗口间的私有 MIME 前缀；实际 MIME 追加每进程随机 nonce，
/// 防止外部应用伪造拖拽（不提供 text/plain，避免外部应用误接收）。
pub const TAB_DRAG_MIME_PREFIX: &str = "application/x-xtervo-tab-drag-v1-";
const PAYLOAD_HEADER: &str = "xtervo-tab-drag-v1";

/// 每进程随机 128-bit token（hex）。优先 /dev/urandom；不可用时用 pid/time
/// 兜底（仍有非零熵，且只在同进程窗口间匹配）。
fn process_token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        use std::io::Read;
        let mut bytes = [0u8; 16];
        let ok = std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .is_ok();
        if !ok || bytes.iter().all(|&b| b == 0) {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let pid = std::process::id() as u128;
            let mixed = nanos ^ ((pid << 64) | pid) ^ 0x9e37_79b9_7f4a_7c15;
            bytes.copy_from_slice(&mixed.to_le_bytes());
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// 当前进程注册/发起拖拽使用的 MIME。
pub fn tab_drag_mime() -> String {
    format!("{TAB_DRAG_MIME_PREFIX}{}", process_token())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabDragPayload {
    pub source: WindowId,
    pub tab_key: i32,
}

pub fn encode_payload(source: WindowId, tab_key: i32) -> Vec<u8> {
    format!(
        "{PAYLOAD_HEADER}\n{}\n{}\n{tab_key}\n",
        process_token(),
        source.get()
    )
    .into_bytes()
}

pub fn decode_payload(data: &[u8]) -> Option<TabDragPayload> {
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    if lines.next()? != PAYLOAD_HEADER {
        return None;
    }
    if lines.next()? != process_token() {
        return None;
    }
    let source = WindowId::new(lines.next()?.parse::<u64>().ok()?);
    if source.get() == 0 {
        return None;
    }
    let tab_key = lines.next()?.parse::<i32>().ok()?;
    Some(TabDragPayload { source, tab_key })
}

/// 每个源窗口当前正在进行的原生拖拽 tab_key（供 Cancelled tear-off 用）。
fn active_drags() -> &'static Mutex<HashMap<u64, i32>> {
    static ACTIVE: OnceLock<Mutex<HashMap<u64, i32>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 在 winit 窗口就绪后注册该窗口的 Wayland DnD handler。
/// 非 Wayland（X11/XWayland）直接无操作。
pub fn register_window_handler(ui: &crate::MainWindow, window_id: WindowId) {
    if platform::backend() != UiBackend::Wayland {
        return;
    }
    let handler: DndHandler = Arc::new(move |event| {
        let _ = slint::invoke_from_event_loop(move || {
            handle_event(window_id, event);
        });
    });
    let mime = tab_drag_mime();
    let installed = ui
        .window()
        .with_winit_window(|window| {
            window.set_dnd_handler(&mime, Some(handler));
        })
        .is_some();
    eprintln!("[dnd] handler window={window_id} installed={installed}");
}

/// Slint UI 在拖拽指针离开源窗口时调用；返回 true 表示原生 DnD 已接管。
pub fn start_native_tab_drag(st: &mut AppState, from: i32) -> bool {
    if platform::backend() != UiBackend::Wayland {
        return false;
    }
    if !st.cfg.borrow().wayland_native_tab_drag {
        return false;
    }
    let source = st.window_id;
    let tabs = st.ws.tabs.len();
    if tabs < 2 || from < 0 || from as usize >= tabs {
        return false;
    }
    let tab_key = st.ws.tabs[from as usize].tab_key;
    let payload = encode_payload(source, tab_key);
    let mime = tab_drag_mime();
    let started = st.ui.window().with_winit_window(|window| {
        window.start_tab_drag(&mime, &payload)
    });
    match started {
        Some(Ok(())) => {
            active_drags()
                .lock()
                .unwrap()
                .insert(source.get(), tab_key);
            eprintln!(
                "[dnd] start source={source} tab_key={tab_key} from={from} bytes={}",
                payload.len()
            );
            true
        }
        Some(Err(err)) => {
            eprintln!("[dnd] start failed source={source} from={from} err={err}");
            false
        }
        None => {
            eprintln!("[dnd] start failed source={source} from={from} err=no-winit-window");
            false
        }
    }
}

fn handle_event(window_id: WindowId, event: DndEvent) {
    match event {
        DndEvent::Enter { x, y } => {
            eprintln!("[dnd] target={window_id} enter x={x:.1} y={y:.1}");
        }
        DndEvent::Motion { .. } => {}
        DndEvent::Leave => {
            eprintln!("[dnd] target={window_id} leave");
        }
        DndEvent::Drop { data, x, y } => {
            handle_drop(window_id, &data, x, y);
        }
        DndEvent::Cancelled => {
            eprintln!("[dnd] source={window_id} cancelled");
            let tab_key = active_drags().lock().unwrap().remove(&window_id.get());
            if let Some(tab_key) = tab_key {
                handle_source_cancelled(window_id, tab_key);
            }
        }
        DndEvent::Finished => {
            active_drags().lock().unwrap().remove(&window_id.get());
            eprintln!("[dnd] source={window_id} finished");
        }
    }
}

fn handle_drop(target: WindowId, data: &[u8], x: f64, y: f64) {
    let Some(payload) = decode_payload(data) else {
        eprintln!(
            "[dnd] drop target={target} invalid payload bytes={} x={x:.1} y={y:.1}",
            data.len()
        );
        return;
    };
    let source = payload.source;
    if source == target {
        eprintln!("[dnd] drop target={target} same-window tab_key={}", payload.tab_key);
        return;
    }
    let source_exists = runtime::registry()
        .map(|registry| registry.borrow().get(source).is_some())
        .unwrap_or(false);
    if !source_exists {
        eprintln!("[dnd] drop target={target} source={source} gone tab_key={}", payload.tab_key);
        return;
    }
    eprintln!(
        "[dnd] drop target={target} source={source} tab_key={} x={x:.1} y={y:.1}",
        payload.tab_key
    );
    match crate::move_tab_to_window(source, target, payload.tab_key, false) {
        Ok(()) => eprintln!(
            "[dnd] moved tab_key={} source={source} → target={target}",
            payload.tab_key
        ),
        Err(error) => eprintln!(
            "[dnd] drop move failed source={source} target={target} tab_key={} err={error}",
            payload.tab_key
        ),
    }
}

fn handle_source_cancelled(source: WindowId, tab_key: i32) {
    let Some((mode, tabs, windows)) = runtime::with_window(source, |st| {
        let mode = st.cfg.borrow().wayland_tab_drag_out();
        let windows = runtime::window_count();
        (mode, st.ws.tabs.len(), windows)
    }) else {
        return;
    };
    let route = crate::wayland_tab_drop_route(mode, true, tabs, windows);
    if route == crate::WaylandTabDropRoute::TearOff {
        eprintln!(
            "[dnd] source={source} cancelled -> tear-off tab_key={tab_key} tabs={tabs} windows={windows} mode={}",
            mode.as_str()
        );
        crate::move_tab_to_new_window(source, tab_key);
    } else {
        eprintln!(
            "[dnd] source={source} cancelled -> no tear-off tab_key={tab_key} tabs={tabs} windows={windows} mode={}",
            mode.as_str()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_roundtrip_and_rejects_garbage() {
        let raw = encode_payload(WindowId::new(7), 42);
        assert_eq!(
            decode_payload(&raw),
            Some(TabDragPayload {
                source: WindowId::new(7),
                tab_key: 42
            })
        );
        assert!(decode_payload(b"").is_none());
        assert!(decode_payload(b"xtervo-tab-drag-v1\n00000000000000000000000000000000\n7\n42\n").is_none());
        assert!(decode_payload(b"xtervo-tab-drag-v1\nx\n7\n42\n").is_none());
        assert!(decode_payload(b"xtervo-tab-drag-v1\n7\nnot-int\n").is_none());
        assert!(decode_payload(&[0xff, 0xfe]).is_none());
        // 篡改 payload 内 token 必须拒绝（即使 MIME 前缀相同）。
        let forged = String::from_utf8(raw.clone()).unwrap().replace(process_token(), "ffffffffffffffffffffffffffffffff");
        assert_ne!(forged.as_bytes(), raw.as_slice());
        assert!(decode_payload(forged.as_bytes()).is_none());
    }

    #[test]
    fn mime_is_private_authenticated_and_versioned() {
        let mime = tab_drag_mime();
        assert!(mime.starts_with("application/x-xtervo-"));
        assert!(mime.ends_with(process_token()));
        assert_eq!(process_token().len(), 32);
        assert!(!mime.contains("text/"));
        // 同进程稳定；不同调用同一 MIME。
        assert_eq!(mime, tab_drag_mime());
    }
}
