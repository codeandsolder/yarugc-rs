// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Clipboard access bound to the window system selected by Winit.

use std::io;

use winit::event_loop::OwnedDisplayHandle;

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "windows",
    target_os = "macos",
))]
use copypasta::{ClipboardContext, ClipboardProvider};

enum Backend {
    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    Wayland(smithay_clipboard::Clipboard),
    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "windows",
        target_os = "macos",
    ))]
    System(Box<ClipboardContext>),
    Unavailable(String),
}

impl Backend {
    fn new(display: &OwnedDisplayHandle) -> Self {
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
        ))]
        if let Some(connection) = display.wayland_connection() {
            return match smithay_clipboard::Clipboard::from_connection(connection) {
                Ok(clipboard) => Self::Wayland(clipboard),
                Err(err) => Self::unavailable(err.to_string()),
            };
        }
        let _ = display;
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
            target_os = "windows",
            target_os = "macos",
        ))]
        {
            match ClipboardContext::new() {
                Ok(clipboard) => Self::System(Box::new(clipboard)),
                Err(err) => Self::unavailable(err.to_string()),
            }
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
            target_os = "windows",
            target_os = "macos",
        )))]
        Self::unavailable("clipboard unsupported on this platform".into())
    }

    fn unavailable(reason: String) -> Self {
        tracing::warn!(%reason, "Clipboard unavailable");
        Self::Unavailable(reason)
    }

    fn get_contents(&mut self) -> io::Result<String> {
        match self {
            #[cfg(any(
                target_os = "linux",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            Self::Wayland(clipboard) => clipboard.load(),
            #[cfg(any(
                target_os = "linux",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly",
                target_os = "windows",
                target_os = "macos"
            ))]
            Self::System(clipboard) => clipboard.get_contents().map_err(io::Error::other),
            Self::Unavailable(reason) => Err(io::Error::other(reason.clone())),
        }
    }

    fn set_contents(&mut self, text: String) -> io::Result<()> {
        match self {
            #[cfg(any(
                target_os = "linux",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            Self::Wayland(clipboard) => clipboard.store(text),
            #[cfg(any(
                target_os = "linux",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly",
                target_os = "windows",
                target_os = "macos"
            ))]
            Self::System(clipboard) => clipboard.set_contents(text).map_err(io::Error::other),
            Self::Unavailable(reason) => {
                drop(text);
                Err(io::Error::other(reason.clone()))
            }
        }
    }
}

/// Native clipboard attached to the event loop's selected display.
pub struct NativeClipboard(Backend);

impl std::fmt::Debug for NativeClipboard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeClipboard")
            .finish_non_exhaustive()
    }
}

impl NativeClipboard {
    /// Connect to the clipboard of the actual native display.
    #[must_use = "Retain the clipboard for native text input."]
    pub fn new(display: &OwnedDisplayHandle) -> Self {
        Self(Backend::new(display))
    }

    /// Read the current clipboard text.
    ///
    /// # Errors
    /// The selected display's clipboard is unavailable or rejects the read.
    pub fn get_contents(&mut self) -> io::Result<String> {
        self.0.get_contents()
    }

    /// Store text in the display's clipboard.
    ///
    /// # Errors
    /// The selected display's clipboard is unavailable or rejects the write.
    pub fn set_contents(&mut self, text: String) -> io::Result<()> {
        self.0.set_contents(text)
    }

    /// Convert a logical keyboard event to retained text input, resolving
    /// the platform paste shortcut only when the host routes it to an editor.
    ///
    /// # Errors
    /// Clipboard access failed for a paste request.
    pub fn keyboard(
        &mut self,
        event: yarugc_ui_core::core::keyboard::KeyboardEvent,
    ) -> io::Result<yarugc_ui_core::core::TextEvent> {
        use yarugc_ui_core::core::{
            TextEvent,
            keyboard::{Key, KeyState},
        };
        let action_mod = if cfg!(target_os = "macos") {
            event.modifiers.meta()
        } else {
            event.modifiers.ctrl()
        };
        if let Key::Character(c) = &event.key
            && c.as_str().eq_ignore_ascii_case("v")
            && action_mod
            && event.state == KeyState::Down
            && !event.is_composing
        {
            return self.get_contents().map(TextEvent::ClipboardPaste);
        }
        Ok(TextEvent::Keyboard(event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_clipboard_reports_both_operations() {
        let mut clipboard = NativeClipboard(Backend::Unavailable("display unavailable".into()));
        assert_eq!(
            clipboard.get_contents().unwrap_err().to_string(),
            "display unavailable"
        );
        assert_eq!(
            clipboard
                .set_contents("text".into())
                .unwrap_err()
                .to_string(),
            "display unavailable"
        );
    }
}
