// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared epoch-indexed directory for fixed-capacity trace rings.
//!
//! The storage slot and retained epoch window must use the same capacity.
//! CPU and GPU payloads retain their own clock domains and retirement policy.

use std::{
    collections::{VecDeque, vec_deque::Drain},
    num::NonZeroUsize,
};

use super::{FrameBoundary, GpuTraceBlock};

pub(super) trait FrameEpoch {
    fn epoch(&self) -> u64;
}

impl FrameEpoch for FrameBoundary {
    fn epoch(&self) -> u64 {
        self.epoch
    }
}

impl FrameEpoch for GpuTraceBlock {
    fn epoch(&self) -> u64 {
        self.epoch
    }
}

#[derive(Debug)]
pub(super) struct FrameDirectory<F> {
    capacity: NonZeroUsize,
    frames: VecDeque<F>,
}

impl<F: FrameEpoch + Copy> FrameDirectory<F> {
    pub(super) fn new(capacity: NonZeroUsize) -> Result<Self, std::collections::TryReserveError> {
        let mut frames = VecDeque::new();
        frames.try_reserve_exact(capacity.get())?;
        Ok(Self { capacity, frames })
    }

    pub(super) const fn slot(&self, epoch: u64) -> u64 {
        epoch % self.capacity.get() as u64
    }

    pub(super) const fn oldest_for(&self, epoch: u64) -> u64 {
        epoch.saturating_sub(self.capacity.get() as u64 - 1)
    }

    pub(super) const fn frames(&self) -> &VecDeque<F> {
        &self.frames
    }

    pub(super) fn find(&self, epoch: u64) -> Option<F> {
        self.frames
            .binary_search_by_key(&epoch, FrameEpoch::epoch)
            .ok()
            .map(|index| self.frames[index])
    }

    // Expiration is always a prefix of epoch order. The optional time bound
    // must also be monotonic in that order. Return the retired entries to
    // their owner so payload-specific accounting stays outside the directory.
    pub(super) fn expire_before(
        &mut self,
        oldest: u64,
        mut also_expired: impl FnMut(&F) -> bool,
    ) -> Drain<'_, F> {
        let count = self
            .frames
            .iter()
            .take_while(|frame| frame.epoch() < oldest || also_expired(frame))
            .count();
        self.frames.drain(..count)
    }

    pub(super) fn push(&mut self, frame: F) {
        debug_assert!(
            self.frames
                .back()
                .is_none_or(|last| last.epoch() < frame.epoch()),
            "frame epochs must increase"
        );
        debug_assert!(
            self.frames
                .front()
                .is_none_or(|first| first.epoch() >= self.oldest_for(frame.epoch())),
            "expired epochs must be retired before overwriting ring slots"
        );
        self.frames.push_back(frame);
    }

    pub(super) fn clear(&mut self) {
        self.frames.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn retained_epochs_and_storage_slots_agree_across_gaps_and_wraps() {
        let mut directory = FrameDirectory::new(NonZeroUsize::new(4).unwrap()).unwrap();
        let mut expected = BTreeMap::new();
        let epochs = [0, 1, 2, 4, 5, 6, 9, 10, 11, 12, 100, u64::MAX - 2, u64::MAX];
        for epoch in epochs {
            // Use an independent distance test rather than the implementation's
            // derived floor to establish which epochs can still own storage.
            expected.retain(|&old, _| epoch - old < 4);
            let floor = directory.oldest_for(epoch);
            drop(directory.expire_before(floor, |_| false));
            let frame = FrameBoundary {
                epoch,
                cpu: [epoch, epoch],
                omitted: 0,
            };
            directory.push(frame);
            expected.insert(epoch, frame);

            assert_eq!(
                directory
                    .frames()
                    .iter()
                    .map(|f| f.epoch)
                    .collect::<Vec<_>>(),
                expected.keys().copied().collect::<Vec<_>>(),
                "retained epoch order"
            );
            let mut used = [false; 4];
            for &retained in expected.keys() {
                let slot = usize::try_from(directory.slot(retained)).unwrap();
                assert!(
                    !used[slot],
                    "retained frames cannot alias the same ring slot"
                );
                used[slot] = true;
            }
            for query in epochs {
                assert_eq!(
                    directory.find(query),
                    expected.get(&query).copied(),
                    "exact lookup for epoch {query}, current epoch {epoch}"
                );
            }
        }
        directory.clear();
        assert!(
            directory.frames().is_empty(),
            "clearing releases all directory entries"
        );
    }

    #[test]
    fn additional_time_expiry_returns_retired_frames_in_order() {
        let mut directory = FrameDirectory::new(NonZeroUsize::new(8).unwrap()).unwrap();
        for (epoch, end) in [(0, 10), (1, 15), (3, 30), (4, 31)] {
            directory.push(FrameBoundary {
                epoch,
                cpu: [0, end],
                omitted: 0,
            });
        }
        let retired: Vec<_> = directory
            .expire_before(1, |frame| frame.cpu[1] < 30)
            .map(|frame| frame.epoch)
            .collect();
        assert_eq!(
            retired,
            [0, 1],
            "epoch and time policies retire one ordered prefix"
        );
        assert_eq!(
            directory.frames().front().unwrap().epoch,
            3,
            "boundary is retained"
        );
        assert!(
            directory.find(1).is_none(),
            "retired epochs are not discoverable"
        );
        assert_eq!(
            directory.find(4).unwrap().cpu,
            [0, 31],
            "payload is unchanged"
        );
    }
}
