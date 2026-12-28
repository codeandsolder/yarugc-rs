// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use futures_channel::oneshot;
use std::sync::Arc;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{
    future_to_promise,
    js_sys::{Array, Promise},
};
use yarugc::imaging::texture_render::Backend;
use yarugc::inspection::{InspectionOutput, InspectionSession, NavigationEffect};
use yarugc::settings::{
    Binding, Settings, SettingsEditor, SettingsOverlay, SettingsTheme, Shortcut,
};
use yarugc::ui::core::keyboard::{Code, Modifiers};
use yarugc::ui::parley::fontique::{FallbackKey, Script};
use yarugc::ui::peniko::Blob;
use yarugc::web_input;
use yarugc_engine::{
    gpu_work::{GpuContext, Recording},
    graphics::{COLOR_FORMAT, GraphicsCapabilities, GraphicsSettings},
    inspection::{
        ComparisonLayout, ComparisonScene, ComparisonStyle, InspectionHit, PanelSelection,
        PendingComparisonPick, PickOutcome,
    },
};

use crate::{
    InspectionControls,
    controls::orientation_from_rows,
    host::capture::{CaptureOutcome, CaptureTarget},
    surface::BrowserSurface,
};
use yarugc::upload::{
    device_health::{DeviceFailure, DeviceHealth, UncapturedErrors},
    swapchain::{Acquisition, Swapchain},
};

pub(crate) fn error(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

/// Single WebGPU surface with independently retained comparison meshes.
#[wasm_bindgen]
#[derive(Debug)]
pub struct InspectionViewport {
    surface: BrowserSurface,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    session: InspectionSession,
    health: DeviceHealth,
    gpu_failure: Option<oneshot::Receiver<String>>,
}

fn default_settings(capabilities: &GraphicsCapabilities) -> Settings {
    let mut graphics = GraphicsSettings::default();
    if capabilities.samples.contains(&4) {
        graphics.samples = 4;
    }
    let bindings = [
        ("fit", "Fit model", Code::KeyF),
        ("wire", "Toggle wireframe", Code::KeyW),
        ("compare", "Show comparison", Code::Digit0),
        ("source", "Show source", Code::Digit1),
        ("native", "Show native / current", Code::Digit2),
        ("mesh", "Show mesh / external", Code::Digit3),
        ("clear", "Clear selection", Code::KeyC),
    ]
    .into_iter()
    .map(|(id, label, code)| Binding {
        id: id.into(),
        label: label.into(),
        shortcut: Shortcut::new(code, Modifiers::empty()),
    })
    .collect();
    Settings { graphics, bindings }
}

pub(crate) fn gpu_error(failure: &DeviceFailure) -> JsValue {
    error(failure.diagnostic("WebGPU"))
}

fn check_gpu(health: &DeviceHealth) -> Result<(), JsValue> {
    health.check().map_err(|failure| gpu_error(&failure))
}

/// A typed, independently owned readback. The renderer is never borrowed
/// across a browser await, and a terminal device failure rejects the result.
#[derive(Debug)]
pub struct BrowserPick {
    pending: PendingComparisonPick,
    health: DeviceHealth,
}

impl BrowserPick {
    /// Await the current readback, suppressing superseded results.
    /// # Errors
    /// Device failure or an unsuccessful current GPU readback.
    #[expect(
        clippy::future_not_send,
        reason = "WebGPU readbacks are confined to the browser event loop"
    )]
    pub async fn read(self) -> Result<Option<InspectionHit>, JsValue> {
        let outcome = self
            .health
            .guard(self.pending.read())
            .await
            .map_err(|failure| gpu_error(&failure))?;
        match outcome.map_err(error)? {
            PickOutcome::Superseded => Ok(None),
            PickOutcome::Hit(hit) => Ok(Some(hit)),
        }
    }

    fn promise(self) -> Promise {
        future_to_promise(async move {
            Ok(self.read().await?.map_or(JsValue::UNDEFINED, |hit| {
                Array::of2(&JsValue::from(hit.slot), &JsValue::from(hit.group)).into()
            }))
        })
    }
}

impl InspectionViewport {
    /// Start a typed readback from the displayed frame.
    /// # Errors
    /// Invalid GPU state or readback setup failure.
    pub fn request_pick(&mut self, x: f64, y: f64) -> Result<Option<BrowserPick>, JsValue> {
        check_gpu(&self.health)?;
        let pending = self
            .session
            .request_pick(
                GpuContext {
                    device: &self.device,
                    queue: &self.queue,
                },
                [x, y],
            )
            .map_err(error)?;
        Ok(pending.map(|pending| BrowserPick {
            pending,
            health: self.health.clone(),
        }))
    }

    /// Route a DOM pointer and return the resulting independently owned pick.
    /// # Errors
    /// Invalid GPU state or readback setup failure.
    pub fn pointer_pick(
        &mut self,
        controls: &mut InspectionControls,
        event: &web_sys::PointerEvent,
    ) -> Result<Option<BrowserPick>, JsValue> {
        let Some(event) = controls.translate_pointer(event) else {
            return Ok(None);
        };
        let extent = controls.extent();
        if let NavigationEffect::Pick([x, y]) =
            controls.with_navigation(|navigation| self.session.pointer(navigation, extent, event))
        {
            self.request_pick(x, y)
        } else {
            Ok(None)
        }
    }

    /// Consume the single terminal device-failure subscription.
    /// # Errors
    /// A subscriber has already consumed it.
    pub fn take_failure(&mut self) -> Result<oneshot::Receiver<String>, JsValue> {
        self.gpu_failure
            .take()
            .ok_or_else(|| error("GPU failure observer already registered"))
    }

    #[cfg(test)]
    pub(super) fn destroy_device_for_test(&self) {
        self.device.destroy();
    }
}

/// Create a WebGPU-backed comparison viewport with shared GPU settings.
///
/// # Errors
/// Returns invalid panel count, adapter, device or surface setup errors.
#[wasm_bindgen]
#[expect(
    clippy::future_not_send,
    reason = "Browser WebGPU surfaces are confined to the JavaScript thread."
)]
pub async fn create_viewport(
    canvas: web_sys::HtmlCanvasElement,
    panels: u32,
    saved_settings: Option<String>,
) -> Result<InspectionViewport, JsValue> {
    console_error_panic_hook::set_once();
    if !(1..=16).contains(&panels) {
        return Err(error("invalid panel count"));
    }
    let extent = [canvas.width().max(panels), canvas.height().max(1)];
    let instance = wgpu::Instance::default();
    let surface = instance
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(error)?;
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        })
        .await
        .map_err(error)?;
    let (device, queue) = yarugc_engine::device::DeviceRequest::default()
        .open(&adapter)
        .await
        .map_err(error)?;
    let (failure_tx, failure_rx) = oneshot::channel();
    let health = DeviceHealth::observe(&device, UncapturedErrors::Terminal, move |failure| {
        let _ = failure_tx.send(failure.diagnostic("WebGPU"));
    });
    let config = surface
        .get_default_config(&adapter, extent[0], extent[1])
        .ok_or_else(|| error("no surface configuration"))?;
    let mut capabilities = GraphicsCapabilities::from_adapter(
        &adapter,
        &device,
        COLOR_FORMAT,
        wgpu::TextureFormat::Depth24Plus,
        &surface.get_capabilities(&adapter),
        true,
    );
    // Browser presentation is synchronized by requestAnimationFrame.
    capabilities.unsynchronized = false;
    let defaults = default_settings(&capabilities);
    let applied = saved_settings
        .and_then(|saved| serde_json::from_str(&saved).ok())
        .map_or_else(
            || defaults.clone(),
            |saved| Settings::restore(&defaults, &saved, &capabilities),
        );
    let graphics = applied.graphics;
    let layout = ComparisonLayout::new(extent, panels, PanelSelection::All).map_err(error)?;
    let scene = ComparisonScene::new(
        &device,
        config.format,
        graphics,
        layout,
        ComparisonStyle::default(),
    )
    .map_err(error)?;
    let mut fonts = yarugc::ui::app::empty_font_context();
    let font: &[u8] =
        include_bytes!("../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf");
    let families = fonts
        .collection
        .register_fonts(Blob::new(Arc::new(font)), None);
    fonts.collection.append_fallbacks(
        FallbackKey::new(Script::from_bytes(*b"Latn"), None),
        families.iter().map(|(family, _)| *family),
    );
    let settings = SettingsOverlay::new(
        &device,
        config.format,
        Backend::VelloHybrid,
        SettingsEditor::new(defaults, applied, capabilities),
        SettingsTheme::default(),
        fonts,
    )
    .map_err(error)?;
    check_gpu(&health)?;
    Ok(InspectionViewport {
        surface: BrowserSurface::new(
            instance,
            canvas,
            Swapchain::new(surface, config, &adapter, &device, &health),
        ),
        adapter,
        device,
        queue,
        session: InspectionSession::new(scene, settings).map_err(error)?,
        health,
        gpu_failure: Some(failure_rx),
    })
}

#[wasm_bindgen]
impl InspectionViewport {
    /// Orient all comparison meshes around their common physical center.
    /// # Errors
    /// The nine row-major floats must describe a finite proper rotation.
    pub fn set_orientation(
        &mut self,
        controls: &mut InspectionControls,
        rows: &[f32],
    ) -> Result<(), JsValue> {
        let orientation = orientation_from_rows(rows)?;
        controls
            .with_navigation(|navigation| self.session.set_orientation(navigation, orientation))
            .map_err(error)
    }

    /// Replace one panel's resident mesh.
    /// # Errors
    /// Rejects invalid panel indices or geometry streams.
    pub fn set_mesh(
        &mut self,
        controls: &mut InspectionControls,
        panel: u32,
        stream: &[f32],
        ids: &[u32],
        groups: u32,
    ) -> Result<(), JsValue> {
        check_gpu(&self.health)?;
        controls
            .with_navigation(|navigation| {
                self.session
                    .set_mesh(&self.device, navigation, panel, stream, ids, groups)
            })
            .map_err(error)
    }

    /// Release all uploaded geometry.
    /// # Errors
    /// A comparison recording is still open.
    pub fn clear(&mut self, controls: &mut InspectionControls) -> Result<(), JsValue> {
        controls
            .with_navigation(|navigation| self.session.clear(navigation))
            .map_err(error)
    }

    /// Update the selection flags of a panel.
    /// # Errors
    /// Invalid panel or unfinished recording.
    pub fn select(&mut self, panel: u32, groups: &[u32]) -> Result<(), JsValue> {
        check_gpu(&self.health)?;
        self.session
            .select(&self.queue, panel, groups)
            .map_err(error)
    }

    /// Pick the displayed framebuffer pixel asynchronously.
    ///
    /// Resolves to a pair of panel index and group ID (zero for a miss).
    /// Resolves to undefined when the frame is absent, the pointer is
    /// outside, or the query is superseded. The promise owns its staging
    /// map and does not borrow the viewport across the await.
    /// # Errors
    /// Reports GPU query setup or mapping failure.
    pub fn pick(&mut self, x: f64, y: f64) -> Result<Promise, JsValue> {
        Ok(self.request_pick(x, y)?.map_or_else(
            || Promise::resolve(&JsValue::UNDEFINED),
            BrowserPick::promise,
        ))
    }

    /// Subscribe once to the first asynchronous device failure, independent of
    /// the frame loop. The promise resolves with the diagnostic message.
    /// # Errors
    /// A second subscription is rejected; dropping the device can reject the
    /// promise if no failure was reported.
    pub fn wait_for_gpu_failure(&mut self) -> Result<Promise, JsValue> {
        let receiver = self.take_failure()?;
        Ok(future_to_promise(async move {
            let message = receiver.await.map_err(error)?;
            Ok(JsValue::from_str(&message))
        }))
    }

    /// Show or hide the shared modal settings window.
    pub fn set_settings_open(&mut self, controls: &mut InspectionControls, open: bool) {
        let _ =
            controls.with_navigation(|navigation| self.session.set_settings_open(navigation, open));
    }

    /// Whether the settings modal owns input.
    #[must_use = "Route host input according to modal visibility."]
    #[expect(
        clippy::missing_const_for_fn,
        reason = "wasm-bindgen rejects const exported methods."
    )]
    pub fn settings_open(&self) -> bool {
        self.session.settings_open()
    }

    /// Return the normalized startup snapshot and each subsequently accepted configuration.
    ///
    /// # Errors
    /// Settings serialization failed.
    pub fn take_settings_update(&mut self) -> Result<Option<String>, JsValue> {
        self.session
            .take_settings_update()
            .map(|settings| serde_json::to_string(&settings).map_err(error))
            .transpose()
    }

    /// Route an original DOM pointer event to the modal or the shared
    /// scene navigation controller. A scene click starts an asynchronous pick.
    ///
    /// # Errors
    /// GPU pick setup failure.
    pub fn pointer(
        &mut self,
        controls: &mut InspectionControls,
        event: &web_sys::PointerEvent,
    ) -> Result<Option<Promise>, JsValue> {
        Ok(self
            .pointer_pick(controls, event)?
            .map(BrowserPick::promise))
    }

    /// Route an original DOM wheel event to the modal or camera zoom.
    pub fn wheel(&mut self, controls: &mut InspectionControls, event: &web_sys::WheelEvent) {
        if let Some(event) = controls.translate_wheel(event) {
            let extent = controls.extent();
            let _ = controls
                .with_navigation(|navigation| self.session.pointer(navigation, extent, event));
        }
    }

    /// Forward host focus changes independently of modal visibility.
    pub fn focus(&mut self, controls: &mut InspectionControls, focused: bool) {
        controls.with_navigation(|navigation| self.session.focus(navigation, focused));
    }

    /// Route a DOM keyboard event to the shared modal or resolve a host shortcut.
    pub fn keyboard(
        &mut self,
        controls: &mut InspectionControls,
        event: &web_sys::KeyboardEvent,
    ) -> Option<String> {
        let event = web_input::keyboard(event)?;
        controls.with_navigation(|navigation| self.session.keyboard(navigation, event))
    }

    /// Present the current panel selection and shared camera.
    /// Returns true while temporal history is settling or acquisition needs a retry.
    /// # Errors
    /// Rejects invalid dimensions, camera, panel or surface acquisition.
    #[must_use = "Request another frame while temporal history settles or retained widgets animate."]
    pub fn render(
        &mut self,
        controls: &mut InspectionControls,
        width: u32,
        height: u32,
        scale: f64,
    ) -> Result<bool, JsValue> {
        self.render_with_capture(controls, width, height, scale, false)
            .map(|(again, _)| again)
    }

    pub(crate) fn render_with_capture(
        &mut self,
        controls: &mut InspectionControls,
        width: u32,
        height: u32,
        scale: f64,
        capture: bool,
    ) -> Result<(bool, CaptureOutcome), JsValue> {
        check_gpu(&self.health)?;
        let output = InspectionOutput {
            extent: [width, height],
            scale,
        };
        self.surface.resize(output.extent);
        controls.sync_extent(output.extent);
        let drawable = controls
            .with_navigation(|navigation| self.session.prepare(&self.device, navigation, output))
            .map_err(error)?;
        if !drawable {
            return Ok((false, None));
        }
        let frame = match self.surface.acquire()? {
            Acquisition::Ready(frame) => frame,
            Acquisition::Timeout => return Ok((true, None)),
            Acquisition::Hidden => {
                controls.with_navigation(|navigation| self.session.hide(navigation));
                return Ok((false, None));
            }
            Acquisition::Outdated { retry } => {
                controls.with_navigation(|navigation| self.session.hide(navigation));
                if retry {
                    return Ok((true, None));
                }
                return Err(error(
                    "canvas surface remains outdated after reconfiguration",
                ));
            }
            Acquisition::Lost { retry } => {
                controls.with_navigation(|navigation| self.session.hide(navigation));
                if retry {
                    return Ok((true, None));
                }
                return Err(error("canvas surface remains lost after recreation"));
            }
            Acquisition::Validation => return Err(error("canvas acquisition failed validation")),
        };
        let view = frame.view();
        // WebGPU surfaces advertise only RENDER_ATTACHMENT. For an explicit
        // capture, render the complete composed frame into a same-format
        // texture and present that identical pixel grid with ScenePresenter.
        // Ordinary frames still render straight into the surface.
        let capture_target =
            capture.then(|| CaptureTarget::new(&self.adapter, &self.device, frame.texture()));
        let target_view = capture_target
            .as_ref()
            .and_then(|target| target.as_ref().ok())
            .map_or(&view, CaptureTarget::view);
        let mut recording = Recording::new(
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let scene_frame = self
            .session
            .encode(
                &self.adapter,
                GpuContext {
                    device: &self.device,
                    queue: &self.queue,
                },
                controls.navigation(),
                &mut recording,
                target_view,
            )
            .map_err(error)?;
        if let Some(Ok(target)) = &capture_target {
            target.record(&self.device, recording.encoder(), &view);
        }
        let submitted = recording.submit(&self.queue);
        check_gpu(&self.health)?;
        let _ = submitted.map_err(error)?;
        frame
            .present(&self.queue)
            .map_err(|failure| gpu_error(&failure))?;
        let again = scene_frame.mark_presented().map_err(error)?;
        let captured = capture_target
            .map(|target| target.and_then(|target| target.begin(self.health.clone())));
        Ok((again, captured))
    }
}

#[cfg(test)]
#[path = "browser_tests.rs"]
mod tests;
