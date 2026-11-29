// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;

use masonry_core::app::RenderRoot;
use masonry_core::core::{
    Handled, PointerEvent, PointerInfo, PointerState, ScrollDelta, TextEvent, WidgetId,
};
use masonry_core::dpi::{PhysicalPosition, PhysicalSize};
use masonry_core::kurbo::{Affine, Point, Vec2};

use crate::Placement;

/// A window root and the exact placement used to compose its surface.
/// The host supplies windows in painter order, back to front.
#[derive(Debug)]
pub struct PlacedWindow<'a> {
    /// The retained window's widget and event state.
    pub root: &'a mut RenderRoot,
    /// The surface's placement in host physical pixels, including its clip.
    pub placement: &'a Placement,
}

impl PlacedWindow<'_> {
    fn host_to_local(&self) -> Option<Affine> {
        let size = self.root.size();
        let transform = self.placement.transform();
        let determinant = transform.determinant();
        if size.width == 0 || size.height == 0 || determinant == 0.0 || !determinant.is_finite() {
            return None;
        }
        let inverse = Affine::scale_non_uniform(f64::from(size.width), f64::from(size.height))
            * transform.inverse();
        inverse.is_finite().then_some(inverse)
    }

    fn visible_at(&self, point: Point) -> bool {
        let polygon = self.placement.clip_polygon();
        if polygon.len() < 3 || !point.is_finite() {
            return false;
        }
        let Some(inverse) = self.host_to_local() else {
            return false;
        };
        let local = inverse * point;
        let size = self.root.size();
        local.x >= 0.0
            && local.y >= 0.0
            && local.x < f64::from(size.width)
            && local.y < f64::from(size.height)
            && polygon
                .iter()
                .copied()
                .zip(polygon.iter().copied().cycle().skip(1))
                .all(|(a, b)| (b - a).cross(point - a) >= 0.0)
    }
}

/// Routes host input to composited widget roots without owning the host's windows.
///
/// Capture remains authoritative in Masonry. The router owns only cross-window
/// hover and keyboard focus; pointer positions use the same affine placement
/// and clip as GPU composition. Hosts must pass all live roots on each dispatch.
#[derive(Debug, Default)]
pub struct InputRouter {
    focused: Option<WidgetId>,
    hovered: HashMap<WidgetId, PointerInfo>,
}

impl InputRouter {
    /// The root currently receiving keyboard, clipboard and IME events.
    #[must_use = "Inspect the focused root."]
    pub const fn focused(&self) -> Option<WidgetId> {
        self.focused
    }

    /// Transfer host keyboard focus, or clear it on host blur.
    /// A missing root is equivalent to clearing focus.
    pub fn focus(&mut self, windows: &mut [PlacedWindow<'_>], target: Option<WidgetId>) {
        self.focused = target.filter(|id| windows.iter().any(|w| w.root.root_id() == *id));
        // Blur old roots before activating the next IME session.
        for window in windows.iter_mut() {
            if Some(window.root.root_id()) != self.focused && window.root.window_focused() {
                window
                    .root
                    .handle_text_event(&TextEvent::WindowFocusChange(false));
                self.hovered.remove(&window.root.root_id());
            }
        }
        if let Some(window) = windows
            .iter_mut()
            .find(|w| Some(w.root.root_id()) == self.focused)
            && !window.root.window_focused()
        {
            window
                .root
                .handle_text_event(&TextEvent::WindowFocusChange(true));
        }
    }

    /// Dispatch keyboard, IME or clipboard input to the focused root.
    pub fn text(&mut self, windows: &mut [PlacedWindow<'_>], event: &TextEvent) -> Handled {
        if matches!(event, TextEvent::WindowFocusChange(false)) {
            self.focus(windows, None);
            self.hovered.clear();
            return Handled::Yes;
        }
        if let Some(window) = windows
            .iter_mut()
            .find(|w| Some(w.root.root_id()) == self.focused)
        {
            window.root.handle_text_event(event)
        } else {
            self.focused = None;
            Handled::No
        }
    }

    /// Dispatch a pointer event expressed in host physical pixels.
    ///
    /// A captured interaction stays with its root outside the clip. Otherwise
    /// the topmost visible window receives the event; an unhandled event is
    /// returned to the host, never sent through an occluding window.
    pub fn pointer(&mut self, windows: &mut [PlacedWindow<'_>], event: &PointerEvent) -> Handled {
        self.hovered
            .retain(|id, _| windows.iter().any(|w| w.root.root_id() == *id));
        let (pointer, position) = pointer_location(event);
        if matches!(event, PointerEvent::Cancel(info) if info.pointer_id.is_none()) {
            let mut handled = false;
            for window in windows.iter_mut() {
                handled |= window.root.handle_pointer_event(event).is_handled();
            }
            self.hovered.clear();
            return Handled::from(handled);
        }
        let capture = windows
            .iter()
            .rposition(|w| w.root.captures_pointer(&pointer));
        let hit = position.and_then(|point| windows.iter().rposition(|w| w.visible_at(point)));
        let target = capture.or(hit);
        let target_id = target.map(|i| windows[i].root.root_id());
        if matches!(event, PointerEvent::Down(_)) {
            self.focus(windows, target_id);
        }
        let mut handled = false;
        // The core has one hover state per root, not one per contact. Only
        // clear the root if this pointer supplied its most recent position.
        for window in windows.iter_mut() {
            let id = window.root.root_id();
            if Some(id) != target_id
                && self
                    .hovered
                    .get(&id)
                    .is_some_and(|old| same_pointer(*old, pointer))
            {
                let leave = if matches!(event, PointerEvent::Cancel(_)) {
                    PointerEvent::Cancel(pointer)
                } else {
                    PointerEvent::Leave(pointer)
                };
                handled |= window.root.handle_pointer_event(&leave).is_handled();
                self.hovered.remove(&id);
            }
        }
        let Some(index) = target else {
            return Handled::from(handled);
        };
        let window = &mut windows[index];
        let id = window.root.root_id();
        let Some(transform) = window.host_to_local() else {
            // A collapsed placement cannot provide coordinates to a capture.
            self.hovered.remove(&id);
            return window
                .root
                .handle_pointer_event(&PointerEvent::Cancel(pointer));
        };
        if window.root.pointer_capture_target().is_some() && !window.root.captures_pointer(&pointer)
        {
            return Handled::from(handled);
        }
        // A captured window can be obscured by a higher window as well as
        // clipped by its own placement. Neither should receive a hidden click.
        let visible = hit == Some(index);
        let local = map_event(event, transform, window.root.scale_factor());
        if visible {
            self.hovered.insert(id, pointer);
        } else {
            self.hovered.remove(&id);
        }
        handled |= window
            .root
            .handle_pointer_event_with_visibility(&local, visible)
            .is_handled();
        Handled::from(handled)
    }
}

fn same_pointer(a: PointerInfo, b: PointerInfo) -> bool {
    a.pointer_id.map_or(a == b, |id| b.pointer_id == Some(id))
}

fn pointer_location(event: &PointerEvent) -> (PointerInfo, Option<Point>) {
    let (info, state) = match event {
        PointerEvent::Down(e) | PointerEvent::Up(e) => (e.pointer, Some(&e.state)),
        PointerEvent::Move(e) => (e.pointer, Some(&e.current)),
        PointerEvent::Scroll(e) => (e.pointer, Some(&e.state)),
        PointerEvent::Gesture(e) => (e.pointer, Some(&e.state)),
        PointerEvent::Cancel(info) | PointerEvent::Enter(info) | PointerEvent::Leave(info) => {
            (*info, None)
        }
    };
    (info, state.map(PointerState::physical_point))
}

fn map_state(state: &mut PointerState, transform: Affine, scale: f64) {
    let position = transform * state.physical_point();
    state.position = PhysicalPosition::new(position.x, position.y);
    state.scale_factor = scale;
    // Contact geometry is an axis-aligned bounding extent, not a position.
    let [xx, yx, xy, yy, _, _] = transform.as_coeffs();
    let size = state.contact_geometry;
    state.contact_geometry = PhysicalSize::new(
        xy.abs().mul_add(size.height, xx.abs() * size.width),
        yy.abs().mul_add(size.height, yx.abs() * size.width),
    );
}

fn map_event(event: &PointerEvent, transform: Affine, scale: f64) -> PointerEvent {
    let mut event = event.clone();
    match &mut event {
        PointerEvent::Down(e) | PointerEvent::Up(e) => map_state(&mut e.state, transform, scale),
        PointerEvent::Move(e) => {
            map_state(&mut e.current, transform, scale);
            for state in e.coalesced.iter_mut().chain(&mut e.predicted) {
                map_state(state, transform, scale);
            }
        }
        PointerEvent::Scroll(e) => {
            map_state(&mut e.state, transform, scale);
            if let ScrollDelta::PixelDelta(delta) = &mut e.delta {
                // A delta is a vector: translation must not affect scrolling.
                let [xx, yx, xy, yy, _, _] = transform.as_coeffs();
                let vector = Vec2::new(
                    xy.mul_add(delta.y, xx * delta.x),
                    yy.mul_add(delta.y, yx * delta.x),
                );
                *delta = PhysicalPosition::new(vector.x, vector.y);
            }
        }
        PointerEvent::Gesture(e) => map_state(&mut e.state, transform, scale),
        PointerEvent::Cancel(_) | PointerEvent::Enter(_) | PointerEvent::Leave(_) => {}
    }
    event
}
