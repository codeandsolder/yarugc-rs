// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use crate::gpu_work::{Recording, TrackedStorage};
use bytemuck::{Pod, Zeroable};

/// Perspective-camera reprojection parameters.
///
/// Matrices are column-major, matching WGSL. The current inverse is unjittered. The previous transform
/// maps current unjittered clip coordinates into previous clip coordinates
/// and includes the difference between camera-relative coordinate origins.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct DepthMotionParams {
    /// Inverse current projection/view matrix.
    pub current_inverse: [[f32; 4]; 4],
    /// Previous projection/view times origin translation times current inverse.
    pub previous_from_current: [[f32; 4]; 4],
    /// Jitter in normalized device coordinates (positive right/up).
    pub jitter_ndc: [f32; 2],
    /// Depth clear value (one for normal Z, zero for reverse Z).
    pub clear_depth: f32,
    /// One if the previous frame is usable, zero on cuts or reactive changes.
    pub history_valid: f32,
}

/// Camera motion metadata derived from the actual visible depth buffer.
///
/// This is exact for static perspective geometry, including camera rotation,
/// translation and rebasing. Moving/deforming geometry must invalidate its
/// history, or use explicit geometry motion vectors instead.
#[derive(Debug)]
pub struct DepthMotion {
    pipeline: wgpu::RenderPipeline,
    params: TrackedStorage,
    bind: wgpu::BindGroup,
}

impl DepthMotion {
    /// Bind readable single-sample depth and stencil aspects. Visible dynamic
    /// fragments must mark the stencil's least significant bit to reject history.
    #[must_use = "Retain the depth reprojection pipeline."]
    pub fn new(
        device: &wgpu::Device,
        depth: &wgpu::TextureView,
        stencil: &wgpu::TextureView,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("depth reprojection"),
            source: wgpu::ShaderSource::Wgsl(include_str!("depth_motion.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("depth motion metadata"),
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
                    format: super::MOTION_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let params = TrackedStorage::zeroed(
            device,
            &wgpu::BufferDescriptor {
                label: Some("depth motion parameters"),
                size: size_of::<DepthMotionParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            },
        );
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("depth motion input"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: params.buffer().as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(stencil),
                },
            ],
        });
        Self {
            pipeline,
            params,
            bind,
        }
    }

    /// Write every motion/depth metadata pixel from the current depth image.
    /// The destination must be the same extent as the bound depth attachment.
    /// Parameters are uploaded inside the recording, so successive passes
    /// observe their own values even before submission.
    /// # Errors
    /// Rejects a conflicting pending recording.
    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        target: &wgpu::TextureView,
        params: DepthMotionParams,
    ) -> std::io::Result<()> {
        encoder.upload_storage(device, &self.params, 0, bytemuck::bytes_of(&params))?;
        let mut pass = encoder
            .encoder()
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("reconstruct camera motion"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}
