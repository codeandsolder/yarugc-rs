// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Instanced text for rapidly changing technical labels, using the same atlas
//! and glyph metrics as the retained fixed-cell readouts.

use super::{GlyphMap, ReadoutError, ReadoutRenderer};
use masonry_imaging::PreparedOutlineGlyphs;
use std::sync::Arc;
use wgpu::util::DeviceExt;

/// Dynamic, fixed-cell technical text. One 16-byte instance per visible
/// nonempty glyph, one draw, no intermediate surface or per-label widget.
#[derive(Debug)]
pub struct DynamicTextBatch {
    device: wgpu::Device,
    queue: wgpu::Queue,
    _atlas: PreparedOutlineGlyphs,
    glyphs: Arc<GlyphMap>,
    cell: [f32; 2],
    pipeline: wgpu::RenderPipeline,
    atlas_binding: wgpu::BindGroup,
    viewport_binding: wgpu::BindGroup,
    viewport_buffer: wgpu::Buffer,
    buffer: wgpu::Buffer,
    extent: [u32; 2],
    uploaded_extent: [u32; 2],
    instances: Vec<[u32; 4]>,
    uploaded: Vec<[u32; 4]>,
    count: u32,
}

impl ReadoutRenderer {
    /// Create a directly rendered text batch sharing this renderer's glyph
    /// atlas lease. Use a prewarmed alphabet appropriate for technical labels.
    ///
    /// # Errors
    /// Reports an unsupported atlas binding configuration.
    pub fn dynamic_text(
        &self,
        format: wgpu::TextureFormat,
    ) -> Result<DynamicTextBatch, ReadoutError> {
        let device = &self.device;
        let viewport_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("dynamic text viewport"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let viewport_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dynamic text viewport"),
            contents: bytemuck::bytes_of(&[0.0_f32; 4]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let viewport_binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dynamic text viewport"),
            layout: &viewport_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: viewport_buffer.as_entire_binding(),
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dynamic text pipeline layout"),
            bind_group_layouts: &[Some(&self.layout), Some(&viewport_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("dynamic atlas text"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_instance"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 16,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Uint32, 2 => Unorm8x4],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        // The fixed-cell ID binding is not read by the instanced entry point.
        // Reuse the read-only metadata buffer there rather than allocate a dummy.
        let atlas_binding = self.create_batch_binding(&self.glyph_table)?;
        Ok(DynamicTextBatch {
            device: device.clone(),
            queue: self.queue.clone(),
            _atlas: self.atlas.clone(),
            glyphs: Arc::clone(&self.glyphs),
            cell: self.cell_size,
            pipeline,
            atlas_binding,
            viewport_binding,
            viewport_buffer,
            buffer: allocate(device, 16),
            extent: [0; 2],
            uploaded_extent: [0; 2],
            instances: Vec::new(),
            uploaded: Vec::new(),
            count: 0,
        })
    }
}

fn allocate(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("dynamic text instances"),
        size,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl DynamicTextBatch {
    /// Start a new batch, retaining all CPU and GPU allocations.
    pub fn begin(&mut self, extent: [u32; 2]) {
        self.extent = extent;
        self.instances.clear();
    }

    /// Physical glyph cell extent.
    #[must_use = "Use the cell size result."]
    pub const fn cell_size(&self) -> [f32; 2] {
        self.cell
    }

    /// Add left-aligned text, vertically centered in a physical rectangle.
    /// Draw only complete cells inside that rectangle and the viewport.
    /// Missing characters use the prewarmed question-mark glyph, if present.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical viewport pixels are GPU f32 coordinates."
    )]
    pub fn text(&mut self, [x0, y0, x1, y1]: [f32; 4], text: &str, color: [u8; 4]) {
        if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) || self.extent.contains(&0) {
            return;
        }
        let [w, h] = self.extent.map(|v| v as f32);
        let x1 = x1.min(w);
        let y = ((y0 + y1 - self.cell[1]) * 0.5).floor();
        if y < y0.max(0.0) || y + self.cell[1] > y1.min(h) {
            return;
        }
        let mut x = x0.ceil();
        let fallback = self.glyphs.get('?').unwrap_or(0);
        let color = u32::from_le_bytes(color);
        for ch in text.chars() {
            if x + self.cell[0] > x1 {
                break;
            }
            let glyph = self.glyphs.get(ch).unwrap_or(fallback);
            if glyph != 0 && x >= 0.0 {
                self.instances
                    .push([x.to_bits(), y.to_bits(), glyph, color]);
            }
            x += self.cell[0];
        }
    }

    /// Upload only the changed instance range, growing the buffer when needed.
    /// Call before encoding the corresponding draw.
    ///
    /// # Errors
    /// Reports unsupported extents or buffer limits.
    #[expect(
        clippy::cast_precision_loss,
        reason = "The viewport transform is evaluated in GPU f32."
    )]
    pub fn prepare(&mut self) -> Result<(), ReadoutError> {
        if self.extent.contains(&0) {
            return Err(ReadoutError::InvalidExtent);
        }
        let count = u32::try_from(self.instances.len()).map_err(|_| ReadoutError::InvalidExtent)?;
        let bytes = u64::from(count) * 16;
        let limit = self.device.limits().max_buffer_size & !15;
        if bytes > limit {
            return Err(ReadoutError::InvalidExtent);
        }
        if self.extent != self.uploaded_extent {
            let [w, h] = self.extent.map(|v| v as f32);
            self.queue.write_buffer(
                &self.viewport_buffer,
                0,
                bytemuck::bytes_of(&[2.0 / w, -2.0 / h, self.cell[0], self.cell[1]]),
            );
            self.uploaded_extent = self.extent;
        }
        let grew = bytes > self.buffer.size();
        if grew {
            self.buffer = allocate(
                &self.device,
                bytes
                    .checked_next_power_of_two()
                    .unwrap_or(limit)
                    .min(limit),
            );
        }
        let shared = self.instances.len().min(self.uploaded.len());
        let first = if grew {
            0
        } else {
            self.instances[..shared]
                .iter()
                .zip(&self.uploaded[..shared])
                .position(|(a, b)| a != b)
                .unwrap_or(shared)
        };
        let last = if grew || self.instances.len() > shared {
            self.instances.len()
        } else {
            self.instances[..shared]
                .iter()
                .zip(&self.uploaded[..shared])
                .rposition(|(a, b)| a != b)
                .map_or(first, |index| index + 1)
        };
        if first < last {
            self.queue.write_buffer(
                &self.buffer,
                u64::try_from(first).map_err(|_| ReadoutError::InvalidExtent)? * 16,
                bytemuck::cast_slice(&self.instances[first..last]),
            );
        }
        self.uploaded.resize(self.instances.len(), [0; 4]);
        if first < last {
            self.uploaded[first..last].copy_from_slice(&self.instances[first..last]);
        }
        self.count = count;
        Ok(())
    }

    /// Draw all visible glyphs directly into the host's render pass.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.count == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.atlas_binding, &[]);
        pass.set_bind_group(1, &self.viewport_binding, &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(..));
        pass.draw(0..6, 0..self.count);
    }

    /// Visible nonempty glyph count.
    #[must_use = "Use the instance count result."]
    pub const fn instance_count(&self) -> u32 {
        self.count
    }
}
