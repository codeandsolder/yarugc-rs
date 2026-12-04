// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::{cell::Cell, rc::Rc};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{
    future_to_promise,
    js_sys::{Array, Promise},
};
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
    presented: Option<PresentedFrame>,
}

#[derive(Debug, PartialEq)]
struct PresentedFrame {
    camera: Camera,
    panels: Vec<(usize, Viewport)>,
}

impl PresentedFrame {
    fn pick(&self, point: [f64; 2]) -> Option<(usize, PickQuery)> {
        self.panels.iter().find_map(|&(panel, viewport)| {
            PickQuery::at_pixel(viewport, point).map(|query| (panel, query))
        })
    }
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
    let (device, queue) = yarugc_engine::device::DeviceRequest::default()
        .open(&adapter)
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
        presented: None,
    })
}

impl InspectionViewport {
    fn invalidate_frame(&mut self) {
        self.presented = None;
        self.invalidate_pick();
    }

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
        self.invalidate_frame();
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
        self.invalidate_frame();
        Ok(())
    }

    /// Release all uploaded geometry.
    pub fn clear(&mut self) {
        self.meshes.iter_mut().for_each(|slot| *slot = None);
        self.invalidate_frame();
    }

    /// Update the selection flags of a panel.
    pub fn select(&mut self, panel: usize, groups: &[u32]) {
        self.invalidate_pick();
        if let Some(Some(mesh)) = self.meshes.get_mut(panel) {
            mesh.select(&self.queue, groups);
        }
    }

    /// Pick the displayed framebuffer pixel asynchronously.
    ///
    /// Resolves to a pair of panel index and group ID (zero for a miss).
    /// Resolves to undefined when the frame is absent, the pointer is
    /// outside, or the query is superseded. The promise owns its staging
    /// map and does not borrow the viewport across the await.
    ///
    /// # Errors
    /// Reports GPU query setup or mapping failure.
    pub fn pick(&self, x: f64, y: f64) -> Result<Promise, JsValue> {
        self.invalidate_pick();
        let Some((frame, panel, query)) = self.presented.as_ref().and_then(|frame| {
            frame
                .pick([x, y])
                .map(|(panel, query)| (frame, panel, query))
        }) else {
            return Ok(Promise::resolve(&JsValue::UNDEFINED));
        };
        let panel_id = u32::try_from(panel).map_err(error)?;
        let hit = move |group: u32| -> JsValue {
            Array::of2(&JsValue::from(panel_id), &JsValue::from(group)).into()
        };
        let pending = self.meshes[panel]
            .as_ref()
            .map(|mesh| {
                self.renderer
                    .request_pick(&self.device, &self.queue, mesh, frame.camera, query)
            })
            .transpose()
            .map_err(error)?;
        let epoch = Rc::clone(&self.selection_epoch);
        let requested = epoch.get();
        Ok(future_to_promise(async move {
            let result = match pending {
                Some(pending) => pending.read().await,
                None => Ok(0),
            };
            if epoch.get() == requested {
                result.map(hit).map_err(error)
            } else {
                Ok(JsValue::UNDEFINED)
            }
        }))
    }

    /// Present all panels side-by-side, or one panel when active is nonnegative.
    ///
    /// # Errors
    /// Rejects invalid dimensions, camera, panel or surface acquisition.
    pub fn render(
        &mut self,
        width: u32,
        height: u32,
        state: &[f32],
        wireframe: bool,
        active: i32,
    ) -> Result<(), JsValue> {
        if width == 0 || height == 0 {
            self.invalidate_frame();
            return Ok(());
        }
        let limit = self.device.limits().max_texture_dimension_2d.min(1 << 24);
        if width > limit || height > limit {
            return Err(error("viewport exceeds device dimensions"));
        }
        if width != self.config.width || height != self.config.height {
            self.invalidate_frame();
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
            self.invalidate_frame();
            return Ok(());
        }
        let camera = camera(state, self.orientation)?;
        let palette = [[0.56, 0.70, 0.89], [0.33, 0.82, 0.72], [0.72, 0.59, 0.92]];
        let panels = indices
            .zip(0..count)
            .map(|(index, i)| {
                Viewport::horizontal_panel([width, height], count, i)
                    .map(|viewport| (index, viewport))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        let presented = PresentedFrame { camera, panels };
        for &(index, viewport) in &presented.panels {
            if let Some(mesh) = self.meshes[index].as_ref() {
                InspectionRenderer::prepare(
                    &self.queue,
                    mesh,
                    camera,
                    viewport.aspect(),
                    palette[index % palette.len()],
                    wireframe,
                )
                .map_err(error)?;
            }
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
            for &(index, viewport) in &presented.panels {
                if let Some(mesh) = self.meshes[index].as_ref() {
                    self.renderer.draw(&mut pass, mesh, viewport);
                }
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(frame);
        if self.presented.as_ref() != Some(&presented) {
            self.invalidate_pick();
        }
        self.presented = Some(presented);
        Ok(())
    }
}
