//! Presentation only: read the current window's modifier state, never change key bindings.
use gpui_kit::{Modifiers, Window};

#[derive(Clone, Copy)]
pub(crate) struct ShortcutHints(Modifiers);

impl ShortcutHints {
    pub(crate) fn for_window(window: &Window) -> Self {
        Self(if window.is_window_active() {
            window.modifiers()
        } else {
            Modifiers::default()
        })
    }

    pub(crate) fn primary(self) -> bool {
        if cfg!(target_os = "macos") {
            self.0.platform
        } else {
            self.0.control
        }
    }

    pub(crate) fn alt(self) -> bool {
        self.0.alt
    }

    pub(crate) fn shift(self) -> bool {
        self.0.shift
    }

    pub(crate) fn any(self) -> bool {
        self.0.platform || self.0.control || self.alt() || self.shift()
    }

    pub(crate) fn primary_label(key: &str) -> String {
        if cfg!(target_os = "macos") {
            format!("⌘{key}")
        } else {
            format!("Ctrl+{key}")
        }
    }
}
