// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use futures_channel::oneshot;
use std::sync::{Arc, Mutex, PoisonError};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{
    future_to_promise,
    js_sys::{Array, Promise},
};
use yarugc::imaging::texture_render::Backend;
use yarugc::inspection::NavigationEffect;
use yarugc::settings::{
    Binding, Settings, SettingsEditor, SettingsOverlay, SettingsTheme, Shortcut,
};
use yarugc::ui::core::{
    PointerEvent,
    keyboard::{Code, KeyState, Modifiers},
    pointer_event_state,
};
use yarugc::ui::parley::fontique::{FallbackKey, Script};
use yarugc::ui::peniko::Blob;
use yarugc::web_input;
use yarugc_engine::{
    gpu_work::{GpuContext, Recording},
    graphics::{COLOR_FORMAT, GraphicsCapabilities, GraphicsSettings},
    inspection::{
        Camera, ComparisonLayout, ComparisonScene, ComparisonStyle, Orientation, PanelSelection,
        PickOutcome,
    },
};

use crate::{InspectionControls, surface::BrowserSurface};
use yarugc::upload::swapchain::Acquisition;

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
    scene: ComparisonScene,
    orientation: Orientation,
    settings: SettingsOverlay,
    updated_settings: Option<String>,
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

fn observe_gpu_failure(device: &wgpu::Device) -> oneshot::Receiver<String> {
    // Browser device loss and uncaptured validation errors are asynchronous:
    // queue submission may have returned normally before the failure arrives.
    // The host can observe the first failure even when no frame is scheduled.
    let (failure_tx, failure_rx) = oneshot::channel();
    let failure_tx = Arc::new(Mutex::new(Some(failure_tx)));
    let notify = {
        let failure_tx = Arc::clone(&failure_tx);
        move |message: String| {
            let sender = failure_tx
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(sender) = sender {
                let _ = sender.send(message);
            }
        }
    };
    let notify_loss = notify.clone();
    device.set_device_lost_callback(move |reason, message| {
        notify_loss(format!("WebGPU device lost ({reason:?}): {message}"));
    });
    device.on_uncaptured_error(Arc::new(move |failure| {
        notify(format!("Uncaptured WebGPU error: {failure}"));
    }));
    failure_rx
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
    let failure_rx = observe_gpu_failure(&device);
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
    let updated_settings = Some(serde_json::to_string(&applied).map_err(error)?);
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
    Ok(InspectionViewport {
        surface: BrowserSurface::new(instance, canvas, surface, config),
        adapter,
        device,
        queue,
        scene,
        orientation: Orientation::IDENTITY,
        settings,
        updated_settings,
        gpu_failure: Some(failure_rx),
    })
}

impl InspectionViewport {
    fn dispatch_pointer(
        &mut self,
        controls: &mut InspectionControls,
        event: PointerEvent,
    ) -> NavigationEffect {
        if self.settings.is_open() {
            self.settings.pointer_event(event);
            return NavigationEffect::None;
        }
        if controls.navigation.layout(controls.extent()) != Some(self.scene.layout()) {
            self.scene.hide();
        }
        let viewport = pointer_event_state(&event).1.and_then(|state| {
            self.scene
                .presented_viewport_at([state.position.x, state.position.y])
        });
        controls.navigation.pointer(&event, viewport)
    }

    fn apply_pending_settings(
        &mut self,
        controls: &mut InspectionControls,
        layout: ComparisonLayout,
    ) {
        let scene = &mut self.scene;
        let device = &self.device;
        let updated = &mut self.updated_settings;
        let was_open = self.settings.is_open();
        self.settings.apply_pending(|settings| {
            let serialized = serde_json::to_string(settings).map_err(|e| e.to_string())?;
            if settings.graphics != scene.graphics() {
                scene
                    .configure(device, settings.graphics, layout)
                    .map_err(|e| e.to_string())?;
            }
            *updated = Some(serialized);
            Ok(())
        });
        if was_open != self.settings.is_open() {
            controls.reset();
            self.scene.hide();
        }
    }
}

#[wasm_bindgen]
impl InspectionViewport {
    /// Orient all comparison meshes around their common physical center.
    /// # Errors
    /// The nine row-major floats must describe a finite proper rotation.
    pub fn set_orientation(&mut self, rows: &[f32]) -> Result<(), JsValue> {
        let ([first, second, third], []) = rows.as_chunks::<3>() else {
            return Err(error("expected nine orientation values"));
        };
        let orientation = Orientation::from_rows([*first, *second, *third]).map_err(error)?;
        self.scene.invalidate().map_err(error)?;
        self.orientation = orientation;
        Ok(())
    }

    /// Replace one panel's resident mesh.
    /// # Errors
    /// Rejects invalid panel indices or geometry streams.
    pub fn set_mesh(
        &mut self,
        panel: u32,
        stream: &[f32],
        ids: &[u32],
        groups: u32,
    ) -> Result<(), JsValue> {
        self.scene
            .set_mesh(&self.device, panel, stream, ids, groups)
            .map_err(error)
    }

    /// Release all uploaded geometry.
    /// # Errors
    /// A comparison recording is still open.
    pub fn clear(&mut self) -> Result<(), JsValue> {
        self.scene.clear().map_err(error)
    }

    /// Update the selection flags of a panel.
    /// # Errors
    /// Invalid panel or unfinished recording.
    pub fn select(&mut self, panel: u32, groups: &[u32]) -> Result<(), JsValue> {
        self.scene.select(&self.queue, panel, groups).map_err(error)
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
        let pending = self
            .scene
            .request_pick(
                GpuContext {
                    device: &self.device,
                    queue: &self.queue,
                },
                [x, y],
            )
            .map_err(error)?;
        let Some(pending) = pending else {
            return Ok(Promise::resolve(&JsValue::UNDEFINED));
        };
        Ok(future_to_promise(async move {
            match pending.read().await.map_err(error)? {
                PickOutcome::Superseded => Ok(JsValue::UNDEFINED),
                PickOutcome::Hit(hit) => {
                    Ok(Array::of2(&JsValue::from(hit.slot), &JsValue::from(hit.group)).into())
                }
            }
        }))
    }

    /// Subscribe once to the first asynchronous device failure, independent of
    /// the frame loop. The promise resolves with the diagnostic message.
    /// # Errors
    /// A second subscription is rejected; dropping the device can reject the
    /// promise if no failure was reported.
    pub fn wait_for_gpu_failure(&mut self) -> Result<Promise, JsValue> {
        let receiver = self
            .gpu_failure
            .take()
            .ok_or_else(|| error("GPU failure observer already registered"))?;
        Ok(future_to_promise(async move {
            let message = receiver.await.map_err(error)?;
            Ok(JsValue::from_str(&message))
        }))
    }

    /// Show or hide the shared modal settings window.
    pub fn set_settings_open(&mut self, controls: &mut InspectionControls, open: bool) {
        if self.settings.is_open() != open {
            self.settings.set_open(open);
            controls.reset();
            self.scene.hide();
        }
    }

    /// Whether the settings modal owns input.
    #[must_use = "Route host input according to modal visibility."]
    #[expect(
        clippy::missing_const_for_fn,
        reason = "wasm-bindgen rejects const exported methods."
    )]
    pub fn settings_open(&self) -> bool {
        self.settings.is_open()
    }

    /// Return the normalized startup snapshot and each subsequently accepted configuration.
    #[expect(
        clippy::missing_const_for_fn,
        reason = "wasm-bindgen rejects const exported methods."
    )]
    pub fn take_settings_update(&mut self) -> Option<String> {
        self.updated_settings.take()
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
        let Some(event) = controls.translate_pointer(event) else {
            return Ok(None);
        };
        if let NavigationEffect::Pick([x, y]) = self.dispatch_pointer(controls, event) {
            self.pick(x, y).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Route an original DOM wheel event to the modal or camera zoom.
    pub fn wheel(&mut self, controls: &mut InspectionControls, event: &web_sys::WheelEvent) {
        if let Some(event) = controls.translate_wheel(event) {
            let _ = self.dispatch_pointer(controls, event);
        }
    }

    /// Forward host focus changes independently of modal visibility.
    pub fn focus(&mut self, controls: &mut InspectionControls, focused: bool) {
        self.settings.host_focus(focused);
        controls.focus(focused);
    }

    /// Route a DOM keyboard event to the shared modal or resolve a host shortcut.
    pub fn keyboard(
        &mut self,
        controls: &mut InspectionControls,
        event: &web_sys::KeyboardEvent,
    ) -> Option<String> {
        let event = web_input::keyboard(event)?;
        if self.settings.is_open() {
            self.settings.keyboard(event);
            if !self.settings.is_open() {
                controls.reset();
                self.scene.hide();
            }
            return None;
        }
        if event.state != KeyState::Down || event.repeat {
            return None;
        }
        self.settings
            .applied()
            .action_for(&event)
            .map(str::to_owned)
    }

    /// Present all panels side-by-side, or one panel when active is nonnegative.
    /// Returns true while temporal history is settling or acquisition needs a retry.
    /// # Errors
    /// Rejects invalid dimensions, camera, panel or surface acquisition.
    #[must_use = "Request another frame while temporal history settles."]
    pub fn render(
        &mut self,
        controls: &mut InspectionControls,
        width: u32,
        height: u32,
        scale: f64,
    ) -> Result<bool, JsValue> {
        let output = [width, height];
        self.surface.resize(output);
        controls.sync_extent(output);
        let count = self.scene.layout().slots();
        if controls.navigation.slots() != count {
            return Err(error("camera controls and resident scene slots differ"));
        }
        let selection = controls.navigation.selection();
        if width == 0 || height == 0 || (selection == PanelSelection::All && width < count) {
            self.scene.hide();
            return Ok(false);
        }
        let layout = ComparisonLayout::new(output, count, selection).map_err(error)?;
        let camera = Camera {
            orientation: self.orientation,
            ..controls.navigation.camera()
        };
        let wireframe = controls.navigation.wireframe();
        self.scene
            .configure(&self.device, self.scene.graphics(), layout)
            .map_err(error)?;
        self.apply_pending_settings(controls, layout);
        let frame = match self.surface.acquire(&self.adapter, &self.device)? {
            Acquisition::Ready(frame) => frame,
            Acquisition::Timeout => return Ok(true),
            Acquisition::Hidden => {
                self.scene.hide();
                controls.reset();
                return Ok(false);
            }
            Acquisition::Outdated { retry } => {
                self.scene.hide();
                controls.reset();
                if retry {
                    return Ok(true);
                }
                return Err(error(
                    "canvas surface remains outdated after reconfiguration",
                ));
            }
            Acquisition::Lost => {
                self.scene.hide();
                controls.reset();
                return Ok(true);
            }
            Acquisition::Validation => return Err(error("canvas acquisition failed validation")),
        };
        let view = frame.view();
        let mut recording = Recording::new(
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let scene_frame = self
            .scene
            .encode(
                GpuContext {
                    device: &self.device,
                    queue: &self.queue,
                },
                &mut recording,
                &view,
                camera,
                wireframe,
            )
            .map_err(error)?;
        if self.settings.is_open() {
            self.settings.resize(output, scale);
            self.settings
                .draw(
                    &self.adapter,
                    &self.device,
                    &self.queue,
                    recording.encoder(),
                    &view,
                )
                .map_err(error)?;
        }
        let _ = recording.submit(&self.queue).map_err(error)?;
        frame.present(&self.queue);
        self.surface.presented();
        scene_frame
            .mark_presented(!self.settings.is_open())
            .map_err(error)
    }
}
