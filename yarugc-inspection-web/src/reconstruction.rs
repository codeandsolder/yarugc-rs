// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use wasm_bindgen::JsValue;
use yarugc::graphics::{
    FrameReconstruction, GraphicsSettings, Reconstruction, ScenePresenter, TemporalTuning,
};
use yarugc_engine::{
    inspection::Camera,
    scene::{SceneAttachments, SceneConfig, Viewport},
};

use crate::browser::error;

/// Each panel owns independent temporal history and exact output dimensions.
#[derive(Debug)]
pub(crate) struct Panel {
    pub(crate) reconstruction: FrameReconstruction,
    pub(crate) attachments: SceneAttachments,
    pub(crate) previous: Option<Camera>,
    pub(crate) bindings: Vec<wgpu::BindGroup>,
    pub(crate) viewport: Viewport,
}

impl Panel {
    pub(crate) fn new(
        device: &wgpu::Device,
        presenter: &ScenePresenter,
        graphics: GraphicsSettings,
        scene: SceneConfig,
        left: u32,
        extent: [u32; 2],
    ) -> Result<Self, JsValue> {
        let output = graphics
            .bounded_output(extent, device.limits().max_texture_dimension_2d)
            .ok_or_else(|| error("invalid reconstruction dimensions"))?;
        let reconstruction = FrameReconstruction::new(
            device,
            output,
            graphics,
            TemporalTuning {
                depth_relative_tolerance: 0.001,
                ..Default::default()
            },
        )
        .map_err(error)?;
        let attachments =
            SceneAttachments::new(device, reconstruction.scene_extent(), scene).map_err(error)?;
        let bindings = reconstruction
            .output_views()
            .map(|view| presenter.bind(device, view))
            .collect();
        let mut viewport = Viewport::letterbox(extent, output);
        #[expect(
            clippy::cast_precision_loss,
            reason = "validated texture extents fit exactly in f32"
        )]
        let offset = left as f32;
        viewport.x += offset;
        Ok(Self {
            reconstruction,
            attachments,
            previous: None,
            bindings,
            viewport,
        })
    }

    pub(crate) fn invalidate(&mut self) {
        self.reconstruction.invalidate_history();
        self.previous = None;
    }

    pub(crate) fn render_viewport(&self) -> Viewport {
        #[expect(
            clippy::cast_precision_loss,
            reason = "validated texture extents fit exactly in f32"
        )]
        let [width, height] = self.reconstruction.scene_extent().map(|n| n as f32);
        Viewport {
            x: 0.,
            y: 0.,
            width,
            height,
        }
    }

    pub(crate) fn jitter(&self) -> [f32; 2] {
        let view = self.render_viewport();
        let [x, y] = self.reconstruction.jitter_pixels();
        [2. * x / view.width, -2. * y / view.height]
    }
}

pub(crate) fn temporal(graphics: GraphicsSettings) -> bool {
    matches!(
        graphics.reconstruction,
        Reconstruction::TemporalAa | Reconstruction::TemporalUpscale
    )
}
