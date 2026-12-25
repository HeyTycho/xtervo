// SPDX-License-Identifier: GPL-3.0-only
//! Quake Mode 全局热键：X11 被动 grab + Wayland GlobalShortcuts portal。
//!
//! - **X11**：保持原实现。热键在独立线程里阻塞等待 KeyPress，再通过
//!   `slint::invoke_from_event_loop` 回到 UI 线程；自动重复由 [`ToggleGate`] 过滤。
//! - **Wayland**：没有 X11 全局 grab（XWayland grab 对 Wayland 窗口是假阳性）。
//!   通过 [`crate::portal_shortcuts`] 探测/注册 `org.freedesktop.portal.GlobalShortcuts`
//!   （GNOME 46 没该接口时明确 disabled）；portal 可用时也只有全局快捷键激活钩子，
//!   不做绝对定位/下拉隐藏（见 `docs/WAYLAND_ADAPTATION.md`）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as XprotoExt, EventMask, GrabMode, ModMask,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::platform::{self, UiBackend};
use crate::portal_shortcuts::{self, PortalEvent, PortalProbe};
use crate::xconn;

/// 同一热键两次 toggle 的最小间隔（防手抖/极快重复）。
const TOGGLE_DEBOUNCE: Duration = Duration::from_millis(250);

/// X11 自动重复的状态机。
///
/// 关闭 detectable auto-repeat 时，X11 对按住键发的是
/// `KeyRelease + KeyPress` 对；只看“当前是否按住”会被这对假事件骗过，
/// 在最初的 repeat delay（通常 ~660ms）之后再次 toggle。这里用
/// release→press 的极短间隔识别自动重复对，只有真正的 release 之后
/// 才接受下一次热键。
#[derive(Debug)]
struct ToggleGate {
    held: bool,
    last_toggle: Instant,
    last_release: Option<Instant>,
}

impl ToggleGate {
    fn new(now: Instant) -> Self {
        Self {
            held: false,
            last_toggle: now.checked_sub(Duration::from_secs(2)).unwrap_or(now),
            last_release: None,
        }
    }

    /// 返回 true 表示这次 KeyPress 应该 toggle。
    fn on_press(&mut self, now: Instant) -> bool {
        if self.held {
            return false;
        }
        self.held = true;
        if let Some(release) = self.last_release {
            if now.saturating_duration_since(release) < REPEAT_PAIR_GAP {
                // X11 自动重复的假 release 后紧跟假 press：仍然算“按住”。
                return false;
            }
        }
        if now.saturating_duration_since(self.last_toggle) < TOGGLE_DEBOUNCE {
            return false;
        }
        self.last_toggle = now;
        true
    }

    fn on_release(&mut self, now: Instant) {
        self.held = false;
        self.last_release = Some(now);
    }
}

/// 自动重复对里 release 与下一个 press 的最大间隔。真实用户按键不会
/// 在 release 后 <30ms 内又按下；X11 repeat 对几乎是连续到达的。
const REPEAT_PAIR_GAP: Duration = Duration::from_millis(30);

struct X11Active {
    hotkey: String,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

struct PortalActive {
    hotkey: String,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

enum ActiveHotkey {
    X11(X11Active),
    Portal(PortalActive),
}

static ACTIVE: Mutex<Option<ActiveHotkey>> = Mutex::new(None);
static PORTAL_GENERATION: AtomicU64 = AtomicU64::new(0);
static LATEST_PORTAL_GENERATION: AtomicU64 = AtomicU64::new(0);

fn stop_active(active: Option<ActiveHotkey>) {
    match active {
        Some(ActiveHotkey::X11(active)) => {
            active.stop.store(true, Ordering::Relaxed);
            let _ = active.handle.join();
        }
        Some(ActiveHotkey::Portal(active)) => {
            active.cancel.store(true, Ordering::Release);
            if let Some(handle) = active.handle {
                let _ = handle.join();
            }
        }
        None => {}
    }
}

/// 探测当前 Wayland 会话是否暴露 GlobalShortcuts portal（每进程只探测/打印
/// 一次；GNOME 46 上明确 `[quake] ... portal missing`）。
pub fn probe_wayland_portal() -> &'static PortalProbe {
    portal_shortcuts::ensure_probe_logged()
}

/// 当前是否由 Wayland GlobalShortcuts portal 提供 Quake 快捷键能力。
pub fn wayland_portal_supported() -> bool {
    if platform::caps().global_hotkey {
        return false;
    }
    if platform::backend() != UiBackend::Wayland {
        return false;
    }
    portal_shortcuts::ensure_probe_logged().available()
}

/// 后台 portal worker 失败/激活回调回到 UI 线程前检查代次，避免旧会话的
/// 迟到事件回滚/触发新配置。
pub fn is_current_portal_generation(generation: u64) -> bool {
    generation != 0 && LATEST_PORTAL_GENERATION.load(Ordering::Acquire) == generation
}

/// 退出时释放全局快捷键（X11 ungrab / Wayland portal Session.Close）。
pub fn shutdown() {
    let active = ACTIVE.lock().ok().and_then(|mut guard| guard.take());
    LATEST_PORTAL_GENERATION.store(0, Ordering::Release);
    stop_active(active);
}

/// 进程级 Quake 全局热键服务：启用/禁用、切换热键都立即生效，无需重启。
///
/// X11：禁用或换键时停止旧监听线程（线程退出前显式 ungrab 并关闭连接），
/// 立刻把快捷键还给其它程序；旧键解绑后才注册新键，避免同一连接/同一键冲突。
///
/// Wayland：只有探测到 `GlobalShortcuts` portal 才允许启用。启用/换键会异步
/// 执行 `CreateSession` + `BindShortcuts`（结果通过回调回到 UI）；失败时 worker
/// 回调会回滚 `quake_enabled` 并记录原因。禁用时同步停止 worker 并 Close session。
pub fn reconfigure(enabled: bool, hotkey: &str) -> Result<(), String> {
    if platform::caps().global_hotkey {
        return reconfigure_x11(enabled, hotkey);
    }
    reconfigure_portal(enabled, hotkey)
}

fn reconfigure_x11(enabled: bool, hotkey: &str) -> Result<(), String> {
    let mut guard = ACTIVE
        .lock()
        .map_err(|_| "quake hotkey lock poisoned".to_string())?;
    if !enabled {
        stop_active(guard.take());
        return Ok(());
    }
    if let Some(ActiveHotkey::X11(active)) = guard.as_ref() {
        if active.hotkey == hotkey {
            return Ok(());
        }
    }
    let previous = guard.take();
    let previous_hotkey = match &previous {
        Some(ActiveHotkey::X11(active)) => Some(active.hotkey.clone()),
        _ => None,
    };
    stop_active(previous);
    match start_listener(hotkey) {
        Ok(active) => {
            *guard = Some(ActiveHotkey::X11(active));
            Ok(())
        }
        Err(error) => {
            // 换键失败时尽量把旧热键恢复回来，避免一次冲突让 Quake 彻底失联。
            if let Some(old) = previous_hotkey {
                if let Ok(restored) = start_listener(&old) {
                    *guard = Some(ActiveHotkey::X11(restored));
                }
            }
            Err(error)
        }
    }
}

fn reconfigure_portal(enabled: bool, hotkey: &str) -> Result<(), String> {
    let mut guard = ACTIVE
        .lock()
        .map_err(|_| "quake hotkey lock poisoned".to_string())?;
    if !enabled {
        LATEST_PORTAL_GENERATION.store(0, Ordering::Release);
        stop_active(guard.take());
        return Ok(());
    }
    let probe = portal_shortcuts::ensure_probe_logged();
    if !probe.available() {
        return Err(probe.failure_reason());
    }
    // 同步校验 hotkey（非法配置不进后台、不占用 session）。
    portal_shortcuts::quake_shortcut_spec(hotkey)?;
    if let Some(ActiveHotkey::Portal(active)) = guard.as_ref() {
        let finished = active
            .handle
            .as_ref()
            .is_none_or(|handle| handle.is_finished());
        if active.hotkey == hotkey && !active.cancel.load(Ordering::Acquire) && !finished {
            return Ok(());
        }
    }
    let previous = guard.take();
    stop_active(previous);

    let generation = PORTAL_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    LATEST_PORTAL_GENERATION.store(generation, Ordering::Release);
    let cancel = Arc::new(AtomicBool::new(false));
    let registered = Arc::new(AtomicBool::new(false));
    let cb_cancel = Arc::clone(&cancel);
    let cb_registered = Arc::clone(&registered);
    let on_event = move |event: PortalEvent| {
        if cb_cancel.load(Ordering::Acquire)
            && !matches!(event, PortalEvent::Released { .. })
        {
            return;
        }
        match event {
            PortalEvent::Registered {
                hotkey,
                trigger,
                shortcut_id,
                trigger_description,
            } => {
                cb_registered.store(true, Ordering::Release);
                let portal_trigger = trigger_description
                    .as_deref()
                    .unwrap_or(trigger.as_str());
                eprintln!(
                    "[quake] GlobalShortcuts shortcut registered: id={shortcut_id} hotkey={hotkey} trigger={trigger} portal_trigger={portal_trigger} (Wayland activation hook only)"
                );
            }
            PortalEvent::Failed { reason } => {
                cb_registered.store(false, Ordering::Release);
                eprintln!(
                    "[quake] GlobalShortcuts registration failed: {reason}; Quake remains disabled"
                );
                let _ = slint::invoke_from_event_loop(move || {
                    crate::on_quake_portal_failed(generation, reason);
                });
            }
            PortalEvent::Activated {
                shortcut_id,
                timestamp,
            } => {
                if !cb_cancel.load(Ordering::Acquire) {
                    let _ = slint::invoke_from_event_loop(move || {
                        crate::on_quake_portal_activated(generation, shortcut_id, timestamp);
                    });
                }
            }
            PortalEvent::Deactivated { shortcut_id } => {
                eprintln!("[quake] GlobalShortcuts deactivated: id={shortcut_id}");
            }
            PortalEvent::Released { hotkey, trigger } => {
                if cb_registered.swap(false, Ordering::AcqRel) {
                    eprintln!(
                        "[quake] GlobalShortcuts portal shortcut released: hotkey={hotkey} trigger={trigger}"
                    );
                }
            }
        }
    };
    let handle = match portal_shortcuts::spawn_quake_portal_session(
        generation,
        hotkey.to_string(),
        cancel.clone(),
        on_event,
    ) {
        Ok(handle) => handle,
        Err(error) => {
            LATEST_PORTAL_GENERATION.store(0, Ordering::Release);
            return Err(error);
        }
    };
    *guard = Some(ActiveHotkey::Portal(PortalActive {
        hotkey: hotkey.to_string(),
        cancel,
        handle: Some(handle),
    }));
    Ok(())
}

/// 注册全局热键并启动后台监听。热键格式：`super+t` / `F12` / `Ctrl+Shift+F12`。
fn start_listener(hotkey: &str) -> Result<X11Active, String> {
    let (mask, keysym) = parse_hotkey(hotkey)?;
    let (conn, screen_num) = xconn::connect()?;
    let root = conn.setup().roots[screen_num].root;
    let keycode =
        keysym_to_keycode(&conn, keysym).ok_or_else(|| format!("键盘映射里找不到 {hotkey}"))?;

    conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
    )
    .map_err(|e| format!("选择 root KeyPress 失败: {e}"))?
    .check()
    .map_err(|e| format!("选择 root KeyPress 失败: {e}"))?;

    // CapsLock/NumLock 打开时修饰位会变，把常见组合都抓一遍。
    let mut grab_masks: Vec<ModMask> = Vec::new();
    for extra in [
        ModMask::default(),
        ModMask::LOCK,
        ModMask::M2,
        ModMask::LOCK | ModMask::M2,
    ] {
        let combo = mask | extra;
        if let Ok(cookie) = conn.grab_key(
            false,
            root,
            combo,
            keycode,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        ) {
            if cookie.check().is_ok() {
                grab_masks.push(combo);
            }
        }
    }
    if grab_masks.is_empty() {
        return Err(format!("{hotkey} 已被其他程序占用（X11 grab 失败）"));
    }
    conn.flush().map_err(|e| format!("flush 失败: {e}"))?;
    eprintln!("[quake] 全局热键 {hotkey} 已注册");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let hotkey_owned = hotkey.to_string();
    let handle = thread::Builder::new()
        .name("xtervo-quake-hotkey".into())
        .spawn(move || {
            let mut gate = ToggleGate::new(Instant::now());
            while !stop_thread.load(Ordering::Relaxed) {
                match conn.poll_for_event() {
                    Ok(Some(Event::KeyPress(ev))) if ev.detail == keycode => {
                        if gate.on_press(Instant::now()) {
                            let _ = slint::invoke_from_event_loop(crate::toggle_quake);
                        }
                    }
                    Ok(Some(Event::KeyRelease(ev))) if ev.detail == keycode => {
                        gate.on_release(Instant::now());
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => thread::sleep(Duration::from_millis(8)),
                    Err(e) => {
                        eprintln!("[quake] 监听线程退出: {e}");
                        break;
                    }
                }
            }
            // 显式让出被动 grab，再关闭连接；禁用/换键后其它程序可立即收到该键。
            for combo in &grab_masks {
                let _ = conn.ungrab_key(keycode, root, *combo);
            }
            let _ = conn.flush();
            eprintln!("[quake] 全局热键 {hotkey_owned} 已释放");
        })
        .map_err(|e| format!("启动热键监听线程失败: {e}"))?;
    Ok(X11Active {
        hotkey: hotkey.to_string(),
        stop,
        handle,
    })
}

fn parse_hotkey(spec: &str) -> Result<(ModMask, u32), String> {
    let parts: Vec<&str> = spec
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let key = parts.last().ok_or_else(|| format!("热键为空: {spec:?}"))?;
    let mut mask = ModMask::default();
    for m in &parts[..parts.len() - 1] {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mask |= ModMask::CONTROL,
            "shift" => mask |= ModMask::SHIFT,
            "alt" => mask |= ModMask::M1,
            "super" | "meta" | "win" => mask |= ModMask::M4,
            other => return Err(format!("不支持的修饰键: {other}")),
        }
    }
    let keysym = keysym_for(key).ok_or_else(|| format!("不支持的键: {key}"))?;
    Ok((mask, keysym))
}

fn keysym_for(key: &str) -> Option<u32> {
    let upper = key.to_ascii_uppercase();
    if let Some(n) = upper.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0xffbe + n - 1);
        }
    }
    let mut chars = key.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(c as u32)
}

fn keysym_to_keycode(conn: &RustConnection, keysym: u32) -> Option<u8> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(min).saturating_add(1);
    let reply = conn.get_keyboard_mapping(min, count).ok()?.reply().ok()?;
    let per = reply.keysyms_per_keycode as usize;
    if per == 0 {
        return None;
    }
    reply
        .keysyms
        .iter()
        .position(|s| *s == keysym)
        .map(|i| min + (i / per) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn auto_repeat_release_press_pairs_do_not_retoggle() {
        let base = Instant::now();
        let mut gate = ToggleGate::new(base - Duration::from_secs(3));

        // 第一次真实按下：toggle。
        assert!(gate.on_press(at(base, 0)));

        // X11 自动重复：~660ms 后开始发 fake release + fake press 对。
        for i in 0..10 {
            let release = at(base, 660 + i * 33);
            gate.on_release(release);
            assert!(
                !gate.on_press(release + Duration::from_millis(1)),
                "auto-repeat pair {i} must not toggle"
            );
        }

        // 真实松开后再次按下（间隔超过 repeat pair 阈值/去抖）才 toggle。
        gate.on_release(at(base, 2_000));
        assert!(gate.on_press(at(base, 2_400)));
    }

    #[test]
    fn quick_double_press_is_debounced_until_release() {
        let base = Instant::now();
        let mut gate = ToggleGate::new(base - Duration::from_secs(3));
        assert!(gate.on_press(at(base, 0)));
        gate.on_release(at(base, 40));
        // release→press 的 80ms 间隔不是自动重复对，但仍在去抖窗口内。
        assert!(!gate.on_press(at(base, 120)));
        gate.on_release(at(base, 150));
        assert!(gate.on_press(at(base, 400)));
    }

    #[test]
    fn parse_hotkey_supports_backquote_and_tilde_keysyms() {
        // 非美布局/美式布局都可能把 Backquote 录成 ` 或 ~；两者都是单字符 keysym，
        // 不能被 hotkey 解析器当成空键或非法修饰键拒绝。
        let (mask, keysym) = parse_hotkey("ctrl+alt+`").expect("ctrl+alt+` 应可解析");
        assert!(mask.contains(ModMask::CONTROL));
        assert!(mask.contains(ModMask::M1));
        assert_eq!(keysym, 0x60, "Backquote keysym");

        let (mask, keysym) = parse_hotkey("ctrl+shift+~").expect("ctrl+shift+~ 应可解析");
        assert!(mask.contains(ModMask::CONTROL));
        assert!(mask.contains(ModMask::SHIFT));
        assert_eq!(keysym, 0x7e, "AsciiTilde keysym");

        assert_eq!(keysym_for("F12"), Some(0xffc9));
        assert!(keysym_for("ab").is_none());
        assert!(parse_hotkey("ctrl+shift").is_err());
        assert!(parse_hotkey("hyper+x").is_err());
    }
}
