// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Pair scene attachments with the reconstruction resources they feed.

use anyhow::{Context, Result, ensure};

use super::{FrameReconstruction, GraphicsSettings, TemporalTuning};
use crate::{
    gpu_work::Recording,
    scene::{SceneAttachments, SceneConfig},
};

/// A scene and its corresponding reconstruction targets on one device.
///
/// Color format, render extent and sampling agree by construction. The host
/// chooses whether to retain depth for a separate motion pass or write motion
/// metadata in the scene pass itself.
#[derive(Debug)]
pub struct SceneTarget<M: Copy = ()> {
    attachments: SceneAttachments,
    reconstruction: FrameReconstruction<M>,
}

impl<M: Copy> SceneTarget<M> {
    /// Allocate the paired resources, using the scene color format and extent.
    ///
    /// The caller still selects a configuration supported by the device.
    ///
    /// # Errors
    /// Invalid or conflicting scene and graphics settings.
    pub fn new(
        device: &wgpu::Device,
        output: [u32; 2],
        settings: GraphicsSettings,
        config: SceneConfig,
        tuning: TemporalTuning,
    ) -> Result<Self> {
        ensure!(
            settings.samples == config.samples,
            "scene and reconstruction sample counts differ"
        );
        let limit = device.limits().max_texture_dimension_2d;
        let extent = settings
            .scene_extent(output, limit)
            .context("invalid scene reconstruction extent")?;
        config.validate(extent, limit)?;
        let reconstruction =
            FrameReconstruction::with_format(device, output, settings, tuning, config.color)?;
        let attachments = SceneAttachments::new(device, reconstruction.scene_extent(), config)?;
        Ok(Self {
            attachments,
            reconstruction,
        })
    }

    /// Retained depth and stencil views, when requested by the scene config.
    #[must_use = "Use these views for separate depth-derived metadata passes."]
    pub const fn attachments(&self) -> &SceneAttachments {
        &self.attachments
    }

    /// Current scene/output views, metadata and jitter.
    #[must_use = "Use reconstruction metadata corresponding to this scene."]
    pub const fn reconstruction(&self) -> &FrameReconstruction<M> {
        &self.reconstruction
    }

    /// Begin the scene pass without writing motion metadata in the fragment shader.
    /// Temporal hosts using this path must generate that metadata separately.
    pub fn begin<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        timestamps: Option<(&wgpu::QuerySet, u32)>,
    ) -> wgpu::RenderPass<'a> {
        self.attachments
            .begin(encoder, self.reconstruction.scene_color(), timestamps)
    }

    /// Begin the scene pass with a metadata attachment when the mode requires one.
    ///
    /// # Errors
    /// Rejects inconsistent multisampling for the motion attachment.
    pub fn begin_with_motion<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        timestamps: Option<(&wgpu::QuerySet, u32)>,
    ) -> Result<wgpu::RenderPass<'a>> {
        if let Some(motion) = self.reconstruction.motion() {
            self.attachments.begin_with_motion(
                encoder,
                self.reconstruction.scene_color(),
                motion,
                timestamps,
            )
        } else {
            Ok(self.begin(encoder, timestamps))
        }
    }

    /// Resolve the scene once per rendered frame after metadata generation.
    ///
    /// # Errors
    /// Rejects overlapping reconstruction recordings.
    pub fn encode<'a>(
        &'a mut self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        metadata: M,
    ) -> Result<&'a wgpu::TextureView> {
        Ok(self.reconstruction.encode(device, encoder, metadata)?)
    }

    /// Discard temporal history and reset the jitter sequence.
    pub const fn invalidate_history(&mut self) {
        self.reconstruction.invalidate_history();
    }
}
