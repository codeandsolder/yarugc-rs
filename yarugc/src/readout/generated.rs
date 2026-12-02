// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared atlas rendering for GPU-produced glyph cells and indirect counts.

use super::{ReadoutError, ReadoutRenderer};
use masonry_imaging::PreparedOutlineGlyphs;
use std::{num::NonZeroU32, sync::Arc};
use wgpu::util::DeviceExt;

/// One positioned glyph in the shared fixed-cell atlas. The producing
/// compute shader writes this 16-byte layout directly.
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct GpuGlyphCell {
    /// Physical pixel position of the cell's top-left corner.
    pub position: [f32; 2],
    /// Atlas glyph index, zero for an empty cell.
    pub glyph: u32,
    /// Little-endian packed straight RGBA.
    pub color: u32,
}

const _: () = assert!(size_of::<GpuGlyphCell>() == 16, "GPU glyph cell layout");

/// Writable resources for a GPU text producer.
///
/// The argument buffer holds
/// four u32 draw arguments: six vertices, an atomic instance count, zero
/// first vertex and zero first instance. Producers must bound reservations
/// by capacity; no CPU readback is necessary for the draw.
#[derive(Clone, Copy, Debug)]
pub struct GpuTextOutput<'a> {
    /// Storage array of `GpuGlyphCell`.
    pub cells: &'a wgpu::Buffer,
    /// Storage and indirect-draw arguments.
    pub arguments: &'a wgpu::Buffer,
    /// Maximum number of cells.
    pub capacity: u32,
    /// Physical fixed-cell dimensions.
    pub cell_size: [f32; 2],
}

/// Bounded text output written entirely by GPU producers and drawn with the
/// existing readout atlas. Ordinary text runs can coexist in the same pass.
#[derive(Debug)]
pub struct GpuTextBatch {
    _atlas: PreparedOutlineGlyphs,
    glyphs: Arc<super::GlyphMap>,
    queue: wgpu::Queue,
    cell_size: [f32; 2],
    capacity: u32,
    cells: wgpu::Buffer,
    arguments: wgpu::Buffer,
    viewport: wgpu::Buffer,
    extent: [u32; 2],
    pipeline: wgpu::RenderPipeline,
    atlas_binding: wgpu::BindGroup,
    binding: wgpu::BindGroup,
}

impl ReadoutRenderer {
    /// Create a fixed-capacity GPU-generated text batch.
    ///
    /// # Errors
    /// The capacity or device binding limits cannot support the batch.
    pub fn generated_text(
        &self,
        format: wgpu::TextureFormat,
        capacity: NonZeroU32,
    ) -> Result<GpuTextBatch, ReadoutError> {
        let device = &self.device;
        let capacity = capacity.get();
        let size = u64::from(capacity) * size_of::<GpuGlyphCell>() as u64;
        let limits = device.limits();
        if size
            > limits
                .max_buffer_size
                .min(limits.max_storage_buffer_binding_size)
            || limits.max_storage_buffers_per_shader_stage < 3
        {
            return Err(ReadoutError::InvalidExtent);
        }
        let cells = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("generated atlas glyph cells"),
            size,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let arguments = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("generated text indirect arguments"),
            contents: bytemuck::cast_slice(&[6_u32, 0, 0, 0]),
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_DST,
        });
        let viewport = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("generated text viewport"),
            contents: bytemuck::cast_slice(&[0.0_f32; 4]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("generated text layout"),
            entries: &[
                super::runs::buffer_entry(0, wgpu::BufferBindingType::Uniform),
                super::runs::buffer_entry(1, wgpu::BufferBindingType::Storage { read_only: true }),
            ],
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("generated text storage"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: viewport.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: cells.as_entire_binding(),
                },
            ],
        });
        let pipeline = self.text_pipeline(format, &layout, "vs_generated");
        let atlas_binding = self.create_batch_binding(&self.glyph_table)?;
        Ok(GpuTextBatch {
            _atlas: self.atlas.clone(),
            glyphs: Arc::clone(&self.glyphs),
            queue: self.queue.clone(),
            cell_size: self.cell_size,
            capacity,
            cells,
            arguments,
            viewport,
            extent: [0; 2],
            pipeline,
            atlas_binding,
            binding,
        })
    }
}

impl GpuTextBatch {
    /// Encode clearing only the indirect instance count before producers run.
    /// The vertex count and first indices are invariant.
    ///
    /// # Errors
    /// The viewport has zero extent.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixels are GPU f32 coordinates."
    )]
    pub fn begin(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        extent: [u32; 2],
    ) -> Result<GpuTextOutput<'_>, ReadoutError> {
        if extent.contains(&0) {
            return Err(ReadoutError::InvalidExtent);
        }
        if self.extent != extent {
            let scale = [
                2.0 / extent[0] as f32,
                -2.0 / extent[1] as f32,
                self.cell_size[0],
                self.cell_size[1],
            ];
            self.queue
                .write_buffer(&self.viewport, 0, bytemuck::cast_slice(&scale));
            self.extent = extent;
        }
        encoder.clear_buffer(
            &self.arguments,
            size_of::<u32>() as u64,
            Some(size_of::<u32>() as u64),
        );
        Ok(GpuTextOutput {
            cells: &self.cells,
            arguments: &self.arguments,
            capacity: self.capacity,
            cell_size: self.cell_size,
        })
    }

    /// Map static metadata to glyph indices once, not once per visible span.
    /// Characters absent from the atlas use the configured question mark.
    pub fn append_glyph_ids(&self, text: &str, ids: &mut Vec<u32>) {
        let fallback = self.glyphs.get('?').unwrap_or(0);
        ids.extend(
            text.chars()
                .map(|ch| self.glyphs.get(ch).unwrap_or(fallback)),
        );
    }

    /// Draw GPU-produced cells using the same atlas and fragment shader as
    /// ordinary readouts, without reading the generated count on the host.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.atlas_binding, &[]);
        pass.set_bind_group(1, &self.binding, &[]);
        pass.draw_indirect(&self.arguments, 0);
    }
}
