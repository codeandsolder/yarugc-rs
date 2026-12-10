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
    /// Retain the original depth samples for postprocessing.
    pub retain_depth: bool,
    /// Retain original color samples for a host postprocess writing the resolve target.
    pub postprocess_color: bool,
}

impl SceneConfig {
    pub(crate) fn validate(self, extent: [u32; 2], limit: u32) -> Result<()> {
        ensure!(
            extent.iter().all(|&n| n > 0 && n <= limit),
            "invalid scene extent"
        );
        ensure!(
            matches!(self.samples, 1 | 2 | 4 | 8 | 16),
            "invalid scene sample count"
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
                texture_binding_view_dimension: None,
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
            color: (config.samples > 1 || config.postprocess_color).then(|| {
                let usage = if config.postprocess_color {
                    render | wgpu::TextureUsages::TEXTURE_BINDING
                } else {
                    render
                };
                attachment("scene input color", config.color, usage)
                    .create_view(&wgpu::TextureViewDescriptor::default())
            }),
            depth: depth.create_view(&wgpu::TextureViewDescriptor::default()),
            readable_depth: config
                .retain_depth
                .then(|| aspect_view(wgpu::TextureAspect::DepthOnly)),
            readable_stencil: (config.retain_depth
                && config.samples == 1
                && config.depth.has_stencil_aspect())
            .then(|| aspect_view(wgpu::TextureAspect::StencilOnly)),
            config,
        })
    }

    /// Original scene color samples, when host postprocessing is configured.
    /// The host must write the final single-sample target before reconstruction.
    #[must_use = "Use this view as input to the host postprocess."]
    pub fn postprocess_color(&self) -> Option<&wgpu::TextureView> {
        self.color
            .as_ref()
            .filter(|_| self.config.postprocess_color)
    }

    /// Sampleable original scene depth, if requested at allocation.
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
    /// With host postprocessing, the original color is stored instead and the
    /// host is responsible for writing the target before reconstruction.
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
            self.config.samples == 1,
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
        let resolve_color = self.config.samples > 1 && !self.config.postprocess_color;
        let attachments = [
            Some(wgpu::RenderPassColorAttachment {
                view: self.color.as_ref().unwrap_or(target),
                resolve_target: resolve_color.then_some(target),
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(self.config.clear_color),
                    store: if resolve_color {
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
                        store: if self.readable_stencil.is_some() {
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

/// A validated, positive viewport in pixels inside a presentation target.
///
/// Integer target coordinates are exact up to the binary32 pixel limit.
/// Aspect fitting and subdivision use host precision until the final
/// inward-bounded conversion to the GPU viewport ABI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    rect: [f32; 4],
}

fn surface_size(surface: [u32; 2]) -> Result<[f64; 2]> {
    ensure!(
        surface.into_iter().all(|n| (1..=1 << 24).contains(&n)),
        "invalid viewport surface dimensions"
    );
    Ok(surface.map(f64::from))
}

fn fit_size(available: [f64; 2], source: [u32; 2]) -> Result<[f64; 2]> {
    ensure!(!source.contains(&0), "empty viewport source");
    let [width, height] = available;
    let [sw, sh] = source.map(f64::from);
    if width * sh > height * sw {
        Ok([height * sw / sh, height])
    } else {
        Ok([width, width * sh / sw])
    }
}

impl Viewport {
    // The target or containing rectangle is already validated. Narrow the
    // origin and then bound the dimension by the actual remaining distance:
    // independent rounding of an origin and width can cross the right edge.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "The final physical rectangle is represented by the GPU f32 viewport ABI."
    )]
    fn bounded(origin: [f64; 2], size: [f64; 2], end: [f64; 2]) -> Result<Self> {
        let [x, y] = origin.map(|v| v as f32);
        let [width, height] = std::array::from_fn(|axis| {
            let room = end[axis] - f64::from([x, y][axis]);
            let maximum = size[axis].min(room);
            let rounded = maximum as f32;
            if f64::from(rounded) > maximum {
                rounded.next_down()
            } else {
                rounded
            }
        });
        ensure!(
            [x, y, width, height].into_iter().all(f32::is_finite)
                && x >= 0.0
                && y >= 0.0
                && width > 0.0
                && height > 0.0
                && (width / height).is_finite()
                && width / height > 0.0,
            "viewport cannot be represented inside its bounds"
        );
        Ok(Self {
            rect: [x, y, width, height],
        })
    }

    /// Maintain the source aspect ratio within the available rectangle.
    ///
    /// # Errors
    /// Rejects empty source or target dimensions, targets outside the exact
    /// binary32 integer pixel range, and unrepresentable viewport geometry.
    pub fn letterbox(surface: [u32; 2], source: [u32; 2]) -> Result<Self> {
        let available = surface_size(surface)?;
        let size = fit_size(available, source)?;
        let origin = std::array::from_fn(|axis| (available[axis] - size[axis]) * 0.5);
        Self::bounded(origin, size, available)
    }

    /// Partition a target into adjacent horizontal panels without gaps,
    /// overlaps or overflow in the integer edge calculation.
    ///
    /// # Errors
    /// Rejects invalid targets, zero panels, more panels than pixels,
    /// or an index outside the requested partition.
    pub fn horizontal_panel(surface: [u32; 2], count: u32, index: u32) -> Result<Self> {
        let (left, extent) = Self::horizontal_partition(surface, count, index)?;
        let origin = [f64::from(left), 0.0];
        let size = extent.map(f64::from);
        Self::bounded(origin, size, [origin[0] + size[0], size[1]])
    }

    /// Return the exact integer origin and extent of a horizontal panel.
    ///
    /// # Errors
    /// Rejects invalid targets and panel indices.
    pub fn horizontal_partition(
        surface: [u32; 2],
        count: u32,
        index: u32,
    ) -> Result<(u32, [u32; 2])> {
        surface_size(surface)?;
        ensure!(
            count > 0 && count <= surface[0] && index < count,
            "invalid viewport panel"
        );
        let edge = |i| -> Result<u32> {
            Ok(u32::try_from(
                u64::from(surface[0]) * u64::from(i) / u64::from(count),
            )?)
        };
        let left = edge(index)?;
        Ok((left, [edge(index + 1)? - left, surface[1]]))
    }

    /// Center an aspect-fitted source within this viewport.
    ///
    /// # Errors
    /// Rejects empty sources and unrepresentable viewport geometry.
    pub fn fit(self, source: [u32; 2]) -> Result<Self> {
        let [x, y, width, height] = self.rect.map(f64::from);
        let size = fit_size([width, height], source)?;
        Self::bounded(
            [
                (width - size[0]).mul_add(0.5, x),
                (height - size[1]).mul_add(0.5, y),
            ],
            size,
            [x + width, y + height],
        )
    }

    /// Fit a picture-in-picture window inside the foreground rectangle.
    /// At most a third of either dimension, with a proportional inset.
    ///
    /// # Errors
    /// Rejects empty sources and unrepresentably small popup geometry.
    pub fn corner(self, source: [u32; 2]) -> Result<Self> {
        let [x, y, width, height] = self.rect.map(f64::from);
        let size = fit_size([width / 3.0, height / 3.0], source)?;
        let inset = width.min(height) * 0.025;
        Self::bounded([x + inset, y + inset], size, [x + width, y + height])
    }

    /// Select a positive subrectangle in normalized viewport coordinates.
    /// The edges are ordered left, top, right, bottom, in the unit square.
    ///
    /// # Errors
    /// Rejects nonfinite, reversed, empty or out-of-range edges, and
    /// subrectangles too small for the GPU coordinate representation.
    pub fn subrect(self, edges: [f64; 4]) -> Result<Self> {
        let [left, top, right, bottom] = edges;
        ensure!(
            edges.into_iter().all(|v| (0.0..=1.0).contains(&v)) && left < right && top < bottom,
            "invalid normalized viewport rectangle"
        );
        let [x, y, width, height] = self.rect.map(f64::from);
        Self::bounded(
            [left.mul_add(width, x), top.mul_add(height, y)],
            [(right - left) * width, (bottom - top) * height],
            [right.mul_add(width, x), bottom.mul_add(height, y)],
        )
    }

    /// Physical origin and dimensions: x, y, width, height.
    #[must_use = "Use the physical viewport coordinates"]
    pub const fn rect(self) -> [f32; 4] {
        self.rect
    }

    /// Aspect ratio of the actual GPU viewport.
    #[must_use = "Use the same aspect ratio for projection and presentation"]
    pub const fn aspect(self) -> f32 {
        self.rect[2] / self.rect[3]
    }

    /// Set this viewport on an active render pass.
    pub fn apply(self, pass: &mut wgpu::RenderPass<'_>) {
        let [x, y, width, height] = self.rect;
        pass.set_viewport(x, y, width, height, 0.0, 1.0);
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
            postprocess_color: false,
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
    fn corner_stays_inside_letterboxed_foreground() -> Result<()> {
        let foreground = Viewport::letterbox([1920, 1080], [1000, 1000])?;
        let popup = foreground.corner([480, 270])?;
        let [x, y, w, h] = foreground.rect();
        let [px, py, pw, ph] = popup.rect();
        assert!(px > x && py > y);
        assert!(px + pw < x + w && py + ph < y + h);
        assert!((popup.aspect() - 16.0 / 9.0).abs() < 1e-6);
        let [lx, ly, lw, lh] = popup.subrect([0.0, 0.85, 1.0, 1.0])?.rect();
        assert_eq!(lx.to_bits(), px.to_bits());
        assert!(ly > py && lw <= pw && ly + lh <= py + ph);
        Ok(())
    }

    #[test]
    fn letterbox_rejects_empty_and_unrepresentable_dimensions() {
        for surface in [[0, 1], [1, 0], [(1 << 24) + 1, 1]] {
            assert!(Viewport::letterbox(surface, [1, 1]).is_err());
        }
        for source in [[0, 1], [1, 0], [0, 0]] {
            assert!(Viewport::letterbox([1, 1], source).is_err());
        }
    }

    #[test]
    fn letterbox_preserves_aspect_and_target_bounds() -> Result<()> {
        for surface in [
            [1200, 800],
            [800, 1200],
            [1, 1],
            [1 << 24, 1 << 24],
            [17, 319],
        ] {
            for source in [[960, 660], [1, 1], [u32::MAX, 1], [1, u32::MAX]] {
                let viewport = Viewport::letterbox(surface, source)?;
                let [x, y, w, h] = viewport.rect().map(f64::from);
                let [sw, sh] = surface.map(f64::from);
                let [iw, ih] = source.map(f64::from);
                assert!(x >= 0.0 && y >= 0.0 && w > 0.0 && h > 0.0);
                assert!(x + w <= sw && y + h <= sh);
                assert!(((w / h) / (iw / ih) - 1.0).abs() < 4.0 * f64::from(f32::EPSILON));
                assert!((2.0_f64.mul_add(x, w) - sw).abs() <= sw * f64::from(f32::EPSILON));
                assert!((2.0_f64.mul_add(y, h) - sh).abs() <= sh * f64::from(f32::EPSILON));
            }
        }
        Ok(())
    }

    #[test]
    fn horizontal_partitions_use_exact_integer_edges() -> Result<()> {
        for (width, count) in [(7, 3), (16_777_216, 1025), (1, 1)] {
            let mut end = 0.0_f32;
            for index in 0..count {
                let [x, y, w, h] = Viewport::horizontal_panel([width, 7], count, index)?.rect();
                assert_eq!(x.to_bits(), end.to_bits());
                assert_eq!([y, h], [0.0, 7.0]);
                assert!(w >= 1.0);
                end = x + w;
            }
            assert_eq!(f64::from(end).to_bits(), f64::from(width).to_bits());
        }
        for (count, index) in [(0, 0), (8, 0), (3, 3)] {
            assert!(Viewport::horizontal_panel([7, 7], count, index).is_err());
        }
        Ok(())
    }

    #[test]
    fn normalized_subrect_rejects_invalid_edges() -> Result<()> {
        let parent = Viewport::letterbox([200, 100], [2, 1])?;
        for edges in [
            [0.0, 0.0, 0.0, 1.0],
            [0.5, 0.0, 0.25, 1.0],
            [-0.1, 0.0, 1.0, 1.0],
            [0.0, 0.0, 1.0, f64::NAN],
            [0.0, 0.0, 1.0, 1.1],
        ] {
            assert!(parent.subrect(edges).is_err());
        }
        assert_eq!(
            parent.subrect([0.25, 0.5, 0.75, 1.0])?.rect(),
            [50.0, 50.0, 100.0, 50.0]
        );
        assert_eq!(parent.subrect([0.0, 0.0, 1.0, 1.0])?, parent);
        Ok(())
    }
}
