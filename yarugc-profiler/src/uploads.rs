// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Live upload statistics displayed in the existing profiler viewport.
use std::time::{Duration, Instant};

use anyhow::Result;
use yarugc::TextRunBatch;
use yarugc_engine::upload::{self, UploadCount, UploadSnapshot, UploadSource};

use crate::view::ScreenRect;

const PERIOD: Duration = Duration::from_secs(1);
const WHITE: [u8; 4] = [231, 238, 247, 255];
const ACCENT: [u8; 4] = [112, 208, 236, 255];

#[derive(Debug, Default)]
pub(crate) struct UploadView {
    baseline: UploadSnapshot,
    rows: Vec<(UploadSource, UploadCount, UploadCount)>,
    recent: UploadCount,
    total: UploadCount,
    sampled_at: Option<Instant>,
    elapsed: Duration,
    first: usize,
    prepared: Option<([u32; 2], u32, usize, Option<Instant>)>,
}

impl UploadView {
    pub(crate) fn deadline(&self) -> Instant {
        self.sampled_at.map_or_else(Instant::now, |at| at + PERIOD)
    }

    pub(crate) fn sample(&mut self, now: Instant) {
        if self.sampled_at.is_some_and(|at| now < at + PERIOD) {
            return;
        }
        self.update(now, upload::snapshot());
    }

    fn update(&mut self, now: Instant, current: UploadSnapshot) {
        let interval = self
            .sampled_at
            .map_or_else(UploadSnapshot::default, |_| current.since(&self.baseline));
        self.elapsed = self
            .sampled_at
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        self.recent = interval.total();
        self.total = current.total();
        self.rows = current
            .sources
            .iter()
            .map(|(&source, &total)| {
                (
                    source,
                    interval.sources.get(&source).copied().unwrap_or_default(),
                    total,
                )
            })
            .collect();
        self.rows.sort_unstable_by_key(|&(source, recent, total)| {
            (
                std::cmp::Reverse(recent.bytes),
                std::cmp::Reverse(total.bytes),
                source,
            )
        });
        self.baseline = current;
        self.sampled_at = Some(now);
    }

    pub(crate) const fn invalidate(&mut self) {
        self.prepared = None;
    }

    pub(crate) const fn scroll(&mut self, rows: i32) {
        self.first = self.first.saturating_add_signed(rows as isize);
    }

    pub(crate) fn prepare(
        &mut self,
        text: &mut TextRunBatch,
        extent: [u32; 2],
        height: u32,
    ) -> Result<()> {
        if extent.contains(&0) {
            return Ok(());
        }
        self.sample(Instant::now());
        let [w, h] = extent;
        let visible = h
            .saturating_sub(height.saturating_mul(4))
            .div_ceil(height.max(1)) as usize;
        self.first = self
            .first
            .min(self.rows.len().saturating_sub(visible.max(1)));
        let key = (extent, height, self.first, self.sampled_at);
        if self.prepared == Some(key) {
            return Ok(());
        }
        text.begin(extent);
        let bounds = |row: u32, left: u32, right: u32| {
            ScreenRect::pixels([
                left,
                row.saturating_mul(height),
                right,
                row.saturating_add(1).saturating_mul(height).min(h),
            ])
            .shader_bounds()
        };
        let split = w.saturating_sub(150);
        let cut = w.saturating_mul(3) / 5;
        text.text(
            bounds(0, 8, split),
            "GPU UPLOADS | host payload bytes",
            ACCENT,
        )?;
        text.cached_text(bounds(0, split, w), "[ Timeline ]", ACCENT)?;
        text.text(
            bounds(1, 8, w),
            &format!(
                "Last {:.2}s: {} B / {} calls | Lifetime: {} B / {} calls",
                self.elapsed.as_secs_f64(),
                self.recent.bytes,
                self.recent.calls,
                self.total.bytes,
                self.total.calls
            ),
            WHITE,
        )?;
        text.cached_text(bounds(2, 8, w), "Wheel: scroll | U: timeline | Includes profiler traffic; excludes GPU copies and opaque dependencies", WHITE)?;
        text.cached_text(bounds(3, 8, cut), "SOURCE / PATH", ACCENT)?;
        text.cached_text(
            bounds(3, cut, w),
            "RECENT BYTES / CALLS | LIFETIME BYTES",
            ACCENT,
        )?;
        for (i, &(source, recent, total)) in
            self.rows.iter().skip(self.first).take(visible).enumerate()
        {
            let row = u32::try_from(i)?.saturating_add(4);
            let file = source
                .file
                .rmatch_indices('/')
                .nth(3)
                .map_or(source.file, |(at, _)| &source.file[at + 1..]);
            text.text(
                bounds(row, 8, cut),
                &format!(
                    "{file}:{}:{} [{}]",
                    source.line,
                    source.column,
                    source.kind.name()
                ),
                WHITE,
            )?;
            text.text(
                bounds(row, cut, w),
                &format!("{} B / {} | {} B", recent.bytes, recent.calls, total.bytes),
                WHITE,
            )?;
        }
        text.prepare()?;
        self.prepared = Some(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yarugc_engine::upload::UploadKind;

    #[test]
    fn upload_samples_keep_inactive_sources_and_rank_recent_payload() {
        let terrain = UploadSource {
            file: "terrain.rs",
            line: 42,
            column: 1,
            kind: UploadKind::QueueBuffer,
        };
        let camera = UploadSource {
            file: "camera.rs",
            line: 8,
            column: 1,
            kind: UploadKind::RecordedBuffer,
        };
        let count = |bytes, calls| UploadCount { bytes, calls };
        let start = Instant::now();
        let mut view = UploadView::default();
        view.update(
            start,
            UploadSnapshot {
                sources: [(terrain, count(2048, 2))].into(),
            },
        );
        view.update(
            start + PERIOD,
            UploadSnapshot {
                sources: [(terrain, count(2048, 2)), (camera, count(128, 1))].into(),
            },
        );
        assert_eq!(
            view.rows,
            [
                (camera, count(128, 1), count(128, 1)),
                (terrain, count(0, 0), count(2048, 2))
            ],
            "recent activity is ranked before inactive historical traffic"
        );
        assert_eq!(
            view.total,
            count(2176, 3),
            "initialization and both sources contribute to lifetime totals"
        );
        assert_eq!(
            view.recent,
            count(128, 1),
            "only new bytes contribute to interval totals"
        );
        assert_eq!(
            view.deadline(),
            start + PERIOD + PERIOD,
            "idle refresh preserves one-second cadence"
        );
    }
}
