// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use masonry_core::core::{
    ScrollDelta, TextEvent,
    keyboard::{Code, Key, KeyState, KeyboardEvent, Modifiers},
};
use masonry_core::dpi::PhysicalPosition;
use masonry_core::parley::fontique::{FallbackKey, Script};
use masonry_core::peniko::Blob;
use masonry_imaging::texture_render::Backend;
use std::sync::Arc;
use wasm_bindgen::prelude::*;
use yarugc::{
    graphics::{FrameReconstruction, GraphicsCapabilities, GraphicsSettings, ScenePresenter},
    settings::{Binding, Settings, SettingsEditor, SettingsOverlay, SettingsTheme, Shortcut},
};
use yarugc_engine::{
    inspection::{Camera, InspectionFrame, InspectionMesh, InspectionRenderer, Orientation},
    scene::SceneConfig,
};

use crate::reconstruction::{Panel, temporal};

pub(crate) fn error(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

const PALETTE: [[f32; 3]; 3] = [[0.56, 0.70, 0.89], [0.33, 0.82, 0.72], [0.72, 0.59, 0.92]];
const BACKGROUND: wgpu::Color = wgpu::Color {
    r: 0.034,
    g: 0.045,
    b: 0.061,
    a: 1.,
};

#[derive(Debug)]
struct Scene {
    renderer: InspectionRenderer,
    presenter: ScenePresenter,
    config: SceneConfig,
    graphics: GraphicsSettings,
    panels: Vec<Panel>,
    output: [u32; 2],
    active: i32,
    settle: u8,
    previous_state: Option<[u32; 5]>,
    previous_wireframe: bool,
}

impl Scene {
    fn build_panels(
        &self,
        device: &wgpu::Device,
        graphics: GraphicsSettings,
        output: [u32; 2],
        active: i32,
        count: u32,
    ) -> Result<Vec<Panel>, JsValue> {
        let count = if active >= 0 { 1 } else { count };
        let config = SceneConfig {
            samples: graphics.samples,
            ..self.config
        };
        (0..count)
            .map(|i| {
                let left = output[0] * i / count;
                let right = output[0] * (i + 1) / count;
                Panel::new(
                    device,
                    &self.presenter,
                    graphics,
                    config,
                    left,
                    [right - left, output[1]],
                )
            })
            .collect()
    }

    fn configure(
        &mut self,
        device: &wgpu::Device,
        graphics: GraphicsSettings,
        output: [u32; 2],
        active: i32,
        count: u32,
    ) -> Result<(), JsValue> {
        let panels = self.build_panels(device, graphics, output, active, count)?;
        if graphics.samples != self.graphics.samples
            || temporal(graphics) != temporal(self.graphics)
        {
            self.config.samples = graphics.samples;
            self.renderer
                .configure(device, self.config, temporal(graphics));
        }
        self.panels = panels;
        self.graphics = graphics;
        self.output = output;
        self.active = active;
        self.invalidate();
        Ok(())
    }

    fn invalidate(&mut self) {
        for panel in &mut self.panels {
            panel.invalidate();
        }
        self.settle = 16;
        self.previous_state = None;
    }
}

#[derive(Clone, Copy)]
struct PanelFrame {
    camera: Camera,
    wireframe: bool,
    start: usize,
}

impl Scene {
    fn encode_panels(
        &mut self,
        queue: &wgpu::Queue,
        meshes: &[Option<InspectionMesh>],
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        frame: PanelFrame,
    ) -> Result<(), JsValue> {
        for (i, panel) in self.panels.iter_mut().enumerate() {
            let index = frame.start + i;
            let mesh = meshes.get(index).and_then(Option::as_ref);
            let viewport = panel.render_viewport();
            if let Some(mesh) = mesh {
                InspectionRenderer::prepare(
                    queue,
                    mesh,
                    InspectionFrame {
                        camera: frame.camera,
                        previous: panel.previous,
                        aspect: panel.viewport.width / panel.viewport.height,
                        jitter_ndc: panel.jitter(),
                        color: PALETTE[index % PALETTE.len()],
                        wireframe: frame.wireframe,
                    },
                )
                .map_err(error)?;
            }
            {
                let mut pass = if let Some(motion) = panel.reconstruction.motion() {
                    panel
                        .attachments
                        .begin_with_motion(
                            encoder,
                            panel.reconstruction.scene_color(),
                            motion,
                            None,
                        )
                        .map_err(error)?
                } else {
                    panel
                        .attachments
                        .begin(encoder, panel.reconstruction.scene_color(), None)
                };
                if let Some(mesh) = mesh {
                    self.renderer.draw(&mut pass, mesh, viewport);
                }
            }
            panel.reconstruction.encode(queue, encoder);
            panel.previous = Some(frame.camera);
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("inspection comparison presentation"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(BACKGROUND),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            for panel in &self.panels {
                panel.viewport.apply(&mut pass);
                if let Some(binding) = panel.bindings.get(panel.reconstruction.output_index()) {
                    self.presenter.draw(&mut pass, binding);
                }
            }
        }
        Ok(())
    }
}

/// Single WebGPU surface with independently retained comparison meshes.
#[wasm_bindgen]
#[derive(Debug)]
pub struct InspectionViewport {
    surface: wgpu::Surface<'static>,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    scene: Scene,
    meshes: Vec<Option<InspectionMesh>>,
    orientation: Orientation,
    settings: SettingsOverlay,
    settings_open: bool,
    updated_settings: Option<String>,
}

fn camera(state: &[f32], orientation: Orientation) -> Result<Camera, JsValue> {
    let &[yaw, pitch, zoom, x, y] = state else {
        return Err(error("expected five camera values"));
    };
    Ok(Camera {
        yaw,
        pitch,
        zoom,
        pan: [x, y],
        orientation,
    })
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

fn create_scene(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    graphics: GraphicsSettings,
    extent: [u32; 2],
    panels: u32,
) -> Result<Scene, JsValue> {
    let scene_config = SceneConfig {
        color: FrameReconstruction::COLOR_FORMAT,
        depth: wgpu::TextureFormat::Depth24Plus,
        samples: graphics.samples,
        clear_color: BACKGROUND,
        clear_depth: 1.,
        retain_depth: false,
    };
    let mut scene = Scene {
        renderer: InspectionRenderer::new(device, scene_config, temporal(graphics)),
        presenter: ScenePresenter::new(device, format),
        config: scene_config,
        graphics,
        panels: Vec::new(),
        output: extent,
        active: -1,
        settle: 16,
        previous_state: None,
        previous_wireframe: false,
    };
    scene.configure(device, graphics, extent, -1, panels)?;
    Ok(scene)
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
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
        .map_err(error)?;
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        })
        .await
        .map_err(error)?;
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
        .map_err(error)?;
    let config = surface
        .get_default_config(&adapter, extent[0], extent[1])
        .ok_or_else(|| error("no surface configuration"))?;
    surface.configure(&device, &config);
    let mut capabilities = GraphicsCapabilities::from_adapter(
        &adapter,
        &device,
        FrameReconstruction::COLOR_FORMAT,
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
    let scene = create_scene(&device, config.format, graphics, extent, panels)?;
    let mut fonts = masonry_core::app::empty_font_context();
    let font: &[u8] =
        include_bytes!("../../masonry_testing/resources/fonts/roboto/Roboto-Regular.ttf");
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
    let meshes = std::iter::repeat_with(|| None)
        .take(panels as usize)
        .collect();
    Ok(InspectionViewport {
        surface,
        adapter,
        device,
        queue,
        config,
        scene,
        meshes,
        orientation: Orientation::IDENTITY,
        settings,
        settings_open: false,
        updated_settings,
    })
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
        self.orientation = Orientation::from_rows([*first, *second, *third]).map_err(error)?;
        self.scene.invalidate();
        Ok(())
    }

    /// Replace one panel's resident mesh.
    /// # Errors
    /// Rejects invalid panel indices or geometry streams.
    pub fn set_mesh(
        &mut self,
        panel: usize,
        stream: &[f32],
        ids: &[u32],
        groups: u32,
    ) -> Result<(), JsValue> {
        let slot = self
            .meshes
            .get_mut(panel)
            .ok_or_else(|| error("invalid panel"))?;
        *slot = if ids.is_empty() && stream.is_empty() {
            None
        } else {
            Some(
                self.scene
                    .renderer
                    .upload(&self.device, stream, ids, groups)
                    .map_err(error)?,
            )
        };
        self.scene.invalidate();
        Ok(())
    }

    /// Release all uploaded geometry.
    pub fn clear(&mut self) {
        self.meshes.fill_with(|| None);
        self.scene.invalidate();
    }

    /// Update the selection flags of a panel.
    pub fn select(&mut self, panel: usize, groups: &[u32]) {
        if let Some(Some(mesh)) = self.meshes.get_mut(panel) {
            mesh.select(&self.queue, groups);
            self.scene.invalidate();
        }
    }

    /// Return the frontmost group at normalized device coordinates.
    /// # Errors
    /// Rejects malformed camera state.
    #[must_use = "The returned group identifies the visible selection."]
    pub fn pick(
        &self,
        panel: usize,
        aspect: f32,
        px: f32,
        py: f32,
        state: &[f32],
    ) -> Result<u32, JsValue> {
        let camera = camera(state, self.orientation)?;
        Ok(self
            .meshes
            .get(panel)
            .and_then(Option::as_ref)
            .map_or(0, |mesh| mesh.pick(camera, aspect, [px, py])))
    }

    /// Show or hide the shared modal settings window.
    pub fn set_settings_open(&mut self, open: bool) {
        self.settings_open = open;
        if open {
            self.settings.focus();
        } else {
            self.settings.cancel();
        }
    }

    /// Whether the settings modal owns input.
    #[must_use = "Route host input according to modal visibility."]
    pub fn settings_open(&self) -> bool {
        self.settings_open
    }

    /// Return the normalized startup snapshot and each subsequently accepted configuration.
    pub fn take_settings_update(&mut self) -> Option<String> {
        self.updated_settings.take()
    }

    /// Forward mouse motion in canvas physical pixels.
    pub fn settings_cursor(&mut self, x: f64, y: f64) {
        if self.settings_open {
            self.settings.cursor(x, y);
        }
    }

    /// Forward primary clicks while the settings modal is open.
    pub fn settings_click(&mut self, pressed: bool) {
        if self.settings_open {
            self.settings.click(pressed);
        }
    }

    /// Forward scroll in physical pixels.
    pub fn settings_scroll(&mut self, x: f64, y: f64) {
        if self.settings_open {
            self.settings
                .scroll(ScrollDelta::PixelDelta(PhysicalPosition::new(x, y)));
        }
    }

    /// Cancel held pointer contacts without blurring the settings window.
    pub fn settings_cancel_pointers(&mut self) {
        if self.settings_open {
            self.settings.cancel_pointers();
        }
    }

    /// Forward host focus changes independently of modal visibility.
    pub fn settings_focus(&mut self, focused: bool) {
        if self.settings_open {
            if focused {
                self.settings.focus();
            } else {
                self.settings.cancel();
            }
        }
    }

    /// Dispatch an ordinary DOM keyboard event to the native settings overlay,
    /// or return the host action ID for a bound shortcut. Modifier bits are
    /// Shift=1, Control=2, Alt=4, Meta=8, AltGraph=16.
    pub fn keyboard(
        &mut self,
        code: &str,
        key: &str,
        pressed: bool,
        repeat: bool,
        modifiers: u8,
    ) -> Option<String> {
        let code = code.parse::<Code>().ok()?;
        let mut flags = Modifiers::empty();
        for (bit, flag) in [
            (1, Modifiers::SHIFT),
            (2, Modifiers::CONTROL),
            (4, Modifiers::ALT),
            (8, Modifiers::META),
            (16, Modifiers::ALT_GRAPH),
        ] {
            if modifiers & bit != 0 {
                flags.insert(flag);
            }
        }
        let event = KeyboardEvent {
            code,
            key: key.parse::<Key>().unwrap_or(Key::Named(
                masonry_core::core::keyboard::NamedKey::Unidentified,
            )),
            state: if pressed {
                KeyState::Down
            } else {
                KeyState::Up
            },
            modifiers: flags,
            repeat,
            ..Default::default()
        };
        if self.settings_open {
            if code == Code::Escape
                && pressed
                && !repeat
                && !self.settings.window().editor().capturing()
            {
                self.set_settings_open(false);
            } else {
                self.settings.text(&TextEvent::Keyboard(event));
            }
            return None;
        }
        if !pressed || repeat {
            return None;
        }
        self.settings
            .window()
            .editor()
            .applied()
            .action_for(&event)
            .map(str::to_owned)
    }

    /// Present all panels side-by-side, or one panel when active is nonnegative.
    /// Returns true while temporal history is still settling.
    /// # Errors
    /// Rejects invalid dimensions, camera, panel or surface acquisition.
    #[must_use = "Request another frame while temporal history settles."]
    pub fn render(
        &mut self,
        width: u32,
        height: u32,
        state: &[f32],
        wireframe: bool,
        active: i32,
        scale: f64,
    ) -> Result<bool, JsValue> {
        if width == 0 || height == 0 {
            return Ok(false);
        }
        let limit = self.device.limits().max_texture_dimension_2d.min(1 << 24);
        if width > limit || height > limit {
            return Err(error("viewport exceeds device dimensions"));
        }
        let count = u32::try_from(self.meshes.len()).map_err(error)?;
        let start = if let Ok(index) = usize::try_from(active) {
            if index >= self.meshes.len() {
                return Err(error("invalid active panel"));
            }
            index
        } else {
            0
        };
        if active < 0 && width < count {
            return Ok(false);
        }
        let output = [width, height];
        let camera = camera(state, self.orientation)?;
        let state_bits: [u32; 5] = [
            camera.yaw,
            camera.pitch,
            camera.zoom,
            camera.pan[0],
            camera.pan[1],
        ]
        .map(f32::to_bits);
        if self.scene.output != output || self.scene.active != active {
            self.scene
                .configure(&self.device, self.scene.graphics, output, active, count)?;
        }
        if width != self.config.width || height != self.config.height {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
        let scene = &mut self.scene;
        let device = &self.device;
        let updated = &mut self.updated_settings;
        self.settings.window().apply_pending(|settings| {
            let serialized = serde_json::to_string(settings).map_err(|e| e.to_string())?;
            if settings.graphics != scene.graphics {
                scene
                    .configure(device, settings.graphics, output, active, count)
                    .map_err(|e| {
                        e.as_string()
                            .unwrap_or_else(|| "invalid graphics settings".into())
                    })?;
            }
            *updated = Some(serialized);
            Ok(())
        });
        if self.settings.window().take_close_request() {
            self.set_settings_open(false);
        }
        if self.scene.previous_wireframe != wireframe {
            self.scene.invalidate();
        }
        if self.scene.previous_state != Some(state_bits) {
            self.scene.settle = 16;
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            other => return Err(error(format!("surface acquisition: {other:?}"))),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.scene.encode_panels(
            &self.queue,
            &self.meshes,
            &mut encoder,
            &view,
            PanelFrame {
                camera,
                wireframe,
                start,
            },
        )?;
        if self.settings_open {
            self.settings.resize(output, scale);
            self.settings
                .draw(
                    &self.adapter,
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    &view,
                )
                .map_err(error)?;
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(frame);
        self.scene.previous_state = Some(state_bits);
        self.scene.previous_wireframe = wireframe;
        self.scene.settle = self.scene.settle.saturating_sub(1);
        Ok(temporal(self.scene.graphics) && self.scene.settle > 0)
    }
}
