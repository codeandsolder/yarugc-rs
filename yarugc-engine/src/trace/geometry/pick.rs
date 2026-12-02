// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Targeted asynchronous event inspection of the resident interval directory.

use super::{LaneUniform, TraceGeometry, buffer_entry, words};
use crate::{buffer::ResidentBuffer, gpu_work::GpuContext, readback::PendingMap};
use anyhow::{Context, Result, ensure};
use std::num::NonZeroU64;

/// Exact selected interval, in its original CPU nanosecond or GPU tick domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct TraceHit {
    /// Original start and end timestamps, not clipped display coordinates.
    pub timestamps: [u64; 2],
    /// Stable scope metadata index.
    pub scope_id: u32,
    /// Original nesting depth.
    pub depth: u32,
    /// Original recording epoch.
    pub epoch: u64,
    /// CPU lane identity; ignored for the GPU clock.
    pub lane: u32,
    /// Zero for CPU nanoseconds, one for device ticks.
    pub clock: u32,
    found: u32,
    padding: u32,
}

const _: () = assert!(size_of::<TraceHit>() == 48, "trace hit layout");

/// A targeted inspection encoded alongside the displayed trace.
#[derive(Debug)]
#[must_use = "Begin mapping only after submitting the containing encoder"]
pub struct RecordedTraceHit {
    staging: wgpu::Buffer,
}

/// One outstanding inspection, never requiring a synchronous device wait.
#[derive(Debug)]
pub struct PendingTraceHit {
    map: PendingMap,
}

impl RecordedTraceHit {
    /// Begin asynchronous mapping after the containing submission.
    ///
    /// # Errors
    /// The diagnostic staging allocation cannot be mapped.
    pub fn begin(self) -> Result<PendingTraceHit> {
        Ok(PendingTraceHit {
            map: PendingMap::begin(&self.staging, 0..self.staging.size())?,
        })
    }
}

impl PendingTraceHit {
    /// Probe the selected interval. Outer None means still pending; inner
    /// None means the pixel contained no visible interval.
    ///
    /// # Errors
    /// Mapping failed or the result was already consumed.
    pub fn try_take(&mut self) -> Result<Option<Option<TraceHit>>> {
        Ok(self.map.try_read(|bytes| {
            let hit: TraceHit = bytemuck::pod_read_unaligned(bytes);
            (hit.found != 0).then_some(hit)
        })?)
    }
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct PickParams {
    point: [f32; 2],
    start: u32,
    count: u32,
    epoch: [u32; 2],
    lane: u32,
    padding: u32,
}

#[derive(Debug)]
pub(super) struct Picker {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    params: ResidentBuffer,
    result: wgpu::Buffer,
    binding: Option<wgpu::BindGroup>,
    scratch: Vec<u8>,
    candidates: Vec<usize>,
}

impl Picker {
    pub(super) fn new(device: &wgpu::Device, geometry: &TraceGeometry) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace inspection layout"),
            entries: &[
                buffer_entry(
                    0,
                    wgpu::BufferBindingType::Uniform,
                    true,
                    size_of::<PickParams>() as u64,
                    wgpu::ShaderStages::COMPUTE,
                ),
                buffer_entry(
                    1,
                    wgpu::BufferBindingType::Storage { read_only: false },
                    false,
                    size_of::<TraceHit>() as u64,
                    wgpu::ShaderStages::COMPUTE,
                ),
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("trace inspection"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("../geometry.wgsl"),
                    "\n",
                    include_str!("../pick.wgsl")
                )
                .into(),
            ),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("trace inspection pipeline layout"),
            bind_group_layouts: &[
                Some(&geometry.global_layout),
                Some(&geometry.interval_layout),
                Some(&layout),
            ],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("trace inspection"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("pick_interval"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let result = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("trace inspection result"),
            size: size_of::<TraceHit>() as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            layout,
            params: ResidentBuffer::new(
                device,
                "trace inspection directory",
                wgpu::BufferUsages::UNIFORM,
            ),
            result,
            binding: None,
            scratch: Vec::new(),
            candidates: Vec::new(),
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "The query uses the same physical pixel centers as rasterization."
    )]
    fn prepare(
        &mut self,
        gpu: GpuContext<'_>,
        geometry: &TraceGeometry,
        point: [u32; 2],
    ) -> Result<usize> {
        let point = point.map(|value| value as f32 + 0.5);
        let alignment = (gpu.device.limits().min_uniform_buffer_offset_alignment as usize)
            .max(size_of::<PickParams>());
        self.candidates.clear();
        self.scratch.clear();
        if point[0] < geometry.left
            || point[0] >= geometry.extent[0]
            || point[1] >= geometry.extent[1]
        {
            return Ok(alignment);
        }
        for (index, draw) in geometry.draws.iter().enumerate() {
            let offset = draw.lane_offset as usize;
            let row: LaneUniform = bytemuck::pod_read_unaligned(
                &geometry.lane_bytes[offset..offset + size_of::<LaneUniform>()],
            );
            if point[1] < row.top || point[1] >= row.top + row.count as f32 * geometry.row_height {
                continue;
            }
            let params = PickParams {
                point,
                start: draw.records.start,
                count: draw.records.end - draw.records.start,
                epoch: words(draw.epoch),
                lane: draw.lane,
                padding: 0,
            };
            let start = self.scratch.len();
            let end = start
                .checked_add(alignment)
                .context("trace pick directory overflow")?;
            self.scratch.resize(end, 0);
            self.scratch[start..start + size_of::<PickParams>()]
                .copy_from_slice(bytemuck::bytes_of(&params));
            self.candidates.push(index);
        }
        if self.candidates.is_empty() {
            return Ok(alignment);
        }
        ensure!(
            u64::try_from(self.scratch.len())? <= gpu.device.limits().max_buffer_size,
            "trace inspection directory exceeds device limit"
        );
        let changed = self
            .params
            .update(gpu.device, gpu.queue, &self.scratch, 0)?
            .reallocated;
        if changed || self.binding.is_none() {
            self.binding = Some(gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("trace inspection binding"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: self.params.buffer(),
                            offset: 0,
                            size: NonZeroU64::new(size_of::<PickParams>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self.result.as_entire_binding(),
                    },
                ],
            }));
        }
        Ok(alignment)
    }

    pub(super) fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        geometry: &TraceGeometry,
        encoder: &mut wgpu::CommandEncoder,
        point: [u32; 2],
    ) -> Result<RecordedTraceHit> {
        let alignment = self.prepare(gpu, geometry, point)?;
        encoder.clear_buffer(&self.result, 0, None);
        if !self.candidates.is_empty() {
            let global = geometry
                .global
                .as_ref()
                .context("missing prepared trace viewport")?;
            let binding = self
                .binding
                .as_ref()
                .context("missing trace inspection resources")?;
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pick visible trace event"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            for (index, &candidate) in self.candidates.iter().enumerate() {
                let draw = &geometry.draws[candidate];
                pass.set_bind_group(0, global, &[draw.lane_offset]);
                pass.set_bind_group(1, &draw.binding, &[]);
                pass.set_bind_group(2, binding, &[u32::try_from(index * alignment)?]);
                pass.dispatch_workgroups(1, 1, 1);
            }
        }
        let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("trace inspection staging"),
            size: self.result.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&self.result, 0, &staging, 0, self.result.size());
        Ok(RecordedTraceHit { staging })
    }
}
