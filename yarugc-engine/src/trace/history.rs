// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-resident rolling history. Only the directory and frame boundaries live
//! on the CPU; normal rendering never maps or decodes interval records.

use super::{DepthCounts, FrameBoundary, Interval, RecorderConfig, TraceChunk};
use crate::upload::{LeasePlacement, PublishedLease};
use anyhow::{Context, Result, ensure};
use std::{collections::VecDeque, num::NonZeroUsize, ops::Range, time::Duration};

#[derive(Debug)]
struct Block {
    epoch: u64,
    records: u32,
    max_depth: u32,
    bounds: [u64; 2],
    prefix_end: u64,
    suffix_start: u64,
    first_record: u32,
    shared: Option<PublishedLease>,
}

impl Block {
    const fn bytes(&self) -> usize {
        self.records as usize * size_of::<Interval>()
    }
}

#[derive(Debug)]
struct LaneHistory {
    device: Option<wgpu::Buffer>,
    blocks: VecDeque<Block>,
    depths: DepthCounts,
}

impl LaneHistory {
    fn new(device: &wgpu::Device, placement: LeasePlacement, capacity: u64) -> Self {
        Self {
            device: (placement == LeasePlacement::Staging).then(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("resident CPU trace ring"),
                    size: capacity,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_DST
                        | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                })
            }),
            blocks: VecDeque::new(),
            depths: DepthCounts::default(),
        }
    }

    // Prefix maxima and suffix minima remain monotonic even for late blocks
    // and scopes starting far before their completion frame.
    fn refresh_prefix(&mut self, from: usize) {
        let mut end = from
            .checked_sub(1)
            .map_or(0, |index| self.blocks[index].prefix_end);
        for (index, block) in self.blocks.range_mut(from..).enumerate() {
            end = end.max(block.bounds[1]);
            let old = std::mem::replace(&mut block.prefix_end, end);
            if index != 0 && old == end {
                break;
            }
        }
    }

    fn refresh_suffix(&mut self, from: usize) {
        let mut start = self
            .blocks
            .get(from + 1)
            .map_or(u64::MAX, |block| block.suffix_start);
        for (index, block) in self.blocks.range_mut(..=from).rev().enumerate() {
            start = start.min(block.bounds[0]);
            let old = std::mem::replace(&mut block.suffix_start, start);
            if index != 0 && old == start {
                break;
            }
        }
    }

    fn insert_block(&mut self, index: usize, block: Block) {
        self.depths.insert(block.max_depth);
        self.blocks.insert(index, block);
        self.refresh_prefix(index);
        self.refresh_suffix(index);
    }

    fn candidates(&self, [start, end]: [u64; 2]) -> Range<usize> {
        if start >= end {
            return 0..0;
        }
        let first = self
            .blocks
            .partition_point(|block| block.prefix_end < start);
        let last = self
            .blocks
            .partition_point(|block| block.suffix_start < end);
        first.min(last)..last
    }

    fn expire(&mut self, oldest: u64, retired: &mut Vec<PublishedLease>) -> usize {
        let mut bytes = 0;
        while self
            .blocks
            .front()
            .is_some_and(|block| block.epoch < oldest)
        {
            if let Some(block) = self.blocks.pop_front() {
                bytes += block.bytes();
                self.depths.remove(block.max_depth);
                retired.extend(block.shared);
            }
        }
        if bytes != 0 && !self.blocks.is_empty() {
            self.refresh_prefix(0);
        }
        bytes
    }

    fn insert(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        chunk: TraceChunk,
        first_record: u32,
        retired: &mut Vec<PublishedLease>,
    ) -> Result<()> {
        let insertion = self
            .blocks
            .binary_search_by_key(&chunk.epoch, |block| block.epoch);
        let Err(index) = insertion else {
            // Do not overwrite an existing retained block on a duplicate.
            retired.push(chunk.lease);
            anyhow::bail!("duplicate trace lane epoch");
        };
        let shared = if let Some(buffer) = &self.device {
            let offset = u64::from(first_record) * size_of::<Interval>() as u64;
            chunk.lease.copy_to(encoder, buffer, offset)?;
            retired.push(chunk.lease);
            None
        } else {
            Some(chunk.lease)
        };
        self.insert_block(
            index,
            Block {
                epoch: chunk.epoch,
                records: chunk.records,
                max_depth: chunk.max_depth,
                bounds: chunk.bounds,
                prefix_end: 0,
                suffix_start: u64::MAX,
                first_record,
                shared,
            },
        );
        Ok(())
    }
}

/// A GPU-readable contiguous interval range. Lane identity is implicit;
/// the shader can use `first_record + instance_index` for direct vertex pulling.
#[derive(Clone, Copy, Debug)]
pub struct TraceBlock<'a> {
    /// Lane index.
    pub lane: u32,
    /// Original recording epoch.
    pub epoch: u64,
    /// Maximum nesting depth in this block.
    pub max_depth: u32,
    /// Exact time bounds for coarse culling.
    pub bounds: [u64; 2],
    /// Number of valid records.
    pub records: u32,
    /// First record within the bound storage buffer.
    pub first_record: u32,
    /// GPU-readable storage, either a retained shared lease or the VRAM ring.
    pub buffer: &'a wgpu::Buffer,
}

fn lane_blocks(
    id: u32,
    lane: &LaneHistory,
    range: Range<usize>,
) -> impl Iterator<Item = TraceBlock<'_>> {
    lane.blocks.range(range).filter_map(move |block| {
        let buffer = block
            .shared
            .as_ref()
            .map(PublishedLease::buffer)
            .or(lane.device.as_ref())?;
        Some(TraceBlock {
            lane: id,
            epoch: block.epoch,
            max_depth: block.max_depth,
            bounds: block.bounds,
            records: block.records,
            first_record: block.first_record,
            buffer,
        })
    })
}

/// Retained interval storage with fixed per-lane circular capacity.
///
/// Shared devices retain the original host allocation. Staged devices have
/// one resident storage buffer per active lane, with epoch-modulo slots.
/// Neither path performs per-interval CPU work. Metadata remains available
/// for frame selection, lane layout and GPU dispatch planning.
#[derive(Debug)]
pub struct TraceHistory {
    config: RecorderConfig,
    retained_frames: NonZeroUsize,
    duration_ns: u64,
    lane_bytes: u64,
    lanes: Vec<Option<LaneHistory>>,
    frames: VecDeque<FrameBoundary>,
    retired: Vec<PublishedLease>,
    bytes: usize,
    expired_records: u64,
}

impl TraceHistory {
    /// Configure bounded storage. Shared rings require at least one producer
    /// slot and one remapping spare beyond the retained history.
    ///
    /// # Errors
    /// Rejects invalid capacity, index overflow or unsupported device limits.
    pub fn new(
        device: &wgpu::Device,
        config: RecorderConfig,
        retained_frames: NonZeroUsize,
        duration: Duration,
    ) -> Result<Self> {
        config.validate(device)?;
        if config.placement == LeasePlacement::Shared {
            ensure!(
                retained_frames
                    .get()
                    .checked_add(2)
                    .is_some_and(|count| count <= config.slots_per_lane.get()),
                "shared trace history needs producer and remap spare slots"
            );
        }
        let records = config
            .records_per_slot
            .get()
            .checked_mul(retained_frames.get())
            .context("trace history record capacity overflow")?;
        ensure!(
            u32::try_from(records).is_ok(),
            "trace history exceeds GPU index"
        );
        let lane_bytes = u64::try_from(
            records
                .checked_mul(size_of::<Interval>())
                .context("trace history lane capacity overflow")?,
        )?;
        if config.placement == LeasePlacement::Staging {
            ensure!(
                lane_bytes <= device.limits().max_buffer_size
                    && lane_bytes <= device.limits().max_storage_buffer_binding_size,
                "resident trace lane exceeds device storage limit"
            );
        }
        lane_bytes
            .checked_mul(u64::try_from(config.max_lanes.get())?)
            .context("total trace device allocation overflow")?;
        let mut lanes = Vec::new();
        lanes.try_reserve_exact(config.max_lanes.get())?;
        lanes.resize_with(config.max_lanes.get(), || None);
        let mut frames = VecDeque::new();
        frames.try_reserve_exact(retained_frames.get())?;
        Ok(Self {
            config,
            retained_frames,
            duration_ns: u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX),
            lane_bytes,
            lanes,
            frames,
            retired: Vec::new(),
            bytes: 0,
            expired_records: 0,
        })
    }

    /// Logical retained event bytes, excluding unused allocation capacity.
    #[must_use = "Use logical trace history occupancy"]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Chunks which arrived after their epoch expired.
    #[must_use = "Report late omitted intervals"]
    pub const fn expired_records(&self) -> u64 {
        self.expired_records
    }

    /// Actual allocated device-local ring bytes, zero for shared memory.
    #[must_use = "Account for persistent GPU storage"]
    pub fn device_bytes(&self) -> u64 {
        self.lanes
            .iter()
            .flatten()
            .filter(|lane| lane.device.is_some())
            .map(|_| self.lane_bytes)
            .sum()
    }

    /// Frame overview metadata, including empty frames.
    #[must_use = "Use retained frame timing metadata"]
    pub const fn frames(&self) -> &VecDeque<FrameBoundary> {
        &self.frames
    }

    /// Iterate retained blocks without visiting their individual events.
    pub fn blocks(&self) -> impl Iterator<Item = TraceBlock<'_>> {
        self.lanes
            .iter()
            .enumerate()
            .filter_map(|(id, lane)| Some((u32::try_from(id).ok()?, lane.as_ref()?)))
            .flat_map(|(id, lane)| lane_blocks(id, lane, 0..lane.blocks.len()))
    }

    /// Retained blocks for one visible lane, without traversing other lanes.
    pub fn blocks_for_lane(&self, id: u32) -> impl Iterator<Item = TraceBlock<'_>> {
        self.lanes
            .get(id as usize)
            .and_then(Option::as_ref)
            .into_iter()
            .flat_map(move |lane| lane_blocks(id, lane, 0..lane.blocks.len()))
    }

    /// Find a retained CPU frame by epoch without scanning its history.
    #[must_use = "Use the retained frame metadata"]
    pub fn frame(&self, epoch: u64) -> Option<FrameBoundary> {
        self.frames
            .binary_search_by_key(&epoch, |frame| frame.epoch)
            .ok()
            .map(|index| self.frames[index])
    }

    /// Maximum retained CPU nesting depth for one lane.
    #[must_use = "Use the lane's retained nesting depth"]
    pub fn max_depth(&self, lane: u32) -> u32 {
        self.lanes
            .get(lane as usize)
            .and_then(Option::as_ref)
            .map_or(0, |lane| lane.depths.maximum())
    }

    /// Time-indexed candidate blocks, preserving epoch order and long
    /// cross-frame scopes. No per-event inspection is needed.
    pub fn blocks_in_time(
        &self,
        id: u32,
        bounds: [u64; 2],
    ) -> impl Iterator<Item = TraceBlock<'_>> {
        self.lanes
            .get(id as usize)
            .and_then(Option::as_ref)
            .into_iter()
            .flat_map(move |lane| lane_blocks(id, lane, lane.candidates(bounds)))
            .filter(move |block| block.bounds[0] < bounds[1] && block.bounds[1] >= bounds[0])
    }

    fn expire(&mut self, boundary: FrameBoundary) -> u64 {
        let oldest_epoch = boundary
            .epoch
            .saturating_sub(self.retained_frames.get() as u64 - 1);
        while self.frames.front().is_some_and(|frame| {
            frame.epoch < oldest_epoch
                || boundary.cpu[1].saturating_sub(frame.cpu[1]) > self.duration_ns
        }) {
            self.frames.pop_front();
        }
        let oldest = self
            .frames
            .front()
            .map_or(boundary.epoch, |frame| frame.epoch);
        for lane in self.lanes.iter_mut().flatten() {
            self.bytes -= lane.expire(oldest, &mut self.retired);
        }
        oldest
    }

    fn validate_chunk(&self, chunk: &TraceChunk, boundary: FrameBoundary) -> Result<()> {
        ensure!(
            (chunk.lane as usize) < self.lanes.len()
                && chunk.epoch <= boundary.epoch
                && chunk.bounds[0] <= chunk.bounds[1]
                && chunk.records > 0
                && (chunk.records as usize) <= self.config.records_per_slot.get()
                && chunk.lease.len() == u64::from(chunk.records) * size_of::<Interval>() as u64
                && chunk.lease.placement() == self.config.placement,
            "trace chunk does not match history layout"
        );
        Ok(())
    }

    fn store(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        chunk: TraceChunk,
        oldest: u64,
    ) -> Result<()> {
        if chunk.epoch < oldest {
            self.expired_records = self
                .expired_records
                .saturating_add(u64::from(chunk.records));
            self.retired.push(chunk.lease);
            return Ok(());
        }
        let first = if self.config.placement == LeasePlacement::Staging {
            u32::try_from(
                (chunk.epoch % self.retained_frames.get() as u64)
                    * self.config.records_per_slot.get() as u64,
            )?
        } else {
            0
        };
        let bytes = chunk.records as usize * size_of::<Interval>();
        let lane = self.lanes[chunk.lane as usize].get_or_insert_with(|| {
            LaneHistory::new(device, self.config.placement, self.lane_bytes)
        });
        lane.insert(encoder, chunk, first, &mut self.retired)?;
        self.bytes += bytes;
        Ok(())
    }

    /// Advance the directory and ingest newly published chunks. Encode staged
    /// DMA into the existing frame encoder, before draws that read this data.
    /// Older chunks may arrive late; expired chunks are retired, never
    /// allowed to overwrite a newer modulo slot.
    ///
    /// # Errors
    /// Rejects a nonmonotonic frame boundary or inconsistent chunk layout.
    /// If encoding fails, discard the encoder before retiring pending leases.
    pub fn ingest(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        boundary: FrameBoundary,
        chunks: &mut Vec<TraceChunk>,
    ) -> Result<()> {
        ensure!(
            boundary.cpu[0] <= boundary.cpu[1]
                && self.frames.back().is_none_or(
                    |frame| frame.epoch < boundary.epoch && frame.cpu[1] <= boundary.cpu[1]
                ),
            "nonmonotonic trace frame"
        );
        for chunk in chunks.iter() {
            self.validate_chunk(chunk, boundary)?;
        }
        let oldest = self.expire(boundary);
        self.frames.push_back(boundary);
        for chunk in chunks.drain(..) {
            self.store(device, encoder, chunk, oldest)?;
        }
        Ok(())
    }

    /// Change the elapsed-time limit without replacing physical ring storage.
    /// All previously encoded users must already have been submitted.
    pub fn set_duration_after_submit(&mut self, duration: Duration) {
        self.duration_ns = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        if let Some(boundary) = self.frames.back().copied() {
            let _oldest = self.expire(boundary);
        }
        self.retire_after_submit();
    }

    /// Remap completed staging sources and expired shared allocations after
    /// submitting the encoder containing their last use. The normal host
    /// poll drives callbacks; this method never waits or submits separately.
    pub fn retire_after_submit(&mut self) {
        for lease in self.retired.drain(..) {
            lease.retire();
        }
    }

    /// Release all retained shared buffers after their last draw was
    /// submitted. Reuse the history allocations for another recording.
    pub fn clear_after_submit(&mut self) {
        for lane in self.lanes.iter_mut().flatten() {
            for block in lane.blocks.drain(..) {
                self.retired.extend(block.shared);
            }
            lane.depths.clear();
        }
        self.frames.clear();
        self.bytes = 0;
        self.expired_records = 0;
        self.retire_after_submit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(epoch: u64, bounds: [u64; 2], depth: u32) -> Block {
        Block {
            epoch,
            records: 1,
            max_depth: depth,
            bounds,
            prefix_end: 0,
            suffix_start: u64::MAX,
            first_record: 0,
            shared: None,
        }
    }

    fn check_index(lane: &LaneHistory) {
        assert_eq!(
            lane.depths.maximum(),
            lane.blocks
                .iter()
                .map(|block| block.max_depth)
                .max()
                .unwrap_or(0)
        );
        for start in (0..320).step_by(7) {
            for length in [1, 13, 61, 320] {
                let end = start + length;
                let expected = lane
                    .blocks
                    .iter()
                    .filter(|block| block.bounds[0] < end && block.bounds[1] >= start)
                    .map(|block| block.epoch)
                    .collect::<Vec<_>>();
                let actual = lane
                    .blocks
                    .range(lane.candidates([start, end]))
                    .filter(|block| block.bounds[0] < end && block.bounds[1] >= start)
                    .map(|block| block.epoch)
                    .collect::<Vec<_>>();
                assert_eq!(actual, expected, "interval-block bounds {start}..{end}");
            }
        }
    }

    #[test]
    fn block_index_handles_late_arrivals_long_scopes_and_eviction() {
        let mut lane = LaneHistory {
            device: None,
            blocks: VecDeque::new(),
            depths: DepthCounts::default(),
        };
        // Non-monotonic start/end bounds deliberately include late and very
        // long records; epoch order remains the rendering order.
        for epoch in [3_u64, 6, 2, 1, 9, 4, 8, 5, 7, 0] {
            let start = epoch * 23 % 127;
            let end = start + 1 + epoch * 43 % 193;
            let index = lane
                .blocks
                .binary_search_by_key(&epoch, |block| block.epoch)
                .unwrap_err();
            lane.insert_block(
                index,
                block(
                    epoch,
                    [start, end],
                    u32::try_from(epoch % 4).unwrap_or_default(),
                ),
            );
            check_index(&lane);
        }
        let mut retired = Vec::new();
        for epoch in 0..11 {
            let _bytes = lane.expire(epoch, &mut retired);
            check_index(&lane);
        }
        assert!(lane.blocks.is_empty());
    }
}
