// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared scene attachments and presentation geometry.
//!
//! The application chooses formats, clear values and sample count. A single
//! sample renders directly to the target; multisampled rendering resolves
//! into that same target without copying the image or reading back to the CPU.
use anyhow::{Result, ensure};

/// Configuration shared by scene pipelines and their attachments.
#[derive(Clone, Copy, Debug)]
pub struct SceneConfig {
    /// Resolved color texture format.
    pub color: wgpu::TextureFormat,
    /// Depth format, including an optional stencil aspect.
    pub depth: wgpu::TextureFormat,
    /// Sample count supported by both formats on the device.
    pub samples: u32,
    /// Scene clear color.
    pub clear_color: wgpu::Color,
    /// Depth clear value (one for normal depth, zero for reverse depth).
    pub clear_depth: f32,
    /// Keep a single-sample depth texture readable for postprocessing.
    pub retain_depth: bool,
}

impl SceneConfig {
    fn validate(self, extent: [u32; 2], limit: u32) -> Result<()> {
        ensure!(
            extent.iter().all(|&n| n > 0 && n <= limit),
            "invalid scene extent"
        );
        ensure!(
            matches!(self.samples, 1 | 2 | 4 | 8 | 16),
            "invalid scene sample count"
        );
        ensure!(
            !self.retain_depth || self.samples == 1,
            "readable depth requires single sampling"
        );
        ensure!(
            !self.color.is_depth_stencil_format() && self.depth.has_depth_aspect(),
            "invalid scene attachment formats"
        );
        ensure!(
            (0.0..=1.0).contains(&self.clear_depth),
            "invalid scene depth clear"
        );
        ensure!(
            [
                self.clear_color.r,
                self.clear_color.g,
                self.clear_color.b,
                self.clear_color.a
            ]
            .iter()
            .all(|v| v.is_finite()),
            "nonfinite scene color clear"
        );
        Ok(())
    }
}

/// Reusable transient depth and optional multisample color storage.
#[derive(Debug)]
pub struct SceneAttachments {
    color: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    readable_depth: Option<wgpu::TextureView>,
    readable_stencil: Option<wgpu::TextureView>,
    config: SceneConfig,
}
impl SceneAttachments {
    /// Allocate attachments for a scene of the given extent.
    ///
    /// The caller selects renderable formats and supported multisample counts
    /// on the adapter; all pipelines must use the same configuration.
    ///
    /// # Errors
    /// Rejects invalid dimensions or structurally invalid configuration.
    pub fn new(device: &wgpu::Device, extent: [u32; 2], config: SceneConfig) -> Result<Self> {
        config.validate(extent, device.limits().max_texture_dimension_2d)?;
        let attachment = |label, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: extent[0],
                    height: extent[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: config.samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let render = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let depth_usage = if config.retain_depth {
            render | wgpu::TextureUsages::TEXTURE_BINDING
        } else {
            render
        };
        let depth = attachment("scene depth", config.depth, depth_usage);
        let aspect_view = |aspect| {
            depth.create_view(&wgpu::TextureViewDescriptor {
                aspect,
                ..Default::default()
            })
        };
        Ok(Self {
            color: (config.samples > 1).then(|| {
                attachment("scene multisample color", config.color, render)
                    .create_view(&wgpu::TextureViewDescriptor::default())
            }),
            depth: depth.create_view(&wgpu::TextureViewDescriptor::default()),
            readable_depth: config
                .retain_depth
                .then(|| aspect_view(wgpu::TextureAspect::DepthOnly)),
            readable_stencil: (config.retain_depth && config.depth.has_stencil_aspect())
                .then(|| aspect_view(wgpu::TextureAspect::StencilOnly)),
            config,
        })
    }

    /// Sampleable single-sample scene depth, if requested at allocation.
    #[must_use = "Use the retained depth for postprocessing."]
    pub const fn readable_depth(&self) -> Option<&wgpu::TextureView> {
        self.readable_depth.as_ref()
    }

    /// Sampleable stencil bits alongside depth, if the retained format has them.
    #[must_use = "Use the retained stencil for reactive masking."]
    pub const fn readable_stencil(&self) -> Option<&wgpu::TextureView> {
        self.readable_stencil.as_ref()
    }

    /// Begin a clear-and-render pass, resolving multisampled color if enabled.
    ///
    /// The target is a single-sampled render attachment of matching format and
    /// extent. The optional timestamp indices must be valid consecutive queries.
    pub fn begin<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        timestamps: Option<(&wgpu::QuerySet, u32)>,
    ) -> wgpu::RenderPass<'a> {
        self.begin_inner(encoder, target, None, timestamps)
    }

    /// Begin a single-sample scene pass with an extra motion/depth metadata
    /// target for temporal reconstruction. The metadata is cleared to zero,
    /// marking pixels without scene output as having invalid history.
    ///
    /// The caller must use single-sample scene attachments and pipelines that
    /// write the supplied metadata format at fragment output location one.
    ///
    /// # Errors
    /// Rejects multisampling; temporal metadata must not be averaged across
    /// distinct surfaces.
    pub fn begin_with_motion<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        motion: &wgpu::TextureView,
        timestamps: Option<(&wgpu::QuerySet, u32)>,
    ) -> Result<wgpu::RenderPass<'a>> {
        ensure!(
            self.color.is_none(),
            "temporal reconstruction requires single-sample scene attachments"
        );
        Ok(self.begin_inner(encoder, target, Some(motion), timestamps))
    }

    fn begin_inner<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        motion: Option<&wgpu::TextureView>,
        timestamps: Option<(&wgpu::QuerySet, u32)>,
    ) -> wgpu::RenderPass<'a> {
        let multisampled = self.color.is_some();
        let attachments = [
            Some(wgpu::RenderPassColorAttachment {
                view: self.color.as_ref().unwrap_or(target),
                resolve_target: multisampled.then_some(target),
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(self.config.clear_color),
                    store: if multisampled {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            }),
            motion.map(|view| wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            }),
        ];
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene camera pass"),
            color_attachments: &attachments[..if motion.is_some() { 2 } else { 1 }],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(self.config.clear_depth),
                    store: if self.config.retain_depth {
                        wgpu::StoreOp::Store
                    } else {
                        wgpu::StoreOp::Discard
                    },
                }),
                stencil_ops: self
                    .config
                    .depth
                    .has_stencil_aspect()
                    .then_some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0),
                        store: if self.config.retain_depth {
                            wgpu::StoreOp::Store
                        } else {
                            wgpu::StoreOp::Discard
                        },
                    }),
            }),
            occlusion_query_set: None,
            timestamp_writes: timestamps.map(|(set, start)| wgpu::RenderPassTimestampWrites {
                query_set: set,
                beginning_of_pass_write_index: Some(start),
                end_of_pass_write_index: Some(start + 1),
            }),
            multiview_mask: None,
        })
    }
}

/// A viewport in pixels inside a single presentation target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Left edge in pixels.
    pub x: f32,
    /// Top edge in pixels.
    pub y: f32,
    /// Width in pixels.
    pub width: f32,
    /// Height in pixels.
    pub height: f32,
}
impl Viewport {
    /// Maintain the source aspect ratio within the available rectangle.
    #[must_use = "Use the aspect-correct content rectangle"]
    #[expect(
        clippy::cast_precision_loss,
        reason = "device texture dimensions fit exactly in f32"
    )]
    pub fn letterbox(surface: [u32; 2], source: [u32; 2]) -> Self {
        let [sw, sh] = surface.map(|v| v as f32);
        let aspect = source[0] as f32 / source[1] as f32;
        let (width, height) = if sw / sh > aspect {
            (sh * aspect, sh)
        } else {
            (sw, sw / aspect)
        };
        Self {
            x: (sw - width) * 0.5,
            y: (sh - height) * 0.5,
            width,
            height,
        }
    }

    /// Fit a picture-in-picture window inside the foreground rectangle.
    /// At most a third of either dimension, with a proportional inset.
    #[must_use = "Apply this viewport only to the popup draw"]
    #[expect(
        clippy::cast_precision_loss,
        reason = "device texture dimensions fit exactly in f32"
    )]
    pub fn corner(self, source: [u32; 2]) -> Self {
        let aspect = source[0] as f32 / source[1] as f32;
        let width = (self.width / 3.0).min(self.height / 3.0 * aspect);
        let inset = self.width.min(self.height) * 0.025;
        Self {
            x: self.x + inset,
            y: self.y + inset,
            width,
            height: width / aspect,
        }
    }

    /// Set this viewport on an active render pass.
    pub fn apply(self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_viewport(self.x, self.y, self.width, self.height, 0.0, 1.0);
    }
}

/// Shared texture/sampler ABI used by scene texture and presentation binds.
#[must_use = "Use the binding layout for the source texture pipeline"]
pub fn source_texture_layout(
    device: &wgpu::Device,
    sampler_visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene source texture layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: sampler_visibility,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_validates_before_allocation() {
        let config = SceneConfig {
            color: wgpu::TextureFormat::Rgba8UnormSrgb,
            depth: wgpu::TextureFormat::Depth24Plus,
            samples: 4,
            clear_color: wgpu::Color::BLACK,
            clear_depth: 1.0,
            retain_depth: false,
        };
        assert!(config.validate([8, 8], 16).is_ok(), "valid scene rejected");
        assert!(
            config.validate([0, 8], 16).is_err(),
            "empty extent accepted"
        );
        assert!(
            config.validate([8, 17], 16).is_err(),
            "oversized extent accepted"
        );
        assert!(
            SceneConfig {
                samples: 3,
                ..config
            }
            .validate([8, 8], 16)
            .is_err(),
            "invalid samples accepted"
        );
        assert!(
            SceneConfig {
                depth: config.color,
                ..config
            }
            .validate([8, 8], 16)
            .is_err(),
            "color as depth accepted"
        );
        assert!(
            SceneConfig {
                clear_depth: f32::NAN,
                ..config
            }
            .validate([8, 8], 16)
            .is_err(),
            "NaN depth accepted"
        );
        assert!(
            SceneConfig {
                samples: 1,
                clear_depth: 0.0,
                ..config
            }
            .validate([8, 8], 16)
            .is_ok(),
            "single-sample reverse depth rejected"
        );
    }

    #[test]
    fn corner_stays_inside_letterboxed_foreground() {
        let foreground = Viewport::letterbox([1920, 1080], [1000, 1000]);
        let popup = foreground.corner([480, 270]);
        assert!(popup.x > foreground.x && popup.y > foreground.y);
        assert!(popup.x + popup.width < foreground.x + foreground.width);
        assert!(popup.y + popup.height < foreground.y + foreground.height);
        assert!((popup.width / popup.height - 16.0 / 9.0).abs() < 1e-6);
    }
}
