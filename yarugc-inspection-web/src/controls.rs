// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! DOM boundary for the device-independent inspection navigation state.

use std::num::NonZeroU32;
use wasm_bindgen::prelude::*;
use yarugc::{
    inspection::{InspectionNavigation, NavigationEffect},
    ui::core::{PointerEvent, pointer_event_state},
    web_input::{BrowserInput, CapturedBrowserInput},
};
use yarugc_engine::inspection::{Camera, Orientation, PanelSelection};

use crate::browser::error;

pub(crate) fn orientation_from_rows(rows: &[f32]) -> Result<Orientation, JsValue> {
    let ([first, second, third], []) = rows.as_chunks::<3>() else {
        return Err(error("expected nine orientation values"));
    };
    Orientation::from_rows([*first, *second, *third]).map_err(error)
}

/// Device-independent navigation, retained even if the WebGPU device fails.
/// Native hosts use the same Rust controller with their translated input.
#[wasm_bindgen]
#[derive(Debug)]
pub struct InspectionControls {
    navigation: InspectionNavigation,
    canvas: web_sys::HtmlCanvasElement,
    input: CapturedBrowserInput,
    extent: [u32; 2],
    input_revision: u64,
}

impl InspectionControls {
    pub(crate) fn sync_extent(&mut self, extent: [u32; 2]) {
        if self.extent != extent {
            self.extent = extent;
            self.reset();
        }
    }

    pub(crate) const fn navigation(&self) -> &InspectionNavigation {
        &self.navigation
    }

    fn sync_contacts(&mut self) {
        let revision = self.navigation.input_revision();
        if self.input_revision != revision {
            self.input_revision = revision;
            let _ = self.input.retire_contacts();
        }
    }

    /// Every shared navigation/session mutation synchronizes translator
    /// ownership, including failed operations that invalidate geometry.
    pub(crate) fn with_navigation<T>(
        &mut self,
        operation: impl FnOnce(&mut InspectionNavigation) -> T,
    ) -> T {
        self.sync_contacts();
        let result = operation(&mut self.navigation);
        self.sync_contacts();
        result
    }

    pub(crate) fn reset(&mut self) {
        self.with_navigation(InspectionNavigation::cancel);
    }

    pub(crate) fn translate_pointer(
        &mut self,
        event: &web_sys::PointerEvent,
    ) -> Option<PointerEvent> {
        self.sync_extent([self.canvas.width(), self.canvas.height()]);
        self.sync_contacts();
        self.input.pointer(event)
    }

    pub(crate) fn translate_wheel(&mut self, event: &web_sys::WheelEvent) -> Option<PointerEvent> {
        self.sync_extent([self.canvas.width(), self.canvas.height()]);
        self.sync_contacts();
        BrowserInput::wheel(&self.canvas, event)
    }

    pub(crate) fn extent(&self) -> [u32; 2] {
        [self.canvas.width(), self.canvas.height()]
    }

    fn dispatch_without_gpu(&mut self, event: &PointerEvent) -> NavigationEffect {
        let viewport = pointer_event_state(event).1.and_then(|state| {
            self.navigation
                .layout(self.extent)?
                .panel_at([state.position.x, state.position.y])
                .map(|(_, view)| view)
        });
        self.with_navigation(|navigation| navigation.pointer(event, viewport))
    }
}

#[wasm_bindgen]
impl InspectionControls {
    /// Construct controls without allocating or requesting a GPU device.
    ///
    /// # Errors
    /// Invalid resident model count.
    #[wasm_bindgen(constructor)]
    pub fn new(canvas: web_sys::HtmlCanvasElement, panels: u32) -> Result<Self, JsValue> {
        let slots = NonZeroU32::new(panels)
            .filter(|slots| slots.get() <= 16)
            .ok_or_else(|| error("invalid panel count"))?;
        Ok(Self {
            navigation: InspectionNavigation::new(slots),
            extent: [canvas.width(), canvas.height()],
            input_revision: 0,
            input: CapturedBrowserInput::for_canvas(canvas.clone()),
            canvas,
        })
    }

    /// Show all panels for a negative index or one resident model otherwise.
    ///
    /// # Errors
    /// Invalid active panel.
    pub fn set_view(&mut self, active: i32) -> Result<(), JsValue> {
        let selection = u32::try_from(active).map_or(PanelSelection::All, PanelSelection::Single);
        self.with_navigation(|navigation| navigation.set_selection(selection))
            .map_err(error)
    }

    /// Current camera as yaw, pitch, zoom and normalized-device pan.
    #[must_use = "Use this snapshot for external camera controls."]
    pub fn camera_state(&self) -> Vec<f32> {
        let camera = self.navigation.camera();
        vec![
            camera.yaw,
            camera.pitch,
            camera.zoom,
            camera.pan[0],
            camera.pan[1],
        ]
    }

    /// Set a camera programmatically instead of using pointer controls.
    ///
    /// # Errors
    /// Invalid camera coordinates or component count.
    pub fn set_camera(&mut self, state: &[f32]) -> Result<(), JsValue> {
        let &[yaw, pitch, zoom, x, y] = state else {
            return Err(error("expected five camera values"));
        };
        self.with_navigation(|navigation| {
            navigation.set_camera(Camera {
                yaw,
                pitch,
                zoom,
                pan: [x, y],
                ..navigation.camera()
            })
        })
        .map_err(error)
    }

    /// Orient the model when the GPU viewport is unavailable.
    ///
    /// # Errors
    /// The nine row-major floats must describe a finite proper rotation.
    pub fn set_orientation(&mut self, rows: &[f32]) -> Result<(), JsValue> {
        let orientation = orientation_from_rows(rows)?;
        self.with_navigation(|navigation| navigation.set_orientation(orientation));
        Ok(())
    }

    /// Reset to the fitted camera.
    pub fn fit(&mut self) {
        self.with_navigation(InspectionNavigation::fit);
    }

    /// Change camera magnification.
    pub fn zoom(&mut self, factor: f64) {
        let _ = self.with_navigation(|navigation| navigation.zoom(factor));
    }

    /// Current wireframe setting.
    #[must_use = "Synchronize the host toggle with the scene."]
    #[expect(
        clippy::missing_const_for_fn,
        reason = "wasm-bindgen rejects const exported methods."
    )]
    pub fn wireframe(&self) -> bool {
        self.navigation.wireframe()
    }

    /// Toggle wireframe presentation.
    pub fn set_wireframe(&mut self, enabled: bool) {
        self.with_navigation(|navigation| navigation.set_wireframe(enabled));
    }

    /// Whether a contact owns the scene camera.
    #[must_use = "Update the host cursor for the current gesture."]
    #[expect(
        clippy::missing_const_for_fn,
        reason = "wasm-bindgen rejects const exported methods."
    )]
    pub fn dragging(&self) -> bool {
        self.navigation.dragging()
    }

    /// Shared output-pixel projection bound for live LOD, independent of GPU
    /// availability or internal reconstruction scale.
    #[must_use = "Use the same projection as the inspection renderer."]
    pub fn projected_extent(&self, width: u32, height: u32) -> Option<f64> {
        self.navigation.projected_extent([width, height])
    }

    /// Dispatch an original pointer event when no GPU viewport is available.
    pub fn pointer(&mut self, event: &web_sys::PointerEvent) {
        if let Some(event) = self.translate_pointer(event) {
            let _ = self.dispatch_without_gpu(&event);
        }
    }

    /// Dispatch an original wheel event when no GPU viewport is available.
    pub fn wheel(&mut self, event: &web_sys::WheelEvent) {
        if let Some(event) = self.translate_wheel(event) {
            let _ = self.dispatch_without_gpu(&event);
        }
    }

    /// Cancel held contacts when the host loses focus.
    pub fn focus(&mut self, focused: bool) {
        if !focused {
            self.reset();
        }
    }
}
