// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use yarugc_upload::QueueUploadExt;

/// A circular overlay marker specified in physical presentation pixels.
#[derive(Clone, Copy, Debug)]
pub struct ScreenMarker {
    /// Center measured from the target's top-left corner.
    pub pixel: [f64; 2],
    /// Radius in physical pixels.
    pub radius: f64,
    /// Straight-alpha linear RGBA.
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Instance {
    center: [f32; 2],
    radii: [f32; 2],
    color: [f32; 4],
}

impl Instance {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "The GPU vertex format is f32."
    )]
    fn new(marker: ScreenMarker, extent: [u32; 2]) -> Result<Self> {
        ensure!(
            marker.radius.is_finite()
                && marker.radius > 0.0
                && marker.pixel.iter().all(|value| value.is_finite())
                && marker.color.iter().all(|value| (0.0..=1.0).contains(value)),
            "invalid overlay marker"
        );
        let [width, height] = extent.map(f64::from);
        let center = [
            (marker.pixel[0] / width).mul_add(2.0, -1.0) as f32,
            (marker.pixel[1] / height).mul_add(-2.0, 1.0) as f32,
        ];
        let radii = [
            (2.0 * marker.radius / width) as f32,
            (2.0 * marker.radius / height) as f32,
        ];
        ensure!(
            center
                .iter()
                .chain(radii.iter())
                .all(|value| value.is_finite()),
            "marker exceeds GPU coordinate range"
        );
        Ok(Self {
            center,
            radii,
            color: marker.color,
        })
    }
}

/// Retained instanced renderer for screen-space handles and selection markers.
#[derive(Debug)]
pub struct MarkerRenderer {
    pipeline: wgpu::RenderPipeline,
    buffer: Option<wgpu::Buffer>,
    instances: Vec<Instance>,
}

impl MarkerRenderer {
    /// Construct a marker pipeline on a single-sample presentation attachment.
    #[must_use = "Retain the marker renderer between frames."]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("screen markers"),
            source: wgpu::ShaderSource::Wgsl(include_str!("markers.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("screen marker pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            buffer: None,
            instances: Vec::new(),
        }
    }

    /// Composite markers in order over the existing contents of an attachment.
    ///
    /// # Errors
    /// Rejects invalid markers, empty extents, or a batch exceeding device limits.
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        extent: [u32; 2],
        markers: &[ScreenMarker],
    ) -> Result<()> {
        if markers.is_empty() {
            return Ok(());
        }
        ensure!(!extent.contains(&0), "empty marker target");
        let count = u32::try_from(markers.len())?;
        let bytes = u64::from(count) * size_of::<Instance>() as u64;
        let limit = device.limits().max_buffer_size;
        ensure!(bytes <= limit, "marker batch exceeds buffer limit");
        self.instances.clear();
        for marker in markers {
            self.instances.push(Instance::new(*marker, extent)?);
        }
        if self
            .buffer
            .as_ref()
            .is_none_or(|buffer| buffer.size() < bytes)
        {
            self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("screen marker instances"),
                size: bytes.next_power_of_two().min(limit),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let buffer = self
            .buffer
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing marker buffer"))?;
        queue.upload_buffer(buffer, 0, bytemuck::cast_slice(&self.instances));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("screen markers"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_vertex_buffer(0, buffer.slice(..bytes));
        pass.draw(0..4, 0..count);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_shader_is_valid() -> Result<()> {
        let module = naga::front::wgsl::parse_str(include_str!("markers.wgsl"))?;
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)?;
        Ok(())
    }

    #[test]
    fn circular_markers_keep_physical_radius_on_rectangular_targets() -> Result<()> {
        let instance = Instance::new(
            ScreenMarker {
                pixel: [200.0, 100.0],
                radius: 16.0,
                color: [1.0; 4],
            },
            [800, 200],
        )?;
        assert!((instance.center[0] + 0.5).abs() < 1e-6);
        assert!(instance.center[1].abs() < 1e-6);
        assert!((instance.radii[0].mul_add(400.0, -16.0)).abs() < 1e-5);
        assert!((instance.radii[1].mul_add(100.0, -16.0)).abs() < 1e-5);
        Ok(())
    }
}
