// Copyright 2026 codeandsolder and the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Sparse, validated replacement of dense resident candidate slots.
use super::{GpuCompactor, PackedInstance, WORKGROUP_SIZE};
use crate::vegetation::{Error, Result};
use yarugc_upload::QueueUploadExt;

/// One full replacement record and its unique target slot.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct CandidatePatch {
    slot: [u32; 4],
    candidate: PackedInstance,
}
impl CandidatePatch {
    /// Construct a replacement record for a candidate slot.
    #[must_use = "Submit the returned patch to update the intended candidate slot"]
    pub const fn new(slot: u32, candidate: PackedInstance) -> Self {
        Self {
            slot: [slot, 0, 0, 0],
            candidate,
        }
    }
    /// Destination candidate slot.
    #[must_use = "Use the destination slot to address the candidate buffer"]
    pub const fn slot(&self) -> u32 {
        self.slot[0]
    }
    /// Replacement candidate data.
    #[must_use = "Use the replacement candidate data when applying the patch"]
    pub const fn candidate(&self) -> &PackedInstance {
        &self.candidate
    }
}

#[derive(Clone, Debug)]
pub(super) struct PatchPipeline {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
}
impl PatchPipeline {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("i-love-proland sparse candidate updates"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("../gpu_instance.wgsl"),
                    include_str!("../patch_candidates.wgsl")
                )
                .into(),
            ),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("i-love-proland sparse candidate updates"),
            layout: None,
            module: &shader,
            entry_point: Some("patch_candidates"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        Self { pipeline, layout }
    }
}

#[derive(Debug)]
pub(super) struct PatchStorage {
    data: wgpu::Buffer,
    count: wgpu::Buffer,
    bind: wgpu::BindGroup,
    capacity: u32,
}
pub(super) fn max_patches(limits: &wgpu::Limits) -> u32 {
    let storage = limits
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size)
        / size_of::<CandidatePatch>() as u64;
    let dispatch = limits
        .max_compute_workgroups_per_dimension
        .saturating_mul(WORKGROUP_SIZE);
    u32::try_from(storage).unwrap_or(u32::MAX).min(dispatch)
}

impl PatchStorage {
    fn new(
        device: &wgpu::Device,
        pipeline: &PatchPipeline,
        input: &wgpu::Buffer,
        required: u32,
    ) -> Result<Self> {
        let limits = device.limits();
        let stride = size_of::<CandidatePatch>() as u64;
        let maximum = max_patches(&limits);
        if required > maximum {
            return Err(Error::InvalidConfiguration(
                "GPU candidate patches exceed device limits",
            ));
        }
        let capacity = required
            .checked_next_power_of_two()
            .unwrap_or(required)
            .min(maximum);
        let data = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("i-love-proland sparse patch records"),
            size: u64::from(capacity) * stride,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let count = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("i-love-proland sparse patch count"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("i-love-proland sparse candidate bindings"),
            layout: &pipeline.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: data.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: count.as_entire_binding(),
                },
            ],
        });
        Ok(Self {
            data,
            count,
            bind,
            capacity,
        })
    }

    fn encode(
        &self,
        pipeline: &PatchPipeline,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        patches: &[CandidatePatch],
        count: u32,
    ) {
        queue.upload_buffer(&self.data, 0, bytemuck::cast_slice(patches));
        queue.upload_buffer(&self.count, 0, bytemuck::bytes_of(&count));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("i-love-proland sparse candidate writes"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipeline.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.dispatch_workgroups(count.div_ceil(WORKGROUP_SIZE), 1, 1);
    }
}

impl GpuCompactor {
    // Called only after the complete dense transfer has been validated.
    pub(super) fn dispatch_patches(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        patches: &[CandidatePatch],
    ) -> Result<()> {
        let n = u32::try_from(patches.len()).map_err(|_| Error::IndexOverflow)?;
        if n != 0 {
            if self.patch_storage.as_ref().is_none_or(|p| p.capacity < n) {
                self.patch_storage = Some(PatchStorage::new(
                    self.pipeline.device(),
                    &self.pipeline.patches,
                    &self.input,
                    n,
                )?);
            }
            self.patch_storage
                .as_ref()
                .ok_or(Error::InvalidConfiguration("missing GPU patch storage"))?
                .encode(&self.pipeline.patches, queue, encoder, patches, n);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_patch_shader_layout() {
        assert_eq!(size_of::<CandidatePatch>(), 144);
        assert_eq!(core::mem::offset_of!(CandidatePatch, candidate), 16);
    }
}
