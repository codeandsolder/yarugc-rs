// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Metadata-only timeline layout. Individual events stay on the GPU.

use std::{collections::BTreeSet, ops::Range};
use yarugc_engine::trace::{FrameBoundary, TraceHistory, TraceLaneRows};

/// CPU thread or independent GPU queue identity.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LaneKey {
    /// Registered native CPU thread.
    Cpu(u32),
    /// The host graphics queue.
    Gpu,
}

#[derive(Clone, Debug)]
#[expect(
    clippy::redundant_pub_crate,
    reason = "Shared profiler internals must stay crate-visible; public declarations conflict with unreachable_pub."
)]
pub(crate) struct LaneLayout {
    pub key: LaneKey,
    pub name: Box<str>,
    pub max_depth: u32,
}

#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::redundant_pub_crate,
    reason = "Shared profiler internals must stay crate-visible; public declarations conflict with unreachable_pub."
)]
pub(crate) struct Row {
    pub key: LaneKey,
    pub depth: u32,
    pub y: u32,
}

/// Current metadata-only view of the resident trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceView {
    /// Selected completed host frame, or None for a free timeline.
    pub frame: Option<u64>,
    /// Earliest visible CPU nanosecond timestamp.
    pub origin: u64,
    /// Host frame anchoring the independent GPU clock.
    pub gpu_anchor: Option<u64>,
    /// Signed nanosecond offset relative to the GPU anchor.
    pub gpu_offset: i64,
    /// Visible nanosecond duration.
    pub duration: u64,
    /// Physical output extent.
    pub extent: [u32; 2],
    /// Width reserved for lane labels.
    pub label_width: u32,
    /// Physical row height.
    pub row_height: u32,
    /// Physical height of controls, history strip and ruler.
    pub header_height: u32,
    /// First visible flattened row.
    pub first_row: usize,
    /// Collapsed lane identities.
    pub collapsed: BTreeSet<LaneKey>,
    /// Case-sensitive scope substring filter.
    pub filter: String,
}

impl TraceView {
    pub(crate) fn select(&mut self, frame: FrameBoundary) {
        self.frame = Some(frame.epoch);
        self.origin = frame.cpu[0];
        self.gpu_anchor = Some(frame.epoch);
        self.gpu_offset = 0;
        self.duration = frame.cpu[1].saturating_sub(frame.cpu[0]).max(10);
    }

    pub(crate) fn row_count(&self, lanes: &[LaneLayout]) -> usize {
        lanes.iter().map(|lane| self.depths(lane).len()).sum()
    }

    fn depths(&self, lane: &LaneLayout) -> Range<u32> {
        0..if self.collapsed.contains(&lane.key) {
            1
        } else {
            lane.max_depth.saturating_add(1)
        }
    }

    pub(crate) fn rows<'a>(&'a self, lanes: &'a [LaneLayout]) -> impl Iterator<Item = Row> + 'a {
        lanes
            .iter()
            .flat_map(|lane| self.depths(lane).map(move |depth| (lane.key, depth)))
            .skip(self.first_row)
            .take(self.visible_rows())
            .enumerate()
            .filter_map(|(index, (key, depth))| {
                Some(Row {
                    key,
                    depth,
                    y: self
                        .header_height
                        .checked_add(u32::try_from(index).ok()?.checked_mul(self.row_height)?)?,
                })
            })
    }

    pub(crate) fn visible_rows(&self) -> usize {
        self.extent[1]
            .saturating_sub(self.header_height)
            .div_ceil(self.row_height.max(1)) as usize
    }

    pub(crate) fn lane_rows(
        &self,
        lanes: &[LaneLayout],
        cpu: &mut Vec<TraceLaneRows>,
    ) -> Option<TraceLaneRows> {
        cpu.clear();
        let mut gpu: Option<TraceLaneRows> = None;
        for row in self.rows(lanes) {
            let entry = TraceLaneRows {
                lane: match row.key {
                    LaneKey::Cpu(id) => id,
                    LaneKey::Gpu => 0,
                },
                first_depth: row.depth,
                count: 1,
                top: row.y,
            };
            match row.key {
                LaneKey::Cpu(id) => {
                    if let Some(last) = cpu.last_mut().filter(|last| last.lane == id) {
                        last.count += 1;
                    } else {
                        cpu.push(entry);
                    }
                }
                LaneKey::Gpu => {
                    if let Some(last) = &mut gpu {
                        last.count += 1;
                    } else {
                        gpu = Some(entry);
                    }
                }
            }
        }
        gpu
    }

    /// Relative ruler offsets, spaced approximately 100 pixels apart.
    pub fn ticks(&self) -> impl Iterator<Item = u64> {
        let count = u64::from(self.extent[0].saturating_sub(self.label_width) / 100).max(1);
        let target = self.duration.div_ceil(count).max(1);
        let power = 10_u64.pow(target.ilog10());
        let step = [1_u64, 2, 5, 10]
            .into_iter()
            .map(|n| power.saturating_mul(n))
            .find(|&n| n >= target)
            .unwrap_or(u64::MAX);
        (0..=self.duration / step).map(move |n| n * step)
    }

    /// Physical x coordinate for a relative ruler offset.
    #[must_use = "Use the ruler position"]
    pub fn tick_pixel(&self, offset: u64) -> u32 {
        let width = self.extent[0].saturating_sub(self.label_width);
        let delta = u128::from(offset.min(self.duration)) * u128::from(width)
            / u128::from(self.duration.max(1));
        self.label_width
            .saturating_add(u32::try_from(delta).unwrap_or(u32::MAX))
    }

    pub(crate) fn overview<'a>(
        &self,
        history: &'a TraceHistory,
    ) -> impl Iterator<Item = (u32, FrameBoundary, bool)> + 'a {
        let capacity = (self.extent[0].saturating_sub(self.label_width) / 5) as usize;
        let bucket = history.frames().len().div_ceil(capacity.max(1)).max(1);
        let mut frames = history.frames().iter().copied();
        let left = self.label_width;
        let selected = self.frame;
        let mut index = 0_u32;
        std::iter::from_fn(move || {
            if capacity == 0 {
                return None;
            }
            let mut peak = frames.next()?;
            let mut contains_selected = selected == Some(peak.epoch);
            for frame in frames.by_ref().take(bucket - 1) {
                contains_selected |= selected == Some(frame.epoch);
                if duration(frame) > duration(peak) {
                    peak = frame;
                }
            }
            let x = left.checked_add(index.checked_mul(5)?)?;
            index = index.checked_add(1)?;
            Some((x, peak, contains_selected))
        })
    }

    pub(crate) fn overview_hit(&self, history: &TraceHistory, x: u32) -> Option<FrameBoundary> {
        self.overview(history)
            .find(|(left, _, _)| x >= *left && x - *left < 5)
            .map(|(_, frame, _)| frame)
    }

    /// Convert a horizontal pixel distance to relative nanoseconds.
    #[must_use = "Use the relative duration"]
    pub fn scale_time(&self, pixel: u32, duration: u64) -> u64 {
        let width = self.extent[0].saturating_sub(self.label_width).max(1);
        u64::try_from(u128::from(duration) * u128::from(pixel) / u128::from(width))
            .unwrap_or(u64::MAX)
    }

    pub(crate) const fn shift(&mut self, amount: i64) {
        self.origin = self.origin.saturating_add_signed(amount);
        self.gpu_offset = self.gpu_offset.saturating_add(amount);
    }
}

#[expect(
    clippy::redundant_pub_crate,
    reason = "Shared profiler internals must stay crate-visible; public declarations conflict with unreachable_pub."
)]
pub(crate) const fn duration(frame: FrameBoundary) -> u64 {
    frame.cpu[1].saturating_sub(frame.cpu[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_rows_merge_visible_depths_and_preserve_identity() {
        let view = TraceView {
            frame: None,
            origin: 0,
            gpu_anchor: None,
            gpu_offset: 0,
            duration: 1000,
            extent: [256, 64],
            label_width: 32,
            row_height: 16,
            header_height: 16,
            first_row: 1,
            collapsed: BTreeSet::new(),
            filter: String::new(),
        };
        let lanes = [
            LaneLayout {
                key: LaneKey::Cpu(7),
                name: "worker".into(),
                max_depth: 2,
            },
            LaneLayout {
                key: LaneKey::Gpu,
                name: "queue".into(),
                max_depth: 3,
            },
        ];
        let mut cpu = Vec::new();
        let gpu = view.lane_rows(&lanes, &mut cpu).expect("GPU row visible");
        assert_eq!(cpu.len(), 1);
        assert_eq!(
            (cpu[0].lane, cpu[0].first_depth, cpu[0].count, cpu[0].top),
            (7, 1, 2, 16)
        );
        assert_eq!((gpu.first_depth, gpu.count, gpu.top), (0, 1, 48));
    }
}
