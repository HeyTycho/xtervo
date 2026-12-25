// SPDX-License-Identifier: GPL-3.0-only
//! Wayland `org.freedesktop.portal.GlobalShortcuts` 能力探测与 Quake 快捷键注册。
//!
//! 设计边界（与 `docs/WAYLAND_ADAPTATION.md` 一致）：
//!
//! - **探测**：通过进程内 zbus 连接 `org.freedesktop.portal.Desktop`
//!   `/org/freedesktop/portal/desktop`，读 Introspectable XML 判断是否暴露
//!   `org.freedesktop.portal.GlobalShortcuts`（以及 `version` 属性）。结果按
//!   `OnceLock` 每进程缓存一次；无 session bus、超时、服务消失、响应/解析失败
//!   全部 fail-closed（`Missing` / `Unavailable`），不会伪装成可用。
//! - **注册**：仅当探测到接口且 Wayland 后端确认后，后台线程才执行
//!   `CreateSession` → `BindShortcuts`（等待 `Request.Response`，处理超时/取消/
//!   error）→ 监听 `Activated`；禁用/换键/退出时对 `org.freedesktop.portal.Session`
//!   调 `Close` 并关闭连接（连接消失也会让 portal 自动清理 session）。
//! - **不承诺完整 Quake**：Wayland `xdg-shell` 没有绝对定位，GNOME 46 也没有
//!   `wlr-layer-shell`；winit 0.30 在 Wayland 上不能 unminimize/focus/置顶。
//!   portal 可用时只声明“全局快捷键激活钩子”（当前实现为请求窗口注意/前置），
//!   不会伪造 `[quake] show w×h at x,y` 或完整下拉显隐。
//!
//! 纯函数部分（introspection 解析、hotkey→XDG trigger 转换、Request.Response
//! 解析、生命周期状态机）与 D-Bus I/O 分离，便于离线单测；真实私有 bus 的
//! mock portal 测试见本文件 `tests`。

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zbus::blocking::connection::Builder as ConnectionBuilder;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

pub const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const GLOBAL_SHORTCUTS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
pub const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
pub const SESSION_IFACE: &str = "org.freedesktop.portal.Session";

pub const SHORTCUT_ID: &str = "xtervo-quake";
pub const SHORTCUT_DESCRIPTION: &str = "Toggle xtervo Quake mode";

/// 探测总超时（含连接/Introspect/读 version）。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// 普通 portal 方法调用超时。
pub const METHOD_TIMEOUT: Duration = Duration::from_secs(2);
/// `CreateSession` 的 `Request.Response` 超时。
pub const CREATE_SESSION_TIMEOUT: Duration = Duration::from_secs(3);
/// `BindShortcuts` 的 `Request.Response` 超时（portal 可能弹确认框，给稍宽余量）。
pub const BIND_SHORTCUTS_TIMEOUT: Duration = Duration::from_secs(15);
/// 清理（Request.Close / Session.Close）超时。
pub const CLEANUP_TIMEOUT: Duration = Duration::from_millis(600);
/// 监听 Activated 时轮询停止标志的间隔。
pub const LISTEN_POLL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
pub struct PortalTimeouts {
    pub method: Duration,
    pub create_session: Duration,
    pub bind_shortcuts: Duration,
    pub cleanup: Duration,
    pub listen_poll: Duration,
}

impl Default for PortalTimeouts {
    fn default() -> Self {
        Self {
            method: METHOD_TIMEOUT,
            create_session: CREATE_SESSION_TIMEOUT,
            bind_shortcuts: BIND_SHORTCUTS_TIMEOUT,
            cleanup: CLEANUP_TIMEOUT,
            listen_poll: LISTEN_POLL,
        }
    }
}

// ------------------------------------------------------------------ probe

/// 探测结果。`Missing` 表示总线可连、portal 对象存在但未暴露
/// `GlobalShortcuts`（GNOME 46 / xdg-desktop-portal 1.18.4 的典型结果）；
/// `Unavailable` 表示无法得到可信答案（无 bus、服务不在、超时、解析失败）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortalProbe {
    Available { version: Option<u32> },
    Missing { detail: String },
    Unavailable { detail: String },
}

impl PortalProbe {
    pub fn available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }

    /// 显式 `[quake] ... portal missing` / `available` 日志行。
    pub fn log_line(&self) -> String {
        match self {
            Self::Available { version } => match version {
                Some(v) => format!(
                    "[quake] GlobalShortcuts portal available ({PORTAL_DEST} {PORTAL_PATH}, {GLOBAL_SHORTCUTS_IFACE} version={v})"
                ),
                None => format!(
                    "[quake] GlobalShortcuts portal available ({PORTAL_DEST} {PORTAL_PATH}, {GLOBAL_SHORTCUTS_IFACE} version=unknown)"
                ),
            },
            Self::Missing { detail } => format!(
                "[quake] GlobalShortcuts portal missing: {GLOBAL_SHORTCUTS_IFACE} not exposed by {PORTAL_DEST} {PORTAL_PATH} ({detail}); Wayland Quake disabled"
            ),
            Self::Unavailable { detail } => format!(
                "[quake] GlobalShortcuts portal missing (probe unavailable: {detail}); Wayland Quake disabled"
            ),
        }
    }

    /// 失败时给 UI/日志的可读原因（不含 `[quake]` 前缀）。
    pub fn failure_reason(&self) -> String {
        match self {
            Self::Available { .. } => "GlobalShortcuts portal is available".to_string(),
            Self::Missing { detail } => format!("Wayland GlobalShortcuts portal missing: {detail}"),
            Self::Unavailable { detail } => {
                format!("Wayland GlobalShortcuts portal unavailable: {detail}")
            }
        }
    }
}

/// 解析 `org.freedesktop.DBus.Introspectable.Introspect` 的结果。
///
/// 同时支持原始 XML（zbus/gdbus `--xml`）和 `gdbus introspect` 文本输出
/// （含 `readonly u version = N;`）。接口不存在返回 `Missing`；输入为空/不可识别
/// 返回 `Err`（fail-closed）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Introspection {
    Missing,
    Present { version: Option<u32> },
}

pub fn parse_global_shortcuts_introspection(input: &str) -> Result<Introspection, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty introspection response".into());
    }
    if trimmed.starts_with('<')
        || trimmed.starts_with("<?xml")
        || trimmed.starts_with("<!DOCTYPE")
        || trimmed.contains("<node")
    {
        return parse_introspection_xml(trimmed);
    }
    parse_introspection_text(trimmed)
}

fn parse_introspection_xml(xml: &str) -> Result<Introspection, String> {
    // zbus/gdbus introspection XML 通常带 DOCTYPE DTD（PUBLIC ... introspect.dtd），
    // roxmltree 默认拒绝 DTD；这里只解析本地字符串，显式允许 DTD 但不加载外部实体。
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..roxmltree::ParsingOptions::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, options)
        .map_err(|e| format!("invalid XML: {e}"))?;
    let Some(iface) = doc.descendants().find(|n| {
        n.is_element()
            && n.tag_name().name() == "interface"
            && n.attribute("name") == Some(GLOBAL_SHORTCUTS_IFACE)
    }) else {
        return Ok(Introspection::Missing);
    };
    let _ = iface;
    // Introspection XML 只描述属性类型，不携带属性值；version 值由
    // Properties.Get 单独读取（见 probe_with_connection）。
    Ok(Introspection::Present { version: None })
}

fn parse_introspection_text(text: &str) -> Result<Introspection, String> {
    let mut saw_interface = false;
    let mut in_global = false;
    let mut present = false;
    let mut version = None;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("interface ") {
            saw_interface = true;
            let name = rest.split_whitespace().next().unwrap_or("").trim_end_matches('{');
            in_global = name == GLOBAL_SHORTCUTS_IFACE;
            if in_global {
                present = true;
            }
            continue;
        }
        if in_global && line.contains("version") {
            if let Some(eq) = line.find('=') {
                let digits: String = line[eq + 1..]
                    .chars()
                    .skip_while(|c| !c.is_ascii_digit())
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(v) = digits.parse::<u32>() {
                    version = Some(v);
                }
            }
        }
    }
    if !saw_interface {
        return Err("unrecognized introspection output".into());
    }
    if present {
        Ok(Introspection::Present { version })
    } else {
        Ok(Introspection::Missing)
    }
}

fn value_to_string(value: &OwnedValue) -> Option<String> {
    value_to_string_ref(value)
}

fn fetch_portal_version_value(conn: &Connection) -> Option<u32> {
    let msg = conn
        .call_method(
            Some(PORTAL_DEST),
            PORTAL_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(GLOBAL_SHORTCUTS_IFACE, "version"),
        )
        .ok()?;
    let (value,): (OwnedValue,) = msg.body().deserialize().ok()?;
    u32::try_from(&value).ok()
}

pub fn probe_cached() -> &'static PortalProbe {
    static CACHE: OnceLock<PortalProbe> = OnceLock::new();
    CACHE.get_or_init(|| probe_session_bus(PROBE_TIMEOUT))
}

/// 每个进程只打印一次探测结果。
pub fn ensure_probe_logged() -> &'static PortalProbe {
    static LOGGED: OnceLock<()> = OnceLock::new();
    let probe = probe_cached();
    LOGGED.get_or_init(|| eprintln!("{}", probe.log_line()));
    probe
}

/// 探测当前 session bus；在工作线程里执行并用 `timeout` 兜底，避免无响应
/// 的 bus/portal 卡住启动或 UI 线程。
pub fn probe_session_bus(timeout: Duration) -> PortalProbe {
    run_with_timeout("xtervo-portal-probe", timeout, probe_session_bus_blocking)
        .unwrap_or_else(|detail| PortalProbe::Unavailable { detail })
}

pub(crate) fn probe_bus_address(address: &str, timeout: Duration) -> PortalProbe {
    let address = address.to_string();
    run_with_timeout("xtervo-portal-probe-test", timeout, move || {
        probe_connection(&address, timeout)
    })
    .unwrap_or_else(|detail| PortalProbe::Unavailable { detail })
}

fn probe_session_bus_blocking() -> PortalProbe {
    probe_connection_opt(None, PROBE_TIMEOUT)
}

fn probe_connection(address: &str, timeout: Duration) -> PortalProbe {
    probe_connection_opt(Some(address), timeout)
}

fn probe_connection_opt(address: Option<&str>, timeout: Duration) -> PortalProbe {
    let conn = match build_connection(address, timeout) {
        Ok(conn) => conn,
        Err(detail) => return PortalProbe::Unavailable { detail },
    };
    probe_with_connection(&conn)
}

pub fn probe_with_connection(conn: &Connection) -> PortalProbe {
    let reply = conn.call_method(
        Some(PORTAL_DEST),
        PORTAL_PATH,
        Some("org.freedesktop.DBus.Introspectable"),
        "Introspect",
        &(),
    );
    let msg = match reply {
        Ok(msg) => msg,
        Err(e) => {
            return PortalProbe::Unavailable {
                detail: format!("introspection call failed: {e}"),
            };
        }
    };
    let xml: String = match msg.body().deserialize() {
        Ok(xml) => xml,
        Err(e) => {
            return PortalProbe::Unavailable {
                detail: format!("invalid introspection reply: {e}"),
            };
        }
    };
    match parse_global_shortcuts_introspection(&xml) {
        Ok(Introspection::Missing) => PortalProbe::Missing {
            detail: "interface absent from introspection XML".into(),
        },
        Ok(Introspection::Present { version }) => {
            let version = version.or_else(|| fetch_portal_version_value(conn));
            PortalProbe::Available { version }
        }
        Err(e) => PortalProbe::Unavailable { detail: e },
    }
}

fn build_connection(address: Option<&str>, timeout: Duration) -> Result<Connection, String> {
    let builder = match address {
        Some(addr) => ConnectionBuilder::address(addr),
        None => ConnectionBuilder::session(),
    }
    .map_err(|e| format!("session bus address unavailable: {e}"))?;
    builder
        .method_timeout(timeout)
        .build()
        .map_err(|e| format!("session bus connection failed: {e}"))
}

fn run_with_timeout<T: Send + 'static>(
    name: &str,
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|e| format!("spawn {name} failed: {e}"))?;
    match rx.recv_timeout(timeout) {
        Ok(value) => Ok(value),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "timed out after {}ms",
            timeout.as_millis()
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("probe worker exited without result".into()),
    }
}

// ------------------------------------------------------- shortcut conversion

/// 把 xtervo 配置里的 `quake_hotkey`（如 `super+t`、`F12`、`Ctrl+Shift+F12`）
/// 转成 XDG shortcuts 规范的 trigger（`LOGO+t`、`F12`、`CTRL+SHIFT+F12`）。
///
/// 规范：修饰键为 `CTRL`/`ALT`/`SHIFT`/`NUM`/`LOGO`，键名为不带 `XKB_KEY_`
/// 前缀的 keysym 名；不支持的多字符/未知键 fail-closed。
pub fn shortcut_trigger_from_hotkey(hotkey: &str) -> Result<String, String> {
    let parts: Vec<&str> = hotkey
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(format!("热键为空: {hotkey:?}"));
    }
    let key_part = parts[parts.len() - 1];
    let mut modifiers = [false; 5]; // CTRL, ALT, SHIFT, NUM, LOGO
    for raw in &parts[..parts.len() - 1] {
        let idx = match raw.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => 0,
            "alt" => 1,
            "shift" => 2,
            "num" => 3,
            "super" | "meta" | "win" | "logo" | "cmd" | "command" => 4,
            other => return Err(format!("不支持的修饰键: {other}")),
        };
        modifiers[idx] = true;
    }
    let key = normalize_xdg_key(key_part)?;
    let names = ["CTRL", "ALT", "SHIFT", "NUM", "LOGO"];
    let mut out: Vec<String> = names
        .iter()
        .enumerate()
        .filter(|(i, _)| modifiers[*i])
        .map(|(_, name)| (*name).to_string())
        .collect();
    out.push(key);
    Ok(out.join("+"))
}

fn normalize_xdg_key(key: &str) -> Result<String, String> {
    if key.is_empty() {
        return Err("热键缺少按键".into());
    }
    let lower = key.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Ok(format!("F{n}"));
            }
        }
    }
    let named = match lower.as_str() {
        "space" => Some("space"),
        "tab" => Some("Tab"),
        "enter" | "return" => Some("Return"),
        "esc" | "escape" => Some("Escape"),
        "backspace" => Some("BackSpace"),
        "delete" | "del" => Some("Delete"),
        "insert" | "ins" => Some("Insert"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" | "page_up" | "pgup" => Some("Prior"),
        "pagedown" | "page_down" | "pgdn" => Some("Next"),
        "left" => Some("Left"),
        "right" => Some("Right"),
        "up" => Some("Up"),
        "down" => Some("Down"),
        "minus" => Some("minus"),
        "equal" => Some("equal"),
        "comma" => Some("comma"),
        "period" => Some("period"),
        "slash" => Some("slash"),
        "semicolon" => Some("semicolon"),
        "apostrophe" => Some("apostrophe"),
        "grave" => Some("grave"),
        "backslash" => Some("backslash"),
        "bracketleft" => Some("bracketleft"),
        "bracketright" => Some("bracketright"),
        _ => None,
    };
    if let Some(name) = named {
        return Ok(name.to_string());
    }
    if key.chars().count() == 1 {
        let c = key.chars().next().unwrap();
        if c.is_ascii_alphabetic() {
            return Ok(c.to_ascii_lowercase().to_string());
        }
        if c.is_ascii_digit() {
            return Ok(c.to_string());
        }
    }
    Err(format!("不支持的键: {key}"))
}

/// 组装给 `GlobalShortcuts.BindShortcuts` 的 shortcut 条目（id/description/
/// preferred_trigger）。返回值保持纯数据，方便单测。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutSpec {
    pub id: String,
    pub description: String,
    pub preferred_trigger: String,
}

pub fn quake_shortcut_spec(hotkey: &str) -> Result<ShortcutSpec, String> {
    let trigger = shortcut_trigger_from_hotkey(hotkey)?;
    Ok(ShortcutSpec {
        id: SHORTCUT_ID.to_string(),
        description: SHORTCUT_DESCRIPTION.to_string(),
        preferred_trigger: trigger,
    })
}

// ---------------------------------------------------- response + state machine

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundShortcut {
    pub id: String,
    pub description: Option<String>,
    pub trigger_description: Option<String>,
}

/// Request.Response code：0 成功、1 用户取消、2 其它错误。
pub fn response_code_label(code: u32) -> &'static str {
    match code {
        0 => "success",
        1 => "cancelled by user",
        2 => "portal error",
        _ => "unknown response",
    }
}

fn response_error(stage: &str, code: u32) -> String {
    format!("{stage}: portal response={code} ({})", response_code_label(code))
}

/// 解析 CreateSession 的 Response results，要求成功码且含 `session_handle`。
pub fn parse_create_session_response(
    code: u32,
    results: &HashMap<String, OwnedValue>,
) -> Result<String, String> {
    if code != 0 {
        return Err(response_error("CreateSession", code));
    }
    let Some(raw) = results.get("session_handle") else {
        return Err("CreateSession: response missing session_handle".into());
    };
    let handle = value_to_string(raw)
        .ok_or_else(|| "CreateSession: session_handle is not an object path/string".to_string())?;
    if ObjectPath::try_from(handle.as_str()).is_err() {
        return Err(format!(
            "CreateSession: invalid session_handle object path: {handle}"
        ));
    }
    Ok(handle)
}

/// 解析 BindShortcuts 的 `shortcuts a(sa{sv})` results。
pub fn parse_bound_shortcuts(
    results: &HashMap<String, OwnedValue>,
) -> Result<Vec<BoundShortcut>, String> {
    let Some(raw) = results.get("shortcuts") else {
        return Err("BindShortcuts: response missing shortcuts".into());
    };
    let value: &Value<'_> = &**raw;
    let Value::Array(arr) = value else {
        return Err("BindShortcuts: shortcuts is not an array".into());
    };
    let mut bound = Vec::new();
    for item in arr.inner() {
        let Value::Structure(fields) = item else {
            return Err("BindShortcuts: shortcut entry is not a structure".into());
        };
        let values = fields.fields();
        if values.len() < 2 {
            return Err("BindShortcuts: shortcut entry has <2 fields".into());
        }
        let id = value_to_string_ref(&values[0])
            .ok_or_else(|| "BindShortcuts: shortcut id is not a string".to_string())?;
        let Value::Dict(dict) = &values[1] else {
            return Err("BindShortcuts: shortcut options is not a dict".into());
        };
        let mut description = None;
        let mut trigger_description = None;
        for (k, v) in dict.iter() {
            let Some(key) = value_to_string_ref(k) else {
                continue;
            };
            let val = value_to_string_ref(v);
            match key.as_str() {
                "description" => description = val,
                "trigger_description" => trigger_description = val,
                _ => {}
            }
        }
        bound.push(BoundShortcut {
            id,
            description,
            trigger_description,
        });
    }
    Ok(bound)
}

fn value_to_string_ref(value: &Value<'_>) -> Option<String> {
    match value {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::ObjectPath(p) => Some(p.as_str().to_string()),
        Value::Value(inner) => value_to_string_ref(inner),
        _ => None,
    }
}

pub fn parse_bind_shortcuts_response(
    code: u32,
    results: &HashMap<String, OwnedValue>,
    expected_id: &str,
) -> Result<BoundShortcut, String> {
    if code != 0 {
        return Err(response_error("BindShortcuts", code));
    }
    let shortcuts = parse_bound_shortcuts(results)?;
    shortcuts
        .into_iter()
        .find(|s| s.id == expected_id)
        .ok_or_else(|| format!("BindShortcuts: response did not bind shortcut {expected_id}"))
}

/// 纯状态机：Idle → CreatingSession → SessionCreated → BindingShortcuts → Active。
/// 任何失败/禁用都返回需要 `org.freedesktop.portal.Session.Close` 的 handle。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortalPhase {
    Idle,
    CreatingSession {
        hotkey: String,
        trigger: String,
        request_path: Option<String>,
    },
    SessionCreated {
        hotkey: String,
        trigger: String,
        session_handle: String,
    },
    BindingShortcuts {
        hotkey: String,
        trigger: String,
        session_handle: String,
        request_path: String,
    },
    Active {
        hotkey: String,
        trigger: String,
        session_handle: String,
        bound: BoundShortcut,
    },
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug)]
pub struct PortalFlow {
    phase: PortalPhase,
}

impl Default for PortalFlow {
    fn default() -> Self {
        Self::idle()
    }
}

impl PortalFlow {
    pub fn idle() -> Self {
        Self {
            phase: PortalPhase::Idle,
        }
    }

    pub fn phase(&self) -> &PortalPhase {
        &self.phase
    }

    pub fn hotkey(&self) -> Option<&str> {
        match &self.phase {
            PortalPhase::CreatingSession { hotkey, .. }
            | PortalPhase::SessionCreated { hotkey, .. }
            | PortalPhase::BindingShortcuts { hotkey, .. }
            | PortalPhase::Active { hotkey, .. } => Some(hotkey),
            _ => None,
        }
    }

    pub fn trigger(&self) -> Option<&str> {
        match &self.phase {
            PortalPhase::CreatingSession { trigger, .. }
            | PortalPhase::SessionCreated { trigger, .. }
            | PortalPhase::BindingShortcuts { trigger, .. }
            | PortalPhase::Active { trigger, .. } => Some(trigger),
            _ => None,
        }
    }

    pub fn session_handle(&self) -> Option<&str> {
        match &self.phase {
            PortalPhase::SessionCreated { session_handle, .. }
            | PortalPhase::BindingShortcuts { session_handle, .. }
            | PortalPhase::Active { session_handle, .. } => Some(session_handle),
            _ => None,
        }
    }

    pub fn pending_request(&self) -> Option<&str> {
        match &self.phase {
            PortalPhase::CreatingSession {
                request_path: Some(p),
                ..
            } => Some(p),
            PortalPhase::BindingShortcuts { request_path, .. } => Some(request_path),
            _ => None,
        }
    }

    pub fn begin_enable(&mut self, hotkey: &str) -> Result<String, String> {
        if let PortalPhase::Active { .. } = self.phase {
            return Err("portal session already active".into());
        }
        let trigger = shortcut_trigger_from_hotkey(hotkey)?;
        self.phase = PortalPhase::CreatingSession {
            hotkey: hotkey.to_string(),
            trigger: trigger.clone(),
            request_path: None,
        };
        Ok(trigger)
    }

    pub fn set_create_request(&mut self, request_path: &str) -> Result<(), String> {
        match &mut self.phase {
            PortalPhase::CreatingSession { request_path: slot, .. } => {
                *slot = Some(request_path.to_string());
                Ok(())
            }
            _ => Err("set_create_request in invalid phase".into()),
        }
    }

    pub fn on_create_response(
        &mut self,
        request_path: &str,
        code: u32,
        results: &HashMap<String, OwnedValue>,
    ) -> Result<String, String> {
        let expected = match &self.phase {
            PortalPhase::CreatingSession {
                request_path: Some(path),
                ..
            } => path.clone(),
            _ => return Err("CreateSession response in invalid phase".into()),
        };
        if expected != request_path {
            return Err(format!(
                "CreateSession response for unexpected request path: {request_path}"
            ));
        }
        let session_handle = parse_create_session_response(code, results)?;
        let (hotkey, trigger) = match &self.phase {
            PortalPhase::CreatingSession { hotkey, trigger, .. } => {
                (hotkey.clone(), trigger.clone())
            }
            _ => unreachable!(),
        };
        self.phase = PortalPhase::SessionCreated {
            hotkey,
            trigger,
            session_handle: session_handle.clone(),
        };
        Ok(session_handle)
    }

    pub fn set_bind_request(&mut self, request_path: &str) -> Result<(), String> {
        let (hotkey, trigger, session_handle) = match &self.phase {
            PortalPhase::SessionCreated {
                hotkey,
                trigger,
                session_handle,
            } => (hotkey.clone(), trigger.clone(), session_handle.clone()),
            _ => return Err("set_bind_request in invalid phase".into()),
        };
        self.phase = PortalPhase::BindingShortcuts {
            hotkey,
            trigger,
            session_handle,
            request_path: request_path.to_string(),
        };
        Ok(())
    }

    pub fn on_bind_response(
        &mut self,
        request_path: &str,
        code: u32,
        results: &HashMap<String, OwnedValue>,
    ) -> Result<BoundShortcut, String> {
        let (hotkey, trigger, session_handle, expected) = match &self.phase {
            PortalPhase::BindingShortcuts {
                hotkey,
                trigger,
                session_handle,
                request_path: expected,
            } => (
                hotkey.clone(),
                trigger.clone(),
                session_handle.clone(),
                expected.clone(),
            ),
            _ => return Err("BindShortcuts response in invalid phase".into()),
        };
        if expected != request_path {
            return Err(format!(
                "BindShortcuts response for unexpected request path: {request_path}"
            ));
        }
        let bound = parse_bind_shortcuts_response(code, results, SHORTCUT_ID)?;
        let trigger_description = bound.trigger_description.clone();
        let description = bound.description.clone();
        self.phase = PortalPhase::Active {
            hotkey: hotkey.clone(),
            trigger: trigger.clone(),
            session_handle: session_handle.clone(),
            bound: BoundShortcut {
                id: SHORTCUT_ID.to_string(),
                description,
                trigger_description,
            },
        };
        Ok(bound)
    }

    /// 只有当前 Active 会话的、匹配 `SHORTCUT_ID` 的 Activated 才返回 true。
    pub fn on_activated(&self, session_handle: &str, shortcut_id: &str) -> bool {
        match &self.phase {
            PortalPhase::Active {
                session_handle: active,
                ..
            } => active == session_handle && shortcut_id == SHORTCUT_ID,
            _ => false,
        }
    }

    pub fn on_deactivated(&self, session_handle: &str, shortcut_id: &str) -> bool {
        self.on_activated(session_handle, shortcut_id)
    }

    /// 转入 Failed 并返回需要关闭的 session handle（若已创建）。
    pub fn fail(&mut self, reason: &str) -> Option<String> {
        let session = self.session_handle().map(str::to_string);
        self.phase = PortalPhase::Failed {
            reason: reason.to_string(),
        };
        session
    }

    /// 转入 Idle 并返回需要关闭的 session handle（若存在）。
    pub fn disable(&mut self) -> Option<String> {
        let session = self.session_handle().map(str::to_string);
        self.phase = PortalPhase::Idle;
        session
    }
}

// ------------------------------------------------------------- D-Bus worker

/// 后台 session 线程向 UI/集成层发送的事件（不含伪造状态）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortalEvent {
    Registered {
        hotkey: String,
        trigger: String,
        shortcut_id: String,
        trigger_description: Option<String>,
    },
    Failed {
        reason: String,
    },
    Activated {
        shortcut_id: String,
        timestamp: u64,
    },
    Deactivated {
        shortcut_id: String,
    },
    Released {
        hotkey: String,
        trigger: String,
    },
}

#[derive(Debug)]
enum PumpMsg {
    Request {
        path: String,
        body: Result<(u32, HashMap<String, OwnedValue>), String>,
    },
    Activated {
        session_handle: String,
        shortcut_id: String,
        timestamp: u64,
    },
    Deactivated {
        session_handle: String,
        shortcut_id: String,
    },
    Closed(String),
    Warning(String),
}

#[derive(Debug)]
enum StepError {
    Cancelled,
    Failed(String),
}

impl From<String> for StepError {
    fn from(value: String) -> Self {
        StepError::Failed(value)
    }
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepError::Cancelled => f.write_str("cancelled"),
            StepError::Failed(reason) => f.write_str(reason),
        }
    }
}

struct SessionTokens {
    create_handle_token: String,
    bind_handle_token: String,
    session_handle_token: String,
}

impl SessionTokens {
    fn new(generation: u64) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // object path element: [A-Za-z0-9_]+，不含 '-'。
        let base = format!(
            "xtervo_quake_{}_{}_{}_{}",
            std::process::id(),
            generation,
            seq,
            nanos
        );
        Self {
            create_handle_token: format!("{base}_create"),
            bind_handle_token: format!("{base}_bind"),
            session_handle_token: format!("{base}_session"),
        }
    }
}

pub(crate) fn portal_request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/request/{sender}/{token}")
}

pub(crate) fn portal_session_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/session/{sender}/{token}")
}

pub fn spawn_quake_portal_session(
    generation: u64,
    hotkey: String,
    cancel: Arc<AtomicBool>,
    on_event: impl Fn(PortalEvent) + Send + Sync + 'static,
) -> Result<JoinHandle<()>, String> {
    spawn_quake_portal_session_with(
        None,
        PortalTimeouts::default(),
        generation,
        hotkey,
        cancel,
        Arc::new(on_event),
    )
}

pub(crate) fn spawn_quake_portal_session_with(
    bus_address: Option<String>,
    timeouts: PortalTimeouts,
    generation: u64,
    hotkey: String,
    cancel: Arc<AtomicBool>,
    on_event: Arc<dyn Fn(PortalEvent) + Send + Sync>,
) -> Result<JoinHandle<()>, String> {
    // 调用方（UI 线程）先校验 hotkey，避免把明显非法配置带进后台线程。
    let _ = quake_shortcut_spec(&hotkey)?;
    thread::Builder::new()
        .name("xtervo-quake-portal".into())
        .spawn(move || {
            run_portal_session(
                bus_address.as_deref(),
                &timeouts,
                generation,
                &hotkey,
                &cancel,
                &*on_event,
            );
        })
        .map_err(|e| format!("启动 GlobalShortcuts portal 线程失败: {e}"))
}

fn run_portal_session(
    bus_address: Option<&str>,
    timeouts: &PortalTimeouts,
    generation: u64,
    hotkey: &str,
    cancel: &AtomicBool,
    emit: &dyn Fn(PortalEvent),
) {
    let conn = match build_connection(bus_address, timeouts.method) {
        Ok(conn) => conn,
        Err(reason) => {
            if !cancel.load(Ordering::Acquire) {
                emit(PortalEvent::Failed {
                    reason: format!("GlobalShortcuts portal connection failed: {reason}"),
                });
            }
            return;
        }
    };
    let tokens = SessionTokens::new(generation);
    let (tx, rx) = mpsc::channel::<PumpMsg>();
    if let Err(reason) = spawn_signal_pumps(&conn, tx) {
        let _ = conn.close();
        if !cancel.load(Ordering::Acquire) {
            emit(PortalEvent::Failed { reason });
        }
        return;
    }
    let mut flow = PortalFlow::idle();
    let mut pending_request: Option<String> = None;
    let outcome: Result<(), StepError> = (|| {
        flow.begin_enable(hotkey)?;
        let create_req = call_create_session(&conn, &tokens)?;
        pending_request = Some(create_req.clone());
        flow.set_create_request(&create_req)?;
        let (code, results) =
            wait_portal_response(&rx, &create_req, timeouts.create_session, cancel)?;
        flow.on_create_response(&create_req, code, &results)?;
        pending_request = None;
        let session_handle = flow
            .session_handle()
            .ok_or_else(|| "internal: missing session handle".to_string())?
            .to_string();
        let bind_req = call_bind_shortcuts(&conn, &session_handle, hotkey, &tokens)?;
        pending_request = Some(bind_req.clone());
        flow.set_bind_request(&bind_req)?;
        let (code, results) =
            wait_portal_response(&rx, &bind_req, timeouts.bind_shortcuts, cancel)?;
        let bound = flow.on_bind_response(&bind_req, code, &results)?;
        pending_request = None;
        let trigger = flow
            .trigger()
            .ok_or_else(|| "internal: missing trigger".to_string())?
            .to_string();
        emit(PortalEvent::Registered {
            hotkey: hotkey.to_string(),
            trigger: trigger.clone(),
            shortcut_id: bound.id.clone(),
            trigger_description: bound.trigger_description.clone(),
        });
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(StepError::Cancelled);
            }
            match rx.recv_timeout(timeouts.listen_poll) {
                Ok(PumpMsg::Activated {
                    session_handle,
                    shortcut_id,
                    timestamp,
                }) => {
                    if flow.on_activated(&session_handle, &shortcut_id) {
                        emit(PortalEvent::Activated {
                            shortcut_id,
                            timestamp,
                        });
                    }
                }
                Ok(PumpMsg::Deactivated {
                    session_handle,
                    shortcut_id,
                }) => {
                    if flow.on_deactivated(&session_handle, &shortcut_id) {
                        emit(PortalEvent::Deactivated { shortcut_id });
                    }
                }
                Ok(PumpMsg::Warning(warning)) => {
                    eprintln!("[quake] GlobalShortcuts warning: {warning}");
                }
                Ok(PumpMsg::Request { .. }) => {}
                Ok(PumpMsg::Closed(reason)) => return Err(StepError::Failed(reason)),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(StepError::Failed(
                        "GlobalShortcuts signal channel closed".into(),
                    ));
                }
            }
        }
    })();

    let was_active = matches!(flow.phase(), PortalPhase::Active { .. });
    let active_info = match flow.phase() {
        PortalPhase::Active {
            hotkey, trigger, ..
        } => Some((hotkey.clone(), trigger.clone())),
        _ => None,
    };
    let session_to_close = flow.disable();
    if let Some(request) = pending_request {
        close_request(&conn, &request, timeouts.cleanup);
    }
    if let Some(session) = session_to_close {
        close_session(&conn, &session, timeouts.cleanup);
    }
    // 关闭连接：唤醒仍阻塞在 MessageIterator 的 signal pump，并让 portal
    // 在连接消失后兜底清理任何漏掉的 session/request。
    let _ = conn.close();

    let cancelled = cancel.load(Ordering::Acquire);
    match outcome {
        Err(StepError::Cancelled) => {
            if was_active {
                if let Some((hotkey, trigger)) = active_info {
                    emit(PortalEvent::Released { hotkey, trigger });
                }
            }
        }
        Err(StepError::Failed(reason)) => {
            if cancelled {
                if was_active {
                    if let Some((hotkey, trigger)) = active_info {
                        emit(PortalEvent::Released { hotkey, trigger });
                    }
                }
            } else {
                emit(PortalEvent::Failed { reason });
            }
        }
        Ok(()) => {}
    }
}

fn spawn_signal_pumps(conn: &Connection, tx: mpsc::Sender<PumpMsg>) -> Result<(), String> {
    let request_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(PORTAL_DEST)
        .map_err(|e| format!("request match rule sender: {e}"))?
        .interface(REQUEST_IFACE)
        .map_err(|e| format!("request match rule interface: {e}"))?
        .member("Response")
        .map_err(|e| format!("request match rule member: {e}"))?
        .build();
    let request_iter = MessageIterator::for_match_rule(request_rule, conn, Some(64))
        .map_err(|e| format!("订阅 Request.Response 失败: {e}"))?;
    let request_tx = tx.clone();
    thread::Builder::new()
        .name("xtervo-portal-req".into())
        .spawn(move || pump_request_responses(request_iter, request_tx))
        .map_err(|e| format!("启动 Request 监听线程失败: {e}"))?;

    let shortcut_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(PORTAL_DEST)
        .map_err(|e| format!("shortcut match rule sender: {e}"))?
        .path(PORTAL_PATH)
        .map_err(|e| format!("shortcut match rule path: {e}"))?
        .interface(GLOBAL_SHORTCUTS_IFACE)
        .map_err(|e| format!("shortcut match rule interface: {e}"))?
        .build();
    let shortcut_iter = MessageIterator::for_match_rule(shortcut_rule, conn, Some(64))
        .map_err(|e| format!("订阅 GlobalShortcuts 信号失败: {e}"))?;
    let shortcut_tx = tx;
    thread::Builder::new()
        .name("xtervo-portal-sig".into())
        .spawn(move || pump_shortcut_signals(shortcut_iter, shortcut_tx))
        .map_err(|e| format!("启动 GlobalShortcuts 监听线程失败: {e}"))?;
    Ok(())
}

fn pump_request_responses(mut iter: MessageIterator, tx: mpsc::Sender<PumpMsg>) {
    loop {
        match iter.next() {
            Some(Ok(msg)) => {
                let path = msg
                    .header()
                    .path()
                    .map(|p| p.to_string())
                    .unwrap_or_default();
                let body = msg
                    .body()
                    .deserialize::<(u32, HashMap<String, OwnedValue>)>()
                    .map_err(|e| format!("invalid Request.Response body: {e}"));
                if tx
                    .send(PumpMsg::Request { path, body })
                    .is_err()
                {
                    break;
                }
            }
            Some(Err(e)) => {
                let _ = tx.send(PumpMsg::Closed(format!(
                    "GlobalShortcuts Request signal stream failed: {e}"
                )));
                break;
            }
            None => {
                let _ = tx.send(PumpMsg::Closed(
                    "GlobalShortcuts Request signal stream ended".into(),
                ));
                break;
            }
        }
    }
}

fn pump_shortcut_signals(mut iter: MessageIterator, tx: mpsc::Sender<PumpMsg>) {
    loop {
        match iter.next() {
            Some(Ok(msg)) => {
                let member = msg
                    .header()
                    .member()
                    .map(|m| m.to_string())
                    .unwrap_or_default();
                match member.as_str() {
                    "Activated" | "Deactivated" => {
                        let parsed = msg.body().deserialize::<(
                            OwnedObjectPath,
                            String,
                            u64,
                            HashMap<String, OwnedValue>,
                        )>();
                        match parsed {
                            Ok((session, shortcut_id, timestamp, _opts)) => {
                                let session_handle = session.as_str().to_string();
                                let event = if member == "Activated" {
                                    PumpMsg::Activated {
                                        session_handle,
                                        shortcut_id,
                                        timestamp,
                                    }
                                } else {
                                    PumpMsg::Deactivated {
                                        session_handle,
                                        shortcut_id,
                                    }
                                };
                                if tx.send(event).is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                let _ = tx.send(PumpMsg::Warning(format!(
                                    "invalid {member} signal: {e}"
                                )));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(Err(e)) => {
                let _ = tx.send(PumpMsg::Closed(format!(
                    "GlobalShortcuts signal stream failed: {e}"
                )));
                break;
            }
            None => {
                let _ = tx.send(PumpMsg::Closed(
                    "GlobalShortcuts signal stream ended".into(),
                ));
                break;
            }
        }
    }
}

fn call_create_session(conn: &Connection, tokens: &SessionTokens) -> Result<String, String> {
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(tokens.create_handle_token.as_str()));
    options.insert(
        "session_handle_token",
        Value::from(tokens.session_handle_token.as_str()),
    );
    let msg = conn
        .call_method(
            Some(PORTAL_DEST),
            PORTAL_PATH,
            Some(GLOBAL_SHORTCUTS_IFACE),
            "CreateSession",
            &(options,),
        )
        .map_err(|e| format!("CreateSession 调用失败: {}", dbus_error(&e)))?;
    let handle: OwnedObjectPath = msg
        .body()
        .deserialize()
        .map_err(|e| format!("CreateSession 返回无效 handle: {e}"))?;
    Ok(handle.as_str().to_string())
}

fn call_bind_shortcuts(
    conn: &Connection,
    session_handle: &str,
    hotkey: &str,
    tokens: &SessionTokens,
) -> Result<String, String> {
    let spec = quake_shortcut_spec(hotkey)?;
    let mut shortcut_opts: HashMap<&str, Value<'_>> = HashMap::new();
    shortcut_opts.insert("description", Value::from(spec.description.as_str()));
    shortcut_opts.insert(
        "preferred_trigger",
        Value::from(spec.preferred_trigger.as_str()),
    );
    let shortcuts = vec![(spec.id.as_str(), shortcut_opts)];
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(tokens.bind_handle_token.as_str()));
    let session = ObjectPath::try_from(session_handle)
        .map_err(|e| format!("无效 session_handle {session_handle}: {e}"))?;
    let msg = conn
        .call_method(
            Some(PORTAL_DEST),
            PORTAL_PATH,
            Some(GLOBAL_SHORTCUTS_IFACE),
            "BindShortcuts",
            &(session, shortcuts, "", options),
        )
        .map_err(|e| format!("BindShortcuts 调用失败: {}", dbus_error(&e)))?;
    let handle: OwnedObjectPath = msg
        .body()
        .deserialize()
        .map_err(|e| format!("BindShortcuts 返回无效 handle: {e}"))?;
    Ok(handle.as_str().to_string())
}

fn wait_portal_response(
    rx: &mpsc::Receiver<PumpMsg>,
    expected_path: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(u32, HashMap<String, OwnedValue>), StepError> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(StepError::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(StepError::Failed(format!(
                "portal Request.Response timeout after {}ms",
                timeout.as_millis()
            )));
        }
        let wait = (deadline - now).min(Duration::from_millis(100));
        match rx.recv_timeout(wait) {
            Ok(PumpMsg::Request { path, body }) if path == expected_path => match body {
                Ok((code, results)) => return Ok((code, results)),
                Err(e) => return Err(StepError::Failed(e)),
            },
            Ok(PumpMsg::Request { .. }) => {}
            Ok(PumpMsg::Activated { .. }) | Ok(PumpMsg::Deactivated { .. }) => {}
            Ok(PumpMsg::Warning(warning)) => {
                eprintln!("[quake] GlobalShortcuts warning: {warning}");
            }
            Ok(PumpMsg::Closed(reason)) => return Err(StepError::Failed(reason)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(StepError::Failed(
                    "GlobalShortcuts signal channel closed".into(),
                ));
            }
        }
    }
}

fn close_request(conn: &Connection, request_path: &str, _timeout: Duration) {
    // Connection 的 method_timeout 已限制清理调用不会无限阻塞；失败也不影响
    // 后续关闭 session/连接（portal 会在连接消失后兜底清理）。
    let _ = conn.call_method(
        Some(PORTAL_DEST),
        request_path,
        Some(REQUEST_IFACE),
        "Close",
        &(),
    );
}

fn close_session(conn: &Connection, session_handle: &str, _timeout: Duration) {
    let _ = conn.call_method(
        Some(PORTAL_DEST),
        session_handle,
        Some(SESSION_IFACE),
        "Close",
        &(),
    );
}

fn dbus_error(error: &zbus::Error) -> String {
    match error {
        zbus::Error::MethodError(name, detail, _) => {
            let name = name.as_str();
            match detail {
                Some(d) if !d.is_empty() => format!("{name}: {d}"),
                _ => name.to_string(),
            }
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn introspection_xml_available_reports_interface() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<node>
  <interface name="org.freedesktop.portal.Settings">
    <property name="version" type="u" access="read"/>
  </interface>
  <interface name="org.freedesktop.portal.GlobalShortcuts">
    <method name="CreateSession">
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="o" name="handle" direction="out"/>
    </method>
    <property name="version" type="u" access="read"/>
  </interface>
</node>"#;
        assert_eq!(
            parse_global_shortcuts_introspection(xml),
            Ok(Introspection::Present { version: None })
        );
        // zbus/gdbus 真实 Introspect 输出带 DOCTYPE DTD，不能被解析器拒绝。
        let body = xml.split_once("?>").map(|(_, rest)| rest.trim_start()).unwrap_or(xml);
        let with_doctype = format!(
            "<?xml version=\"1.0\"?>\n<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\"\n \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n{body}"
        );
        assert_eq!(
            parse_global_shortcuts_introspection(&with_doctype),
            Ok(Introspection::Present { version: None })
        );
    }

    #[test]
    fn introspection_missing_and_invalid_fail_closed() {
        let xml = r#"<node><interface name="org.freedesktop.portal.Settings"/></node>"#;
        assert_eq!(
            parse_global_shortcuts_introspection(xml),
            Ok(Introspection::Missing)
        );
        assert!(parse_global_shortcuts_introspection("").is_err());
        assert!(parse_global_shortcuts_introspection("garbage").is_err());
        assert!(parse_global_shortcuts_introspection("<node><broken").is_err());
        let text = r#"node /org/freedesktop/portal/desktop {
  interface org.freedesktop.portal.Settings {
    readonly u version = 1;
  };
};"#;
        assert_eq!(
            parse_global_shortcuts_introspection(text),
            Ok(Introspection::Missing)
        );
        let text = r#"node /org/freedesktop/portal/desktop {
  interface org.freedesktop.portal.GlobalShortcuts {
    methods:
      CreateSession(in  a{sv} options, out o handle);
    signals:
      Activated(o session_handle, s shortcut_id, t timestamp, a{sv} options);
    properties:
      readonly u version = 2;
  };
};"#;
        assert_eq!(
            parse_global_shortcuts_introspection(text),
            Ok(Introspection::Present { version: Some(2) })
        );
    }

    #[test]
    fn probe_log_lines_are_explicit_and_fail_closed() {
        let missing = PortalProbe::Missing {
            detail: "interface absent".into(),
        };
        assert!(missing.log_line().contains("[quake]"));
        assert!(missing.log_line().contains("portal missing"));
        assert!(!missing.available());
        assert!(missing.failure_reason().contains("portal missing"));

        let unavailable = PortalProbe::Unavailable {
            detail: "timed out after 2000ms".into(),
        };
        assert!(unavailable.log_line().contains("portal missing"));
        assert!(unavailable.log_line().contains("timed out"));
        assert!(!unavailable.available());

        let available = PortalProbe::Available { version: Some(1) };
        assert!(available.log_line().contains("portal available"));
        assert!(available.log_line().contains("version=1"));
        assert!(available.available());
    }

    #[test]
    fn probe_without_bus_fails_closed() {
        let probe = probe_bus_address("unix:path=/nonexistent/xtervo-missing-bus", Duration::from_millis(800));
        assert!(!probe.available(), "{probe:?}");
        assert!(probe.log_line().contains("portal missing"));
    }

    #[test]
    fn shortcut_conversion_matches_xdg_spec() {
        assert_eq!(
            shortcut_trigger_from_hotkey("super+t").unwrap(),
            "LOGO+t"
        );
        assert_eq!(
            shortcut_trigger_from_hotkey("Super+T").unwrap(),
            "LOGO+t"
        );
        assert_eq!(shortcut_trigger_from_hotkey("F12").unwrap(), "F12");
        assert_eq!(
            shortcut_trigger_from_hotkey("f12").unwrap(),
            "F12"
        );
        assert_eq!(
            shortcut_trigger_from_hotkey("Ctrl+Shift+F12").unwrap(),
            "CTRL+SHIFT+F12"
        );
        assert_eq!(
            shortcut_trigger_from_hotkey("ctrl+alt+delete").unwrap(),
            "CTRL+ALT+Delete"
        );
        assert_eq!(
            shortcut_trigger_from_hotkey("meta+space").unwrap(),
            "LOGO+space"
        );
        assert_eq!(
            shortcut_trigger_from_hotkey("win+shift+a").unwrap(),
            "SHIFT+LOGO+a"
        );
        assert_eq!(
            quake_shortcut_spec("super+t").unwrap(),
            ShortcutSpec {
                id: SHORTCUT_ID.into(),
                description: SHORTCUT_DESCRIPTION.into(),
                preferred_trigger: "LOGO+t".into(),
            }
        );
        for bad in ["", "super+", "hyper+t", "super+nosuchkey", "super+ab"] {
            assert!(shortcut_trigger_from_hotkey(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn request_paths_follow_portal_convention() {
        assert_eq!(
            portal_request_path(":1.42", "tok_create"),
            "/org/freedesktop/portal/desktop/request/1_42/tok_create"
        );
        assert_eq!(
            portal_session_path(":1.42", "tok_session"),
            "/org/freedesktop/portal/desktop/session/1_42/tok_session"
        );
    }

    fn results_with_session(path: &str) -> HashMap<String, OwnedValue> {
        let mut map = HashMap::new();
        let value = Value::from(ObjectPath::try_from(path).unwrap());
        map.insert("session_handle".to_string(), OwnedValue::try_from(value).unwrap());
        map
    }

    fn results_with_shortcuts() -> HashMap<String, OwnedValue> {
        let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
        opts.insert("description", Value::from("Toggle xtervo Quake mode"));
        opts.insert("trigger_description", Value::from("Meta+T"));
        let shortcuts = vec![(SHORTCUT_ID, opts)];
        let mut map = HashMap::new();
        map.insert(
            "shortcuts".to_string(),
            OwnedValue::try_from(Value::from(shortcuts)).unwrap(),
        );
        map
    }

    #[test]
    fn response_parsers_handle_success_cancel_and_malformed() {
        let session = "/org/freedesktop/portal/desktop/session/1_42/s";
        let results = results_with_session(session);
        assert_eq!(parse_create_session_response(0, &results), Ok(session.into()));
        assert!(parse_create_session_response(1, &results)
            .unwrap_err()
            .contains("cancelled"));
        assert!(parse_create_session_response(2, &results)
            .unwrap_err()
            .contains("response=2"));
        assert!(parse_create_session_response(0, &HashMap::new()).is_err());

        let mut bad = HashMap::new();
        bad.insert("session_handle".to_string(), OwnedValue::from(1u32));
        assert!(parse_create_session_response(0, &bad).is_err());

        let bind_results = results_with_shortcuts();
        let bound = parse_bind_shortcuts_response(0, &bind_results, SHORTCUT_ID).unwrap();
        assert_eq!(bound.id, SHORTCUT_ID);
        assert_eq!(bound.description.as_deref(), Some("Toggle xtervo Quake mode"));
        assert_eq!(bound.trigger_description.as_deref(), Some("Meta+T"));
        assert!(parse_bind_shortcuts_response(1, &bind_results, SHORTCUT_ID).is_err());
        assert!(parse_bind_shortcuts_response(0, &bind_results, "other-id").is_err());
        assert!(parse_bound_shortcuts(&HashMap::new()).is_err());
    }

    #[test]
    fn flow_state_machine_happy_path_and_stale_events() {
        let mut flow = PortalFlow::idle();
        assert_eq!(flow.begin_enable("super+t").unwrap(), "LOGO+t");
        assert!(matches!(flow.phase(), PortalPhase::CreatingSession { .. }));
        let create_req = "/req/create";
        flow.set_create_request(create_req).unwrap();
        let session = "/org/freedesktop/portal/desktop/session/1_1/s";
        let results = results_with_session(session);
        // 错误 path / 取消都不得推进状态。
        assert!(flow
            .on_create_response("/req/wrong", 0, &results)
            .is_err());
        assert!(flow.on_create_response(create_req, 1, &results).is_err());
        assert_eq!(flow.session_handle(), None);
        // 失败后可重新开始。
        flow.begin_enable("super+t").unwrap();
        flow.set_create_request(create_req).unwrap();
        assert_eq!(flow.on_create_response(create_req, 0, &results), Ok(session.into()));
        assert_eq!(flow.session_handle(), Some(session));
        let bind_req = "/req/bind";
        flow.set_bind_request(bind_req).unwrap();
        let bind_results = results_with_shortcuts();
        assert!(flow.on_bind_response("/req/wrong", 0, &bind_results).is_err());
        let bound = flow.on_bind_response(bind_req, 0, &bind_results).unwrap();
        assert_eq!(bound.id, SHORTCUT_ID);
        assert!(flow.on_activated(session, SHORTCUT_ID));
        assert!(!flow.on_activated("/other/session", SHORTCUT_ID));
        assert!(!flow.on_activated(session, "other"));
        assert!(flow.on_deactivated(session, SHORTCUT_ID));
        assert_eq!(flow.disable(), Some(session.to_string()));
        assert!(!flow.on_activated(session, SHORTCUT_ID));
        assert_eq!(flow.disable(), None);
    }

    #[test]
    fn flow_failure_returns_session_for_close_once() {
        let mut flow = PortalFlow::idle();
        flow.begin_enable("F12").unwrap();
        flow.set_create_request("/req/create").unwrap();
        let session = "/org/freedesktop/portal/desktop/session/1_1/s";
        flow.on_create_response("/req/create", 0, &results_with_session(session))
            .unwrap();
        assert_eq!(flow.pending_request(), None);
        flow.set_bind_request("/req/bind").unwrap();
        assert_eq!(flow.pending_request(), Some("/req/bind"));
        let close = flow.fail("BindShortcuts: portal response=1 (cancelled by user)");
        assert_eq!(close, Some(session.to_string()));
        assert!(matches!(flow.phase(), PortalPhase::Failed { .. }));
        assert_eq!(flow.fail("again"), None);
        flow.begin_enable("F12").unwrap();
        flow.set_create_request("/req/create2").unwrap();
        flow.on_create_response("/req/create2", 0, &results_with_session(session))
            .unwrap();
        assert_eq!(flow.disable(), Some(session.to_string()));
        assert_eq!(flow.disable(), None);
    }

    // ------------------------------------------------ private-bus mock D-Bus tests

    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;

    struct PrivateBus {
        child: Child,
        address: String,
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn start_private_bus() -> Option<PrivateBus> {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let address = line.trim().to_string();
        if address.is_empty() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        Some(PrivateBus { child, address })
    }

    const MOCK_SESSION_PATH: &str = "/org/freedesktop/portal/desktop/session/mock/session";

    #[derive(Clone, Copy, Debug)]
    enum MockMode {
        Success,
        MissingInterface,
        BindCancel,
        BindTimeout,
        CreateTimeout,
    }

    struct MockPortal {
        mode: MockMode,
        server_conn: Arc<Mutex<Option<zbus::Connection>>>,
        session_closes: Arc<std::sync::atomic::AtomicUsize>,
    }

    fn mock_response_path(
        header: &zbus::message::Header<'_>,
        options: &HashMap<String, OwnedValue>,
    ) -> Result<String, zbus::fdo::Error> {
        let token = options
            .get("handle_token")
            .and_then(value_to_string)
            .unwrap_or_else(|| "request".into());
        let sender = header
            .sender()
            .map(|s| s.to_string())
            .unwrap_or_else(|| ":0.0".into());
        let path = portal_request_path(&sender, &token);
        ObjectPath::try_from(path.as_str())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(path)
    }

    #[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
    impl MockPortal {
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            1
        }

        async fn create_session(
            &self,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            *self.server_conn.lock().unwrap() = Some(conn.clone());
            let request_path = mock_response_path(&header, &options)?;
            let request_obj = OwnedObjectPath::try_from(request_path.as_str())
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
            if matches!(self.mode, MockMode::CreateTimeout) {
                return Ok(request_obj);
            }
            let code = 0u32;
            let mut results: HashMap<&str, Value<'_>> = HashMap::new();
            results.insert(
                "session_handle",
                Value::from(ObjectPath::try_from(MOCK_SESSION_PATH).unwrap()),
            );
            conn.emit_signal(
                None::<&str>,
                request_path.as_str(),
                REQUEST_IFACE,
                "Response",
                &(code, results),
            )
            .await
            .expect("emit CreateSession Response");
            Ok(request_obj)
        }

        async fn bind_shortcuts(
            &self,
            session_handle: OwnedObjectPath,
            shortcuts: Vec<(String, HashMap<String, OwnedValue>)>,
            parent_window: String,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            *self.server_conn.lock().unwrap() = Some(conn.clone());
            assert_eq!(session_handle.as_str(), MOCK_SESSION_PATH);
            assert_eq!(parent_window, "");
            let request_path = mock_response_path(&header, &options)?;
            let request_obj = OwnedObjectPath::try_from(request_path.as_str())
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
            match self.mode {
                MockMode::BindTimeout | MockMode::CreateTimeout => return Ok(request_obj),
                MockMode::BindCancel => {
                    let results: HashMap<&str, Value<'_>> = HashMap::new();
                    conn.emit_signal(
                        None::<&str>,
                        request_path.as_str(),
                        REQUEST_IFACE,
                        "Response",
                        &(1u32, results),
                    )
                    .await
                    .expect("emit BindShortcuts cancel Response");
                    return Ok(request_obj);
                }
                MockMode::MissingInterface | MockMode::Success => {}
            }
            let expected = shortcuts.iter().any(|(id, opts)| {
                id == SHORTCUT_ID
                    && opts
                        .get("preferred_trigger")
                        .and_then(value_to_string)
                        .as_deref()
                        == Some("LOGO+t")
            });
            assert!(expected, "BindShortcuts request missing preferred_trigger: {shortcuts:?}");
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("description", Value::from(SHORTCUT_DESCRIPTION));
            opts.insert("trigger_description", Value::from("Meta+T"));
            let shortcuts_val = Value::from(vec![(SHORTCUT_ID, opts)]);
            let mut results: HashMap<&str, Value<'_>> = HashMap::new();
            results.insert("shortcuts", shortcuts_val);
            conn.emit_signal(
                None::<&str>,
                request_path.as_str(),
                REQUEST_IFACE,
                "Response",
                &(0u32, results),
            )
            .await
            .expect("emit BindShortcuts Response");
            Ok(request_obj)
        }
    }

    struct MockSession {
        closes: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[zbus::interface(name = "org.freedesktop.portal.Session")]
    impl MockSession {
        fn close(&self) {
            self.closes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            1
        }
    }

    struct MockOther;

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl MockOther {
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            1
        }
    }

    struct MockServerHandle {
        stop: Option<mpsc::Sender<()>>,
        join: Option<JoinHandle<()>>,
        conn_slot: Arc<Mutex<Option<zbus::Connection>>>,
        session_closes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Drop for MockServerHandle {
        fn drop(&mut self) {
            if let Some(stop) = self.stop.take() {
                let _ = stop.send(());
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn start_mock_server(address: &str, mode: MockMode) -> Option<MockServerHandle> {
        let conn_slot: Arc<Mutex<Option<zbus::Connection>>> = Arc::new(Mutex::new(None));
        let session_closes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let addr = address.to_string();
        let slot = Arc::clone(&conn_slot);
        let closes = Arc::clone(&session_closes);
        let join = thread::Builder::new()
            .name("xtervo-mock-portal".into())
            .spawn(move || {
                let session = MockSession {
                    closes: Arc::clone(&closes),
                };
                let builder = match ConnectionBuilder::address(addr.as_str()) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let builder = match builder.name(PORTAL_DEST) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let builder = if matches!(mode, MockMode::MissingInterface) {
                    builder.serve_at(PORTAL_PATH, MockOther)
                } else {
                    builder.serve_at(
                        PORTAL_PATH,
                        MockPortal {
                            mode,
                            server_conn: Arc::clone(&slot),
                            session_closes: Arc::clone(&closes),
                        },
                    )
                };
                let builder = match builder {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let builder = match builder.serve_at(
                    MOCK_SESSION_PATH,
                    MockSession {
                        closes: Arc::clone(&closes),
                    },
                ) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                match builder.build() {
                    Ok(conn) => {
                        let _ = ready_tx.send(Ok(()));
                        let _ = stop_rx.recv();
                        let _ = conn.close();
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                    }
                }
            })
            .ok()?;
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Some(MockServerHandle {
                stop: Some(stop_tx),
                join: Some(join),
                conn_slot,
                session_closes,
            }),
            _ => {
                let _ = stop_tx.send(());
                let _ = join.join();
                None
            }
        }
    }

    fn test_timeouts() -> PortalTimeouts {
        PortalTimeouts {
            method: Duration::from_millis(800),
            create_session: Duration::from_millis(250),
            bind_shortcuts: Duration::from_millis(400),
            cleanup: Duration::from_millis(150),
            listen_poll: Duration::from_millis(20),
        }
    }

    fn wait_events(
        events: &Arc<Mutex<Vec<PortalEvent>>>,
        timeout: Duration,
        pred: impl Fn(&PortalEvent) -> bool,
    ) -> Option<PortalEvent> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let guard = events.lock().unwrap();
                if let Some(event) = guard.iter().find(|e| pred(e)) {
                    return Some(event.clone());
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn private_bus_probe_available_missing_and_unavailable() {
        let Some(bus) = start_private_bus() else {
            eprintln!("SKIP: dbus-daemon 不可用");
            return;
        };
        // 无 portal 服务：Unavailable（fail-closed），日志仍明确 portal missing。
        let probe = probe_bus_address(&bus.address, Duration::from_millis(800));
        assert!(!probe.available(), "{probe:?}");
        assert!(probe.log_line().contains("portal missing"), "{}", probe.log_line());

        // 有 portal 对象但没有 GlobalShortcuts 接口：Missing。
        {
            let _server = start_mock_server(&bus.address, MockMode::MissingInterface)
                .expect("start missing mock portal");
            let probe = probe_bus_address(&bus.address, Duration::from_millis(800));
            assert!(matches!(probe, PortalProbe::Missing { .. }), "{probe:?}");
            assert!(probe.log_line().contains("portal missing"));
            assert!(probe.failure_reason().contains("portal missing"));
        }

        // 有接口：Available + 读取 version=1。
        let _bus2 = start_private_bus().expect("second private bus");
        let bus2 = _bus2;
        let _server = start_mock_server(&bus2.address, MockMode::Success)
            .expect("start success mock portal");
        let probe = probe_bus_address(&bus2.address, Duration::from_millis(800));
        assert_eq!(probe, PortalProbe::Available { version: Some(1) });
        assert!(probe.log_line().contains("portal available"));
        assert!(probe.log_line().contains("version=1"));
    }

    #[test]
    fn private_bus_registration_activate_and_close_session() {
        let Some(bus) = start_private_bus() else {
            eprintln!("SKIP: dbus-daemon 不可用");
            return;
        };
        let server = start_mock_server(&bus.address, MockMode::Success)
            .expect("start success mock portal");
        let cancel = Arc::new(AtomicBool::new(false));
        let events: Arc<Mutex<Vec<PortalEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let handle = spawn_quake_portal_session_with(
            Some(bus.address.clone()),
            test_timeouts(),
            42,
            "super+t".into(),
            Arc::clone(&cancel),
            Arc::new(move |event| sink.lock().unwrap().push(event)),
        )
        .expect("spawn portal session");
        let registered = wait_events(&events, Duration::from_secs(3), |e| {
            matches!(e, PortalEvent::Registered { .. })
        })
        .expect("Registered event");
        match registered {
            PortalEvent::Registered {
                hotkey,
                trigger,
                shortcut_id,
                trigger_description,
            } => {
                assert_eq!(hotkey, "super+t");
                assert_eq!(trigger, "LOGO+t");
                assert_eq!(shortcut_id, SHORTCUT_ID);
                assert_eq!(trigger_description.as_deref(), Some("Meta+T"));
            }
            _ => unreachable!(),
        }
        // 服务器收到 CreateSession/BindShortcuts 的正确参数并已保存连接。
        let server_conn = server
            .conn_slot
            .lock()
            .unwrap()
            .clone()
            .expect("mock server connection captured");
        let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
        opts.insert("anything", Value::from("x"));
        zbus::block_on(server_conn.emit_signal(
            None::<&str>,
            PORTAL_PATH,
            GLOBAL_SHORTCUTS_IFACE,
            "Activated",
            &(
                ObjectPath::try_from(MOCK_SESSION_PATH).unwrap(),
                SHORTCUT_ID.to_string(),
                4321u64,
                opts,
            ),
        ))
        .expect("emit Activated");
        let activated = wait_events(&events, Duration::from_secs(2), |e| {
            matches!(e, PortalEvent::Activated { .. })
        })
        .expect("Activated event");
        assert_eq!(
            activated,
            PortalEvent::Activated {
                shortcut_id: SHORTCUT_ID.into(),
                timestamp: 4321,
            }
        );
        // 禁用/退出路径：cancel 后 worker 必须 Close session 并退出。
        cancel.store(true, Ordering::Release);
        handle.join().expect("portal worker join");
        assert!(
            server
                .session_closes
                .load(std::sync::atomic::Ordering::SeqCst)
                >= 1,
            "Session.Close 未被调用"
        );
        assert!(
            wait_events(&events, Duration::from_secs(1), |e| {
                matches!(e, PortalEvent::Released { .. })
            })
            .is_some(),
            "缺少 Released 事件"
        );
    }

    #[test]
    fn private_bus_bind_cancel_and_timeouts_fail_with_close() {
        let Some(bus) = start_private_bus() else {
            eprintln!("SKIP: dbus-daemon 不可用");
            return;
        };
        // BindShortcuts 用户取消 -> Failed，不出现 Registered，并关闭已创建 session。
        {
            let server = start_mock_server(&bus.address, MockMode::BindCancel)
                .expect("start cancel mock portal");
            let cancel = Arc::new(AtomicBool::new(false));
            let events: Arc<Mutex<Vec<PortalEvent>>> = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&events);
            let handle = spawn_quake_portal_session_with(
                Some(bus.address.clone()),
                test_timeouts(),
                43,
                "F12".into(),
                Arc::clone(&cancel),
                Arc::new(move |event| sink.lock().unwrap().push(event)),
            )
            .expect("spawn cancel session");
            let failed = wait_events(&events, Duration::from_secs(3), |e| {
                matches!(e, PortalEvent::Failed { .. })
            })
            .expect("Failed event");
            match failed {
                PortalEvent::Failed { reason } => {
                    assert!(reason.contains("cancelled"), "{reason}");
                }
                _ => unreachable!(),
            }
            handle.join().expect("worker join");
            assert!(!events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, PortalEvent::Registered { .. })));
            assert!(
                server
                    .session_closes
                    .load(std::sync::atomic::Ordering::SeqCst)
                    >= 1,
                "取消后未 Close session"
            );
        }
        // BindShortcuts 无 Response -> 超时失败，关闭 session。
        {
            let server = start_mock_server(&bus.address, MockMode::BindTimeout)
                .expect("start bind timeout mock portal");
            let cancel = Arc::new(AtomicBool::new(false));
            let events: Arc<Mutex<Vec<PortalEvent>>> = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&events);
            let handle = spawn_quake_portal_session_with(
                Some(bus.address.clone()),
                test_timeouts(),
                44,
                "F12".into(),
                Arc::clone(&cancel),
                Arc::new(move |event| sink.lock().unwrap().push(event)),
            )
            .expect("spawn bind timeout session");
            let failed = wait_events(&events, Duration::from_secs(3), |e| {
                matches!(e, PortalEvent::Failed { .. })
            })
            .expect("bind timeout Failed event");
            match failed {
                PortalEvent::Failed { reason } => {
                    assert!(reason.contains("timeout"), "{reason}");
                }
                _ => unreachable!(),
            }
            handle.join().expect("worker join");
            assert!(
                server
                    .session_closes
                    .load(std::sync::atomic::Ordering::SeqCst)
                    >= 1,
                "Bind 超时后未 Close session"
            );
        }
        // CreateSession 无 Response -> 超时失败，不调用 Session.Close（无 session）。
        {
            let _server = start_mock_server(&bus.address, MockMode::CreateTimeout)
                .expect("start create timeout mock portal");
            let cancel = Arc::new(AtomicBool::new(false));
            let events: Arc<Mutex<Vec<PortalEvent>>> = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&events);
            let handle = spawn_quake_portal_session_with(
                Some(bus.address.clone()),
                test_timeouts(),
                45,
                "F12".into(),
                Arc::clone(&cancel),
                Arc::new(move |event| sink.lock().unwrap().push(event)),
            )
            .expect("spawn create timeout session");
            let failed = wait_events(&events, Duration::from_secs(3), |e| {
                matches!(e, PortalEvent::Failed { .. })
            })
            .expect("create timeout Failed event");
            match failed {
                PortalEvent::Failed { reason } => {
                    assert!(reason.contains("timeout"), "{reason}");
                }
                _ => unreachable!(),
            }
            handle.join().expect("worker join");
            assert!(!events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, PortalEvent::Registered { .. })));
        }
    }

    #[test]
    fn timeout_helper_fails_closed() {
        let result = run_with_timeout("xtervo-test-timeout", Duration::from_millis(30), || {
            thread::sleep(Duration::from_millis(200));
            7u32
        });
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("timed out"));
    }
}
