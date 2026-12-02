// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Small metadata-only timeline background, frame strip and ruler.

use super::view::{LaneKey, LaneLayout, TraceView, duration};
use anyhow::Result;
use yarugc_engine::{buffer::ResidentBuffer, gpu_work::GpuContext, trace::TraceHistory};

#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Rect {
    bounds: [f32; 4],
    color: [u8; 4],
}

#[derive(Debug)]
#[expect(
    clippy::redundant_pub_crate,
    reason = "Shared profiler internals must stay crate-visible; public declarations conflict with unreachable_pub."
)]
pub(crate) struct Chrome {
    pipeline: wgpu::RenderPipeline,
    buffer: ResidentBuffer,
    rects: Vec<Rect>,
    count: u32,
}

impl Chrome {
    #[must_use = "Use the new result."]
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("profiler timeline"),
            source: wgpu::ShaderSource::Wgsl(include_str!("chrome.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("profiler instanced rectangles"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Rect>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Unorm8x4],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            buffer: ResidentBuffer::new(device, "profiler instances", wgpu::BufferUsages::VERTEX),
            rects: Vec::new(),
            count: 0,
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixels enter clip-space coordinates."
    )]
    fn rect(&mut self, extent: [u32; 2], bounds: [f32; 4], color: [u8; 4]) {
        let [w, h] = extent.map(|value| value as f32);
        let [x0, y0, x1, y1] = bounds;
        self.rects.push(Rect {
            bounds: [
                2.0 * x0 / w - 1.0,
                1.0 - 2.0 * y0 / h,
                2.0 * x1 / w - 1.0,
                1.0 - 2.0 * y1 / h,
            ],
            color,
        });
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Overview bars use relative duration and physical pixels."
    )]
    fn overview(&mut self, history: &TraceHistory, view: &TraceView) {
        let bottom = view.header_height.saturating_sub(view.row_height) as f32;
        let height = view.row_height as f32;
        let peak = history
            .frames()
            .iter()
            .copied()
            .map(duration)
            .max()
            .unwrap_or(1)
            .max(1);
        for (x, frame, selected) in view.overview(history) {
            let ratio = duration(frame) as f32 / peak as f32;
            let x = x as f32;
            let color = if selected {
                [250, 231, 141, 255]
            } else if duration(frame) > 33_333_333 {
                [219, 111, 92, 255]
            } else {
                [72, 179, 155, 255]
            };
            self.rect(
                view.extent,
                [
                    x,
                    ratio
                        .mul_add(-(height - 4.0), bottom - 2.0)
                        .max(bottom - height),
                    x + 4.0,
                    bottom - 2.0,
                ],
                color,
            );
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixels enter clip-space coordinates."
    )]
    pub(crate) fn prepare(
        &mut self,
        gpu: GpuContext<'_>,
        history: &TraceHistory,
        view: &TraceView,
        lanes: &[LaneLayout],
    ) -> Result<()> {
        self.rects.clear();
        let [width, height] = view.extent;
        if width <= view.label_width || height == 0 || view.duration == 0 {
            self.count = 0;
            return Ok(());
        }
        self.rect(
            view.extent,
            [
                0.0,
                0.0,
                width as f32,
                view.header_height.min(height) as f32,
            ],
            [18, 24, 34, 255],
        );
        self.overview(history, view);
        for row in view.rows(lanes) {
            let color = match row.key {
                LaneKey::Cpu(id) if id.is_multiple_of(2) => [24, 31, 42, 255],
                LaneKey::Cpu(_) => [30, 39, 51, 255],
                LaneKey::Gpu => [22, 38, 48, 255],
            };
            self.rect(
                view.extent,
                [
                    0.0,
                    row.y as f32,
                    width as f32,
                    row.y.saturating_add(view.row_height).min(height) as f32,
                ],
                color,
            );
        }
        for tick in view.ticks() {
            let x = view.tick_pixel(tick) as f32;
            if x < width as f32 {
                self.rect(
                    view.extent,
                    [
                        x,
                        view.header_height.saturating_sub(view.row_height) as f32,
                        x + 1.0,
                        height as f32,
                    ],
                    [65, 77, 94, 255],
                );
            }
        }
        self.count = u32::try_from(self.rects.len())?;
        self.buffer
            .update(gpu.device, gpu.queue, bytemuck::cast_slice(&self.rects), 0)?;
        Ok(())
    }

    pub(crate) const fn count(&self) -> u32 {
        self.count
    }

    /// Encode the entire visible timeline into an existing render pass.
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.count != 0 {
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.buffer.buffer().slice(..));
            pass.draw(0..6, 0..self.count);
        }
    }
}
