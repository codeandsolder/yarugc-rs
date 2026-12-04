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
        placement: Viewport,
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
        let viewport = placement.fit(output).map_err(error)?;
        Ok(Self {
            reconstruction,
            attachments,
            previous: None,
            bindings,
            viewport,
        })
    }

    pub(crate) const fn invalidate(&mut self) {
        self.reconstruction.invalidate_history();
        self.previous = None;
    }

    pub(crate) fn render_viewport(&self) -> Result<Viewport, JsValue> {
        let extent = self.reconstruction.scene_extent();
        Viewport::letterbox(extent, extent).map_err(error)
    }

    pub(crate) fn jitter(&self, view: Viewport) -> [f32; 2] {
        let [_, _, width, height] = view.rect();
        let [x, y] = self.reconstruction.jitter_pixels();
        [2. * x / width, -2. * y / height]
    }
}

pub(crate) const fn temporal(graphics: GraphicsSettings) -> bool {
    matches!(
        graphics.reconstruction,
        Reconstruction::TemporalAa | Reconstruction::TemporalUpscale
    )
}
