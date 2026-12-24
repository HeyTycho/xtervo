// SPDX-License-Identifier: GPL-3.0-only
//! Native Wayland clipboard text routing with arboard/XWayland fallback.
//!
//! Text clipboard / PRIMARY operations try winit's native `wl_data_device`
//! bridge first when the window backend is Wayland. If the native bridge is
//! unavailable (protocol missing, no recent serial, timeout) the existing
//! arboard/XWayland path runs unchanged. X11 windows never enter the native
//! branch, preserving the old behavior/logs exactly.
//!
//! Images intentionally remain on arboard/XWayland: native Wayland text only,
//! with a one-time readable limitation log when an image paste is attempted.

use std::sync::Once;

use slint::winit_030::winit::platform::wayland::clipboard::{
    ClipboardKind, WindowExtWaylandClipboard,
};
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;

use crate::platform::{self, UiBackend};
use crate::AppState;

/// Result of attempting the native Wayland clipboard bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeCall<T> {
    /// Not a Wayland window backend; native path must not be attempted and no
    /// native-specific log is emitted.
    Inactive,
    /// Native bridge completed successfully.
    Ok(T),
    /// Native bridge could not be used or failed; caller should fall back.
    Failed(String),
}

impl<T> NativeCall<T> {
    pub fn failure_reason(&self) -> Option<&str> {
        match self {
            Self::Failed(reason) => Some(reason.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveKind {
    /// X11/unknown backend: legacy path only.
    Legacy,
    /// Native Wayland bridge handled the operation.
    Native,
    /// Native bridge failed/unavailable; legacy fallback handled it.
    Fallback,
}

/// Pure routing decision used by every text clipboard operation.
///
/// On `Inactive`, `fallback` is the legacy backend and no native branch ran.
/// On `Ok`, `on_native` maps the native value and `fallback` is NOT called.
/// On `Failed`, `fallback` is used and the caller logs the native failure once.
pub fn resolve_native_call<T, R>(
    call: NativeCall<T>,
    on_native: impl FnOnce(T) -> R,
    fallback: impl FnOnce() -> R,
) -> (R, ResolveKind) {
    match call {
        NativeCall::Inactive => (fallback(), ResolveKind::Legacy),
        NativeCall::Ok(value) => (on_native(value), ResolveKind::Native),
        NativeCall::Failed(_) => (fallback(), ResolveKind::Fallback),
    }
}

/// Whether the native Wayland clipboard bridge may be attempted for `backend`.
pub fn native_supported_backend(backend: UiBackend) -> bool {
    backend == UiBackend::Wayland
}

fn native_attempt_enabled() -> bool {
    native_supported_backend(platform::backend())
}

fn kind_label(kind: ClipboardKind) -> &'static str {
    match kind {
        ClipboardKind::Clipboard => "clipboard",
        ClipboardKind::Primary => "primary",
    }
}

pub fn try_set_text(st: &AppState, kind: ClipboardKind, text: &str) -> NativeCall<()> {
    if !native_attempt_enabled() {
        return NativeCall::Inactive;
    }
    let Some(result) = st
        .ui
        .window()
        .with_winit_window(|window| window.set_text(kind, text))
    else {
        return NativeCall::Failed("没有可用的 winit 窗口".to_string());
    };
    match result {
        Ok(()) => NativeCall::Ok(()),
        Err(error) => NativeCall::Failed(error.to_string()),
    }
}

pub fn try_get_text(st: &AppState, kind: ClipboardKind) -> NativeCall<Option<String>> {
    if !native_attempt_enabled() {
        return NativeCall::Inactive;
    }
    let Some(result) = st
        .ui
        .window()
        .with_winit_window(|window| window.get_text(kind))
    else {
        return NativeCall::Failed("没有可用的 winit 窗口".to_string());
    };
    match result {
        Ok(text) => NativeCall::Ok(text),
        Err(error) => NativeCall::Failed(error.to_string()),
    }
}

pub fn try_clear(st: &AppState, kind: ClipboardKind) -> NativeCall<()> {
    if !native_attempt_enabled() {
        return NativeCall::Inactive;
    }
    let Some(result) = st
        .ui
        .window()
        .with_winit_window(|window| window.clear(kind))
    else {
        return NativeCall::Failed("没有可用的 winit 窗口".to_string());
    };
    match result {
        Ok(()) => NativeCall::Ok(()),
        Err(error) => NativeCall::Failed(error.to_string()),
    }
}

pub fn log_native_used_once(kind: ClipboardKind, op: &str) {
    static USED: Once = Once::new();
    USED.call_once(|| {
        eprintln!(
            "[clipboard] 使用原生 Wayland 文本剪贴板 (wl_data_device, selection={}, op={op})",
            kind_label(kind)
        );
    });
}

pub fn log_native_failed_once(reason: &str) {
    static FAILED: Once = Once::new();
    FAILED.call_once(|| {
        eprintln!("[clipboard] 原生 Wayland 剪贴板不可用，回退 arboard/XWayland: {reason}");
    });
}

/// Image paste stays on arboard/XWayland; log the readable limitation once.
pub fn log_image_limitation_once() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        eprintln!(
            "[clipboard] 图片剪贴板仍使用 arboard/XWayland（原生 Wayland 仅支持文本；无 DISPLAY 时不可用）"
        );
    });
}

/// Plugin host `clipboard.read` on Wayland (text only, bounded by plugin later).
pub fn plugin_get_text(st: &mut AppState) -> Result<String, String> {
    let call = try_get_text(st, ClipboardKind::Clipboard);
    let reason = call.failure_reason().map(str::to_string);
    let (result, resolution) = resolve_native_call(
        call,
        |text| text.ok_or_else(|| "ContentNotAvailable".to_string()),
        || match crate::with_clipboard(st, |clipboard| clipboard.get_text()) {
            Some(Ok(text)) => Ok(text),
            Some(Err(error)) => Err(error.to_string()),
            None => Err("clipboard unavailable".to_string()),
        },
    );
    match resolution {
        ResolveKind::Native => log_native_used_once(ClipboardKind::Clipboard, "plugin.get"),
        ResolveKind::Fallback => {
            log_native_failed_once(reason.as_deref().unwrap_or("native unavailable"))
        }
        ResolveKind::Legacy => {}
    }
    result
}

/// Plugin host `clipboard.write` on Wayland (text only).
pub fn plugin_set_text(st: &mut AppState, text: &str) -> Result<(), String> {
    let call = try_set_text(st, ClipboardKind::Clipboard, text);
    let reason = call.failure_reason().map(str::to_string);
    let (result, resolution) = resolve_native_call(
        call,
        |_| Ok(()),
        || match crate::with_clipboard(st, |clipboard| clipboard.set_text(text.to_string())) {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => Err(error.to_string()),
            None => Err("clipboard unavailable".to_string()),
        },
    );
    match resolution {
        ResolveKind::Native => log_native_used_once(ClipboardKind::Clipboard, "plugin.set"),
        ResolveKind::Fallback => {
            log_native_failed_once(reason.as_deref().unwrap_or("native unavailable"))
        }
        ResolveKind::Legacy => {}
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_and_unknown_backends_never_try_native() {
        assert!(!native_supported_backend(UiBackend::X11));
        assert!(!native_supported_backend(UiBackend::Unknown));
        assert!(native_supported_backend(UiBackend::Wayland));
    }

    #[test]
    fn inactive_call_uses_legacy_without_native_hook() {
        let mut native_called = false;
        let mut fallback_called = false;
        let (value, kind) = resolve_native_call(
            NativeCall::<u32>::Inactive,
            |_| {
                native_called = true;
                1
            },
            || {
                fallback_called = true;
                2
            },
        );
        assert_eq!(value, 2);
        assert_eq!(kind, ResolveKind::Legacy);
        assert!(!native_called);
        assert!(fallback_called);
    }

    #[test]
    fn native_success_does_not_call_fallback() {
        let mut fallback_called = false;
        let (value, kind) = resolve_native_call(
            NativeCall::Ok(Some("native".to_string())),
            |v| v,
            || {
                fallback_called = true;
                Some("fallback".to_string())
            },
        );
        assert_eq!(value.as_deref(), Some("native"));
        assert_eq!(kind, ResolveKind::Native);
        assert!(!fallback_called);
    }

    #[test]
    fn native_empty_selection_is_not_treated_as_failure() {
        let mut fallback_called = false;
        let (value, kind) = resolve_native_call(
            NativeCall::Ok(None::<String>),
            |v| v,
            || {
                fallback_called = true;
                Some("stale-xwayland".to_string())
            },
        );
        assert_eq!(value, None);
        assert_eq!(kind, ResolveKind::Native);
        assert!(!fallback_called);
    }

    #[test]
    fn winit_public_mime_preference_matches_fallback_contract() {
        use slint::winit_030::winit::platform::wayland::clipboard::preferred_text_mime;
        let offered = vec![
            "text/plain".to_string(),
            "UTF8_STRING".to_string(),
            "text/plain;charset=utf-8".to_string(),
        ];
        assert_eq!(
            preferred_text_mime(&offered),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            preferred_text_mime(&["image/png".to_string()]),
            None
        );
    }

    #[test]
    fn native_failure_falls_back_and_preserves_reason() {
        let call = NativeCall::<String>::Failed("no recent serial".to_string());
        assert_eq!(call.failure_reason(), Some("no recent serial"));
        let mut fallback_called = false;
        let (value, kind) = resolve_native_call(
            call,
            |v| v,
            || {
                fallback_called = true;
                "xwayland".to_string()
            },
        );
        assert_eq!(value, "xwayland");
        assert_eq!(kind, ResolveKind::Fallback);
        assert!(fallback_called);
    }
}
