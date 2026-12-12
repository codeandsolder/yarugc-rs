// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Platform-independent profiler interaction policy.

use anyhow::Result;
use num_traits::ToPrimitive;
use yarugc::ui::core::{
    KeyboardEvent, PointerButton, PointerButtonEvent, PointerEvent, PointerInfo, PointerState,
    PointerType, ScrollDelta,
    keyboard::{Key, KeyState, NamedKey},
    same_pointer,
};

use super::ProfilerPanel;

#[derive(Debug)]
pub(super) struct Drag {
    pointer: PointerInfo,
    last_x: u32,
    started_at: u64,
    moved: bool,
}

impl Drag {
    const fn new(pointer: PointerInfo, point: [u32; 2], started_at: u64) -> Self {
        Self {
            pointer,
            last_x: point[0],
            started_at,
            moved: false,
        }
    }

    fn advance(&mut self, point: [u32; 2]) -> i64 {
        let x = point[0];
        if !self.moved && self.last_x.abs_diff(x) < 3 {
            return 0;
        }
        let delta = i64::from(x) - i64::from(self.last_x);
        self.last_x = x;
        self.moved = true;
        delta
    }
}

fn primary(edge: &PointerButtonEvent) -> bool {
    edge.button == Some(PointerButton::Primary)
        || (edge.pointer.pointer_type == PointerType::Touch && edge.button.is_none())
}

fn pixel(state: &PointerState, extent: [u32; 2]) -> Option<[u32; 2]> {
    viewport_pixel([state.position.x, state.position.y], extent)
}

fn viewport_pixel(position: [f64; 2], extent: [u32; 2]) -> Option<[u32; 2]> {
    let coordinate = |value: f64, limit: u32| {
        if !(0.0..f64::from(limit)).contains(&value) {
            return None;
        }
        value.to_u32()
    };
    Some([
        coordinate(position[0], extent[0])?,
        coordinate(position[1], extent[1])?,
    ])
}

impl ProfilerPanel {
    /// Cancel captured interaction and hover when the platform loses focus.
    /// This does not discard the current text edit or selected trace event.
    pub fn cancel_pointer(&mut self) {
        self.drag = None;
        self.hover(None);
    }

    /// Dispatch one translated pointer event in physical panel coordinates.
    /// Hosts retain responsibility for capture, focus and redraw scheduling.
    /// Only the initiating contact can move or release an active drag.
    pub fn pointer_event(&mut self, event: &PointerEvent) {
        match event {
            PointerEvent::Down(edge) if primary(edge) && self.drag.is_none() => {
                let point = pixel(&edge.state, self.view.extent);
                self.hover(point);
                self.drag = point.map(|point| Drag::new(edge.pointer, point, edge.state.time));
            }
            PointerEvent::Move(update) if self.accepts_pointer(update.pointer) => {
                self.move_pointer(
                    update
                        .coalesced
                        .iter()
                        .chain(core::iter::once(&update.current)),
                    &update.current,
                );
            }
            PointerEvent::Up(edge)
                if primary(edge)
                    && self
                        .drag
                        .as_ref()
                        .is_some_and(|drag| same_pointer(drag.pointer, edge.pointer)) =>
            {
                self.move_pointer(core::iter::once(&edge.state), &edge.state);
                if let Some(drag) = self.drag.take()
                    && !drag.moved
                    && let Some(point) = self.cursor
                {
                    self.click(point);
                }
                if edge.pointer.pointer_type == PointerType::Touch {
                    self.hover(None);
                }
            }
            PointerEvent::Cancel(pointer)
                if pointer.pointer_id.is_none() || self.accepts_pointer(*pointer) =>
            {
                self.cancel_pointer();
            }
            PointerEvent::Leave(pointer) if self.accepts_pointer(*pointer) => self.cancel_pointer(),
            PointerEvent::Scroll(scroll) if self.accepts_pointer(scroll.pointer) => {
                self.scroll_pointer(scroll.delta, &scroll.state);
            }
            _ => {}
        }
    }

    fn accepts_pointer(&self, pointer: PointerInfo) -> bool {
        self.drag
            .as_ref()
            .is_none_or(|drag| same_pointer(drag.pointer, pointer))
    }

    fn move_pointer<'a>(
        &mut self,
        samples: impl Iterator<Item = &'a PointerState>,
        current: &PointerState,
    ) {
        // Only actual samples since the press participate in dragging. Apply
        // their total displacement once, avoiding per-sample rounding and
        // repeated inspection invalidation. An excursion still makes the
        // drag sticky, even when the pointer returns to its starting point.
        let mut delta = 0_i64;
        if let Some(drag) = &mut self.drag {
            for state in samples {
                if state.time < drag.started_at {
                    continue;
                }
                let Some(point) = pixel(state, self.view.extent) else {
                    self.drag = None;
                    break;
                };
                delta += drag.advance(point);
            }
        }
        if delta != 0 {
            self.pan(delta);
        }
        let point = pixel(current, self.view.extent);
        if point.is_none() {
            self.drag = None;
        }
        self.hover(point);
    }

    fn scroll_pointer(&mut self, delta: ScrollDelta, state: &PointerState) {
        let dy = match delta {
            ScrollDelta::LineDelta(_, y) | ScrollDelta::PageDelta(_, y) => f64::from(y),
            ScrollDelta::PixelDelta(point) => point.y,
        };
        if !dy.is_finite() || dy == 0.0 {
            return;
        }
        let x = pixel(state, self.view.extent).map_or(self.view.extent[0] / 2, |point| point[0]);
        if self.uploads_open() || state.modifiers.shift() || x < self.view.label_width {
            self.scroll_rows(if dy > 0.0 { -3 } else { 3 });
        } else {
            self.zoom(x, dy > 0.0);
        }
    }

    /// Insert committed text into the active budget or filter editor.
    pub fn text_input(&mut self, text: &str) {
        if self.editing_budget() {
            self.budget_input(text);
        } else if self.editing_filter() {
            self.filter_input(text);
        }
    }

    /// Dispatch a shared logical key event. Hosts may supply committed text
    /// accompanying the event (for example Winit's keyboard text). IME or DOM
    /// text commits without a key event use [`Self::text_input`].
    ///
    /// # Errors
    /// Capture reconfiguration or recording changes failed.
    pub fn keyboard_event(&mut self, event: &KeyboardEvent, text: Option<&str>) -> Result<()> {
        if event.state != KeyState::Down || event.is_composing {
            return Ok(());
        }
        if self.editing_budget() {
            match &event.key {
                Key::Named(NamedKey::Escape) => self.finish_budget(false),
                Key::Named(NamedKey::Enter) => self.finish_budget(true),
                Key::Named(NamedKey::Backspace) => self.budget_backspace(false),
                Key::Character(c) if event.modifiers.ctrl() && c.eq_ignore_ascii_case("a") => {
                    self.budget_backspace(true);
                }
                _ => {
                    if let Some(text) = text {
                        self.text_input(text);
                    }
                }
            }
        } else if self.editing_filter() {
            match &event.key {
                Key::Named(NamedKey::Escape) => self.finish_filter(true),
                Key::Named(NamedKey::Enter) => self.finish_filter(false),
                Key::Named(NamedKey::Backspace) => self.filter_backspace(),
                _ => {
                    if let Some(text) = text {
                        self.text_input(text);
                    }
                }
            }
        } else {
            match &event.key {
                Key::Character(c) if c == " " && !event.repeat => {
                    self.toggle_recording()?;
                }
                Key::Named(NamedKey::Home) => self.reset_view(),
                Key::Named(NamedKey::ArrowUp) => self.scroll_rows(-1),
                Key::Named(NamedKey::ArrowDown) => self.scroll_rows(1),
                Key::Named(NamedKey::ArrowLeft) => self.pan(80),
                Key::Named(NamedKey::ArrowRight) => self.pan(-80),
                Key::Character(c) if c.eq_ignore_ascii_case("u") && !event.repeat => {
                    self.toggle_uploads();
                }
                Key::Character(c) if c.eq_ignore_ascii_case("f") => {
                    self.follow_live();
                }
                Key::Character(c) if c.eq_ignore_ascii_case("h") => {
                    self.fit_history();
                }
                Key::Character(c) if c.as_str() == "/" => self.begin_filter(),
                Key::Character(c) if c.eq_ignore_ascii_case("b") => {
                    self.begin_budget();
                }
                Key::Character(c) if c.as_str() == "[" => {
                    self.adjust_budget(true, false)?;
                }
                Key::Character(c) if c.as_str() == "]" => {
                    self.adjust_budget(true, true)?;
                }
                Key::Character(c) if c.as_str() == "," => {
                    self.adjust_budget(false, false)?;
                }
                Key::Character(c) if c.as_str() == "." => {
                    self.adjust_budget(false, true)?;
                }
                Key::Named(NamedKey::PageUp) => self.step_frame(false),
                Key::Named(NamedKey::PageDown) => self.step_frame(true),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_coordinates_are_never_clamped_into_the_viewport() {
        let extent = [128, 64];
        assert_eq!(viewport_pixel([0.0, 0.0], extent), Some([0, 0]));
        assert_eq!(viewport_pixel([127.999, 63.999], extent), Some([127, 63]));
        for point in [
            [-0.01, 0.0],
            [128.0, 0.0],
            [0.0, 64.0],
            [f64::NAN, 1.0],
            [1.0, f64::INFINITY],
        ] {
            assert_eq!(viewport_pixel(point, extent), None);
        }
        assert_eq!(viewport_pixel([0.0; 2], [0, 64]), None);
        let edge = f64::from(u32::MAX);
        assert_eq!(
            viewport_pixel([edge.next_down(), 0.0], [u32::MAX, 1]),
            Some([u32::MAX - 1, 0])
        );
        assert_eq!(viewport_pixel([edge, 0.0], [u32::MAX, 1]), None);
    }

    #[test]
    fn drag_threshold_is_sticky_and_relative_to_the_initial_press() {
        let pointer = PointerInfo {
            pointer_id: None,
            persistent_device_id: None,
            pointer_type: PointerType::Mouse,
        };
        let mut drag = Drag::new(pointer, [100, 10], 0);
        assert_eq!(drag.advance([101, 10]), 0);
        assert_eq!(drag.advance([102, 10]), 0);
        assert!(!drag.moved);
        assert_eq!(drag.advance([103, 10]), 3);
        assert_eq!(drag.advance([102, 10]), -1);
        assert_eq!(drag.advance([100, 10]), -2);
        assert!(drag.moved, "returning to the press is not a click");
    }
}
