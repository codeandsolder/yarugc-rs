// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-only, independently timestamped presentation poses.
use super::RigidBody;
use crate::terrain::{Kernel, invalid};
use crate::{
    gpu_work::{RecordedValue, Recording, StorageAccess, TrackedStorage},
    readback::RecordedReadback,
};
use std::io;
use yarugc_upload::DeviceUploadExt;

/// Shared presentation-pose storage ABI for dependent render pipelines.
pub const POSE_WGSL: &str = include_str!("pose.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
/// Interpolated presentation transform, independent of integration state.
pub struct RenderPose {
    /// Interpolated chart-local position and padding.
    pub position: [f32; 4],
    /// Interpolated unit quaternion in xyzw order.
    pub rotation: [f32; 4],
}

/// Requested render timestamp in integral physics ticks plus a fractional
/// tick; it is independent of the number of steps encoded per submission.
#[derive(Clone, Copy, Debug)]
pub struct PresentationTime {
    /// Whole requested physics tick.
    pub tick: u64,
    /// Fraction of one integration step after the whole tick.
    pub fraction: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Query {
    time: [u32; 2],
    fraction: f32,
    count: u32,
}

// Position, orientation and completed tick are the only fields needed by
// interpolation. A vec4-aligned record retains their exact representation.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Sample {
    position: [f32; 4],
    rotation: [f32; 4],
    tick: [u32; 2],
    padding: [u32; 2],
}

const _: () = assert!(size_of::<Sample>() == 48, "presentation history ABI");

/// Two compact resident pose snapshots and a GPU-interpolated render pose buffer.
#[derive(Debug)]
pub struct PresentationHistory {
    pipeline: Kernel,
    capture_pipeline: Kernel,
    capture_bindings: [wgpu::BindGroup; 2],
    source: TrackedStorage,
    states: [TrackedStorage; 2],
    poses: TrackedStorage,
    count: u32,
    history: RecordedValue<Option<[usize; 2]>>,
}

impl PresentationHistory {
    /// Allocate two compact snapshots and a separate render pose buffer.
    /// Retains the shared source allocation and its access state.
    /// # Errors
    /// Rejects invalid storage buffers or unsupported sizes.
    pub fn new(device: &wgpu::Device, source: &TrackedStorage) -> io::Result<Self> {
        let buffer = source.buffer();
        let limits = device.limits();
        let stride = size_of::<RigidBody>() as u64;
        let count = u32::try_from(buffer.size() / stride).map_err(io::Error::other)?;
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if count == 0
            || !buffer.usage().contains(wgpu::BufferUsages::STORAGE)
            || !buffer.size().is_multiple_of(stride)
            || buffer.size() > limit
            || count.div_ceil(64) > limits.max_compute_workgroups_per_dimension
        {
            return Err(invalid("invalid presentation body storage"));
        }
        let bytes = u64::from(count) * size_of::<RenderPose>() as u64;
        let sample_bytes = u64::from(count) * size_of::<Sample>() as u64;
        let states = std::array::from_fn(|_| {
            TrackedStorage::allocate(
                device,
                &wgpu::BufferDescriptor {
                    label: Some("timestamped physics state on GPU"),
                    size: sample_bytes,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                },
            )
        });
        let poses = TrackedStorage::allocate(
            device,
            &wgpu::BufferDescriptor {
                label: Some("interpolated vessel render poses"),
                size: bytes,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::VERTEX
                    | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            },
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compact presentation history"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("body.wgsl"),
                    include_str!("pose.wgsl"),
                    include_str!("presentation.wgsl")
                )
                .into(),
            ),
        });
        let capture_pipeline = Kernel::from_module(
            device,
            "capture presentation fields",
            &shader,
            "capture",
            &[],
        );
        let capture_bindings = [
            capture_pipeline.bind_numbered(
                device,
                "presentation snapshot A",
                &[(4, buffer), (5, states[0].buffer())],
            ),
            capture_pipeline.bind_numbered(
                device,
                "presentation snapshot B",
                &[(4, buffer), (5, states[1].buffer())],
            ),
        ];
        let pipeline = Kernel::from_module(
            device,
            "interpolate presentation poses",
            &shader,
            "interpolate",
            &[],
        );
        Ok(Self {
            pipeline,
            capture_pipeline,
            capture_bindings,
            source: source.clone(),
            states,
            poses,
            count,
            history: RecordedValue::new(None),
        })
    }

    /// Capture the current physics buffer in GPU queue order.
    ///
    /// Gather only the presentation fields into an immutable GPU snapshot.
    /// The actual per-body completed time is retained, including stopped bodies.
    ///
    /// # Errors
    /// Rejects pending body writes or overlapping history access.
    pub fn capture(&mut self, encoder: &mut Recording) -> io::Result<()> {
        let current = self
            .history
            .available(Some(encoder.submission()))?
            .map(|pair| pair[1]);
        let index = current.map_or(0, |current| 1 - current);
        encoder.encode_storage(
            &[
                StorageAccess::Read(&self.source),
                StorageAccess::Write(&self.states[index]),
            ],
            |raw| {
                self.capture_pipeline.dispatch(
                    raw,
                    "capture compact presentation state",
                    &self.capture_bindings[index],
                    [self.count.div_ceil(64), 1, 1],
                );
            },
        )?;
        self.history.record(
            encoder.submission(),
            Some([current.unwrap_or(index), index]),
        );
        Ok(())
    }

    /// Compute poses at a requested timestamp, clamped to available states.
    ///
    /// Consecutive renders may choose different timestamps without changing the
    /// simulation clock or issuing any physics steps.
    ///
    /// # Errors
    /// Rejects requests before the first capture, invalid fractions or
    /// conflicting pending reads and writes.
    pub fn interpolate(
        &self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        time: PresentationTime,
    ) -> io::Result<()> {
        if !(0.0..1.0).contains(&time.fraction) {
            return Err(invalid("invalid fractional presentation tick"));
        }
        let [previous, current] = self
            .history
            .available(Some(encoder.submission()))?
            .ok_or_else(|| invalid("no presentation history"))?;
        let [lo0, lo1, lo2, lo3, hi0, hi1, hi2, hi3] = time.tick.to_le_bytes();
        let query = Query {
            time: [
                u32::from_le_bytes([lo0, lo1, lo2, lo3]),
                u32::from_le_bytes([hi0, hi1, hi2, hi3]),
            ],
            fraction: time.fraction,
            count: self.count,
        };
        let uniform = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("presentation timestamp"),
            contents: bytemuck::bytes_of(&query),
            usage: wgpu::BufferUsages::UNIFORM,
        })?;
        let bind = self.pipeline.bind(
            device,
            "sample presentation time",
            &[
                self.states[previous].buffer(),
                self.states[current].buffer(),
                self.poses.buffer(),
                &uniform,
            ],
        )?;
        encoder.encode_storage(
            &[
                StorageAccess::Read(&self.states[previous]),
                StorageAccess::Read(&self.states[current]),
                StorageAccess::Write(&self.poses),
            ],
            |raw| {
                self.pipeline.dispatch(
                    raw,
                    "sample presentation time",
                    &bind,
                    [self.count.div_ceil(64), 1, 1],
                );
            },
        )?;
        Ok(())
    }

    /// Bytes allocated for the two immutable history snapshots, excluding
    /// the interpolated output and driver allocation overhead.
    #[must_use = "Account for presentation history storage"]
    pub fn history_bytes(&self) -> u64 {
        self.states[0].buffer().size() + self.states[1].buffer().size()
    }

    #[must_use = "Bind the interpolated GPU poses in the renderer"]
    /// Resident interpolated poses for rendering. Reserve before actual reads.
    pub const fn poses(&self) -> &TrackedStorage {
        &self.poses
    }

    /// Optional diagnostic readback; rendering binds poses directly.
    /// # Errors
    /// Rejects uninitialized or unrelated pending pose writes.
    pub fn snapshot(
        &self,
        device: &wgpu::Device,
        encoder: &mut Recording,
    ) -> io::Result<RecordedReadback<RenderPose>> {
        self.poses.reserve_read(encoder)?;
        Ok(RecordedReadback::copy(
            device,
            encoder,
            self.poses.buffer(),
            0,
            self.poses.buffer().size(),
        ))
    }
}

// The WGSL layout is mirrored as a buffer of seven vec4 fields.
const _: () = assert!(
    size_of::<RigidBody>() == 112,
    "Rigid-body storage must match the WGSL ABI"
);
