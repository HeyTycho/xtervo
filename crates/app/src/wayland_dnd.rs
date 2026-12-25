// SPDX-License-Identifier: GPL-3.0-only
//! 原生 Wayland 跨窗口 Tab 拖拽（patched winit `wl_data_device` v3 bridge）。
//!
//! - 同进程 xterxo 窗口间只传 `source WindowId + tab_key` 小 token；活 PTY
//!   不序列化、不重启。
//! - 每进程随机 nonce 进 MIME/payload；每笔拖拽再有一次性 drag token +
//!   winit drag_id。只有本进程实际发起且尚未消费的活动事务才能触发迁移，
//!   外部应用伪造 MIME/payload 或迟到的旧拖拽事件都不能移动 Tab。
//! - source `Finished` 表示已有 destination 接收（迁移由目标窗口 Drop 完成）；
//!   `Cancelled`（拖出窗外释放/取消）继续按 `wayland_tab_drag_out` 策略决定
//!   是否 tear-off；`Failed` 只清理事务，不迁移、不 tear-off。

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use slint::winit_030::winit::platform::wayland::dnd::{
    DndEvent, DndHandler, FileDropEvent, FileDropHandler, WindowExtWaylandDragAndDrop,
};
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;

use crate::platform::{self, UiBackend};
use crate::runtime::{self, WindowId};
use crate::workspace::{PaneId, Rect};
use crate::AppState;

/// 同进程 xterxo 窗口间的私有 MIME 前缀；实际 MIME 追加每进程随机 nonce。
pub const TAB_DRAG_MIME_PREFIX: &str = "application/x-xtervo-tab-drag-v1-";
const PAYLOAD_HEADER: &str = "xtervo-tab-drag-v1";

fn random_hex() -> String {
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
}

/// 每进程随机 128-bit token（hex），用于 MIME 与 payload 的进程归属校验。
fn process_token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(random_hex)
}

/// 当前进程注册的目标 MIME 前缀；每笔拖拽的完整 MIME 在其后追加一次性 token。
pub fn tab_drag_mime_prefix() -> String {
    format!("{TAB_DRAG_MIME_PREFIX}{}-", process_token())
}

/// 某笔拖拽的完整 MIME（前缀 + 一次性 token）。
pub fn tab_drag_mime(token: &str) -> String {
    format!("{}{}", tab_drag_mime_prefix(), token)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabDragPayload {
    /// 每笔拖拽一次性 token。
    pub token: String,
    pub source: WindowId,
    pub tab_key: i32,
}

#[derive(Debug, Clone)]
struct ActiveDrag {
    token: String,
    drag_id: u64,
    source: WindowId,
    tab_key: i32,
    finished: bool,
}

/// key = 一次性 drag token。
fn active_drags() -> &'static Mutex<HashMap<String, ActiveDrag>> {
    static ACTIVE: OnceLock<Mutex<HashMap<String, ActiveDrag>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// winit 分配的 drag_id → 一次性 drag token。
fn win_drag_ids() -> &'static Mutex<HashMap<u64, String>> {
    static IDS: OnceLock<Mutex<HashMap<u64, String>>> = OnceLock::new();
    IDS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn encode_payload(token: &str, source: WindowId, tab_key: i32) -> Vec<u8> {
    format!(
        "{PAYLOAD_HEADER}\n{token_outer}\n{token}\n{source_id}\n{tab_key}\n",
        token_outer = process_token(),
        source_id = source.get()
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
    let token = lines.next()?;
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let source = WindowId::new(lines.next()?.parse::<u64>().ok()?);
    if source.get() == 0 {
        return None;
    }
    let tab_key = lines.next()?.parse::<i32>().ok()?;
    Some(TabDragPayload {
        token: token.to_string(),
        source,
        tab_key,
    })
}

fn native_enabled_for_window(window_id: WindowId) -> bool {
    runtime::with_window(window_id, |st| st.cfg.borrow().wayland_native_tab_drag).unwrap_or(false)
}

/// 配置保存/热更新后把接收开关同步到当前窗口的 winit WindowRequests。
pub fn sync_native_dnd_enabled(st: &AppState) {
    if platform::backend() != UiBackend::Wayland {
        return;
    }
    let enabled = st.cfg.borrow().wayland_native_tab_drag;
    let _ = st
        .ui
        .window()
        .with_winit_window(|window| window.set_dnd_enabled(enabled));
}

/// 在 winit 窗口就绪后注册该窗口的 Wayland DnD handler。
/// 非 Wayland（X11/XWayland）直接无操作。
pub fn register_window_handler(ui: &crate::MainWindow, window_id: WindowId) {
    if platform::backend() != UiBackend::Wayland {
        return;
    }
    let enabled = runtime::with_window(window_id, |st| st.cfg.borrow().wayland_native_tab_drag)
        .unwrap_or(false);
    let handler: DndHandler = Arc::new(move |event| {
        let _ = slint::invoke_from_event_loop(move || {
            handle_event(window_id, event);
        });
    });
    let file_handler: FileDropHandler = Arc::new(move |event| {
        let _ = slint::invoke_from_event_loop(move || {
            handle_file_drop_event(window_id, event);
        });
    });
    let mime_prefix = tab_drag_mime_prefix();
    let installed = ui
        .window()
        .with_winit_window(|window| {
            window.set_dnd_handler(&mime_prefix, Some(handler));
            window.set_dnd_enabled(enabled);
            window.set_file_drop_handler(Some(file_handler));
            window.set_file_drop_enabled(true);
        })
        .is_some();
    eprintln!("[dnd] handler window={window_id} installed={installed} enabled={enabled}");
    eprintln!("[file-drop] handler window={window_id} installed={installed} enabled=true");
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
    let token = random_hex();
    let payload = encode_payload(&token, source, tab_key);
    let mime = tab_drag_mime(&token);
    let started = st
        .ui
        .window()
        .with_winit_window(|window| window.start_tab_drag(&mime, &payload));
    match started {
        Some(Ok(drag_id)) => {
            active_drags().lock().unwrap().insert(
                token.clone(),
                ActiveDrag {
                    token: token.clone(),
                    drag_id,
                    source,
                    tab_key,
                    finished: false,
                },
            );
            win_drag_ids().lock().unwrap().insert(drag_id, token);
            eprintln!(
                "[dnd] start source={source} tab_key={tab_key} from={from} bytes={} drag_id={drag_id}",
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
        DndEvent::Drop {
            data,
            x,
            y,
            source_drag_id,
        } => {
            handle_drop(window_id, &data, x, y, source_drag_id);
        }
        DndEvent::Failed { drag_id } => {
            if let Some(drag_id) = drag_id {
                let token = win_drag_ids().lock().unwrap().remove(&drag_id);
                let active = token.and_then(|t| active_drags().lock().unwrap().remove(&t));
                eprintln!(
                    "[dnd] window={window_id} transfer failed drag_id={drag_id} matched={}",
                    active.is_some()
                );
            } else {
                eprintln!("[dnd] target={window_id} transfer failed");
            }
        }
        DndEvent::Cancelled { drag_id } => {
            eprintln!("[dnd] source={window_id} cancelled drag_id={drag_id}");
            let token = win_drag_ids().lock().unwrap().get(&drag_id).cloned();
            if let Some(token) = token {
                let active = active_drags().lock().unwrap().get(&token).cloned();
                match active {
                    Some(active) if active.finished => {
                        eprintln!("[dnd] late cancelled ignored after finished drag_id={drag_id}");
                    }
                    Some(active) => {
                        cleanup_transaction(&token, drag_id);
                        handle_source_cancelled(active.source, active.tab_key);
                    }
                    None => cleanup_transaction(&token, drag_id),
                }
            }
        }
        DndEvent::Finished { drag_id } => {
            eprintln!("[dnd] source={window_id} finished drag_id={drag_id}");
            let token = win_drag_ids().lock().unwrap().get(&drag_id).cloned();
            if let Some(token) = token {
                let mut active = active_drags().lock().unwrap();
                if let Some(drag) = active.get_mut(&token) {
                    drag.finished = true;
                    drop(active);
                    // Drop 事件由读线程投递，可能晚于 source Finished；保留事务和
                    // drag_id 映射供一次性消费/迟到 Failed 撤销，5s 后清理。
                    let cleanup_token = token;
                    let _ = slint::Timer::single_shot(Duration::from_secs(5), move || {
                        cleanup_transaction(&cleanup_token, drag_id);
                    });
                } else {
                    drop(active);
                    cleanup_transaction(&token, drag_id);
                }
            }
        }
    }
}

fn file_drop_pane_at(rects: &[(PaneId, Rect)], x: f64, y: f64) -> Option<PaneId> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    crate::nearest_pane(rects, x as f32, y as f32)
}

/// Window-local Wayland surface coordinates -> pane under the drag pointer.
/// Wayland X/Y are logical surface-local coordinates (same space as Slint
/// pane rects); unlike X11 no root-pointer lookup is involved.
fn file_drop_target_in_window(st: &AppState, x: f64, y: f64) -> Option<PaneId> {
    let tab = st.ws.active_tab()?;
    let rects: Vec<(PaneId, Rect)> = tab
        .panes()
        .into_iter()
        .filter_map(|id| st.panes.get(&id).map(|rt| (id, rt.rect)))
        .collect();
    file_drop_pane_at(&rects, x, y)
}

fn set_drop_hover(window_id: WindowId, target: Option<PaneId>) {
    let _ = runtime::with_window(window_id, |st| {
        st.ui
            .set_drop_hover_pane(target.map(|id| id as i32).unwrap_or(-1));
    });
}

fn handle_file_drop_event(window_id: WindowId, event: FileDropEvent) {
    match event {
        FileDropEvent::Hover { x, y } => {
            let target = runtime::with_window(window_id, |st| {
                let target = file_drop_target_in_window(st, x, y);
                st.ui
                    .set_drop_hover_pane(target.map(|id| id as i32).unwrap_or(-1));
                target
            })
            .flatten();
            eprintln!(
                "[file-drop] target={window_id} hover pane={target:?} x={x:.1} y={y:.1}"
            );
        }
        FileDropEvent::Motion { x, y } => {
            let _ = runtime::with_window(window_id, |st| {
                let target = file_drop_target_in_window(st, x, y);
                st.ui
                    .set_drop_hover_pane(target.map(|id| id as i32).unwrap_or(-1));
            });
        }
        FileDropEvent::Leave => {
            set_drop_hover(window_id, None);
            eprintln!("[file-drop] target={window_id} leave");
        }
        FileDropEvent::Drop { x, y, paths } => {
            let target = runtime::with_window(window_id, |st| {
                st.ui.set_drop_hover_pane(-1);
                file_drop_target_in_window(st, x, y)
            })
            .flatten();
            let Some(pane) = target else {
                eprintln!(
                    "[file-drop] target={window_id} drop no-pane files={} x={x:.1} y={y:.1}",
                    paths.len()
                );
                return;
            };
            let first = paths
                .first()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            eprintln!(
                "[file-drop] target={window_id} drop pane={pane} files={} x={x:.1} y={y:.1} first={first}",
                paths.len()
            );
            crate::drop_files_into_pane(pane, &paths);
            runtime::with_window(window_id, |st| crate::focus_pane_inner(st, pane));
        }
        FileDropEvent::Failed => {
            set_drop_hover(window_id, None);
            eprintln!("[file-drop] target={window_id} failed");
        }
    }
}

fn cleanup_transaction(token: &str, drag_id: u64) {
    active_drags().lock().unwrap().remove(token);
    let mut ids = win_drag_ids().lock().unwrap();
    if ids.get(&drag_id).is_some_and(|mapped| mapped == token) {
        ids.remove(&drag_id);
    }
}

/// 首次消费必须同时绑定本次本地 source drag_id、一次性 token 与
/// source/tab_key；消费后同时移除活动事务与 drag_id 映射（一次性）。
fn consume_active_drop(source_drag_id: u64, payload: &TabDragPayload) -> bool {
    let token = win_drag_ids().lock().unwrap().get(&source_drag_id).cloned();
    if token.as_deref() != Some(payload.token.as_str()) {
        return false;
    }
    let mut active = active_drags().lock().unwrap();
    let matched = active.get(&payload.token).is_some_and(|drag| {
        drag.source == payload.source
            && drag.tab_key == payload.tab_key
            && drag.drag_id == source_drag_id
    });
    if matched {
        active.remove(&payload.token);
        drop(active);
        win_drag_ids().lock().unwrap().remove(&source_drag_id);
    }
    matched
}

fn handle_drop(target: WindowId, data: &[u8], x: f64, y: f64, source_drag_id: u64) {
    let Some(payload) = decode_payload(data) else {
        eprintln!(
            "[dnd] drop target={target} invalid payload bytes={} x={x:.1} y={y:.1}",
            data.len()
        );
        return;
    };
    if !native_enabled_for_window(target) {
        eprintln!("[dnd] drop target={target} ignored: wayland_native_tab_drag=false");
        return;
    }
    if !consume_active_drop(source_drag_id, &payload) {
        eprintln!(
            "[dnd] drop target={target} ignored: no matching local drag transaction (source={} tab_key={} drag_id={source_drag_id})",
            payload.source, payload.tab_key
        );
        return;
    }
    let source = payload.source;
    if source == target {
        eprintln!(
            "[dnd] drop target={target} same-window tab_key={}",
            payload.tab_key
        );
        return;
    }
    let source_exists = runtime::registry()
        .map(|registry| registry.borrow().get(source).is_some())
        .unwrap_or(false);
    if !source_exists {
        eprintln!(
            "[dnd] drop target={target} source={source} gone tab_key={}",
            payload.tab_key
        );
        return;
    }
    eprintln!(
        "[dnd] drop target={target} source={source} tab_key={} x={x:.1} y={y:.1}",
        payload.tab_key
    );
    match crate::move_tab_to_window(source, target, payload.tab_key, false, None) {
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
        let raw = encode_payload("0123456789abcdef0123456789abcdef", WindowId::new(7), 42);
        assert_eq!(
            decode_payload(&raw),
            Some(TabDragPayload {
                token: "0123456789abcdef0123456789abcdef".to_string(),
                source: WindowId::new(7),
                tab_key: 42,
            })
        );
        assert!(decode_payload(b"").is_none());
        assert!(decode_payload(b"xtervo-tab-drag-v1\n00000000000000000000000000000000\n0123456789abcdef0123456789abcdef\n7\n42\n").is_none());
        assert!(decode_payload(b"xtervo-tab-drag-v1\nx\n7\n42\n").is_none());
        assert!(decode_payload(&[0xff, 0xfe]).is_none());
        // 篡改进程 token 或每笔 token 都必须拒绝。
        let text = String::from_utf8(raw.clone()).unwrap();
        let forged_proc = text.replace(process_token(), "ffffffffffffffffffffffffffffffff");
        assert_ne!(forged_proc.as_bytes(), raw.as_slice());
        assert!(decode_payload(forged_proc.as_bytes()).is_none());
        let forged_drag = text.replace(
            "0123456789abcdef0123456789abcdef",
            "ffffffffffffffffffffffffffffffff",
        );
        let decoded = decode_payload(forged_drag.as_bytes()).expect("well-formed forged payload");
        assert_eq!(decoded.token, "ffffffffffffffffffffffffffffffff");
        // 即使格式合法，也必须匹配本进程活动事务 + 本地 drag_id 才会被消费。
        assert!(!consume_active_drop(1, &decoded));
    }

    #[test]
    fn mime_is_private_authenticated_and_versioned() {
        let prefix = tab_drag_mime_prefix();
        let token = "0123456789abcdef0123456789abcdef";
        let mime = tab_drag_mime(token);
        assert!(prefix.starts_with("application/x-xtervo-tab-drag-v1-"));
        assert!(prefix.ends_with(&format!("{}-", process_token())));
        assert_eq!(process_token().len(), 32);
        assert!(mime.starts_with(&prefix));
        assert_eq!(mime, format!("{prefix}{token}"));
        assert!(!mime.contains("text/"));
        assert_eq!(prefix, tab_drag_mime_prefix());
    }

    #[test]
    fn file_drop_uses_window_local_coordinates() {
        let rects = vec![
            (1u64, Rect::new(0.0, 32.0, 400.0, 300.0)),
            (2u64, Rect::new(404.0, 32.0, 400.0, 300.0)),
        ];
        assert_eq!(file_drop_pane_at(&rects, 50.0, 100.0), Some(1));
        assert_eq!(file_drop_pane_at(&rects, 500.0, 100.0), Some(2));
        // Gaps / outside edges route to the nearest pane, matching nearest_pane.
        assert_eq!(file_drop_pane_at(&rects, 402.0, 100.0), Some(1));
        assert_eq!(file_drop_pane_at(&rects, 403.0, 100.0), Some(2));
        assert_eq!(file_drop_pane_at(&rects, -10.0, -10.0), Some(1));
        assert_eq!(file_drop_pane_at(&rects, f64::NAN, 100.0), None);
        assert_eq!(file_drop_pane_at(&rects, 0.0, f64::INFINITY), None);
        assert_eq!(file_drop_pane_at(&[], 0.0, 0.0), None);
    }

    #[test]
    fn winit_public_uri_list_parser_is_fail_closed() {
        use slint::winit_030::winit::platform::wayland::dnd::parse_text_uri_list;
        assert_eq!(
            parse_text_uri_list(b"file:///tmp/a%20b\r\n# note\n").unwrap(),
            vec![std::path::PathBuf::from("/tmp/a b")]
        );
        for bad in [
            &b"https://example.com/x"[..],
            &b"file://remote/tmp/x"[..],
            &b"file:///tmp/%00"[..],
            &b"file:///tmp/%ZZ"[..],
            &b"file:///tmp/x\0"[..],
        ] {
            assert!(parse_text_uri_list(bad).is_err(), "bad={bad:?}");
        }
    }

    #[test]
    fn drop_requires_matching_local_drag_and_is_one_shot() {
        let token = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let drag_id = 9u64;
        let payload = TabDragPayload {
            token: token.to_string(),
            source: WindowId::new(1),
            tab_key: 7,
        };
        // 没有本地 drag_id 映射时拒绝。
        assert!(!consume_active_drop(drag_id, &payload));
        active_drags().lock().unwrap().insert(
            token.to_string(),
            ActiveDrag {
                token: token.to_string(),
                drag_id,
                source: WindowId::new(1),
                tab_key: 7,
                finished: false,
            },
        );
        win_drag_ids()
            .lock()
            .unwrap()
            .insert(drag_id, token.to_string());
        // 同 token 但 source_drag_id 不匹配时拒绝且不消费。
        assert!(!consume_active_drop(drag_id + 1, &payload));
        // 同 token 但 source/tab_key 不匹配时拒绝且不消费。
        let wrong = TabDragPayload {
            source: WindowId::new(1),
            tab_key: 8,
            ..payload.clone()
        };
        assert!(!consume_active_drop(drag_id, &wrong));
        let wrong_source = TabDragPayload {
            source: WindowId::new(2),
            tab_key: 7,
            ..payload.clone()
        };
        assert!(!consume_active_drop(drag_id, &wrong_source));
        assert!(active_drags().lock().unwrap().contains_key(token));
        // 第一次消费成功、第二次拒绝（一次性），映射同时清理。
        assert!(consume_active_drop(drag_id, &payload));
        assert!(!consume_active_drop(drag_id, &payload));
        assert!(!active_drags().lock().unwrap().contains_key(token));
        assert!(!win_drag_ids().lock().unwrap().contains_key(&drag_id));
    }
}
