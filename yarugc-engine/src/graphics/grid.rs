// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! A retained analytic metric/reference plane for 3D tools.
use crate::gpu_work::{Recording, TrackedStorage};
use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};

/// Attachments and depth convention of the host's opaque scene pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridTarget {
    /// Color attachment format.
    pub color: wgpu::TextureFormat,
    /// Depth (or depth/stencil) attachment format.
    pub depth: wgpu::TextureFormat,
    /// Scene sample count.
    pub samples: u32,
    /// Comparison appropriate to the host's depth convention.
    pub compare: wgpu::CompareFunction,
}

/// Finite, one-sided reference plane in the scene coordinate system.
/// Local X/Y are the lattice axes; local +Z is the front face.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GridPlane {
    /// Column-major transform from the grid's local coordinates into the scene.
    pub plane_to_scene: [[f32; 4]; 4],
    /// Local rectangular half extents.
    pub half_extent: [f32; 2],
    /// Spacing of the fine lattice in local units.
    pub minor_step: f32,
    /// Spacing of the coarse lattice in local units.
    pub major_step: f32,
    /// Opaque base color (linear RGB; fourth component reserved).
    pub base_color: [f32; 4],
    /// Fine line color, with alpha controlling line strength.
    pub minor_color: [f32; 4],
    /// Coarse line color, with alpha controlling line strength.
    pub major_color: [f32; 4],
}

impl GridPlane {
    /// Check finite, positive geometry and normalized colors before GPU upload.
    ///
    /// # Errors
    /// Invalid transform, extent, spacing or color.
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.plane_to_scene
                .iter()
                .flatten()
                .all(|value| value.is_finite())
                && self
                    .half_extent
                    .iter()
                    .all(|value| value.is_finite() && *value > 0.0)
                && self.minor_step.is_finite()
                && self.minor_step > 0.0
                && self.major_step.is_finite()
                && self.major_step >= self.minor_step,
            "invalid grid plane"
        );
        let [u, v, normal, origin] = self.plane_to_scene;
        let axis = |column: [f32; 4]| {
            nalgebra::Vector3::new(
                f64::from(column[0]),
                f64::from(column[1]),
                f64::from(column[2]),
            )
        };
        ensure!(
            u[3].abs().to_bits() == 0
                && v[3].abs().to_bits() == 0
                && normal[3].abs().to_bits() == 0
                && origin[3].to_bits() == 1.0_f32.to_bits()
                && axis(u).cross(&axis(v)).norm_squared() > 0.0,
            "grid requires a nondegenerate affine plane"
        );
        ensure!(
            [self.base_color, self.minor_color, self.major_color]
                .iter()
                .flatten()
                .all(|value| (0.0..=1.0).contains(value)),
            "invalid grid color"
        );
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Parameters {
    scene_to_clip: [[f32; 4]; 4],
    plane: GridPlane,
}

/// Retained six-vertex renderer, depth-tested within the host's existing
/// color pass. No geometry buffers or extra render targets are necessary.
#[derive(Debug)]
pub struct GridRenderer {
    target: GridTarget,
    pipeline: wgpu::RenderPipeline,
    params: TrackedStorage,
    bind: wgpu::BindGroup,
}

impl GridRenderer {
    /// Create a grid renderer for the scene's attachment configuration.
    #[must_use = "Retain the grid renderer until the attachment configuration changes."]
    pub fn new(device: &wgpu::Device, target: GridTarget) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reference grid"),
            source: wgpu::ShaderSource::Wgsl(include_str!("grid.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("reference grid pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target.color,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: target.depth,
                depth_write_enabled: Some(true),
                depth_compare: Some(target.compare),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: target.samples,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });
        let params = TrackedStorage::zeroed(
            device,
            &wgpu::BufferDescriptor {
                label: Some("reference grid parameters"),
                size: size_of::<Parameters>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            },
        );
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("reference grid input"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: params.buffer().as_entire_binding(),
            }],
        });
        Self {
            target,
            pipeline,
            params,
            bind,
        }
    }

    /// The attachment configuration for this retained pipeline.
    #[must_use = "Recreate the renderer if the host attachment configuration changes."]
    pub const fn target(&self) -> GridTarget {
        self.target
    }

    /// Record the camera and grid parameters before the scene pass.
    ///
    /// # Errors
    /// Invalid parameters or a conflicting GPU recording.
    pub fn prepare(
        &self,
        device: &wgpu::Device,
        recording: &mut Recording,
        scene_to_clip: [[f32; 4]; 4],
        plane: GridPlane,
    ) -> Result<()> {
        plane.validate()?;
        ensure!(
            scene_to_clip
                .iter()
                .flatten()
                .all(|value| value.is_finite()),
            "invalid grid projection"
        );
        recording.upload_storage(
            device,
            &self.params,
            0,
            bytemuck::bytes_of(&Parameters {
                scene_to_clip,
                plane,
            }),
        )?;
        self.params.reserve_read(recording)?;
        Ok(())
    }

    /// Render the prepared plane in the matching opaque scene pass.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..6, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grid_shader_is_valid() -> Result<()> {
        let module = naga::front::wgsl::parse_str(include_str!("grid.wgsl"))?;
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)?;
        Ok(())
    }

    #[test]
    fn rejects_invalid_spacing_extent_and_color() -> Result<()> {
        let mut plane = GridPlane {
            plane_to_scene: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            half_extent: [10.0; 2],
            minor_step: 1.0,
            major_step: 10.0,
            base_color: [0.1; 4],
            minor_color: [0.2; 4],
            major_color: [0.3; 4],
        };
        plane.validate()?;
        plane.major_step = 0.5;
        assert!(plane.validate().is_err());
        plane.major_step = 10.0;
        plane.half_extent[0] = f32::NAN;
        assert!(plane.validate().is_err());
        plane.half_extent[0] = 10.0;
        plane.major_color[3] = 1.1;
        assert!(plane.validate().is_err());
        plane.major_color[3] = 1.0;
        plane.plane_to_scene[1] = plane.plane_to_scene[0];
        assert!(plane.validate().is_err());
        Ok(())
    }
}
