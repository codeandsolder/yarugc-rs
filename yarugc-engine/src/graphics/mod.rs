// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared scene resolution and GPU reconstruction, before native UI composition.

mod target;
pub use target::SceneTarget;

mod depth_motion;
pub use depth_motion::{DepthMotion, DepthMotionParams};
mod grid;
pub use grid::{GridPlane, GridRenderer, GridTarget};
mod markers;
pub use markers::{MarkerRenderer, ScreenMarker};
mod present;
pub use present::ScenePresenter;
mod resolve;
pub use resolve::{
    COLOR_FORMAT, FrameReconstruction, HISTORY_DEPTH_FORMAT, MOTION_FORMAT, ReconstructionError,
    TemporalTuning,
};

/// Scene reconstruction, independent of the UI render extent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "graphics-serde",
    derive(serde::Serialize, serde::Deserialize)
)]
pub enum Reconstruction {
    /// Render at the output resolution.
    #[default]
    Native,
    /// Render above output resolution and resolve to output.
    Supersample,
    /// Temporal antialiasing at output resolution.
    TemporalAa,
    /// Temporal reconstruction from a smaller scene extent.
    TemporalUpscale,
}

impl Reconstruction {
    /// Whether this reconstruction requires per-frame motion/depth metadata.
    #[must_use = "Provide temporal metadata only for modes that consume it."]
    pub const fn is_temporal(self) -> bool {
        matches!(self, Self::TemporalAa | Self::TemporalUpscale)
    }

    /// Display name without implying a particular vendor implementation.
    #[must_use = "Display the reconstruction mode name."]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::Supersample => "SSAA",
            Self::TemporalAa => "TAA",
            Self::TemporalUpscale => "Temporal upscale",
        }
    }

    /// Supported scale percentages (per dimension, not pixel count).
    #[must_use = "Use the supported scales for the selected mode."]
    pub const fn scales(self) -> &'static [u16] {
        match self {
            Self::Native | Self::TemporalAa => &[100],
            Self::Supersample => &[125, 150, 200],
            Self::TemporalUpscale => &[50, 59, 67, 77],
        }
    }
}

/// Graphics settings to apply together at a frame boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "graphics-serde",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct GraphicsSettings {
    /// Scene reconstruction.
    pub reconstruction: Reconstruction,
    /// Internal resolution as a percentage of the output extent.
    pub scale_percent: u16,
    /// Scene multisampling count.
    pub samples: u32,
    /// Synchronize presentation with the display.
    pub vsync: bool,
}

impl Default for GraphicsSettings {
    fn default() -> Self {
        Self {
            reconstruction: Reconstruction::Native,
            scale_percent: 100,
            samples: 1,
            vsync: true,
        }
    }
}

impl GraphicsSettings {
    /// Fit a requested output into both the output and scaled scene texture limits.
    ///
    /// Maintains aspect ratio to the nearest integer pixel. The host can letterbox
    /// this output while retaining the actual window extent for UI composition.
    #[must_use = "Allocate the reconstruction output at the returned dimensions."]
    pub fn bounded_output(self, viewport: [u32; 2], limit: u32) -> Option<[u32; 2]> {
        if !self.reconstruction.scales().contains(&self.scale_percent) || limit == 0 {
            return None;
        }
        let cap = (u64::from(limit) * 100 / u64::from(self.scale_percent)).min(u64::from(limit));
        if cap == 0 {
            return None;
        }
        let largest = u64::from(viewport[0].max(viewport[1]).max(1));
        let output = viewport.map(|extent| {
            // Products are bounded by u32::MAX squared; the quotient is at most limit.
            u32::try_from(u64::from(extent) * cap.min(largest) / largest)
                .unwrap_or(limit)
                .max(1)
        });
        Some(output)
    }

    /// Calculate the actual scene extent, rounding up and rejecting device limits.
    #[must_use = "Allocate attachments at the calculated scene extent."]
    pub fn scene_extent(self, output: [u32; 2], limit: u32) -> Option<[u32; 2]> {
        if !self.reconstruction.scales().contains(&self.scale_percent) {
            return None;
        }
        let scaled = |value: u32| {
            let result = (u64::from(value) * u64::from(self.scale_percent)).div_ceil(100);
            let result = u32::try_from(result).ok()?;
            (result > 0 && result <= limit).then_some(result)
        };
        Some([scaled(output[0])?, scaled(output[1])?])
    }
}

/// Advertised by the host from its actual rendering and presentation paths.
#[derive(Clone, Debug)]
pub struct GraphicsCapabilities {
    /// Available reconstruction modes, including native rendering.
    pub reconstruction: Vec<Reconstruction>,
    /// Sample counts supported by the scene color and depth formats.
    pub samples: Vec<u32>,
    /// Whether presentation can run without synchronization.
    pub unsynchronized: bool,
}

impl Default for GraphicsCapabilities {
    fn default() -> Self {
        Self {
            reconstruction: vec![Reconstruction::Native],
            samples: vec![1],
            unsynchronized: false,
        }
    }
}

impl GraphicsCapabilities {
    /// Check the entire combination, including temporal/MSAA exclusivity.
    #[must_use = "Validate the complete configuration before applying it."]
    pub fn supports(&self, graphics: GraphicsSettings) -> bool {
        self.reconstruction.contains(&graphics.reconstruction)
            && graphics
                .reconstruction
                .scales()
                .contains(&graphics.scale_percent)
            && matches!(graphics.samples, 1 | 2 | 4 | 8 | 16)
            && self.samples.contains(&graphics.samples)
            && (graphics.samples == 1 || !graphics.reconstruction.is_temporal())
            && (graphics.vsync || self.unsynchronized)
    }
}

impl GraphicsCapabilities {
    /// Determine the modes supported by an adapter and surface.
    ///
    /// Set `motion_vectors` only if the host scene pipelines produce the
    /// reprojection metadata documented by [`FrameReconstruction`].
    #[must_use = "Advertise the modes supported by the actual device."]
    pub fn from_adapter(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        color: wgpu::TextureFormat,
        depth: wgpu::TextureFormat,
        surface: &wgpu::SurfaceCapabilities,
        motion_vectors: bool,
    ) -> Self {
        let features = device.features();
        let format_features = |format: wgpu::TextureFormat| {
            let actual = adapter.get_texture_format_features(format);
            if features.contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES) {
                actual
            } else {
                let guaranteed = format.guaranteed_format_features(features);
                wgpu::TextureFormatFeatures {
                    allowed_usages: actual.allowed_usages & guaranteed.allowed_usages,
                    flags: actual.flags & guaranteed.flags,
                }
            }
        };
        let color = format_features(color);
        let depth = format_features(depth);
        let limits = device.limits();
        let temporal = motion_vectors
            && limits.max_color_attachments >= 2
            && limits.max_color_attachment_bytes_per_sample >= 24
            && [MOTION_FORMAT, HISTORY_DEPTH_FORMAT].iter().all(|format| {
                format_features(*format).allowed_usages.contains(
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC
                        | wgpu::TextureUsages::COPY_DST,
                )
            });
        let mut reconstruction = vec![Reconstruction::Native, Reconstruction::Supersample];
        if temporal {
            reconstruction.extend([Reconstruction::TemporalAa, Reconstruction::TemporalUpscale]);
        }
        let samples = color
            .flags
            .supported_sample_counts()
            .into_iter()
            .filter(|&count| {
                depth.flags.sample_count_supported(count)
                    && (count == 1
                        || color
                            .flags
                            .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE))
            })
            .collect();
        Self {
            reconstruction,
            samples,
            unsynchronized: surface
                .present_modes
                .contains(&wgpu::PresentMode::Immediate),
        }
    }
}

impl GraphicsSettings {
    /// Select a supported surface presentation mode.
    #[must_use = "Configure the surface with a supported mode."]
    pub fn present_mode(self, surface: &wgpu::SurfaceCapabilities) -> Option<wgpu::PresentMode> {
        if self.vsync {
            return surface
                .present_modes
                .contains(&wgpu::PresentMode::Fifo)
                .then_some(wgpu::PresentMode::Fifo);
        }
        surface
            .present_modes
            .contains(&wgpu::PresentMode::Immediate)
            .then_some(wgpu::PresentMode::Immediate)
    }
}
