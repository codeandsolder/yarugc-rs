// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Host-owned settings with retained native widgets.
//!
//! The host supplies supported rendering modes and action definitions. Changes
//! are staged until the host applies them; a failed apply leaves the draft intact.

mod overlay;
mod view;
mod window;

pub use overlay::SettingsOverlay;
pub use view::{SettingsTheme, settings_view};
pub use window::SettingsWindow;
pub use yarugc_ui_core::core::keyboard::{Code, Modifiers};
use yarugc_ui_core::core::keyboard::{KeyState, KeyboardEvent};
use yarugc_ui_core::core::{Handled, TextEvent};

pub use crate::graphics::{GraphicsCapabilities, GraphicsSettings, Reconstruction};

/// Physical keyboard shortcut, independent of keyboard layout and lock state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Shortcut {
    code: Code,
    modifiers: Modifiers,
}

impl Shortcut {
    /// Construct a shortcut, excluding lock state and unidentified keys.
    #[must_use = "Use the normalized shortcut."]
    pub fn new(code: Code, modifiers: Modifiers) -> Option<Self> {
        if code == Code::Unidentified {
            return None;
        }
        let mask = Modifiers::SHIFT
            | Modifiers::CONTROL
            | Modifiers::ALT
            | Modifiers::META
            | Modifiers::ALT_GRAPH;
        Some(Self {
            code,
            modifiers: (modifiers & mask) - modifier_for(code),
        })
    }

    /// Physical key.
    #[must_use = "Use the shortcut physical key."]
    pub const fn code(self) -> Code {
        self.code
    }

    /// Required modifiers.
    #[must_use = "Use the shortcut modifier mask."]
    pub const fn modifiers(self) -> Modifiers {
        self.modifiers
    }

    /// Match a host keyboard event.
    #[must_use = "Dispatch only matching input."]
    pub fn matches(self, event: &KeyboardEvent) -> bool {
        Self::new(event.code, event.modifiers) == Some(self)
    }
}

impl std::fmt::Display for Shortcut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (flag, name) in [
            (Modifiers::CONTROL, "Ctrl"),
            (Modifiers::ALT, "Alt"),
            (Modifiers::SHIFT, "Shift"),
            (Modifiers::META, "Meta"),
            (Modifiers::ALT_GRAPH, "AltGr"),
        ] {
            if self.modifiers.contains(flag) {
                write!(f, "{name} + ")?;
            }
        }
        std::fmt::Display::fmt(&self.code, f)
    }
}

fn modifier_for(code: Code) -> Modifiers {
    match code {
        Code::ShiftLeft | Code::ShiftRight => Modifiers::SHIFT,
        Code::ControlLeft | Code::ControlRight => Modifiers::CONTROL,
        Code::AltLeft | Code::AltRight => Modifiers::ALT | Modifiers::ALT_GRAPH,
        Code::MetaLeft | Code::MetaRight => Modifiers::META,
        _ => Modifiers::empty(),
    }
}

/// Host-defined action and its default binding.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Binding {
    /// Stable host action identifier.
    pub id: String,
    /// Human-readable name.
    pub label: String,
    /// Current shortcut; none means unbound.
    pub shortcut: Option<Shortcut>,
}

/// One atomic settings snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    /// Graphics configuration.
    pub graphics: GraphicsSettings,
    /// Host-defined actions.
    pub bindings: Vec<Binding>,
}

impl Settings {
    /// Resolve a physical keyboard event to a stable host action identifier.
    ///
    /// The host owns repeat/held-key policy and should remember which actions it
    /// pressed so releasing a modifier first cannot leave an action stuck.
    #[must_use = "Dispatch the matched host action."]
    pub fn action_for(&self, event: &KeyboardEvent) -> Option<&str> {
        if event.is_composing {
            return None;
        }
        self.bindings
            .iter()
            .find(|binding| binding.shortcut.is_some_and(|key| key.matches(event)))
            .map(|binding| binding.id.as_str())
    }

    /// Reconcile persisted bindings with the current application's action registry.
    /// Removed actions are discarded and newly introduced actions retain their defaults.
    #[must_use = "Use the reconciled snapshot, not the persisted schema."]
    pub fn restore(defaults: &Self, saved: &Self, capabilities: &GraphicsCapabilities) -> Self {
        let mut result = defaults.clone();
        if capabilities.supports(saved.graphics) {
            result.graphics = saved.graphics;
        }
        // Preserve the user's explicit bindings before assigning newly added
        // default actions. A default collision must not erase unrelated edits.
        let mut occupied = Vec::new();
        for binding in &mut result.bindings {
            if let Some(previous) = saved.bindings.iter().find(|old| old.id == binding.id) {
                binding.shortcut = unique_shortcut(previous.shortcut, &mut occupied);
            }
        }
        for binding in &mut result.bindings {
            if !saved.bindings.iter().any(|old| old.id == binding.id) {
                binding.shortcut = unique_shortcut(binding.shortcut, &mut occupied);
            }
        }
        result
    }

    /// Check that action IDs and assigned shortcuts are unique.
    #[must_use = "Reject conflicting action IDs and shortcuts."]
    pub fn bindings_valid(&self) -> bool {
        self.bindings.iter().enumerate().all(|(i, binding)| {
            !binding.id.is_empty()
                && !self.bindings[..i].iter().any(|other| {
                    other.id == binding.id
                        || (binding.shortcut.is_some() && other.shortcut == binding.shortcut)
                })
        })
    }
}

fn unique_shortcut(shortcut: Option<Shortcut>, occupied: &mut Vec<Shortcut>) -> Option<Shortcut> {
    let shortcut = shortcut.and_then(|key| Shortcut::new(key.code(), key.modifiers()))?;
    if occupied.contains(&shortcut) {
        return None;
    }
    occupied.push(shortcut);
    Some(shortcut)
}

/// Settings navigation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsPage {
    /// Graphics and display.
    #[default]
    Graphics,
    /// Keyboard shortcuts.
    KeyBindings,
}

/// Retained settings editor state.
#[derive(Debug)]
pub struct SettingsEditor {
    defaults: Settings,
    applied: Settings,
    draft: Settings,
    capabilities: GraphicsCapabilities,
    page: SettingsPage,
    capture: Option<usize>,
    captured_release: Option<Code>,
    pending_modifier: Option<Shortcut>,
    apply_requested: Option<Settings>,
    close_requested: bool,
    error: Option<String>,
}

impl SettingsEditor {
    /// Construct an editor from host defaults and the actual running configuration.
    #[must_use = "Retain the settings editor."]
    pub fn new(defaults: Settings, applied: Settings, capabilities: GraphicsCapabilities) -> Self {
        Self {
            defaults,
            draft: applied.clone(),
            applied,
            capabilities,
            page: SettingsPage::Graphics,
            capture: None,
            captured_release: None,
            pending_modifier: None,
            apply_requested: None,
            close_requested: false,
            error: None,
        }
    }

    /// Request closing the modal without discarding staged edits.
    pub const fn request_close(&mut self) {
        self.cancel_capture();
        self.close_requested = true;
    }

    /// Consume the user's close request.
    pub fn take_close_request(&mut self) -> bool {
        std::mem::take(&mut self.close_requested)
    }

    /// Whether a keyboard shortcut is being captured.
    #[must_use = "Route keyboard events according to capture state."]
    pub const fn capturing(&self) -> bool {
        self.capture.is_some()
    }

    /// Current draft, including unapplied edits.
    #[must_use = "Read the staged configuration."]
    pub const fn draft(&self) -> &Settings {
        &self.draft
    }

    /// Last successfully applied configuration.
    #[must_use = "Use the last accepted configuration."]
    pub const fn applied(&self) -> &Settings {
        &self.applied
    }

    /// Whether there are pending edits.
    #[must_use = "Indicate whether there are unapplied edits."]
    pub fn dirty(&self) -> bool {
        self.draft != self.applied
    }

    /// Whether the current draft can be submitted to the host.
    #[must_use = "Submit only a valid draft."]
    pub fn can_apply(&self) -> bool {
        self.dirty()
            && self.capabilities.supports(self.draft.graphics)
            && self.draft.bindings_valid()
    }

    /// Request application of the exact staged snapshot.
    pub fn request_apply(&mut self) {
        if self.can_apply() {
            self.apply_requested = Some(self.draft.clone());
        }
    }

    /// Retrieve the requested snapshot. Apply it atomically at a host frame boundary.
    pub const fn take_apply_request(&mut self) -> Option<Settings> {
        self.apply_requested.take()
    }

    /// Acknowledge the exact snapshot accepted by the host.
    pub fn applied_successfully(&mut self, settings: Settings) {
        self.applied = settings;
        self.error = None;
    }

    /// Keep edits and expose a host application error.
    pub fn apply_failed(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }

    /// Discard pending edits.
    pub fn revert(&mut self) {
        self.draft = self.applied.clone();
        self.cancel_capture();
        self.apply_requested = None;
        self.error = None;
    }

    /// Restore the selected page to defaults.
    pub fn reset_page(&mut self) {
        match self.page {
            SettingsPage::Graphics => self.draft.graphics = self.defaults.graphics,
            SettingsPage::KeyBindings => self.draft.bindings.clone_from(&self.defaults.bindings),
        }
        self.cancel_capture();
        self.error = None;
    }

    /// Select a page and cancel any active shortcut capture.
    pub const fn set_page(&mut self, page: SettingsPage) {
        self.page = page;
        self.cancel_capture();
    }

    /// Begin capturing a physical shortcut for a registered action.
    pub fn begin_capture(&mut self, index: usize) {
        self.cancel_capture();
        self.capture = (index < self.draft.bindings.len()).then_some(index);
        self.error = None;
    }

    /// Cancel capture without changing the existing binding.
    pub const fn cancel_capture(&mut self) {
        self.capture = None;
        self.pending_modifier = None;
    }

    /// Clear a binding without changing the action registry.
    pub fn clear_binding(&mut self, index: usize) {
        if let Some(binding) = self.draft.bindings.get_mut(index) {
            binding.shortcut = None;
        }
        self.cancel_capture();
        self.error = None;
    }

    /// Intercept key capture before dispatching to the normal input router.
    /// Hosts should rebuild their view after a handled event, and suppress gameplay
    /// input while their settings window is modal.
    pub fn capture_text(&mut self, event: &TextEvent) -> Handled {
        if matches!(event, TextEvent::WindowFocusChange(false)) {
            self.cancel_capture();
            self.captured_release = None;
            return Handled::No;
        }
        let TextEvent::Keyboard(key) = event else {
            return Handled::No;
        };
        if self.captured_release == Some(key.code) {
            if key.state == KeyState::Up {
                self.captured_release = None;
            }
            return Handled::Yes;
        }
        let Some(index) = self.capture else {
            return Handled::No;
        };
        if key.repeat || key.is_composing {
            return Handled::Yes;
        }
        if key.state == KeyState::Up {
            if let Some(shortcut) = self
                .pending_modifier
                .take_if(|shortcut| shortcut.code == key.code)
            {
                self.assign(index, shortcut);
            }
            return Handled::Yes;
        }
        if key.code == Code::Escape {
            self.cancel_capture();
            self.captured_release = Some(key.code);
            return Handled::Yes;
        }
        let Some(shortcut) = Shortcut::new(key.code, key.modifiers) else {
            return Handled::Yes;
        };
        // Modifier-only bindings are common in games. Wait for key-up to
        // distinguish them from the start of Ctrl+K or Shift+W.
        if !modifier_for(key.code).is_empty() {
            self.pending_modifier = Some(shortcut);
            return Handled::Yes;
        }
        self.pending_modifier = None;
        self.assign(index, shortcut);
        self.captured_release = Some(key.code);
        Handled::Yes
    }

    fn assign(&mut self, index: usize, shortcut: Shortcut) {
        if let Some(other) = self
            .draft
            .bindings
            .iter()
            .enumerate()
            .find(|(i, binding)| *i != index && binding.shortcut == Some(shortcut))
        {
            self.error = Some(format!("Already assigned to {}", other.1.label));
        } else if let Some(binding) = self.draft.bindings.get_mut(index) {
            binding.shortcut = Some(shortcut);
            self.cancel_capture();
            self.error = None;
        }
    }

    /// Select a supported reconstruction mode and its default scale.
    pub fn set_reconstruction(&mut self, mode: Reconstruction) {
        let mut graphics = self.draft.graphics;
        graphics.reconstruction = mode;
        graphics.scale_percent = match mode {
            Reconstruction::TemporalUpscale => 67,
            Reconstruction::Supersample => 150,
            Reconstruction::Native | Reconstruction::TemporalAa => 100,
        };
        if matches!(
            mode,
            Reconstruction::TemporalAa | Reconstruction::TemporalUpscale
        ) {
            graphics.samples = 1;
        }
        if self.capabilities.supports(graphics) {
            self.draft.graphics = graphics;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_is_per_dimension_and_bounded() {
        let settings = GraphicsSettings {
            reconstruction: Reconstruction::Supersample,
            scale_percent: 150,
            ..GraphicsSettings::default()
        };
        assert_eq!(
            settings.scene_extent([1920, 1081], 4096),
            Some([2880, 1622])
        );
        assert_eq!(settings.scene_extent([1920, 1081], 2048), None);
        assert_eq!(settings.scene_extent([0, 1081], 4096), None);
    }

    #[test]
    fn capabilities_do_not_claim_temporal_reconstruction() {
        let mut editor = SettingsEditor::new(
            Settings::default(),
            Settings::default(),
            GraphicsCapabilities::default(),
        );
        editor.set_reconstruction(Reconstruction::TemporalUpscale);
        assert!(!editor.dirty(), "unsupported mode must not change draft");
    }

    #[test]
    fn new_default_actions_cannot_erase_existing_custom_bindings() {
        let binding = |id: &str, code| Binding {
            id: id.into(),
            label: id.into(),
            shortcut: Shortcut::new(code, Modifiers::empty()),
        };
        let defaults = Settings {
            bindings: vec![
                binding("new", Code::KeyX),
                binding("old", Code::KeyW),
                binding("other", Code::KeyS),
            ],
            ..Settings::default()
        };
        let saved = Settings {
            bindings: vec![binding("old", Code::KeyX), binding("other", Code::KeyA)],
            ..Settings::default()
        };
        let restored = Settings::restore(&defaults, &saved, &GraphicsCapabilities::default());
        assert_eq!(restored.bindings[0].shortcut, None);
        assert_eq!(restored.bindings[1].shortcut, saved.bindings[0].shortcut);
        assert_eq!(restored.bindings[2].shortcut, saved.bindings[1].shortcut);
        assert!(restored.bindings_valid());
    }

    #[test]
    fn capture_conflicts_and_releases() {
        let shortcut = Shortcut::new(Code::KeyW, Modifiers::empty());
        let state = Settings {
            bindings: vec![
                Binding {
                    id: "forward".into(),
                    label: "Forward".into(),
                    shortcut,
                },
                Binding {
                    id: "back".into(),
                    label: "Back".into(),
                    shortcut: None,
                },
            ],
            ..Settings::default()
        };
        let mut editor = SettingsEditor::new(state.clone(), state, GraphicsCapabilities::default());
        editor.capture = Some(1);
        let event = |code, state| {
            TextEvent::Keyboard(KeyboardEvent {
                code,
                state,
                ..KeyboardEvent::default()
            })
        };
        assert_eq!(
            editor.capture_text(&event(Code::KeyW, KeyState::Down)),
            Handled::Yes
        );
        assert!(editor.error.is_some(), "duplicate binding must be reported");
        editor.capture_text(&event(Code::KeyW, KeyState::Up));
        editor.capture_text(&event(Code::KeyS, KeyState::Down));
        assert_eq!(
            editor.capture_text(&event(Code::KeyS, KeyState::Up)),
            Handled::Yes
        );
        assert!(editor.dirty(), "successful capture changes draft");
        editor.request_apply();
        let pending = editor.take_apply_request().expect("apply snapshot");
        editor.applied_successfully(pending);
        assert!(!editor.dirty(), "acknowledged snapshot is clean");
    }
}
