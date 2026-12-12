// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU continuous candidate search over known rigid pose intervals.
use super::{MeshBatch, MeshCatalog, MeshContact, TrackedStorage, invalid, output_buffer};
use std::{io, marker::PhantomData, sync::Arc};
use yarugc_upload::DeviceUploadExt;

/// A rigid position and unit quaternion in a shared local metric frame.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RigidPose {
    /// Shared-frame translation in metres and padding.
    pub position: [f32; 4],
    /// Unit quaternion in xyzw order.
    pub rotation: [f32; 4],
}

/// A pair of linearly translated, shortest-arc rotated meshes.
///
/// The four poses are A start/end followed by B start/end.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SweepPair {
    /// Indices of the two immutable collision meshes.
    pub meshes: [u32; 2],
    /// Reserved words for storage alignment.
    pub padding: [u32; 2],
    /// Start/end poses of A followed by start/end poses of B.
    pub poses: [RigidPose; 4],
}

/// Bounds for a normalized forecast interval.
///
/// Nonrigid or curved animation paths must supply a certified maximum deviation
/// in metres from the interpolated poses, summed over both meshes.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SweepSettings {
    /// Distance threshold in metres.
    pub margin: f32,
    /// Maximum normalized time-bracket width.
    pub time_tolerance: f32,
    /// Certified combined trajectory deviation in metres.
    pub trajectory_deviation_m: f32,
    /// Maximum number of distance evaluations per pair.
    pub query_budget: u32,
}

/// Earliest unresolved interval, not a fabricated exact impact time.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SweepResult {
    /// Proven clear-before time, possible-until time, midpoint, radius.
    pub interval: [f32; 4],
    /// 0 clear, 1 candidate bracket, 2 invalid, 3 budget exhausted.
    ///
    /// Second word: number of distance queries.
    pub status: [u32; 4],
    /// Closest features under the inflated midpoint query radius.
    pub contact: MeshContact,
}

/// A resident batch of continuous mesh sweep queries.
pub type MeshSweeps = MeshBatch<SweepResult>;

impl MeshCatalog {
    /// Bind a resident GPU-written or CPU-uploaded sweep array.
    ///
    /// # Errors
    /// Rejects invalid buffer dimensions or search settings.
    pub fn sweeps(
        &self,
        device: &wgpu::Device,
        pairs: &TrackedStorage,
        settings: SweepSettings,
    ) -> io::Result<MeshSweeps> {
        self.sweeps_impl(device, pairs, settings, false)
    }

    /// Use the conservative coarse mesh envelope during every temporal
    /// subdivision.
    ///
    /// Closed-solid containment is still evaluated.
    ///
    /// # Errors
    /// Same validation as the unfiltered sweep.
    pub fn envelope_sweeps(
        &self,
        device: &wgpu::Device,
        pairs: &TrackedStorage,
        settings: SweepSettings,
    ) -> io::Result<MeshSweeps> {
        self.sweeps_impl(device, pairs, settings, true)
    }

    fn sweeps_impl(
        &self,
        device: &wgpu::Device,
        pairs: &TrackedStorage,
        settings: SweepSettings,
        envelope: bool,
    ) -> io::Result<MeshSweeps> {
        let pair_buffer = pairs.buffer();
        let stride = size_of::<SweepPair>() as u64;
        let count = u32::try_from(pair_buffer.size() / stride).map_err(io::Error::other)?;
        if count == 0
            || count > device.limits().max_compute_workgroups_per_dimension
            || !pair_buffer.size().is_multiple_of(stride)
            || !pair_buffer.usage().contains(wgpu::BufferUsages::STORAGE)
            || !settings.margin.is_finite()
            || settings.margin < 0.0
            || !settings.trajectory_deviation_m.is_finite()
            || settings.trajectory_deviation_m < 0.0
            || !(1.0 / 1_048_576.0..=1.0).contains(&settings.time_tolerance)
            || settings.query_budget == 0
        {
            return Err(invalid("invalid mesh sweep settings"));
        }
        let output = output_buffer::<SweepResult>(device, count, "mesh sweep results")?;
        let kernel = self.sweep_kernels[usize::from(envelope)].get_or_init(|| {
            Arc::new(super::Kernel::specialized(
                device,
                "mesh swept query",
                concat!(
                    include_str!("common.wgsl"),
                    include_str!("containment.wgsl"),
                    include_str!("sweep.wgsl")
                ),
                "sweep",
                &[("SWEEP_ENVELOPE", f64::from(u32::from(envelope)))],
            ))
        });
        let config = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("mesh sweep settings"),
            contents: bytemuck::bytes_of(&settings),
            usage: wgpu::BufferUsages::UNIFORM,
        })?;
        let bind = kernel.bind(
            device,
            "resident mesh sweeps",
            &[
                &self.nodes,
                &self.triangles,
                &self.meshes,
                pair_buffer,
                &output,
                &config,
            ],
        )?;
        Ok(MeshSweeps {
            bind,
            input: pairs.clone(),
            output: TrackedStorage::from_uninitialized(output),
            count,
            groups: count,
            kernel: Arc::clone(kernel),
            marker: PhantomData,
            label: "mesh continuous candidate search",
            prefilter: None,
        })
    }
}
