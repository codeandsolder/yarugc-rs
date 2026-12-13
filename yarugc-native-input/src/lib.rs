// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared native pointer, keyboard, focus and IME translation.
//!
//! The application retains window, shortcut, clipboard and event-loop
//! ownership. No renderer or GPU device is required by this adapter.

use ui_events_winit::{WindowEventReducer, WindowEventTranslation};
use winit::event::{Ime as WinitIme, WindowEvent};
use yarugc_ui_core::core::{Ime, PointerEvent, TextEvent, keyboard::KeyboardEvent};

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
                Some(NativeEvent::Text(TextEvent::WindowFocusChange(*focused)))
            }
            WindowEvent::Ime(ime) => Some(NativeEvent::Text(TextEvent::Ime(match ime {
                WinitIme::Enabled => Ime::Enabled,
                WinitIme::Disabled => Ime::Disabled,
                WinitIme::Preedit(text, cursor) => Ime::Preedit(text.clone(), *cursor),
                WinitIme::Commit(text) => Ime::Commit(text.clone()),
            }))),
            _ => translated.map(|translated| match translated {
                WindowEventTranslation::Pointer(pointer) => NativeEvent::Pointer(pointer),
                WindowEventTranslation::Keyboard(key) => NativeEvent::Keyboard {
                    event: key,
                    committed: match event {
                        WindowEvent::KeyboardInput { event, .. } => event.text.as_deref(),
                        _ => None,
                    },
                },
            }),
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
