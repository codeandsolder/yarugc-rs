// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Metadata-only timeline layout. Individual events stay on the GPU.

use std::collections::BTreeSet;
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
pub(crate) struct LaneLayout {
    pub key: LaneKey,
    pub name: Box<str>,
    pub max_depth: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Row {
    pub key: LaneKey,
    pub depth: u32,
    pub y: u32,
    pub bottom: u32,
}

// Screen rectangles retain the exact integer pixel domain (and fractional
// overview heights) until they cross the renderer's f32 attribute boundary.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScreenRect([f64; 4]);

impl ScreenRect {
    pub(crate) fn pixels(bounds: [u32; 4]) -> Self {
        Self(bounds.map(f64::from))
    }

    pub(crate) const fn fractional(bounds: [f64; 4]) -> Self {
        Self(bounds)
    }

    pub(crate) fn clip_space(self, extent: [u32; 2]) -> Self {
        let [w, h] = extent.map(f64::from);
        let [x0, y0, x1, y1] = self.0;
        Self([
            2.0 * x0 / w - 1.0,
            1.0 - 2.0 * y0 / h,
            2.0 * x1 / w - 1.0,
            1.0 - 2.0 * y1 / h,
        ])
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "Both the rectangle and glyph renderers use f32 vertex coordinates."
    )]
    pub(crate) fn shader_bounds(self) -> [f32; 4] {
        self.0.map(|value| value as f32)
    }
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
        lanes.iter().fold(0_usize, |count, lane| {
            let depths = u64::from(self.last_depth(lane)) + 1;
            count.saturating_add(usize::try_from(depths).unwrap_or(usize::MAX))
        })
    }

    fn last_depth(&self, lane: &LaneLayout) -> u32 {
        if self.collapsed.contains(&lane.key) {
            0
        } else {
            lane.max_depth
        }
    }

    pub(crate) fn rows<'a>(&'a self, lanes: &'a [LaneLayout]) -> impl Iterator<Item = Row> + 'a {
        // Skip complete lanes rather than visiting hidden depths. Inclusive
        // ranges retain even the last representable u32 nesting depth.
        let mut skip = self.first_row as u64;
        lanes
            .iter()
            .filter_map(move |lane| {
                let last = self.last_depth(lane);
                let count = u64::from(last) + 1;
                if skip >= count {
                    skip -= count;
                    return None;
                }
                let first = u32::try_from(skip).ok()?;
                skip = 0;
                Some((first..=last).map(move |depth| (lane.key, depth)))
            })
            .flatten()
            .take(self.visible_rows())
            .enumerate()
            .filter_map(|(index, (key, depth))| {
                let y = self
                    .header_height
                    .checked_add(u32::try_from(index).ok()?.checked_mul(self.row_height)?)?;
                Some(Row {
                    key,
                    depth,
                    y,
                    bottom: y.saturating_add(self.row_height).min(self.extent[1]),
                })
            })
    }

    pub(crate) const fn visible_rows(&self) -> usize {
        if self.row_height == 0 {
            return 0;
        }
        self.extent[1]
            .saturating_sub(self.header_height)
            .div_ceil(self.row_height) as usize
    }

    pub(crate) const fn contains(&self, [x, y]: [u32; 2]) -> bool {
        x < self.extent[0] && y < self.extent[1]
    }

    pub(crate) const fn history_band(&self) -> [u32; 2] {
        [
            self.header_height
                .saturating_sub(self.row_height.saturating_mul(2)),
            self.header_height.saturating_sub(self.row_height),
        ]
    }

    pub(crate) const fn ruler_band(&self) -> [u32; 2] {
        [self.history_band()[1], self.header_height]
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

pub(crate) const fn duration(frame: FrameBoundary) -> u64 {
    frame.cpu[1].saturating_sub(frame.cpu[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_rect_preserves_pixel_and_clip_space_edges() {
        let rect = ScreenRect::pixels([128, 64, 384, 192]);
        assert_eq!(rect.shader_bounds(), [128.0, 64.0, 384.0, 192.0]);
        assert_eq!(
            rect.clip_space([512, 256]).shader_bounds(),
            [-0.5, 0.5, 0.5, -0.5]
        );
        let fractional = ScreenRect::fractional([0.0, 63.5, 4.0, 64.0]);
        assert_eq!(
            fractional.clip_space([512, 256]).shader_bounds(),
            [-1.0, 0.503_906_25, -0.984_375, 0.5]
        );
    }

    fn test_view() -> TraceView {
        TraceView {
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
        }
    }

    #[test]
    fn large_hidden_depth_ranges_and_partial_rows_are_exact() {
        let mut view = TraceView {
            extent: [256, 39],
            first_row: u32::MAX as usize,
            ..test_view()
        };
        let lanes = [
            LaneLayout {
                key: LaneKey::Cpu(1),
                name: "deep".into(),
                max_depth: u32::MAX,
            },
            LaneLayout {
                key: LaneKey::Gpu,
                name: "queue".into(),
                max_depth: 0,
            },
        ];
        let rows: Vec<_> = view
            .rows(&lanes)
            .map(|row| (row.key, row.depth, row.y, row.bottom))
            .collect();
        assert_eq!(
            rows,
            [
                (LaneKey::Cpu(1), u32::MAX, 16, 32),
                (LaneKey::Gpu, 0, 32, 39)
            ]
        );
        assert!(view.contains([255, 38]));
        assert!(!view.contains([256, 38]));
        assert!(!view.contains([255, 39]));
        view.collapsed.insert(LaneKey::Cpu(1));
        view.first_row = 1;
        let rows: Vec<_> = view
            .rows(&lanes)
            .map(|row| (row.key, row.depth, row.y, row.bottom))
            .collect();
        assert_eq!(rows, [(LaneKey::Gpu, 0, 16, 32)]);
        assert_eq!(view.row_count(&lanes), 2);
        view.row_height = 0;
        assert_eq!(view.rows(&lanes).count(), 0);
    }

    #[test]
    fn lane_rows_merge_visible_depths_and_preserve_identity() {
        let view = test_view();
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
