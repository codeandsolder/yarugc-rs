// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-only timestamp resolution, using the same fixed interval layout as
//! native CPU recording but retaining the independent device tick domain.

use super::{DepthCounts, Interval, register_site};
use crate::{gpu_work::GpuContext, kernel::Kernel};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, VecDeque},
    num::NonZeroU32,
};

const LABEL: &str = "resident GPU trace";

/// An exact device-clock interval. The GPU clock is not calibrated to the
/// CPU; convert relative tick differences using the queue timestamp period.
#[derive(Clone, Copy, Debug, Eq, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct GpuInterval {
    /// Native start timestamp.
    pub start_tick: u64,
    /// Native end timestamp.
    pub end_tick: u64,
    /// Process-stable callsite index.
    pub scope_id: u32,
    /// Nesting row, or `u32::MAX` for an invalid wrapped interval.
    pub depth: u32,
}

const _: () = assert!(
    size_of::<GpuInterval>() == size_of::<Interval>(),
    "shared interval layout"
);

#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct ScopeMeta {
    id: u32,
    depth: u32,
}

#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct ResolveParams {
    base: u32,
    count: u32,
    padding: [u32; 2],
}

/// Directory entry for a GPU-resident frame. All indices address the ring's
/// storage buffer. No host timestamp readback is required to obtain bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GpuTraceBlock {
    /// Host frame identity, not GPU clock calibration.
    pub epoch: u64,
    /// First GPU interval record.
    pub first_record: u32,
    /// Number of submitted scope pairs.
    pub records: u32,
    /// Record holding GPU-computed min/max ticks and valid count in `scope_id`.
    pub summary_record: u32,
    /// Maximum submitted nesting depth.
    pub max_depth: u32,
    /// Scope reservations omitted because of capacity.
    pub omitted: u64,
}

#[derive(Clone, Copy, Debug)]
struct ActiveFrame {
    epoch: u64,
    depth: u32,
    max_depth: u32,
    omitted: u64,
}

/// Fixed-capacity GPU timestamp history on the host's existing device.
///
/// One query set and scratch allocation are reused in queue order. Each
/// submitted frame resolves and packs its timestamps into a modulo slot
/// using one GPU dispatch. No mapping, CPU clock conversion or GPU readback.
#[derive(Debug)]
pub struct GpuTraceRing {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    metadata: wgpu::Buffer,
    params: wgpu::Buffer,
    intervals: wgpu::Buffer,
    kernel: Kernel,
    binding: wgpu::BindGroup,
    pairs: u32,
    slots: u32,
    period_ns: f32,
    encoder_timestamps: bool,
    scopes: Vec<ScopeMeta>,
    labels: HashMap<&'static str, u32>,
    frames: VecDeque<GpuTraceBlock>,
    depths: DepthCounts,
    retained_records: u64,
    last_epoch: Option<u64>,
    active: Option<ActiveFrame>,
}

fn allocate(device: &wgpu::Device, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(LABEL),
        size,
        usage,
        mapped_at_creation: false,
    })
}

impl GpuTraceRing {
    /// Compute the physical timestamp buffer allocation before creating resources.
    ///
    /// # Errors
    /// The requested ring index or byte count overflows.
    pub fn required_bytes(frames: NonZeroU32, pairs: NonZeroU32) -> Result<u64> {
        let pairs = pairs.get();
        let records = pairs
            .checked_add(1)
            .and_then(|count| count.checked_mul(frames.get()))
            .context("GPU trace index overflow")?;
        Ok(u64::from(records) * size_of::<GpuInterval>() as u64
            + u64::from(pairs) * (2 * size_of::<u64>() + size_of::<ScopeMeta>()) as u64
            + size_of::<ResolveParams>() as u64)
    }

    /// Allocate the query scratch space and retained GPU interval ring.
    ///
    /// # Errors
    /// Invalid capacity, timestamp period, or unsupported device limits.
    pub fn new(gpu: GpuContext<'_>, frames: NonZeroU32, pairs: NonZeroU32) -> Result<Self> {
        let device = gpu.device;
        let pairs = pairs.get();
        let slots = frames.get();
        let query_count = pairs
            .checked_mul(2)
            .context("GPU trace query count overflow")?;
        ensure!(
            device.features().contains(wgpu::Features::TIMESTAMP_QUERY)
                && query_count <= wgpu::QUERY_SET_MAX_QUERIES,
            "GPU trace timestamp queries unsupported or excessive"
        );
        let period_ns = gpu.queue.get_timestamp_period();
        ensure!(
            period_ns.is_finite() && period_ns > 0.0,
            "invalid GPU timestamp period"
        );
        let records = (pairs + 1)
            .checked_mul(slots)
            .context("GPU trace index overflow")?;
        let bytes = u64::from(records) * size_of::<GpuInterval>() as u64;
        let storage_limit = device
            .limits()
            .max_storage_buffer_binding_size
            .min(device.limits().max_buffer_size);
        ensure!(
            bytes <= storage_limit,
            "GPU trace history exceeds storage limit"
        );
        let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some(LABEL),
            ty: wgpu::QueryType::Timestamp,
            count: query_count,
        });
        let resolved = allocate(
            device,
            u64::from(query_count) * size_of::<u64>() as u64,
            wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::STORAGE,
        );
        let metadata = allocate(
            device,
            u64::from(pairs) * size_of::<ScopeMeta>() as u64,
            wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::STORAGE,
        );
        let params = allocate(
            device,
            size_of::<ResolveParams>() as u64,
            wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::UNIFORM,
        );
        let intervals = allocate(
            device,
            bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let kernel = Kernel::new(device, LABEL, include_str!("gpu.wgsl"), "pack");
        let binding = kernel.bind(device, LABEL, &[&resolved, &metadata, &params, &intervals])?;
        Ok(Self {
            queries,
            resolved,
            metadata,
            params,
            intervals,
            kernel,
            binding,
            pairs,
            slots,
            period_ns,
            encoder_timestamps: device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
            scopes: Vec::with_capacity(pairs as usize),
            labels: HashMap::new(),
            frames: VecDeque::with_capacity(slots as usize),
            depths: DepthCounts::default(),
            retained_records: 0,
            last_epoch: None,
            active: None,
        })
    }

    /// Device-clock nanoseconds per tick.
    #[must_use = "Scale relative device tick differences"]
    pub const fn period_ns(&self) -> f32 {
        self.period_ns
    }

    /// GPU-readable storage shared by every retained frame.
    #[must_use = "Bind the resident timestamp intervals"]
    pub const fn buffer(&self) -> &wgpu::Buffer {
        &self.intervals
    }

    /// Actual allocated GPU buffer bytes, including scratch and metadata.
    #[must_use = "Account for timestamp storage"]
    pub fn allocated_bytes(&self) -> u64 {
        self.resolved.size() + self.metadata.size() + self.params.size() + self.intervals.size()
    }

    /// Retained frame descriptors in chronological order.
    pub fn frames(
        &self,
    ) -> impl DoubleEndedIterator<Item = GpuTraceBlock> + ExactSizeIterator + '_ {
        self.frames.iter().copied()
    }

    /// Look up a retained GPU frame without scanning all descriptors.
    #[must_use = "Use the retained GPU frame directory entry"]
    pub fn frame(&self, epoch: u64) -> Option<GpuTraceBlock> {
        self.frames
            .binary_search_by_key(&epoch, |frame| frame.epoch)
            .ok()
            .map(|index| self.frames[index])
    }

    /// Maximum nesting depth in retained GPU frames.
    #[must_use = "Use the retained GPU lane depth"]
    pub fn max_depth(&self) -> u32 {
        self.depths.maximum()
    }

    /// Logical number of retained GPU interval records.
    #[must_use = "Account for logical GPU history occupancy"]
    pub const fn retained_records(&self) -> u64 {
        self.retained_records
    }

    /// Drop descriptors whose CPU frame history has expired.
    pub fn expire_before(&mut self, epoch: u64) {
        while self.frames.front().is_some_and(|frame| frame.epoch < epoch) {
            if let Some(frame) = self.frames.pop_front() {
                self.depths.remove(frame.max_depth);
                self.retained_records -= u64::from(frame.records);
            }
        }
    }

    /// Begin the next host frame, without allocating any GPU resources.
    ///
    /// # Errors
    /// Epochs must increase. All earlier query and resolve encoders must
    /// have been submitted, in order, on the host's queue.
    pub fn begin_frame(&mut self, epoch: u64) -> Result<GpuTraceFrame<'_>> {
        ensure!(
            self.last_epoch.is_none_or(|last| epoch > last),
            "nonmonotonic GPU trace epoch"
        );
        ensure!(
            self.active.is_none(),
            "previous GPU trace frame still active"
        );
        self.scopes.clear();
        self.active = Some(ActiveFrame {
            epoch,
            depth: 0,
            max_depth: 0,
            omitted: 0,
        });
        Ok(GpuTraceFrame { ring: self })
    }

    /// Borrow the active frame again after another host submission.
    /// No timestamps or query metadata are discarded.
    #[must_use = "Use the active frame for further instrumentation"]
    pub fn resume_frame(&mut self) -> Option<GpuTraceFrame<'_>> {
        self.active.as_ref()?;
        Some(GpuTraceFrame { ring: self })
    }

    /// Discard an active frame after abandoning its unsubmitted commands.
    /// Already submitted query commands remain ordered on the same queue.
    pub fn discard_frame(&mut self) {
        self.active = None;
        self.scopes.clear();
    }

    fn scope_id(&mut self, label: &'static str) -> Option<u32> {
        if let Some(&id) = self.labels.get(label) {
            return Some(id);
        }
        let id = register_site(label, "", 0)?;
        self.labels.insert(label, id);
        Some(id)
    }
}

/// Exclusive frame recording lease. Query pairs are allocated only for
/// actual encoder regions or passes, with no heap allocation after warm-up.
#[derive(Debug)]
pub struct GpuTraceFrame<'a> {
    ring: &'a mut GpuTraceRing,
}

/// Encoder region reservation, independent of the short frame borrow.
#[derive(Debug)]
pub(super) struct Region {
    index: u32,
    epoch: u64,
    depth: u32,
}

impl<'a> GpuTraceFrame<'a> {
    fn reserve(&mut self, label: &'static str) -> Option<u32> {
        let ring = &mut *self.ring;
        let active = ring.active.as_mut()?;
        if ring.scopes.len() >= ring.pairs as usize {
            active.omitted = active.omitted.saturating_add(1);
            return None;
        }
        let Some(id) = ring.scope_id(label) else {
            if let Some(active) = &mut ring.active {
                active.omitted = active.omitted.saturating_add(1);
            }
            return None;
        };
        let active = ring.active.as_mut()?;
        let index = u32::try_from(ring.scopes.len()).ok()? * 2;
        ring.scopes.push(ScopeMeta {
            id,
            depth: active.depth,
        });
        active.max_depth = active.max_depth.max(active.depth);
        Some(index)
    }

    pub(super) fn begin_region(
        &mut self,
        label: &'static str,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Option<Region> {
        if !self.ring.encoder_timestamps {
            return None;
        }
        let index = self.reserve(label)?;
        let active = self.ring.active.as_mut()?;
        let region = Region {
            index,
            epoch: active.epoch,
            depth: active.depth,
        };
        active.depth += 1;
        encoder.write_timestamp(&self.ring.queries, index);
        Some(region)
    }

    pub(super) fn end_region(&mut self, region: &Region, encoder: &mut wgpu::CommandEncoder) {
        if let Some(active) = &mut self.ring.active
            && active.epoch == region.epoch
            && active.depth == region.depth + 1
        {
            active.depth = region.depth;
            encoder.write_timestamp(&self.ring.queries, region.index + 1);
        }
    }

    /// Time an encoder region when arbitrary encoder timestamps are supported.
    /// On other devices the closure still runs, and individual pass timestamps
    /// remain available. Nested regions receive distinct depth indices.
    pub fn encode_scope<T>(
        &mut self,
        label: &'static str,
        encoder: &mut wgpu::CommandEncoder,
        encode: impl FnOnce(&mut Self, &mut wgpu::CommandEncoder) -> T,
    ) -> T {
        let region = self.begin_region(label, encoder);
        let result = encode(self, encoder);
        if let Some(region) = region {
            self.end_region(&region, encoder);
        }
        result
    }

    /// Reserve a pass-boundary timestamp pair. Use it in exactly one render
    /// or compute pass before resolving the frame. An existing host query
    /// configuration can be preserved by not reserving a pair for that pass.
    #[must_use = "Attach the reserved pair to one pass"]
    pub fn pass_timestamps(&mut self, label: &'static str) -> Option<GpuPassTimestamps<'_>> {
        let index = self.reserve(label)?;
        Some(GpuPassTimestamps {
            query_set: &self.ring.queries,
            index,
        })
    }

    /// Resolve directly into GPU storage and pack exact tick pairs together
    /// with the small callsite metadata table. Encode after all scoped passes.
    ///
    /// # Errors
    /// Reports an invalid frame index or incomplete encoding.
    pub fn resolve(
        self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<ResolvedGpuTrace<'a>> {
        let ring = self.ring;
        let active = ring.active.context("missing GPU trace frame")?;
        ensure!(active.depth == 0, "unclosed GPU trace region");
        let count = u32::try_from(ring.scopes.len())?;
        let slot = u32::try_from(active.epoch % u64::from(ring.slots))?;
        let base = slot * (ring.pairs + 1);
        let block = GpuTraceBlock {
            epoch: active.epoch,
            first_record: base + 1,
            records: count,
            summary_record: base,
            max_depth: active.max_depth,
            omitted: active.omitted,
        };
        // Empty frames do not expose stale slot data, and need no dispatch.
        if count != 0 {
            queue.write_buffer(&ring.metadata, 0, bytemuck::cast_slice(&ring.scopes));
            queue.write_buffer(
                &ring.params,
                0,
                bytemuck::bytes_of(&ResolveParams {
                    base,
                    count,
                    padding: [0; 2],
                }),
            );
            encoder.resolve_query_set(&ring.queries, 0..count * 2, &ring.resolved, 0);
            ring.kernel
                .dispatch(encoder, LABEL, &ring.binding, [1, 1, 1]);
        }
        Ok(ResolvedGpuTrace { ring, block })
    }
}

/// One reserved query pair for a native pass descriptor.
#[derive(Debug)]
#[must_use = "Use exactly one of the pass timestamp descriptors"]
pub struct GpuPassTimestamps<'a> {
    query_set: &'a wgpu::QuerySet,
    index: u32,
}

impl<'a> GpuPassTimestamps<'a> {
    /// Timestamp writes for a render pass.
    #[must_use = "Attach to the render pass descriptor"]
    pub const fn render(self) -> wgpu::RenderPassTimestampWrites<'a> {
        wgpu::RenderPassTimestampWrites {
            query_set: self.query_set,
            beginning_of_pass_write_index: Some(self.index),
            end_of_pass_write_index: Some(self.index + 1),
        }
    }

    /// Timestamp writes for a compute pass.
    #[must_use = "Attach to the compute pass descriptor"]
    pub const fn compute(self) -> wgpu::ComputePassTimestampWrites<'a> {
        wgpu::ComputePassTimestampWrites {
            query_set: self.query_set,
            beginning_of_pass_write_index: Some(self.index),
            end_of_pass_write_index: Some(self.index + 1),
        }
    }
}

/// Encoded GPU trace awaiting submission on the host queue.
#[derive(Debug)]
#[must_use = "Submit the encoder before publishing the frame directory"]
pub struct ResolvedGpuTrace<'a> {
    ring: &'a mut GpuTraceRing,
    block: GpuTraceBlock,
}

impl ResolvedGpuTrace<'_> {
    /// Publish metadata after submitting the resolve encoder. GPU use of
    /// these buffers in subsequent submissions is ordered, even before GPU
    /// completion. Dropping this token instead requires discarding the
    /// resolve encoder; do not submit abandoned frame commands later.
    pub fn publish_after_submit(self) {
        let ring = self.ring;
        ring.expire_before(self.block.epoch.saturating_sub(u64::from(ring.slots) - 1));
        ring.last_epoch = Some(self.block.epoch);
        ring.active = None;
        ring.depths.insert(self.block.max_depth);
        ring.retained_records += u64::from(self.block.records);
        ring.frames.push_back(self.block);
    }
}
