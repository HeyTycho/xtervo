//! # Wayland
//!
//! **Note:** Windows don't appear on Wayland until you draw/present to them.
//!
//! By default, Winit loads system libraries using `dlopen`. This can be
//! disabled by disabling the `"wayland-dlopen"` cargo feature.
//!
//! ## Client-side decorations
//!
//! Winit provides client-side decorations by default, but the behaviour can
//! be controlled with the following feature flags:
//!
//! * `wayland-csd-adwaita` (default).
//! * `wayland-csd-adwaita-crossfont`.
//! * `wayland-csd-adwaita-notitle`.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::event_loop::{ActiveEventLoop, EventLoop, EventLoopBuilder};
use crate::monitor::MonitorHandle;
use crate::window::{Window, WindowAttributes};

pub use crate::window::Theme;

/// Additional methods on [`ActiveEventLoop`] that are specific to Wayland.
pub trait ActiveEventLoopExtWayland {
    /// True if the [`ActiveEventLoop`] uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl ActiveEventLoopExtWayland for ActiveEventLoop {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.p.is_wayland()
    }
}

/// Additional methods on [`EventLoop`] that are specific to Wayland.
pub trait EventLoopExtWayland {
    /// True if the [`EventLoop`] uses Wayland.
    fn is_wayland(&self) -> bool;
}

impl<T: 'static> EventLoopExtWayland for EventLoop<T> {
    #[inline]
    fn is_wayland(&self) -> bool {
        self.event_loop.is_wayland()
    }
}

/// Additional methods on [`EventLoopBuilder`] that are specific to Wayland.
pub trait EventLoopBuilderExtWayland {
    /// Force using Wayland.
    fn with_wayland(&mut self) -> &mut Self;

    /// Whether to allow the event loop to be created off of the main thread.
    ///
    /// By default, the window is only allowed to be created on the main
    /// thread, to make platform compatibility easier.
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
}

impl<T> EventLoopBuilderExtWayland for EventLoopBuilder<T> {
    #[inline]
    fn with_wayland(&mut self) -> &mut Self {
        self.platform_specific.forced_backend = Some(crate::platform_impl::Backend::Wayland);
        self
    }

    #[inline]
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self {
        self.platform_specific.any_thread = any_thread;
        self
    }
}

/// Additional methods on [`Window`] that are specific to Wayland.
///
/// [`Window`]: crate::window::Window
pub trait WindowExtWayland {
    /// Returns `xdg_toplevel` of the window or [`None`] if the window is X11 window.
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>>;
}

impl WindowExtWayland for Window {
    #[inline]
    fn xdg_toplevel(&self) -> Option<NonNull<c_void>> {
        #[allow(clippy::single_match)]
        match &self.window {
            #[cfg(x11_platform)]
            crate::platform_impl::Window::X(_) => None,
            #[cfg(wayland_platform)]
            crate::platform_impl::Window::Wayland(window) => window.xdg_toplevel(),
        }
    }
}

/// Additional methods on [`WindowAttributes`] that are specific to Wayland.
pub trait WindowAttributesExtWayland {
    /// Build window with the given name.
    ///
    /// The `general` name sets an application ID, which should match the `.desktop`
    /// file distributed with your program. The `instance` is a `no-op`.
    ///
    /// For details about application ID conventions, see the
    /// [Desktop Entry Spec](https://specifications.freedesktop.org/desktop-entry-spec/desktop-entry-spec-latest.html#desktop-file-id)
    fn with_name(self, general: impl Into<String>, instance: impl Into<String>) -> Self;
}

impl WindowAttributesExtWayland for WindowAttributes {
    #[inline]
    fn with_name(mut self, general: impl Into<String>, instance: impl Into<String>) -> Self {
        self.platform_specific.name =
            Some(crate::platform_impl::ApplicationName::new(general.into(), instance.into()));
        self
    }
}

/// Additional methods on `MonitorHandle` that are specific to Wayland.
pub trait MonitorHandleExtWayland {
    /// Returns the inner identifier of the monitor.
    fn native_id(&self) -> u32;
}

impl MonitorHandleExtWayland for MonitorHandle {
    #[inline]
    fn native_id(&self) -> u32 {
        self.inner.native_identifier()
    }
}

/// Minimal Wayland drag-and-drop source/destination API.
pub mod dnd {
    use std::fmt;
    use std::sync::Arc;

    use super::Window;

    /// Drag-and-drop event delivered to the window's registered handler.
    ///
    /// Destination windows receive `Enter` / `Motion` / `Leave` / `Drop`;
    /// source windows receive `Cancelled` / `Finished`.
    #[derive(Debug, Clone)]
    pub enum DndEvent {
        Enter { x: f64, y: f64 },
        Motion { x: f64, y: f64 },
        Leave,
        Drop { x: f64, y: f64, data: Vec<u8>, source_drag_id: u64 },
        /// Transfer/write/read failed for the given source drag (or destination
        /// when `drag_id` is `None`). No tab migration or tear-off is performed.
        Failed { drag_id: Option<u64> },
        Cancelled { drag_id: u64 },
        Finished { drag_id: u64 },
    }

    /// Callback registered per window.
    pub type DndHandler = Arc<dyn Fn(DndEvent) + Send + Sync>;

    /// Error starting a DnD operation.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StartDragError {
        /// Backend is not Wayland or DnD is unavailable.
        Unsupported,
        /// No active left pointer button serial is available.
        NoPointerButton,
        PayloadTooLarge,
        Wayland,
    }

    impl fmt::Display for StartDragError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Unsupported => write!(f, "Wayland drag-and-drop is unavailable"),
                Self::NoPointerButton => write!(f, "no active pointer button serial"),
                Self::PayloadTooLarge => write!(f, "drag payload is too large"),
                Self::Wayland => write!(f, "Wayland connection flush failed"),
            }
        }
    }

    impl std::error::Error for StartDragError {}

    /// Additional Wayland DnD methods on [`Window`].
    pub trait WindowExtWaylandDragAndDrop {
        /// Register or clear the destination handler and the accepted MIME prefix.
        fn set_dnd_handler(&self, mime_prefix: &str, handler: Option<DndHandler>);
        /// Enable/disable receiving drag offers on this window.
        fn set_dnd_enabled(&self, enabled: bool);
        /// Start a native Wayland drag from this window using its latest left-button
        /// serial; returns the unique drag id carried by source events.
        fn start_tab_drag(
            &self,
            mime_type: &str,
            payload: &[u8],
        ) -> Result<u64, StartDragError>;
    }

    impl WindowExtWaylandDragAndDrop for Window {
        fn set_dnd_handler(&self, mime_type: &str, handler: Option<DndHandler>) {
            #[cfg(wayland_platform)]
            if let crate::platform_impl::Window::Wayland(window) = &self.window {
                window.set_dnd_handler(mime_type, handler);
                return;
            }
            let _ = (mime_type, handler);
        }

        fn set_dnd_enabled(&self, enabled: bool) {
            #[cfg(wayland_platform)]
            if let crate::platform_impl::Window::Wayland(window) = &self.window {
                window.set_dnd_enabled(enabled);
                return;
            }
            let _ = enabled;
        }

        fn start_tab_drag(
            &self,
            mime_type: &str,
            payload: &[u8],
        ) -> Result<u64, StartDragError> {
            #[cfg(wayland_platform)]
            if let crate::platform_impl::Window::Wayland(window) = &self.window {
                return window.start_tab_drag(mime_type, payload);
            }
            let _ = (mime_type, payload);
            Err(StartDragError::Unsupported)
        }
    }
}


/// Minimal native Wayland CLIPBOARD / PRIMARY selection text API.
///
/// This uses the standard `wl_data_device` selection protocol (and
/// `wp_primary_selection_unstable_v1` when the compositor advertises it), so
/// it works on compositors without `ext-/wlr-data-control` (e.g. GNOME/Mutter).
/// Only UTF-8 text is supported; callers should keep image handling on their
/// existing X11/XWayland backend.
pub mod clipboard {
    use std::fmt;

    use super::Window;

    /// Text MIME types offered by xtervo, in preference order when reading.
    pub const TEXT_MIME_TYPES: [&str; 3] = [
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "text/plain",
    ];

    /// Which selection to operate on.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ClipboardKind {
        /// Ordinary Ctrl+C/Ctrl+V clipboard (`wl_data_device` selection).
        Clipboard,
        /// PRIMARY selection (`wp_primary_selection_unstable_v1`).
        Primary,
    }

    /// Error from a native Wayland clipboard operation.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ClipboardError {
        /// Backend is not Wayland, the protocol global is unavailable, or the
        /// window is gone.
        Unsupported,
        /// No recent keyboard/pointer input serial is available; Wayland
        /// requires one for `set_selection`.
        NoSerial,
        /// Payload exceeds the bounded clipboard transfer limit.
        PayloadTooLarge,
        /// The selection owner did not finish writing within the read deadline.
        Timeout,
        /// The selection payload was not valid UTF-8 or was malformed.
        InvalidData,
        /// Reading from the selection pipe failed.
        ReadFailed,
        /// Flushing the Wayland connection failed.
        Wayland,
    }

    impl fmt::Display for ClipboardError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Unsupported => write!(f, "Wayland clipboard is unavailable"),
                Self::NoSerial => write!(f, "no recent Wayland input serial"),
                Self::PayloadTooLarge => write!(f, "clipboard payload is too large"),
                Self::Timeout => write!(f, "clipboard transfer timed out"),
                Self::InvalidData => write!(f, "clipboard payload is not valid UTF-8 text"),
                Self::ReadFailed => write!(f, "clipboard read failed"),
                Self::Wayland => write!(f, "Wayland connection flush failed"),
            }
        }
    }

    impl std::error::Error for ClipboardError {}

    /// Pick the preferred advertised text MIME type from `offered`.
    ///
    /// Exact matches against [`TEXT_MIME_TYPES`] win in the declared order;
    /// an ASCII case-insensitive fallback handles clients that advertise e.g.
    /// `text/plain;charset=UTF-8`, while returning the original advertised
    /// string (which is what must be sent in `wl_data_offer.receive`).
    pub fn preferred_text_mime(offered: &[String]) -> Option<&str> {
        for want in TEXT_MIME_TYPES {
            if let Some(mime) = offered.iter().find(|mime| mime.as_str() == want) {
                return Some(mime.as_str());
            }
        }
        for want in TEXT_MIME_TYPES {
            if let Some(mime) =
                offered.iter().find(|mime| mime.eq_ignore_ascii_case(want))
            {
                return Some(mime.as_str());
            }
        }
        None
    }

    /// Additional native Wayland clipboard methods on [`Window`].
    pub trait WindowExtWaylandClipboard {
        /// Offer `text` as the selected clipboard/primary source. The source is
        /// kept alive until replaced or cancelled by the compositor.
        fn set_text(&self, kind: ClipboardKind, text: &str) -> Result<(), ClipboardError>;
        /// Read the current selection as UTF-8 text.
        ///
        /// `Ok(None)` means there is no selection or it offers no text MIME.
        /// Reads are bounded in both payload size and wall-clock time.
        fn get_text(&self, kind: ClipboardKind) -> Result<Option<String>, ClipboardError>;
        /// Clear the selection (also requires a recent input serial).
        fn clear(&self, kind: ClipboardKind) -> Result<(), ClipboardError>;
    }

    impl WindowExtWaylandClipboard for Window {
        fn set_text(&self, kind: ClipboardKind, text: &str) -> Result<(), ClipboardError> {
            #[cfg(wayland_platform)]
            if let crate::platform_impl::Window::Wayland(window) = &self.window {
                return window.set_clipboard_text(kind, text);
            }
            let _ = (kind, text);
            Err(ClipboardError::Unsupported)
        }

        fn get_text(&self, kind: ClipboardKind) -> Result<Option<String>, ClipboardError> {
            #[cfg(wayland_platform)]
            if let crate::platform_impl::Window::Wayland(window) = &self.window {
                return window.get_clipboard_text(kind);
            }
            let _ = kind;
            Err(ClipboardError::Unsupported)
        }

        fn clear(&self, kind: ClipboardKind) -> Result<(), ClipboardError> {
            #[cfg(wayland_platform)]
            if let crate::platform_impl::Window::Wayland(window) = &self.window {
                return window.clear_clipboard(kind);
            }
            let _ = kind;
            Err(ClipboardError::Unsupported)
        }
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::clipboard::{preferred_text_mime, TEXT_MIME_TYPES};

    #[test]
    fn preferred_text_mime_follows_priority() {
        let all = vec![
            "text/plain".to_string(),
            "UTF8_STRING".to_string(),
            "text/plain;charset=utf-8".to_string(),
        ];
        assert_eq!(preferred_text_mime(&all), Some("text/plain;charset=utf-8"));
        assert_eq!(TEXT_MIME_TYPES[0], "text/plain;charset=utf-8");
        let two = vec!["text/plain".to_string(), "UTF8_STRING".to_string()];
        assert_eq!(preferred_text_mime(&two), Some("UTF8_STRING"));
        let one = vec!["text/plain".to_string()];
        assert_eq!(preferred_text_mime(&one), Some("text/plain"));
    }

    #[test]
    fn preferred_text_mime_accepts_case_variant_and_rejects_other_types() {
        let variant = vec!["text/plain;charset=UTF-8".to_string()];
        assert_eq!(
            preferred_text_mime(&variant),
            Some("text/plain;charset=UTF-8")
        );
        let non_text = vec![
            "text/html".to_string(),
            "image/png".to_string(),
            "text/plain;charset=utf-16".to_string(),
            "application/x-xtervo-tab-drag-v1".to_string(),
        ];
        assert_eq!(preferred_text_mime(&non_text), None);
        assert_eq!(preferred_text_mime(&[]), None);
    }
}
