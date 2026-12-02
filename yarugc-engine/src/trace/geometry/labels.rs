// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU scope labels emitted directly from the interval draw directory.

use super::{Draw, TraceGeometry};
use crate::{buffer::ResidentBuffer, gpu_work::GpuContext};
use anyhow::{Context, Result, ensure};
use std::num::NonZeroU64;
use wgpu::util::DeviceExt;

/// Glyph metadata indexed by the process-stable scope ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct TraceGlyphRange {
    /// Offset into the retained glyph ID table.
    pub offset: u32,
    /// Number of glyph cells in the label.
    pub count: u32,
}

/// Shared atlas output buffers, independent of the UI renderer.
#[derive(Clone, Copy, Debug)]
pub struct TraceLabelOutput<'a> {
    /// Storage array of 16-byte positioned glyph cells.
    pub cells: &'a wgpu::Buffer,
    /// Indirect arguments with an initially zero atomic instance count.
    pub arguments: &'a wgpu::Buffer,
    /// Maximum writable cell count.
    pub capacity: u32,
    /// Physical cell dimensions from the atlas.
    pub cell_size: [f32; 2],
    /// Packed straight RGBA tint.
    pub color: u32,
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct LabelView {
    cell_size: [f32; 2],
    capacity: u32,
    color: u32,
    range_count: u32,
    id_count: u32,
    padding: [u32; 2],
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct BlockRange {
    start: u32,
    count: u32,
    padding: [u32; 2],
}

#[derive(Debug)]
pub(super) struct Labels {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    view: wgpu::Buffer,
    ranges: ResidentBuffer,
    ids: ResidentBuffer,
    blocks: ResidentBuffer,
    scratch: Vec<u8>,
    binding: Option<Binding>,
}

#[derive(Debug)]
struct Binding {
    group: wgpu::BindGroup,
    cells: wgpu::Buffer,
    arguments: wgpu::Buffer,
}

const fn entry(
    binding: u32,
    ty: wgpu::BufferBindingType,
    dynamic: bool,
    size: u64,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: dynamic,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    }
}

fn storage_binding(buffer: &wgpu::Buffer, limit: u64) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer,
        offset: 0,
        size: NonZeroU64::new(buffer.size().min(limit)),
    })
}

impl Labels {
    pub(super) fn new(device: &wgpu::Device, geometry: &TraceGeometry) -> Self {
        let uniform = wgpu::BufferBindingType::Uniform;
        let read = wgpu::BufferBindingType::Storage { read_only: true };
        let write = wgpu::BufferBindingType::Storage { read_only: false };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace glyph output"),
            entries: &[
                entry(0, uniform, false, size_of::<LabelView>() as u64),
                entry(1, read, false, 8),
                entry(2, read, false, 4),
                entry(3, write, false, 16),
                entry(4, write, false, 16),
                entry(5, uniform, true, 16),
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("trace GPU labels"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("../geometry.wgsl"),
                    "\n",
                    include_str!("../labels.wgsl")
                )
                .into(),
            ),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("trace labels pipeline layout"),
            bind_group_layouts: &[
                Some(&geometry.global_layout),
                Some(&geometry.interval_layout),
                Some(&layout),
            ],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("trace GPU labels"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("label_cells"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let view = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("trace glyph dimensions"),
            contents: bytemuck::bytes_of(&<LabelView as bytemuck::Zeroable>::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        Self {
            pipeline,
            layout,
            view,
            ranges: ResidentBuffer::new(device, "trace glyph ranges", wgpu::BufferUsages::STORAGE),
            ids: ResidentBuffer::new(device, "trace glyph IDs", wgpu::BufferUsages::STORAGE),
            blocks: ResidentBuffer::new(device, "trace glyph blocks", wgpu::BufferUsages::UNIFORM),
            scratch: Vec::new(),
            binding: None,
        }
    }

    fn upload_blocks(&mut self, gpu: GpuContext<'_>, draws: &[Draw]) -> Result<(bool, usize)> {
        let alignment = (gpu.device.limits().min_uniform_buffer_offset_alignment as usize)
            .max(size_of::<BlockRange>());
        let bytes = alignment
            .checked_mul(draws.len())
            .context("trace glyph block capacity overflow")?;
        ensure!(
            u64::try_from(bytes)? <= gpu.device.limits().max_buffer_size,
            "trace glyph blocks exceed device limit"
        );
        self.scratch.clear();
        self.scratch.resize(bytes, 0);
        for (index, draw) in draws.iter().enumerate() {
            let start = index * alignment;
            let block = BlockRange {
                start: draw.records.start,
                count: draw.records.end - draw.records.start,
                padding: [0; 2],
            };
            self.scratch[start..start + size_of::<BlockRange>()]
                .copy_from_slice(bytemuck::bytes_of(&block));
        }
        let changed = self
            .blocks
            .update(gpu.device, gpu.queue, &self.scratch, 0)?
            .reallocated;
        Ok((changed, alignment))
    }

    fn bind(&mut self, device: &wgpu::Device, output: TraceLabelOutput<'_>) {
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("trace glyph resources"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.view.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: storage_binding(
                        self.ranges.buffer(),
                        device.limits().max_storage_buffer_binding_size,
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: storage_binding(
                        self.ids.buffer(),
                        device.limits().max_storage_buffer_binding_size,
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: output.cells.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: output.arguments.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: self.blocks.buffer(),
                        offset: 0,
                        size: NonZeroU64::new(size_of::<BlockRange>() as u64),
                    }),
                },
            ],
        });
        self.binding = Some(Binding {
            group,
            cells: output.cells.clone(),
            arguments: output.arguments.clone(),
        });
    }

    pub(super) fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        geometry: &TraceGeometry,
        encoder: &mut wgpu::CommandEncoder,
        ranges: &[TraceGlyphRange],
        ids: &[u32],
        output: TraceLabelOutput<'_>,
    ) -> Result<()> {
        let Some(global) = geometry.global.as_ref() else {
            return Ok(());
        };
        if geometry.draws.is_empty() || ranges.is_empty() || ids.is_empty() || output.capacity == 0
        {
            return Ok(());
        }
        ensure!(
            output
                .cell_size
                .iter()
                .all(|value| value.is_finite() && *value > 0.0),
            "invalid trace glyph dimensions"
        );
        ensure!(
            u64::from(output.capacity) * 16 <= output.cells.size() && output.arguments.size() >= 16,
            "trace glyph output too small"
        );
        let range_bytes = bytemuck::cast_slice(ranges);
        let id_bytes = bytemuck::cast_slice(ids);
        let limit = gpu.device.limits().max_storage_buffer_binding_size;
        ensure!(
            u64::try_from(range_bytes.len())? <= limit && u64::try_from(id_bytes.len())? <= limit,
            "trace glyph metadata exceeds storage limit"
        );
        let range_changed = self
            .ranges
            .update(gpu.device, gpu.queue, range_bytes, range_bytes.len())?
            .reallocated;
        let ids_changed = self
            .ids
            .update(gpu.device, gpu.queue, id_bytes, id_bytes.len())?
            .reallocated;
        let (blocks_changed, alignment) = self.upload_blocks(gpu, &geometry.draws)?;
        if range_changed
            || ids_changed
            || blocks_changed
            || self.binding.as_ref().is_none_or(|binding| {
                binding.cells != *output.cells || binding.arguments != *output.arguments
            })
        {
            self.bind(gpu.device, output);
        }
        let binding = self
            .binding
            .as_ref()
            .context("missing trace label resources")?;
        gpu.queue.write_buffer(
            &self.view,
            0,
            bytemuck::bytes_of(&LabelView {
                cell_size: output.cell_size,
                capacity: output.capacity,
                color: output.color,
                range_count: u32::try_from(ranges.len())?,
                id_count: u32::try_from(ids.len())?,
                padding: [0; 2],
            }),
        );
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("generate visible trace glyphs"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);
        for (index, draw) in geometry.draws.iter().enumerate() {
            pass.set_bind_group(0, global, &[draw.lane_offset]);
            pass.set_bind_group(1, &draw.binding, &[]);
            pass.set_bind_group(2, &binding.group, &[u32::try_from(index * alignment)?]);
            let groups = (draw.records.end - draw.records.start).div_ceil(64);
            let [x, y, z] = crate::kernel::Kernel::dispatch_shape(
                groups,
                gpu.device.limits().max_compute_workgroups_per_dimension,
            )?;
            pass.dispatch_workgroups(x, y, z);
        }
        Ok(())
    }
}
