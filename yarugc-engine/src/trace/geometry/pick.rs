// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Targeted asynchronous event inspection of the resident interval directory.

use super::{LaneUniform, TraceGeometry, TraceViewport, buffer_entry, words};
use crate::{buffer::ResidentBuffer, gpu_work::GpuContext, readback::PendingMap};
use anyhow::{Context, Result, ensure};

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

/// Result of a nonblocking inspection probe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TracePick {
    /// Mapping has not completed yet.
    Pending,
    /// Mapping completed, with an optional hit at the requested pixel.
    Ready(Option<TraceHit>),
}

impl PendingTraceHit {
    /// Probe the selected interval without waiting for the GPU.
    ///
    /// # Errors
    /// Mapping failed or the result was already consumed.
    pub fn try_take(&mut self) -> Result<TracePick> {
        Ok(self
            .map
            .try_read(|bytes| {
                let hit: TraceHit = bytemuck::pod_read_unaligned(bytes);
                TracePick::Ready((hit.found != 0).then_some(hit))
            })?
            .unwrap_or(TracePick::Pending))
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

// A conservative inverse of the GPU x transform for metadata-only CPU
// block culling. The two-pixel allowance covers pixel centers and minimum
// one-pixel bars. Eight f32 epsilons of the physical extent cover rounding
// in the relative timestamp conversion, scale, multiply, and translation.
// Long cross-frame scopes retain their original bounds.
fn cpu_time_window(view: TraceViewport, x: u32) -> [u64; 2] {
    let width = view.extent[0].saturating_sub(view.left).max(1);
    let margin = 2 + view.extent[0].div_ceil(1 << 20);
    let pixel = x.saturating_sub(view.left);
    let start = pixel.saturating_sub(margin).min(width);
    let end = pixel.saturating_add(margin).min(width);
    let duration = view.origin_ns.saturating_add(view.duration_ns) - view.origin_ns;
    let relative = |pixels: u32, ceil: bool| {
        let numerator = u128::from(pixels) * u128::from(duration);
        let denominator = u128::from(width);
        let ns = if ceil {
            numerator.div_ceil(denominator)
        } else {
            numerator / denominator
        };
        view.origin_ns
            .saturating_add(u64::try_from(ns).unwrap_or(u64::MAX))
    };
    [relative(start, false), relative(end, true)]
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

pub(super) fn hit_buffer(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("trace inspection result"),
        size: size_of::<TraceHit>() as u64,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

pub(super) fn copy_hit(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    result: &wgpu::Buffer,
) -> RecordedTraceHit {
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("trace inspection staging"),
        size: result.size(),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_buffer_to_buffer(result, 0, &staging, 0, result.size());
    RecordedTraceHit { staging }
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
        let pipeline = geometry.compute_pipeline(
            device,
            &layout,
            &geometry.interval_layout,
            "trace inspection",
            concat!(
                include_str!("../geometry.wgsl"),
                "\n",
                include_str!("../interval_single.wgsl"),
                "\n",
                include_str!("../hit.wgsl"),
                "\n",
                include_str!("../pick.wgsl")
            ),
            "pick_interval",
        );
        let result = hit_buffer(device);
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
        let time = geometry
            .cpu_view
            .map(|view| cpu_time_window(view, point[0]));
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
            if time
                .zip(draw.location.cpu_bounds)
                .is_some_and(|(time, bounds)| bounds[1] < time[0] || bounds[0] > time[1])
            {
                continue;
            }
            let offset = draw.lane_offset as usize;
            let row: LaneUniform = bytemuck::pod_read_unaligned(
                &geometry.lane_bytes[offset..offset + size_of::<LaneUniform>()],
            );
            if point[1] < row.top
                || point[1] >= (row.count as f32).mul_add(geometry.row_height, row.top)
            {
                continue;
            }
            let params = PickParams {
                point,
                start: draw.records.start,
                count: draw.records.end - draw.records.start,
                epoch: words(draw.location.epoch),
                lane: draw.location.lane,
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
                    super::uniform_binding::<PickParams>(0, self.params.buffer()),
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
        Ok(copy_hit(gpu.device, encoder, &self.result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::cast_precision_loss,
        reason = "Reproduce the shader's f32 timestamp projection."
    )]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Reproduce the shader's split u64 words."
    )]
    #[expect(clippy::cast_sign_loss, reason = "Projected pixels are nonnegative.")]
    fn conservative_pick_window_keeps_every_projected_interval() {
        for duration in [10_u64, 10_000, 1 << 32, 1 << 52, u64::MAX] {
            for width in [1_u32, 17, 980, 8192, 65535] {
                let origin = 1 << 50;
                let view = TraceViewport {
                    origin_ns: origin,
                    duration_ns: duration,
                    extent: [width + 32, 64],
                    left: 32,
                    row_height: 16,
                };
                let limit = origin.saturating_add(duration);
                let actual = limit - origin;
                let scale = width as f32 / actual.max(1) as f32;
                for index in 0..257_u64 {
                    let start =
                        u64::try_from(u128::from(actual) * u128::from(index) / 257).unwrap();
                    let end = start.saturating_add(actual / 13).min(actual);
                    let project = |delta: u64| {
                        // The shader reconstructs the high word at an exact power of two.
                        let ticks =
                            ((delta >> 32) as f32).mul_add(4_294_967_296.0, (delta as u32) as f32);
                        ticks.mul_add(scale, 32.0)
                    };
                    let first = project(start);
                    let last = project(end).max(first + 1.0).min((width + 32) as f32);
                    for x in [
                        first.floor() as u32,
                        first.midpoint(last).floor() as u32,
                        last.floor() as u32,
                    ] {
                        let point = x as f32 + 0.5;
                        if point >= first && point < last {
                            let [lo, hi] = cpu_time_window(view, x);
                            assert!(
                                origin + end >= lo && origin + start <= hi,
                                "visible interval must survive block culling"
                            );
                        }
                    }
                }
            }
        }
    }
}
