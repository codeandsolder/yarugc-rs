// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Compact dispatch directory for both resident rings and independent leases.

use super::{Draw, buffer_entry, prepare::Destination};
use crate::{buffer::ResidentBuffer, gpu_work::GpuContext};
use anyhow::{Context, Result, ensure};
use std::num::NonZeroU32;

const BLOCKS: u32 = 64;
const BLOCK_COUNT: usize = BLOCKS as usize;
const WORKGROUP: u32 = 64;
pub(super) const BYTES: u64 = (16 + BLOCK_COUNT * size_of::<BlockRange>()) as u64;
pub(in crate::trace) const ARRAY_FEATURES: wgpu::Features = wgpu::Features::BUFFER_BINDING_ARRAY
    .union(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY)
    .union(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING);

pub(in crate::trace) const ARRAY_CAPABILITY: crate::device::OptionalCapability =
    crate::device::OptionalCapability::new(ARRAY_FEATURES)
        .on_device_type(wgpu::DeviceType::IntegratedGpu)
        .with_minimum_limits(wgpu::Limits {
            max_binding_array_elements_per_shader_stage: BLOCKS,
            ..wgpu::Limits::defaults()
        })
        .with_extensions(wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY);

pub(super) fn layout(device: &wgpu::Device) -> Option<wgpu::BindGroupLayout> {
    if !device.features().contains(ARRAY_FEATURES)
        || device.limits().max_binding_array_elements_per_shader_stage < BLOCKS
    {
        return None;
    }
    let mut entry = buffer_entry(
        0,
        wgpu::BufferBindingType::Storage { read_only: true },
        false,
        size_of::<crate::trace::Interval>() as u64,
        wgpu::ShaderStages::COMPUTE,
    );
    entry.count = NonZeroU32::new(BLOCKS);
    Some(
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace resident buffer array"),
            entries: &[entry],
        }),
    )
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct BlockRange {
    start: u32,
    count: u32,
    destination: u32,
    group_end: u32,
    epoch: [u32; 2],
    lane: u32,
    padding: u32,
}

#[derive(Debug)]
pub(super) struct Dispatch {
    pub(super) page: usize,
    pub(super) lane_offset: u32,
    pub(super) binding: wgpu::BindGroup,
    pub(super) offset: u32,
    pub(super) array: bool,
    pub(super) shape: [u32; 3],
}

#[derive(Debug)]
struct ArrayBinding {
    buffers: Vec<wgpu::Buffer>,
    group: wgpu::BindGroup,
}

#[derive(Debug)]
pub(super) struct Directory {
    buffer: ResidentBuffer,
    scratch: Vec<u8>,
    dispatches: Vec<Dispatch>,
    arrays: Vec<Option<ArrayBinding>>,
}

fn batch_end(draws: &[Draw], destinations: &[Destination], start: usize, arrays: bool) -> usize {
    let first = &draws[start];
    let page = destinations[start].page;
    let last = (start + BLOCK_COUNT).min(draws.len());
    (start + 1..last)
        .find(|&index| {
            let next = &draws[index];
            destinations[index].page != page
                || next.lane_offset != first.lane_offset
                || (!arrays && next.binding != first.binding)
        })
        .unwrap_or(last)
}

fn array_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    draws: &[Draw],
) -> ArrayBinding {
    let buffers: Vec<_> = draws.iter().map(|draw| draw.buffer.clone()).collect();
    let mut bindings: Vec<_> = buffers
        .iter()
        .map(wgpu::Buffer::as_entire_buffer_binding)
        .collect();
    if !device
        .features()
        .contains(wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY)
    {
        bindings.resize(BLOCK_COUNT, draws[0].buffer.as_entire_buffer_binding());
    }
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("trace batch source buffers"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::BufferArray(&bindings),
        }],
    });
    ArrayBinding { buffers, group }
}

impl Directory {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        Self {
            buffer: ResidentBuffer::new(
                device,
                "trace batch directory",
                wgpu::BufferUsages::UNIFORM,
            ),
            scratch: Vec::new(),
            dispatches: Vec::new(),
            arrays: Vec::new(),
        }
    }

    pub(super) const fn buffer(&self) -> &wgpu::Buffer {
        self.buffer.buffer()
    }

    pub(super) fn dispatches(&self) -> &[Dispatch] {
        &self.dispatches
    }

    fn source_binding(
        &mut self,
        device: &wgpu::Device,
        layout: Option<&wgpu::BindGroupLayout>,
        draws: &[Draw],
    ) -> (wgpu::BindGroup, bool) {
        let index = self.dispatches.len();
        if self.arrays.len() <= index {
            self.arrays.resize_with(index + 1, || None);
        }
        let Some(layout) = layout.filter(|_| {
            draws[1..]
                .iter()
                .any(|draw| draw.binding != draws[0].binding)
        }) else {
            // Live mode and the discrete resident ring retain their normal
            // single-source binding, even on a descriptor-indexing adapter.
            self.arrays[index] = None;
            return (draws[0].binding.clone(), false);
        };
        if let Some(cached) = self.arrays[index].as_ref().filter(|cached| {
            cached
                .buffers
                .iter()
                .eq(draws.iter().map(|draw| &draw.buffer))
        }) {
            return (cached.group.clone(), true);
        }
        let binding = array_binding(device, layout, draws);
        let group = binding.group.clone();
        self.arrays[index] = Some(binding);
        (group, true)
    }

    fn append_batch(
        &mut self,
        gpu: GpuContext<'_>,
        draws: &[Draw],
        destinations: &[Destination],
        layout: Option<&wgpu::BindGroupLayout>,
    ) -> Result<()> {
        let alignment = (gpu.device.limits().min_uniform_buffer_offset_alignment as usize).max(16);
        let start = self
            .scratch
            .len()
            .div_ceil(alignment)
            .checked_mul(alignment)
            .context("trace batch offset overflow")?;
        self.scratch.resize(start + 16, 0);
        let mut groups = 0_u32;
        for (draw, destination) in draws.iter().zip(destinations) {
            let count = draw.records.end - draw.records.start;
            groups = groups
                .checked_add(count.div_ceil(WORKGROUP))
                .context("trace batch workgroup overflow")?;
            self.scratch
                .extend_from_slice(bytemuck::bytes_of(&BlockRange {
                    start: draw.records.start,
                    count,
                    destination: destination.start,
                    group_end: groups,
                    epoch: super::words(draw.location.epoch),
                    lane: draw.location.lane,
                    padding: 0,
                }));
        }
        self.scratch[start..start + 8]
            .copy_from_slice(bytemuck::bytes_of(&[u32::try_from(draws.len())?, groups]));
        let (binding, array) = self.source_binding(gpu.device, layout, draws);
        self.dispatches.push(Dispatch {
            page: destinations[0].page,
            lane_offset: draws[0].lane_offset,
            binding,
            array,
            offset: u32::try_from(start)?,
            shape: crate::kernel::Kernel::dispatch_shape(
                groups,
                gpu.device.limits().max_compute_workgroups_per_dimension,
            )?,
        });
        Ok(())
    }

    pub(super) fn upload(
        &mut self,
        gpu: GpuContext<'_>,
        draws: &[Draw],
        destinations: &[Destination],
        layout: Option<&wgpu::BindGroupLayout>,
    ) -> Result<bool> {
        self.scratch.clear();
        self.dispatches.clear();
        let mut start = 0;
        while start < draws.len() {
            let end = batch_end(draws, destinations, start, layout.is_some());
            self.append_batch(gpu, &draws[start..end], &destinations[start..end], layout)?;
            start = end;
        }
        self.arrays.truncate(self.dispatches.len());
        // Dynamic binding size is the fixed shader directory capacity.
        // Entries of earlier batches may overlap unused trailing entries;
        // the shader only indexes the header's logical block count.
        if let Some(last) = self.dispatches.last() {
            let bytes = u64::from(last.offset)
                .checked_add(BYTES)
                .context("trace directory size overflow")?;
            ensure!(
                bytes <= gpu.device.limits().max_buffer_size,
                "trace directory exceeds buffer limit"
            );
            self.scratch.resize(usize::try_from(bytes)?, 0);
        }
        Ok(self
            .buffer
            .update(gpu.device, gpu.queue, &self.scratch, 0)?
            .reallocated)
    }
}
