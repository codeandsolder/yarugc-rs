// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Frame-oriented native trace history and viewport queries.

mod capture;
mod renderer;
pub use capture::Capture;
pub use renderer::{
    ClockView, ClockViews, TimelineLabel, TimelineRenderer, TimelineRow, TimelineView,
};
pub use wgpu_profiler;

use anyhow::{Context, Result};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, VecDeque},
    num::NonZeroUsize,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// Independent timestamp domains. GPU time is not assumed to be CPU time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Clock {
    /// Puffin's monotonic host clock.
    Cpu,
    /// The device timestamp clock.
    Gpu,
}

/// Lane type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneKind {
    /// A profiled host thread.
    Cpu,
    /// A GPU execution stream.
    Gpu,
}

/// Metadata attached to a lane.
#[derive(Clone, Debug)]
pub struct LaneInfo {
    /// Display name.
    pub name: Rc<str>,
    /// Source type.
    pub kind: LaneKind,
    /// Time domain for all events on this lane.
    pub clock: Clock,
}

// A scope can be reported by a second thread before Puffin has delivered
// the registering thread's metadata. Resolve that handle in place when its
// metadata arrives so all retained events immediately get their proper name.
#[derive(Debug, Default)]
struct ScopeLabel(OnceCell<LabelData>);

#[derive(Debug)]
struct LabelData {
    name: Box<str>,
    color: u32,
    location: Box<str>,
}

impl ScopeLabel {
    fn new(name: &str, color: u32) -> Rc<Self> {
        Rc::new(Self(OnceCell::from(LabelData {
            name: name.into(),
            color,
            location: "".into(),
        })))
    }

    fn from_details(detail: &puffin::ScopeDetails) -> LabelData {
        let name = detail.name().as_ref();
        LabelData {
            name: name.into(),
            color: capture::color(name),
            location: detail.location().into_boxed_str(),
        }
    }

    fn resolve(&self, detail: &puffin::ScopeDetails) {
        let _ = self.0.get_or_init(|| Self::from_details(detail));
    }
}

/// A completed interval in nanoseconds within its lane's clock domain.
#[derive(Clone, Debug)]
pub struct Span {
    /// Start timestamp.
    pub start: u64,
    /// End timestamp, inclusive of zero-duration markers.
    pub end: u64,
    label: Rc<ScopeLabel>,
    /// Nested row index.
    pub depth: u16,
}

impl PartialEq for Span {
    fn eq(&self, other: &Self) -> bool {
        self.start == other.start
            && self.end == other.end
            && self.depth == other.depth
            && Rc::ptr_eq(&self.label, &other.label)
    }
}

impl Eq for Span {}

impl Span {
    /// Display name, shared across occurrences of the same scope.
    #[must_use = "Use the scope name."]
    pub fn name(&self) -> &str {
        self.label
            .0
            .get()
            .map_or("Unresolved scope", |data| data.name.as_ref())
    }

    /// Source file and line for instrumented CPU scopes.
    #[must_use = "Use the scope source location."]
    pub fn location(&self) -> &str {
        self.label.0.get().map_or("", |data| data.location.as_ref())
    }

    /// Stable category color, packed as little-endian RGBA.
    #[must_use = "Use the scope color."]
    pub fn color(&self) -> u32 {
        self.label.0.get().map_or(0xff9a_9a9a, |data| data.color)
    }
}

// This is the hot decoded event representation, not a wire format.
const _: () = assert!(size_of::<Span>() <= 32, "decoded spans must fit 32 bytes");

/// Retained decoded-history budget, excluding shared metadata, backend working memory and GPU buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryLimits {
    /// Maximum accounted retained bytes across all lanes.
    pub bytes: NonZeroUsize,
    /// Maximum elapsed history, measured at application frame boundaries.
    pub duration: Duration,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            bytes: NonZeroUsize::new(64 * 1024 * 1024).unwrap_or(NonZeroUsize::MIN),
            duration: Duration::from_secs(10),
        }
    }
}

/// GPU availability for a particular CPU frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuFrame {
    /// The asynchronous result has not arrived.
    Pending,
    /// Resolved device clock interval; not calibrated against the CPU.
    Ready([u64; 2]),
    /// No timestamps were available, or the backend discarded this frame.
    Unavailable,
}

/// Host frame interval and the result of its GPU work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSummary {
    /// Monotonic host frame number.
    pub id: u64,
    /// Host frame start and end.
    pub cpu: [u64; 2],
    /// GPU completion state.
    pub gpu: GpuFrame,
    /// Intervals omitted because the decoded history budget was exhausted.
    pub lost_spans: u64,
}

impl FrameSummary {
    /// Host frame duration.
    #[must_use = "Use the frame duration."]
    pub const fn duration_ns(self) -> u64 {
        self.cpu[1].saturating_sub(self.cpu[0])
    }
}

#[derive(Debug)]
struct Frame {
    summary: FrameSummary,
    // These are consumer-side references for eviction, never producer queues.
    spans: Vec<(usize, Span)>,
    bytes: usize,
}

// Account for the row entry, frame eviction entry and prefix index.
const SPAN_BYTES: usize = size_of::<(usize, Span)>() + size_of::<Span>() + size_of::<u64>();

struct SpanWriter<'a> {
    frame: &'a mut Frame,
    lane: &'a mut Lane,
    lane_id: usize,
    remaining: usize,
    bytes: &'a mut usize,
    lost: &'a mut u64,
}

impl SpanWriter<'_> {
    fn insert(&mut self, span: Span) {
        if self.remaining == 0 {
            self.frame.summary.lost_spans = self.frame.summary.lost_spans.saturating_add(1);
            *self.lost = self.lost.saturating_add(1);
            return;
        }
        self.remaining -= 1;
        self.frame.bytes += SPAN_BYTES;
        *self.bytes += SPAN_BYTES;
        self.lane
            .rows
            .entry(span.depth)
            .or_default()
            .insert(span.clone());
        self.frame.spans.push((self.lane_id, span));
    }
}

// A time-ordered deque and prefix maximum index. Sequential insertion
// and FIFO eviction are constant-time; delayed scopes can arrive out of order.
#[derive(Debug, Default)]
struct Row {
    spans: VecDeque<Span>,
    max_end: VecDeque<u64>,
}

impl Row {
    fn insert(&mut self, span: Span) {
        if self
            .spans
            .back()
            .is_none_or(|last| last.start <= span.start)
        {
            let maximum = self.max_end.back().copied().unwrap_or(0).max(span.end);
            self.spans.push_back(span);
            self.max_end.push_back(maximum);
            return;
        }
        let index = self.spans.partition_point(|s| s.start <= span.start);
        let maximum = index
            .checked_sub(1)
            .map_or(span.end, |i| self.max_end[i].max(span.end));
        self.spans.insert(index, span);
        self.max_end.insert(index, maximum);
        self.reindex_from(index + 1);
    }

    fn remove(&mut self, span: &Span) -> Result<()> {
        if self.spans.front() == Some(span) {
            self.spans.pop_front();
            let removed = self.max_end.pop_front();
            if self.max_end.front().copied() == removed {
                self.reindex_from(0);
            }
            return Ok(());
        }
        let start = self.spans.partition_point(|s| s.start < span.start);
        let index = self
            .spans
            .iter()
            .skip(start)
            .take_while(|s| s.start == span.start)
            .position(|s| s == span)
            .map(|offset| start + offset)
            .context("history and row index disagree")?;
        self.spans.remove(index);
        let removed = self.max_end.remove(index);
        if self.max_end.get(index).copied() == removed {
            self.reindex_from(index);
        }
        Ok(())
    }

    fn reindex_from(&mut self, index: usize) {
        let mut end = index.checked_sub(1).map_or(0, |i| self.max_end[i]);
        for (span, maximum) in self.spans.iter().zip(&mut self.max_end).skip(index) {
            end = end.max(span.end);
            if *maximum == end {
                break;
            }
            *maximum = end;
        }
    }

    fn visible(&self, start: u64, end: u64) -> impl Iterator<Item = &Span> {
        let lo = self.max_end.partition_point(|&v| v < start);
        let hi = self.spans.partition_point(|v| v.start <= end);
        self.spans
            .range(lo.min(hi)..hi)
            .filter(move |s| s.end >= start)
    }
}

// Viewport-specific query parameters. Exact picking continues to use visible().
#[derive(Clone, Copy, Debug)]
pub(super) struct DisplayRange {
    pub(super) bounds: [u64; 2],
    pub(super) origin: u64,
    pub(super) duration: u64,
    pub(super) pixels: u32,
    pub(super) coalesce: bool,
}

impl Row {
    fn display(&self, range: DisplayRange) -> impl Iterator<Item = &Span> {
        let [start, end] = range.bounds;
        let hi = self.spans.partition_point(|span| span.start <= end);
        let mut i = self
            .max_end
            .partition_point(|&maximum| maximum < start)
            .min(hi);
        std::iter::from_fn(move || {
            while i < hi {
                let span = &self.spans[i];
                i += 1;
                if span.end < start {
                    continue;
                }
                if range.coalesce && range.pixels > 0 && range.duration > 0 {
                    let relative = span.start.max(start).saturating_sub(range.origin);
                    let bucket = u128::from(relative) * u128::from(range.pixels)
                        / u128::from(range.duration);
                    let next = (bucket + 1) * u128::from(range.duration);
                    let cutoff = range.origin.saturating_add(
                        u64::try_from(next.div_ceil(u128::from(range.pixels))).unwrap_or(u64::MAX),
                    );
                    // Skip only intervals wholly in this pixel. The prefix
                    // maximum prevents skipping a long interval starting here.
                    if span.end < cutoff
                        && i < hi
                        && self.spans[i].start < cutoff
                        && self.max_end[i] < cutoff
                    {
                        let after_starts = self
                            .spans
                            .partition_point(|candidate| candidate.start < cutoff);
                        let after_ends = self.max_end.partition_point(|&maximum| maximum < cutoff);
                        i = i.max(after_starts.min(after_ends).min(hi));
                    }
                }
                return Some(span);
            }
            None
        })
    }
}

/// Indexed history of a single source.
#[derive(Debug)]
pub struct Lane {
    info: LaneInfo,
    rows: BTreeMap<u16, Row>,
}

impl Lane {
    /// Lane identity and clock.
    #[must_use = "Use lane metadata."]
    pub const fn info(&self) -> &LaneInfo {
        &self.info
    }

    /// Observed nesting rows, in depth order.
    pub fn depths(&self) -> impl Iterator<Item = u16> + '_ {
        self.rows.keys().copied()
    }

    /// Latest retained interval end in this lane.
    #[must_use = "Use the latest timestamp."]
    pub fn latest(&self) -> Option<u64> {
        self.rows
            .values()
            .filter_map(|row| row.max_end.back().copied())
            .max()
    }

    /// Query intervals intersecting a time range.
    pub fn visible(&self, depth: u16, start: u64, end: u64) -> impl Iterator<Item = &Span> {
        self.rows
            .get(&depth)
            .into_iter()
            .flat_map(move |row| row.visible(start, end))
    }

    pub(super) fn display(&self, depth: u16, range: DisplayRange) -> impl Iterator<Item = &Span> {
        self.rows
            .get(&depth)
            .into_iter()
            .flat_map(move |row| row.display(range))
    }
}

/// Consumer-side, globally bounded index of completed frame snapshots.
/// The upstream profilers own recording and asynchronous readback.
#[derive(Debug)]
pub struct History {
    lanes: Vec<Lane>,
    frames: VecDeque<Frame>,
    limits: HistoryLimits,
    bytes: usize,
    expired: u64,
    gpu_dropped: u64,
    lost_spans: u64,
    revision: u64,
    identity: u64,
}

impl History {
    fn new(limits: HistoryLimits) -> Self {
        static IDENTITIES: AtomicU64 = AtomicU64::new(0);
        Self {
            lanes: Vec::new(),
            frames: VecDeque::new(),
            limits,
            bytes: 0,
            expired: 0,
            gpu_dropped: 0,
            lost_spans: 0,
            revision: 0,
            identity: IDENTITIES.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Current history limits.
    #[must_use = "Use the current limits."]
    pub const fn limits(&self) -> HistoryLimits {
        self.limits
    }

    /// Accounted retained bytes (not a process RSS measurement).
    #[must_use = "Use the retained byte count."]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Number of evicted frames.
    #[must_use = "Use the expired frame count."]
    pub const fn expired(&self) -> u64 {
        self.expired
    }

    /// Number of backend GPU frames discarded before completion.
    #[must_use = "Use the dropped GPU count."]
    pub const fn gpu_dropped(&self) -> u64 {
        self.gpu_dropped
    }

    /// Number of individual spans omitted by the history budget.
    #[must_use = "Use the omitted span count."]
    pub const fn lost_spans(&self) -> u64 {
        self.lost_spans
    }

    /// Stable lane indices.
    #[must_use = "Use the lanes."]
    pub fn lanes(&self) -> &[Lane] {
        &self.lanes
    }

    /// Retained frame summaries, oldest first.
    pub fn frames(&self) -> impl DoubleEndedIterator<Item = FrameSummary> + ExactSizeIterator + '_ {
        self.frames.iter().map(|frame| frame.summary)
    }

    /// Find a retained frame by its host identity.
    #[must_use = "Use the selected frame."]
    pub fn frame(&self, id: u64) -> Option<FrameSummary> {
        self.frame_index(id)
            .and_then(|index| self.frames.get(index))
            .map(|frame| frame.summary)
    }

    fn frame_index(&self, id: u64) -> Option<usize> {
        let last = self.frames.len().checked_sub(1)?;
        if self.frames[last].summary.id == id {
            return Some(last);
        }
        self.frames
            .binary_search_by_key(&id, |frame| frame.summary.id)
            .ok()
    }

    /// Prefer the newest resolved frame, without pairing unrelated CPU/GPU data.
    #[must_use = "Use the live frame."]
    pub fn live_frame(&self) -> Option<FrameSummary> {
        self.frames()
            .rev()
            .find(|frame| frame.gpu != GpuFrame::Pending)
            .or_else(|| self.frames().next_back())
    }

    /// Latest retained end in a single clock domain.
    #[must_use = "Use the latest timestamp."]
    pub fn latest(&self, clock: Clock) -> Option<u64> {
        self.lanes
            .iter()
            .filter(|lane| lane.info.clock == clock)
            .filter_map(Lane::latest)
            .max()
    }

    /// Content revision for retained rendering.
    #[must_use = "Use the content revision."]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    const fn identity(&self) -> u64 {
        self.identity
    }

    fn register_lane(&mut self, info: LaneInfo) -> usize {
        let index = self.lanes.len();
        self.lanes.push(Lane {
            info,
            rows: BTreeMap::new(),
        });
        self.revision = self.revision.wrapping_add(1);
        index
    }

    fn begin_frame(&mut self, summary: FrameSummary) -> Result<()> {
        let bytes = size_of::<Frame>();
        while self.bytes.saturating_add(bytes) > self.limits.bytes.get() && !self.frames.is_empty()
        {
            self.evict_oldest()?;
        }
        if bytes > self.limits.bytes.get() {
            self.expired = self.expired.saturating_add(1);
            return Ok(());
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.frames.push_back(Frame {
            summary,
            spans: Vec::new(),
            bytes,
        });
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    fn span_writer(
        &mut self,
        frame_id: u64,
        lane: usize,
        count: usize,
    ) -> Result<Option<SpanWriter<'_>>> {
        if self.frame_index(frame_id).is_none() {
            return Ok(None);
        }
        // Reserve once for a completed stream, not once for every decoded span.
        // Never evict the destination frame or newer frames to append late data.
        let requested = SPAN_BYTES.saturating_mul(count);
        while self.bytes.saturating_add(requested) > self.limits.bytes.get()
            && self
                .frames
                .front()
                .is_some_and(|frame| frame.summary.id < frame_id)
        {
            self.evict_oldest()?;
        }
        let index = self
            .frame_index(frame_id)
            .context("reserved destination frame disappeared")?;
        let available =
            (self.limits.bytes.get().saturating_sub(self.bytes) / SPAN_BYTES).min(count);
        let frame = &mut self.frames[index];
        frame.spans.reserve(available);
        Ok(Some(SpanWriter {
            frame,
            lane: self.lanes.get_mut(lane).context("missing indexed lane")?,
            lane_id: lane,
            remaining: available,
            bytes: &mut self.bytes,
            lost: &mut self.lost_spans,
        }))
    }

    fn add_span(&mut self, frame_id: u64, lane: usize, span: Span) -> Result<()> {
        if let Some(mut writer) = self.span_writer(frame_id, lane, 1)? {
            writer.insert(span);
        }
        Ok(())
    }

    fn finish_gpu(&mut self, id: u64, state: GpuFrame) {
        if let Some(index) = self.frame_index(id) {
            let frame = &mut self.frames[index];
            frame.summary.gpu = state;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    fn discard_gpu(&mut self, id: u64) {
        self.gpu_dropped = self.gpu_dropped.saturating_add(1);
        self.finish_gpu(id, GpuFrame::Unavailable);
    }

    fn evict_oldest(&mut self) -> Result<()> {
        let Some(frame) = self.frames.pop_front() else {
            return Ok(());
        };
        for (lane, span) in &frame.spans {
            let rows = &mut self
                .lanes
                .get_mut(*lane)
                .context("missing indexed lane")?
                .rows;
            let row = rows.get_mut(&span.depth).context("missing indexed row")?;
            row.remove(span)?;
            // Release high-water allocations after a budget reduction.
            if row.spans.capacity() > row.spans.len().saturating_mul(2).max(64) {
                row.spans.shrink_to_fit();
                row.max_end.shrink_to_fit();
            }
        }
        self.bytes = self.bytes.saturating_sub(frame.bytes);
        self.expired = self.expired.saturating_add(1);
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    fn evict(&mut self, now: u64) -> Result<()> {
        let age_limit = u64::try_from(self.limits.duration.as_nanos()).unwrap_or(u64::MAX);
        while self.frames.front().is_some_and(|frame| {
            self.bytes > self.limits.bytes.get()
                || now.saturating_sub(frame.summary.cpu[1]) > age_limit
        }) {
            self.evict_oldest()?;
        }
        Ok(())
    }

    fn set_limits(&mut self, limits: HistoryLimits, now: u64) -> Result<()> {
        if self.limits != limits {
            self.limits = limits;
            self.revision = self.revision.wrapping_add(1);
        }
        self.evict(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: u64, end: u64) -> Span {
        Span {
            start,
            end,
            label: ScopeLabel::new("test", 0),
            depth: 0,
        }
    }

    #[test]
    fn overview_skips_subpixel_runs_without_losing_long_intervals() {
        let mut row = Row::default();
        for start in 0..10_000 {
            row.insert(span(start * 10, start * 10 + 1));
        }
        let long = span(505, 50_000);
        row.insert(long.clone());
        let range = DisplayRange {
            bounds: [0, 100_000],
            origin: 0,
            duration: 100_000,
            pixels: 100,
            coalesce: true,
        };
        let displayed: Vec<_> = row.display(range).collect();
        assert!(
            displayed.len() < 5200,
            "subpixel runs skipped even with overlapping intervals"
        );
        assert!(displayed.contains(&&long), "long interval preserved");
        assert_eq!(
            row.display(DisplayRange {
                coalesce: false,
                ..range
            })
            .count(),
            10_001,
            "exact filtered/selected rendering"
        );
    }

    #[test]
    fn prefix_index_matches_linear_oracle_after_mixed_insertions_and_eviction() -> Result<()> {
        let mut row = Row::default();
        let mut oracle = Vec::new();
        // Delayed worker completions, duplicate starts and overlapping intervals.
        for n in 0..128_u64 {
            let start = (n * 37) % 97;
            let event = span(start, start + (n * 11) % 51);
            row.insert(event.clone());
            oracle.push(event);
        }
        for remove in 0..96 {
            for start in [0, 20, 70, 120] {
                let end = start + 7;
                let expected = oracle
                    .iter()
                    .filter(|s| s.start <= end && s.end >= start)
                    .count();
                assert_eq!(
                    row.visible(start, end).count(),
                    expected,
                    "index must match linear oracle after {remove} evictions"
                );
            }
            let event = oracle.remove((remove * 13) % oracle.len());
            row.remove(&event)?;
        }
        Ok(())
    }

    #[test]
    fn stream_reservation_matches_scalar_admission() -> Result<()> {
        let limits = HistoryLimits {
            bytes: NonZeroUsize::new(size_of::<Frame>() * 2 + SPAN_BYTES * 10)
                .context("test budget")?,
            duration: Duration::MAX,
        };
        let build = |batch: bool| -> Result<History> {
            let mut h = History::new(limits);
            let lane = h.register_lane(LaneInfo {
                name: "test".into(),
                kind: LaneKind::Cpu,
                clock: Clock::Cpu,
            });
            for id in 0..5_u64 {
                h.begin_frame(FrameSummary {
                    id,
                    cpu: [id * 10, id * 10 + 10],
                    gpu: GpuFrame::Unavailable,
                    lost_spans: 0,
                })?;
                let count = if id == 4 { 15 } else { 6 };
                if batch {
                    let mut writer = h.span_writer(id, lane, count)?.context("missing writer")?;
                    for n in 0..count {
                        writer.insert(span(
                            id * 10 + u64::try_from(n)?,
                            id * 10 + u64::try_from(n)? + 1,
                        ));
                    }
                } else {
                    for n in 0..count {
                        h.add_span(
                            id,
                            lane,
                            span(id * 10 + u64::try_from(n)?, id * 10 + u64::try_from(n)? + 1),
                        )?;
                    }
                }
            }
            Ok(h)
        };
        let bulk = build(true)?;
        let scalar = build(false)?;
        assert_eq!(bulk.bytes(), scalar.bytes(), "equal budget accounting");
        assert_eq!(
            bulk.frames().collect::<Vec<_>>(),
            scalar.frames().collect::<Vec<_>>(),
            "equal frame eviction and losses"
        );
        let times = |h: &History| {
            h.lanes()[0]
                .visible(0, 0, u64::MAX)
                .map(|s| (s.start, s.end))
                .collect::<Vec<_>>()
        };
        assert_eq!(times(&bulk), times(&scalar), "equal retained intervals");
        Ok(())
    }

    #[test]
    fn budget_change_invalidates_display_without_eviction() -> Result<()> {
        let limits = HistoryLimits::default();
        let mut history = History::new(limits);
        let before = history.revision();
        history.set_limits(limits, 0)?;
        assert_eq!(history.revision(), before, "identical limits are a no-op");
        history.set_limits(
            HistoryLimits {
                duration: Duration::from_secs(30),
                ..limits
            },
            0,
        )?;
        assert_ne!(
            history.revision(),
            before,
            "budget text needs a fresh presentation"
        );
        Ok(())
    }

    #[test]
    fn global_budget_and_late_gpu_result() -> Result<()> {
        let mut h = History::new(HistoryLimits {
            bytes: NonZeroUsize::new(4096).context("budget")?,
            duration: Duration::from_nanos(10),
        });
        let lane = h.register_lane(LaneInfo {
            name: "CPU".into(),
            kind: LaneKind::Cpu,
            clock: Clock::Cpu,
        });
        h.begin_frame(FrameSummary {
            id: 1,
            cpu: [0, 10],
            gpu: GpuFrame::Pending,
            lost_spans: 0,
        })?;
        h.add_span(1, lane, span(0, 8))?;
        h.begin_frame(FrameSummary {
            id: 2,
            cpu: [10, 20],
            gpu: GpuFrame::Pending,
            lost_spans: 0,
        })?;
        h.add_span(2, lane, span(5, 15))?;
        h.finish_gpu(1, GpuFrame::Ready([100, 110]));
        assert_eq!(
            h.live_frame().map(|f| f.id),
            Some(1),
            "live chooses complete frame"
        );
        h.evict(21)?;
        assert_eq!(h.frames().count(), 1, "old frame removed");
        assert_eq!(
            h.lanes()[lane].visible(0, 0, 20).count(),
            1,
            "late interval retained"
        );
        h.finish_gpu(1, GpuFrame::Ready([100, 110]));
        assert!(
            h.frame(1).is_none(),
            "late result cannot recreate an expired frame"
        );
        h.set_limits(
            HistoryLimits {
                bytes: NonZeroUsize::MIN,
                duration: Duration::MAX,
            },
            21,
        )?;
        assert_eq!(h.bytes(), 0, "global byte cap");
        Ok(())
    }
}
