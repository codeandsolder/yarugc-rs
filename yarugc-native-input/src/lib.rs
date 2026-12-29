// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared native pointer, keyboard, focus and IME translation.
//!
//! The application retains window, shortcut, clipboard and event-loop
//! ownership. No renderer or GPU device is required by this adapter.

use ui_events_winit::{WindowEventReducer, WindowEventTranslation};
use winit::event::{Ime as WinitIme, WindowEvent};
use yarugc_ui_core::core::{Ime, PointerEvent, TextEvent, keyboard::KeyboardEvent};

mod clipboard;
pub use clipboard::NativeClipboard;

/// Platform text services requested by a retained root.
#[derive(Debug)]
pub enum NativeTextCommand {
    /// Enable or disable native IME.
    ImeAllowed(bool),
    /// Update the IME candidate area in window logical coordinates.
    ImeArea(
        winit::dpi::LogicalPosition<f64>,
        winit::dpi::LogicalSize<f64>,
    ),
    /// Store text in the native clipboard.
    ClipboardStore(String),
}

impl TryFrom<yarugc_ui_core::app::RenderRootSignal> for NativeTextCommand {
    type Error = yarugc_ui_core::app::RenderRootSignal;

    fn try_from(signal: Self::Error) -> Result<Self, Self::Error> {
        use yarugc_ui_core::app::RenderRootSignal;
        match signal {
            RenderRootSignal::StartIme => Ok(Self::ImeAllowed(true)),
            RenderRootSignal::EndIme => Ok(Self::ImeAllowed(false)),
            RenderRootSignal::ImeMoved(position, size) => Ok(Self::ImeArea(position, size)),
            RenderRootSignal::ClipboardStore(text) => Ok(Self::ClipboardStore(text)),
            other => Err(other),
        }
    }
}

impl NativeTextCommand {
    /// Perform the platform operation for the owning native window.
    ///
    /// # Errors
    /// The clipboard rejected a store request.
    pub fn apply(
        self,
        window: &winit::window::Window,
        clipboard: &mut NativeClipboard,
    ) -> std::io::Result<()> {
        match self {
            Self::ImeAllowed(allowed) => window.set_ime_allowed(allowed),
            Self::ImeArea(position, size) => window.set_ime_cursor_area(position, size),
            Self::ClipboardStore(text) => return clipboard.set_contents(text),
        }
        Ok(())
    }
}

/// A translated native input event.
#[derive(Debug)]
pub enum NativeEvent<'a> {
    /// Original pointer identity, geometry and button state.
    Pointer(PointerEvent),
    /// Logical key event and optional platform-committed text.
    Keyboard {
        /// Shared logical key, modifiers, repetition and composition state.
        event: KeyboardEvent,
        /// Committed text supplied by Winit, not synthesized from the key.
        committed: Option<&'a str>,
    },
    /// Focus or IME transition, using the retained text contract.
    Text(TextEvent),
}

/// Stateful native window input translation, one instance per window.
#[derive(Debug, Default)]
pub struct NativeInput {
    reducer: WindowEventReducer,
    composing: bool,
    unfocused: bool,
}

impl NativeInput {
    /// Translate an original window event. Synthetic key edges do not
    /// trigger user commands; focus loss retires the reducer's contacts.
    #[must_use = "Dispatch the translated input event."]
    pub fn reduce<'a>(&mut self, scale: f64, event: &'a WindowEvent) -> Option<NativeEvent<'a>> {
        if matches!(
            event,
            WindowEvent::KeyboardInput {
                is_synthetic: true,
                ..
            }
        ) {
            return None;
        }
        let translated = self.reducer.reduce(scale, event);
        match event {
            WindowEvent::Focused(focused) => {
                self.unfocused = !focused;
                if !focused {
                    self.composing = false;
                }
                Some(NativeEvent::Text(TextEvent::WindowFocusChange(*focused)))
            }
            WindowEvent::Ime(ime) => {
                // Blur already retires the logical text owner. A delayed
                // platform notification must not revive its composition or
                // deliver a commit into another editor.
                if self.unfocused {
                    return None;
                }
                self.composing = matches!(ime, WinitIme::Preedit(text, _) if !text.is_empty());
                Some(NativeEvent::Text(TextEvent::Ime(match ime {
                    WinitIme::Enabled => Ime::Enabled,
                    WinitIme::Disabled => Ime::Disabled,
                    WinitIme::Preedit(text, cursor) => Ime::Preedit(text.clone(), *cursor),
                    WinitIme::Commit(text) => Ime::Commit(text.clone()),
                })))
            }
            _ => translated.map(|translated| match translated {
                WindowEventTranslation::Pointer(pointer) => NativeEvent::Pointer(pointer),
                WindowEventTranslation::Keyboard(key) => self.keyboard(
                    key,
                    match event {
                        WindowEvent::KeyboardInput { event, .. } => event.text.as_deref(),
                        _ => None,
                    },
                ),
            }),
        }
    }

    // Winit's converter has no IME lifetime information. A nonempty
    // preedit owns key commands until it is cleared, committed or retired.
    const fn keyboard<'a>(
        &self,
        mut event: KeyboardEvent,
        committed: Option<&'a str>,
    ) -> NativeEvent<'a> {
        event.is_composing |= self.composing;
        NativeEvent::Keyboard {
            committed: if event.is_composing { None } else { committed },
            event,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::{
        dpi::PhysicalPosition,
        event::{DeviceId, ElementState, MouseButton},
    };

    #[test]
    fn focus_loss_retires_mouse_state_before_next_motion() {
        let mut input = NativeInput::default();
        let device_id = DeviceId::dummy();
        let press = WindowEvent::MouseInput {
            device_id,
            state: ElementState::Pressed,
            button: MouseButton::Left,
        };
        assert!(
            matches!(input.reduce(2., &press), Some(NativeEvent::Pointer(PointerEvent::Down(edge))) if !edge.state.buttons.is_empty()),
            "primary press holds the contact"
        );
        assert!(
            matches!(
                input.reduce(2., &WindowEvent::Focused(false)),
                Some(NativeEvent::Text(TextEvent::WindowFocusChange(false)))
            ),
            "focus loss reaches retained root"
        );
        let motion = WindowEvent::CursorMoved {
            device_id,
            position: PhysicalPosition::new(40., 50.),
        };
        assert!(
            matches!(input.reduce(2., &motion), Some(NativeEvent::Pointer(PointerEvent::Move(update))) if update.current.buttons.is_empty() && update.current.pressure == 0.),
            "motion after focus loss cannot retain the old held button"
        );
    }

    #[test]
    fn preedit_owns_keys_until_commit_clear_disable_or_blur() {
        use yarugc_ui_core::core::keyboard::{Code, Key, KeyState};
        let key = KeyboardEvent::key_down(Key::Character("x".into()), Code::KeyX);
        let mut input = NativeInput::default();
        for end in [
            WindowEvent::Ime(WinitIme::Preedit(String::new(), None)),
            WindowEvent::Ime(WinitIme::Commit("確定".into())),
            WindowEvent::Ime(WinitIme::Disabled),
            WindowEvent::Focused(false),
        ] {
            let _ = input.reduce(1., &WindowEvent::Ime(WinitIme::Enabled));
            assert!(
                matches!(input.keyboard(key.clone(), Some("x")), NativeEvent::Keyboard { event, committed: Some("x") } if !event.is_composing),
                "enabled IME without preedit does not own ordinary keys"
            );
            let _ = input.reduce(
                1.,
                &WindowEvent::Ime(WinitIme::Preedit("仮".into(), Some((0, 3)))),
            );
            for state in [KeyState::Down, KeyState::Up] {
                let key = KeyboardEvent {
                    state,
                    ..key.clone()
                };
                assert!(
                    matches!(input.keyboard(key, Some("x")), NativeEvent::Keyboard { event, committed: None } if event.is_composing),
                    "both edges are marked composing and cannot insert keyboard text"
                );
            }
            let _ = input.reduce(1., &end);
            assert!(
                matches!(input.keyboard(key.clone(), Some("x")), NativeEvent::Keyboard { event, committed: Some("x") } if !event.is_composing),
                "retiring preedit restores ordinary input"
            );
        }
    }

    #[test]
    fn retired_window_ignores_late_ime_events() {
        use yarugc_ui_core::core::keyboard::{Code, Key};
        let key = KeyboardEvent::key_down(Key::Character("x".into()), Code::KeyX);
        let mut input = NativeInput::default();
        let _ = input.reduce(1., &WindowEvent::Focused(true));
        let _ = input.reduce(1., &WindowEvent::Ime(WinitIme::Preedit("仮".into(), None)));
        let _ = input.reduce(1., &WindowEvent::Focused(false));
        for ime in [
            WinitIme::Enabled,
            WinitIme::Preedit("遅".into(), None),
            WinitIme::Commit("遅".into()),
            WinitIme::Disabled,
        ] {
            assert!(
                input.reduce(1., &WindowEvent::Ime(ime)).is_none(),
                "retired window cannot receive stale text"
            );
        }
        let _ = input.reduce(1., &WindowEvent::Focused(true));
        assert!(
            matches!(input.keyboard(key.clone(), Some("x")), NativeEvent::Keyboard { event, committed: Some("x") } if !event.is_composing),
            "new focus does not inherit retired preedit"
        );
        let _ = input.reduce(1., &WindowEvent::Ime(WinitIme::Preedit("新".into(), None)));
        assert!(
            matches!(input.keyboard(key, Some("x")), NativeEvent::Keyboard { event, committed: None } if event.is_composing),
            "fresh composition still works"
        );
    }

    #[test]
    fn ime_preserves_utf8_cursor_and_committed_text() {
        let mut input = NativeInput::default();
        for (raw, expected) in [
            (WinitIme::Enabled, Ime::Enabled),
            (
                WinitIme::Preedit("é猫".into(), Some((2, 5))),
                Ime::Preedit("é猫".into(), Some((2, 5))),
            ),
            (
                WinitIme::Preedit(String::new(), None),
                Ime::Preedit(String::new(), None),
            ),
            (WinitIme::Commit("猫".into()), Ime::Commit("猫".into())),
            (WinitIme::Disabled, Ime::Disabled),
        ] {
            assert!(
                matches!(input.reduce(1., &WindowEvent::Ime(raw)), Some(NativeEvent::Text(TextEvent::Ime(actual))) if actual == expected),
                "IME transition must preserve committed text and byte cursor"
            );
        }
    }
}
