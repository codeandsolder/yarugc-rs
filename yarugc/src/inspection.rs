// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared inspection camera controls for native and browser input streams.
//!
//! Surface hosts translate platform events and own capture and presentation;
//! they do not implement orbit, pan, zoom, click recognition or LOD projection.

#[cfg(feature = "settings")]
mod session;
#[cfg(feature = "settings")]
pub use session::{InspectionOutput, InspectionSession, RecordedInspection};

use num_traits::ToPrimitive;
use std::num::NonZeroU32;
use yarugc_engine::{
    inspection::{Camera, ComparisonLayout, Orientation, PanelSelection},
    scene::Viewport,
};
use yarugc_ui_core::{
    core::{
        DragTracker, PointerButton, PointerEvent, PointerGesture, PointerInfo, PointerState,
        PointerUpdate, actual_pointer_samples, keyboard::Modifiers, same_pointer,
    },
    dpi::PhysicalPosition,
    kurbo::Point,
};

const CLICK_SLOP: f64 = 4.;
const ORBIT_RADIANS_PER_PIXEL: f64 = 0.008;
const ZOOM_PER_PIXEL: f64 = 0.0015;
const MIN_ZOOM: f64 = 0.08;
const MAX_ZOOM: f64 = 100.;
const MAX_PITCH: f64 = 1.55;

/// Invalid user or programmatic navigation state.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum NavigationError {
    /// A selected panel is not a resident slot.
    #[error("invalid inspection panel")]
    InvalidPanel,
    /// The requested camera is nonfinite or has nonpositive zoom.
    #[error("invalid inspection camera")]
    InvalidCamera,
}

/// Host response to a translated inspection input event.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[must_use = "Redraw the changed camera or request a pick as indicated."]
pub enum NavigationEffect {
    /// No camera change or selection request.
    #[default]
    None,
    /// The camera changed; schedule a frame.
    Redraw,
    /// A click at this physical position in the displayed frame.
    Pick([f64; 2]),
}

fn position(state: &PointerState) -> Option<[f64; 2]> {
    let point = [state.position.x, state.position.y];
    point.into_iter().all(f64::is_finite).then_some(point)
}

fn valid_scale(scale: f64) -> bool {
    scale.is_finite() && scale > 0.
}

fn normalized_yaw(yaw: f64) -> Option<f32> {
    let value =
        (yaw + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
    value.to_f32().filter(|v| v.is_finite())
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    pointer: PointerInfo,
    button: PointerButton,
    motion: DragTracker,
    scale: f64,
    extent: [f64; 2],
    pan: bool,
}

impl Drag {
    fn advance(&mut self, camera: &mut Camera, state: &PointerState) -> NavigationEffect {
        let Some(delta) = self
            .motion
            .advance(Point::new(state.position.x, state.position.y), state.time)
        else {
            return NavigationEffect::None;
        };
        let next = if self.pan {
            let x = f64::from(camera.pan[0]) + 2. * delta.x / self.extent[0];
            let y = f64::from(camera.pan[1]) - 2. * delta.y / self.extent[1];
            let (Some(x), Some(y)) = (
                x.to_f32().filter(|v| v.is_finite()),
                y.to_f32().filter(|v| v.is_finite()),
            ) else {
                return NavigationEffect::None;
            };
            Camera {
                pan: [x, y],
                ..*camera
            }
        } else {
            let Some(yaw) = normalized_yaw(
                (delta.x / self.scale).mul_add(ORBIT_RADIANS_PER_PIXEL, f64::from(camera.yaw)),
            ) else {
                return NavigationEffect::None;
            };
            let pitch = (delta.y / self.scale)
                .mul_add(ORBIT_RADIANS_PER_PIXEL, f64::from(camera.pitch))
                .clamp(-MAX_PITCH, MAX_PITCH)
                .to_f32()
                .unwrap_or(camera.pitch);
            Camera {
                yaw,
                pitch,
                ..*camera
            }
        };
        if next == *camera {
            NavigationEffect::None
        } else {
            *camera = next;
            NavigationEffect::Redraw
        }
    }
}

/// One authoritative camera and navigation state for a comparison viewport.
/// The GPU renderer may be unavailable: navigation and projected LOD bounds
/// are still valid on a CPU-only host.
#[derive(Debug)]
pub struct InspectionNavigation {
    camera: Camera,
    slots: NonZeroU32,
    selection: PanelSelection,
    wireframe: bool,
    drag: Option<Drag>,
    input_revision: u64,
}

impl InspectionNavigation {
    /// Start with all slots displayed and the fitted orbit camera.
    #[must_use = "Retain the navigation state for the inspection host."]
    pub fn new(slots: NonZeroU32) -> Self {
        Self {
            camera: Camera::default(),
            slots,
            selection: PanelSelection::All,
            wireframe: false,
            drag: None,
            input_revision: 0,
        }
    }

    /// Current camera for the next presentation.
    #[must_use = "Render using this camera."]
    pub const fn camera(&self) -> Camera {
        self.camera
    }

    /// Current resident slot count.
    #[must_use = "Use the same model count for the comparison scene."]
    pub const fn slots(&self) -> u32 {
        self.slots.get()
    }

    /// Current displayed slot selection.
    #[must_use = "Use the same panel selection for presentation."]
    pub const fn selection(&self) -> PanelSelection {
        self.selection
    }

    /// Whether the wireframe presentation is enabled.
    #[must_use = "Render using this wireframe setting."]
    pub const fn wireframe(&self) -> bool {
        self.wireframe
    }

    /// Whether a contact currently owns camera navigation.
    #[must_use = "Update host cursor and capture state."]
    pub const fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Display a model slot or the complete comparison.
    ///
    /// # Errors
    /// Invalid resident slot.
    pub fn set_selection(&mut self, selection: PanelSelection) -> Result<(), NavigationError> {
        if let PanelSelection::Single(slot) = selection
            && slot >= self.slots()
        {
            return Err(NavigationError::InvalidPanel);
        }
        if self.selection != selection {
            self.selection = selection;
            self.cancel();
        }
        Ok(())
    }

    /// Replace the camera programmatically (including model orientation).
    ///
    /// # Errors
    /// A nonfinite camera or nonpositive zoom.
    pub fn set_camera(&mut self, camera: Camera) -> Result<(), NavigationError> {
        if !camera.is_valid() {
            return Err(NavigationError::InvalidCamera);
        }
        if self.camera != camera || self.drag.is_some() {
            self.camera = camera;
            self.cancel();
        }
        Ok(())
    }

    /// Change the normalized model coordinate frame without changing the view.
    pub fn set_orientation(&mut self, orientation: Orientation) {
        if self.camera.orientation != orientation {
            self.camera.orientation = orientation;
            self.cancel();
        }
    }

    /// Restore the fitted view without changing the model orientation.
    pub fn fit(&mut self) {
        self.camera = Camera {
            orientation: self.camera.orientation,
            ..Camera::default()
        };
        self.cancel();
    }

    /// Set wireframe state independently of camera geometry.
    pub const fn set_wireframe(&mut self, enabled: bool) {
        self.wireframe = enabled;
    }

    /// Revision of the coordinate and interaction ownership boundary.
    ///
    /// Hosts must retire translated contacts when this changes, even when
    /// no camera drag was active (a modal or another contact may own capture).
    #[must_use = "Retire host contacts when the revision changes."]
    pub const fn input_revision(&self) -> u64 {
        self.input_revision
    }

    /// Cancel held contacts on focus loss, modal entry, or a layout change.
    pub const fn cancel(&mut self) {
        self.drag = None;
        self.input_revision = self.input_revision.wrapping_add(1);
    }

    /// Resolve the exact output partition for the current model selection.
    /// None means no valid framebuffer layout is available.
    #[must_use = "Use this layout for rendering and projection."]
    pub fn layout(&self, output: [u32; 2]) -> Option<ComparisonLayout> {
        ComparisonLayout::new(output, self.slots(), self.selection).ok()
    }

    /// Conservative output-pixel projection bound for live LOD.
    #[must_use = "Use the common camera projection when computing LOD."]
    pub fn projected_extent(&self, output: [u32; 2]) -> Option<f64> {
        self.layout(output)?.projected_extent(self.camera)
    }

    /// Apply a positive magnification factor, clamped to the navigation range.
    /// Invalid factors do not alter the current camera.
    pub fn zoom(&mut self, factor: f64) -> NavigationEffect {
        if !factor.is_finite() || factor <= 0. {
            return NavigationEffect::None;
        }
        let zoom = (f64::from(self.camera.zoom) * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let Some(zoom) = zoom.to_f32() else {
            return NavigationEffect::None;
        };
        if zoom.to_bits() == self.camera.zoom.to_bits() {
            return NavigationEffect::None;
        }
        self.camera.zoom = zoom;
        NavigationEffect::Redraw
    }

    fn start(
        &mut self,
        event: &yarugc_ui_core::core::PointerButtonEvent,
        viewport: Option<Viewport>,
    ) {
        let Some(button @ (PointerButton::Primary | PointerButton::Secondary)) = event.button
        else {
            return;
        };
        if self.drag.is_some() {
            return;
        }
        let Some(viewport) = viewport else {
            return;
        };
        let Some(point) = position(&event.state) else {
            return;
        };
        let scale = event.state.scale_factor;
        if !valid_scale(scale) {
            return;
        }
        let [x, y, width, height] = viewport.rect().map(f64::from);
        if !(x..x + width).contains(&point[0]) || !(y..y + height).contains(&point[1]) {
            return;
        }
        let pan =
            button == PointerButton::Secondary || event.state.modifiers.contains(Modifiers::SHIFT);
        let Some(motion) = DragTracker::new(
            Point::new(point[0], point[1]),
            event.state.time,
            if pan { 0.0 } else { CLICK_SLOP * scale },
        ) else {
            return;
        };
        self.drag = Some(Drag {
            pointer: event.pointer,
            button,
            motion,
            scale,
            extent: [width, height],
            pan,
        });
    }

    fn release(&mut self, event: &yarugc_ui_core::core::PointerButtonEvent) -> NavigationEffect {
        let Some(mut drag) = self.drag.filter(|drag| {
            same_pointer(drag.pointer, event.pointer)
                && Some(drag.button) == event.button
                && drag.motion.accepts_time(event.state.time)
        }) else {
            return NavigationEffect::None;
        };
        self.drag = None;
        let changed = drag.advance(&mut self.camera, &event.state);
        if drag.pan || drag.motion.dragged() {
            changed
        } else {
            position(&event.state).map_or(NavigationEffect::None, NavigationEffect::Pick)
        }
    }

    fn motion(&mut self, update: &PointerUpdate) -> NavigationEffect {
        let Some(drag) = self
            .drag
            .as_mut()
            .filter(|drag| same_pointer(drag.pointer, update.pointer))
        else {
            return NavigationEffect::None;
        };
        // Coalescing must be transparent to navigation: each actual sample
        // participates in drag recognition and orbit/pan, including excursions
        // that return before the event's current sample. Predicted samples
        // never change retained camera state or turn a click into a drag.
        let mut effect = NavigationEffect::None;
        for state in actual_pointer_samples(update) {
            if drag.advance(&mut self.camera, state) == NavigationEffect::Redraw {
                effect = NavigationEffect::Redraw;
            }
        }
        effect
    }

    fn scroll(
        &mut self,
        event: &yarugc_ui_core::core::PointerScrollEvent,
        viewport: Option<Viewport>,
    ) -> NavigationEffect {
        let Some(viewport) = viewport else {
            return NavigationEffect::None;
        };
        let scale = event.state.scale_factor;
        if !valid_scale(scale) {
            return NavigationEffect::None;
        }
        let [_, _, width, height] = viewport.rect().map(f64::from);
        let delta = event.delta.to_pixel_delta(
            PhysicalPosition::new(16. * scale, 16. * scale),
            PhysicalPosition::new(width, height),
        );
        let logical = delta.y / scale;
        if !logical.is_finite() {
            return NavigationEffect::None;
        }
        self.zoom((logical * ZOOM_PER_PIXEL).clamp(-100., 100.).exp())
    }

    /// Dispatch the same core pointer event used by retained widgets.
    ///
    /// The host supplies the exact displayed viewport under this event for
    /// presses and scrolling. A drag retains its original panel dimensions
    /// across panel boundaries; unrelated contacts cannot release or cancel it.
    pub fn pointer(
        &mut self,
        event: &PointerEvent,
        viewport: Option<Viewport>,
    ) -> NavigationEffect {
        match event {
            PointerEvent::Down(press) => {
                self.start(press, viewport);
                NavigationEffect::None
            }
            PointerEvent::Up(release) => self.release(release),
            PointerEvent::Move(update) => self.motion(update),
            PointerEvent::Cancel(pointer) => {
                if pointer.pointer_id.is_none() {
                    self.cancel();
                } else if self
                    .drag
                    .is_some_and(|drag| same_pointer(drag.pointer, *pointer))
                {
                    // Individual contact retirement does not retire other contacts.
                    self.drag = None;
                }
                NavigationEffect::None
            }
            PointerEvent::Scroll(scroll) => self.scroll(scroll, viewport),
            PointerEvent::Gesture(gesture) => {
                if viewport.is_some()
                    && let PointerGesture::Pinch(delta) = gesture.gesture
                {
                    return self.zoom(1. + f64::from(delta));
                }
                NavigationEffect::None
            }
            PointerEvent::Enter(_) | PointerEvent::Leave(_) => NavigationEffect::None,
        }
    }
}
