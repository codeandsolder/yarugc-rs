// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Retained browser canvas host. The application supplies models, UI and
//! persistence; this host owns DOM input, frame scheduling and GPU lifetime.

mod capture;
mod dom;
mod runtime;

use std::{fmt, rc::Rc};

use wasm_bindgen::{JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::js_sys::{Array, Function, Promise};
use web_sys::HtmlCanvasElement;
use yarugc_engine::inspection::InspectionHit;

use runtime::Runtime;

/// Events delivered to the application, after the host releases its state
/// borrow. A listener may synchronously update the host in response.
#[derive(Clone, Debug)]
pub enum CanvasEvent {
    /// A GPU renderer is available and can receive resident meshes.
    Ready,
    /// Terminal failure; navigation remains usable without the GPU.
    Unavailable(String),
    /// A recoverable frame or readback error.
    DrawError(String),
    /// A successful frame followed a recoverable error.
    Restored,
    /// A still-current displayed-pixel selection (group zero is background).
    Pick(InspectionHit),
    /// The output-space projected model extent, or none for hidden geometry.
    Projection(Option<f64>),
    /// Accepted settings snapshot for host persistence.
    Settings(String),
    /// Modal input ownership changed.
    Modal(bool),
    /// A navigation gesture owns the camera.
    Dragging(bool),
    /// A configured application shortcut was triggered.
    Action(String),
}

impl CanvasEvent {
    fn deliver_js(self, callback: &Function) {
        let (kind, payload) = match self {
            Self::Ready => ("ready", JsValue::UNDEFINED),
            Self::Unavailable(message) => ("unavailable", JsValue::from(message)),
            Self::DrawError(message) => ("error", JsValue::from(message)),
            Self::Restored => ("restored", JsValue::UNDEFINED),
            Self::Pick(hit) => (
                "pick",
                Array::of2(&JsValue::from(hit.slot), &JsValue::from(hit.group)).into(),
            ),
            Self::Projection(extent) => ("projection", extent.map_or(JsValue::NULL, JsValue::from)),
            Self::Settings(snapshot) => ("settings", JsValue::from(snapshot)),
            Self::Modal(open) => ("modal", JsValue::from(open)),
            Self::Dragging(dragging) => ("dragging", JsValue::from(dragging)),
            Self::Action(action) => ("action", JsValue::from(action)),
        };
        if let Err(cause) = callback.call2(&JsValue::UNDEFINED, &JsValue::from_str(kind), &payload)
        {
            web_sys::console::error_1(&cause);
        }
    }
}

/// A retained, event-driven WebGPU inspection host with CPU navigation.
///
/// Dropping the owner unregisters DOM listeners, disconnects resize
/// observation, cancels the queued frame and retires its GPU incarnation.
#[wasm_bindgen]
pub struct InspectionHost {
    runtime: Rc<Runtime>,
}

impl fmt::Debug for InspectionHost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InspectionHost")
            .field("gpu_ready", &self.gpu_ready())
            .field("failure", &self.failure())
            .finish_non_exhaustive()
    }
}

impl InspectionHost {
    /// Attach to a canvas. CPU controls are available immediately, with GPU
    /// setup proceeding asynchronously. The callback receives typed events.
    /// The canvas must have a CSS-controlled extent; its drawing-buffer size
    /// follows that extent. Host chrome, file IO and persistence are external.
    ///
    /// # Errors
    /// Invalid panel count, detached document, or browser subscription failure.
    pub fn attach(
        canvas: HtmlCanvasElement,
        panels: u32,
        saved_settings: Option<String>,
        callback: impl Fn(CanvasEvent) + 'static,
    ) -> Result<Self, JsValue> {
        Ok(Self {
            runtime: Runtime::attach(canvas, panels, saved_settings, Box::new(callback))?,
        })
    }
}

#[wasm_bindgen]
impl InspectionHost {
    /// JavaScript binding of the same retained Rust host. The event callback
    /// receives a kind and a payload; no application frame loop is required.
    /// # Errors
    /// Invalid canvas, panel count or browser subscription.
    #[wasm_bindgen(constructor)]
    pub fn new(
        canvas: HtmlCanvasElement,
        panels: u32,
        saved_settings: Option<String>,
        callback: Function,
    ) -> Result<Self, JsValue> {
        Self::attach(canvas, panels, saved_settings, move |event| {
            event.deliver_js(&callback);
        })
    }

    /// Whether a live GPU incarnation is available.
    #[must_use = "Only upload geometry when the GPU is available."]
    pub fn gpu_ready(&self) -> bool {
        self.runtime.state.borrow().viewport.is_some()
    }

    /// Retained first terminal failure, if any.
    #[must_use = "Keep the terminal diagnosis visible after CPU-only updates."]
    pub fn failure(&self) -> Option<String> {
        self.runtime.state.borrow().failure.clone()
    }

    /// Request a coalesced animation frame.
    /// # Errors
    /// The browser rejected frame scheduling.
    pub fn invalidate(&self) -> Result<(), JsValue> {
        self.runtime.invalidate()
    }

    /// Capture the freshly presented inspection canvas as a PNG Blob. The
    /// screenshot is requested before a host comment dialog can obscure it.
    ///
    /// # Errors
    /// GPU unavailable, no presented frame, or browser PNG encoding failure.
    pub fn capture_frame(&self) -> Result<Promise, JsValue> {
        self.runtime.capture_frame()
    }

    /// The last accepted graphics and shortcut settings, even if persistence
    /// was unavailable. Read after requesting a capture to describe that frame.
    #[must_use = "Include accepted settings in reproducible visual reports."]
    pub fn settings_snapshot(&self) -> Option<String> {
        self.runtime.state.borrow().settings_snapshot.clone()
    }

    /// Encode a complete local issue TAR using the shared native report schema.
    /// No browser download or network action happens here.
    ///
    /// # Errors
    /// Invalid screenshot, JSON metadata, field sizes, or archive encoding.
    pub fn visual_report_archive(
        &self,
        application: &str,
        details: &str,
        comments: &str,
        metadata_json: &str,
        screenshot_png: &[u8],
    ) -> Result<Vec<u8>, JsValue> {
        yarugc_issues::VisualReport {
            application,
            platform: "browser WebGPU",
            details,
            comments,
            metadata_json,
            screenshot_png,
        }
        .archive()
        .map_err(crate::browser::error)
    }

    /// Replace one resident GPU mesh and request presentation.
    /// # Errors
    /// GPU unavailable, invalid slot or geometry, or frame scheduling failure.
    pub fn set_mesh(
        &self,
        panel: u32,
        stream: &[f32],
        ids: &[u32],
        groups: u32,
    ) -> Result<(), JsValue> {
        self.runtime.gpu_mut(|viewport, controls| {
            viewport.set_mesh(controls, panel, stream, ids, groups)
        })?;
        self.invalidate()
    }

    /// Release all resident meshes.
    /// # Errors
    /// GPU unavailable, pending recording or scheduling failure.
    pub fn clear(&self) -> Result<(), JsValue> {
        self.runtime.gpu_mut(crate::InspectionViewport::clear)?;
        self.invalidate()
    }

    /// Update the selection flags of a resident panel.
    /// # Errors
    /// GPU unavailable, invalid group or scheduling failure.
    pub fn select(&self, panel: u32, groups: &[u32]) -> Result<(), JsValue> {
        self.runtime
            .gpu_mut(|viewport, _| viewport.select(panel, groups))?;
        self.invalidate()
    }

    /// Choose all panels (negative) or one resident slot.
    /// # Errors
    /// Invalid panel or scheduling failure.
    pub fn set_view(&self, panel: i32) -> Result<(), JsValue> {
        self.runtime
            .mutate_input(|state| state.controls.set_view(panel))?;
        self.invalidate()
    }

    /// Apply a proper row-major rotation to every panel.
    /// # Errors
    /// Invalid orientation or scheduling failure.
    pub fn set_orientation(&self, rows: &[f32]) -> Result<(), JsValue> {
        self.runtime.mutate_input(|state| {
            if let Some(viewport) = &mut state.viewport {
                viewport.set_orientation(&mut state.controls, rows)
            } else {
                state.controls.set_orientation(rows)
            }
        })?;
        self.invalidate()
    }

    /// Return the current camera (yaw, pitch, zoom, normalized-device pan).
    #[must_use = "Use this snapshot for external camera controls."]
    pub fn camera_state(&self) -> Vec<f32> {
        self.runtime.state.borrow().controls.camera_state()
    }

    /// Set a camera programmatically.
    /// # Errors
    /// Invalid camera or scheduling failure.
    pub fn set_camera(&self, camera: &[f32]) -> Result<(), JsValue> {
        self.runtime
            .mutate_input(|state| state.controls.set_camera(camera))?;
        self.invalidate()
    }

    /// Reset to the fitted camera.
    /// # Errors
    /// The browser rejected frame scheduling.
    pub fn fit(&self) -> Result<(), JsValue> {
        self.runtime.mutate_input(|state| state.controls.fit());
        self.invalidate()
    }

    /// Change camera magnification.
    /// # Errors
    /// The browser rejected frame scheduling.
    pub fn zoom(&self, factor: f64) -> Result<(), JsValue> {
        self.runtime.state.borrow_mut().controls.zoom(factor);
        self.invalidate()
    }

    /// Current wireframe setting.
    #[must_use = "Synchronize the host toggle with the scene."]
    pub fn wireframe(&self) -> bool {
        self.runtime.state.borrow().controls.wireframe()
    }

    /// Change the wireframe setting.
    /// # Errors
    /// The browser rejected frame scheduling.
    pub fn set_wireframe(&self, wireframe: bool) -> Result<(), JsValue> {
        self.runtime
            .state
            .borrow_mut()
            .controls
            .set_wireframe(wireframe);
        self.invalidate()
    }

    /// Current output-space projection, independent of GPU availability.
    #[must_use = "Use the same projection as the inspection renderer."]
    pub fn projected_extent(&self) -> Option<f64> {
        let output = self.runtime.output();
        self.runtime
            .state
            .borrow()
            .controls
            .projected_extent(output.extent[0], output.extent[1])
    }

    /// Whether the retained settings modal owns input.
    #[must_use = "Synchronize host chrome and focus with the modal."]
    pub fn settings_open(&self) -> bool {
        self.runtime.state.borrow().modal()
    }

    /// Show or hide settings, releasing held contacts and notifying host chrome.
    /// # Errors
    /// GPU unavailable or browser frame scheduling failure.
    pub fn set_settings_open(&self, open: bool) -> Result<(), JsValue> {
        self.runtime.set_settings_open(open)
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
