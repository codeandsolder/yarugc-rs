// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::{cell::Cell, rc::Rc};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{future_to_promise, js_sys::Promise};
use yarugc_engine::{
    inspection::{Camera, InspectionMesh, InspectionRenderer, Orientation, PickQuery},
    scene::{SceneAttachments, SceneConfig, Viewport},
};

fn error(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

/// Single WebGPU surface with independently retained comparison meshes.
#[wasm_bindgen]
#[derive(Debug)]
pub struct InspectionViewport {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    scene: SceneConfig,
    attachments: SceneAttachments,
    renderer: InspectionRenderer,
    meshes: Vec<Option<InspectionMesh>>,
    orientation: Orientation,
    selection_epoch: Rc<Cell<u64>>,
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

/// Create a WebGPU-backed comparison viewport.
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
) -> Result<InspectionViewport, JsValue> {
    console_error_panic_hook::set_once();
    if !(1..=16).contains(&panels) {
        return Err(error("invalid panel count"));
    }
    let extent = [canvas.width().max(1), canvas.height().max(1)];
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
    let scene = SceneConfig {
        color: config.format,
        depth: wgpu::TextureFormat::Depth24Plus,
        samples: 4,
        clear_color: wgpu::Color {
            r: 0.034,
            g: 0.045,
            b: 0.061,
            a: 1.,
        },
        clear_depth: 1.,
    };
    let attachments = SceneAttachments::new(&device, extent, scene).map_err(error)?;
    let renderer = InspectionRenderer::new(&device, scene).map_err(error)?;
    let meshes = std::iter::repeat_with(|| None)
        .take(panels as usize)
        .collect();
    Ok(InspectionViewport {
        surface,
        device,
        queue,
        config,
        scene,
        attachments,
        renderer,
        meshes,
        orientation: Orientation::IDENTITY,
        selection_epoch: Rc::new(Cell::new(0)),
    })
}

impl InspectionViewport {
    fn invalidate_pick(&self) {
        self.selection_epoch
            .set(self.selection_epoch.get().wrapping_add(1));
    }
}

#[wasm_bindgen]
impl InspectionViewport {
    /// Orient all comparison meshes around their common physical center.
    ///
    /// # Errors
    /// The nine row-major floats must describe a finite proper rotation.
    pub fn set_orientation(&mut self, rows: &[f32]) -> Result<(), JsValue> {
        let ([first, second, third], []) = rows.as_chunks::<3>() else {
            return Err(error("expected nine orientation values"));
        };
        self.orientation = Orientation::from_rows([*first, *second, *third]).map_err(error)?;
        self.invalidate_pick();
        Ok(())
    }

    /// Replace one panel's resident mesh.
    ///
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
                self.renderer
                    .upload(&self.device, stream, ids, groups)
                    .map_err(error)?,
            )
        };
        self.invalidate_pick();
        Ok(())
    }

    /// Release all uploaded geometry.
    pub fn clear(&mut self) {
        self.meshes.iter_mut().for_each(|slot| *slot = None);
        self.invalidate_pick();
    }

    /// Update the selection flags of a panel.
    pub fn select(&mut self, panel: usize, groups: &[u32]) {
        self.invalidate_pick();
        if let Some(Some(mesh)) = self.meshes.get_mut(panel) {
            mesh.select(&self.queue, groups);
        }
    }

    /// Resolve the visible group asynchronously. Zero denotes a miss;
    /// undefined denotes a superseded selection or replaced geometry.
    /// The promise owns its staging map and never borrows the viewport across
    /// the await, so subsequent frames and mesh uploads can continue.
    ///
    /// # Errors
    /// Rejects invalid camera state, panel or GPU mapping failure.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Framebuffer dimensions fit exactly in f32."
    )]
    pub fn pick(
        &self,
        panel: usize,
        aspect: f32,
        px: f32,
        py: f32,
        state: &[f32],
    ) -> Result<Promise, JsValue> {
        let camera = camera(state, self.orientation)?;
        let slot = self
            .meshes
            .get(panel)
            .ok_or_else(|| error("invalid panel"))?;
        self.invalidate_pick();
        let Some(mesh) = slot else {
            return Ok(Promise::resolve(&JsValue::from(0_u32)));
        };
        let height = self.config.height as f32;
        let query = PickQuery {
            extent: [(aspect * height).round(), height],
            ndc: [px, py],
        };
        let pending = self
            .renderer
            .request_pick(&self.device, &self.queue, mesh, camera, query)
            .map_err(error)?;
        let epoch = Rc::clone(&self.selection_epoch);
        let requested = epoch.get();
        Ok(future_to_promise(async move {
            let result = pending.read().await;
            if epoch.get() == requested {
                result.map(JsValue::from).map_err(error)
            } else {
                Ok(JsValue::UNDEFINED)
            }
        }))
    }

    /// Present all panels side-by-side, or one panel when active is nonnegative.
    ///
    /// # Errors
    /// Rejects invalid dimensions, camera, panel or surface acquisition.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Viewport dimensions and offsets are checked to be exactly representable in f32."
    )]
    pub fn render(
        &mut self,
        width: u32,
        height: u32,
        state: &[f32],
        wireframe: bool,
        active: i32,
    ) -> Result<(), JsValue> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let limit = self.device.limits().max_texture_dimension_2d.min(1 << 24);
        if width > limit || height > limit {
            return Err(error("viewport exceeds device dimensions"));
        }
        if width != self.config.width || height != self.config.height {
            self.attachments =
                SceneAttachments::new(&self.device, [width, height], self.scene).map_err(error)?;
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
        let indices = if let Ok(index) = usize::try_from(active) {
            if index >= self.meshes.len() {
                return Err(error("invalid active panel"));
            }
            index..index + 1
        } else {
            0..self.meshes.len()
        };
        let count = u32::try_from(indices.len()).map_err(error)?;
        if width < count {
            return Ok(());
        }
        let camera = camera(state, self.orientation)?;
        let palette = [[0.56, 0.70, 0.89], [0.33, 0.82, 0.72], [0.72, 0.59, 0.92]];
        let panel_viewport = |i: u32| {
            let left = width * i / count;
            let right = width * (i + 1) / count;
            Viewport {
                x: left as f32,
                y: 0.,
                width: (right - left) as f32,
                height: height as f32,
            }
        };
        let draw_panels = || {
            indices.clone().zip(0..count).filter_map(|(index, i)| {
                self.meshes[index]
                    .as_ref()
                    .map(|mesh| (index, mesh, panel_viewport(i)))
            })
        };
        for (index, mesh, viewport) in draw_panels() {
            InspectionRenderer::prepare(
                &self.queue,
                mesh,
                camera,
                viewport.width / viewport.height,
                palette[index % palette.len()],
                wireframe,
            )
            .map_err(error)?;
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
        {
            let mut pass = self.attachments.begin(&mut encoder, &view, None);
            for (_, mesh, viewport) in draw_panels() {
                self.renderer.draw(&mut pass, mesh, viewport);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(frame);
        Ok(())
    }
}
