// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Bounded native trace recording and viewport queries.

mod renderer;
pub use renderer::{TimelineLabel, TimelineRenderer, TimelineRow, TimelineView};

use std::{
    cell::{Cell, OnceCell},
    collections::{BTreeMap, VecDeque},
    num::NonZeroUsize,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Instant,
};

/// Identifies a time domain. Only calibrated clocks may share a domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Clock(pub u64);

impl Clock {
    /// Monotonic host clock relative to capture creation.
    pub const CPU: Self = Self(0);
}

/// Lane type, extensible to counters and other producers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneKind {
    /// One instrumented host thread.
    Cpu,
    /// One GPU queue or execution stream.
    Gpu,
    /// An external interval producer.
    External,
}

/// Metadata attached to a lane.
#[derive(Clone, Debug)]
pub struct LaneInfo {
    /// Display name.
    pub name: Arc<str>,
    /// Source type.
    pub kind: LaneKind,
    /// Time domain for all events on this lane.
    pub clock: Clock,
}

/// A completed interval in nanoseconds within its lane's clock domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// Start timestamp.
    pub start: u64,
    /// End timestamp, inclusive of zero-duration markers.
    pub end: u64,
    /// Static label; no allocation on the producer hot path.
    pub name: &'static str,
    /// Nested row index.
    pub depth: u16,
    /// Stable category color, packed as little-endian RGBA.
    pub color: u32,
}

#[derive(Debug)]
struct Source {
    info: LaneInfo,
    receiver: Receiver<Span>,
    dropped: Arc<AtomicU64>,
}

#[derive(Debug)]
struct Shared {
    epoch: Instant,
    active: AtomicBool,
    sources: Mutex<Vec<Lane>>,
    capacity: NonZeroUsize,
    next_clock: AtomicU64,
}

/// Shared registration and recording control. Cloning does not allocate.
#[derive(Clone, Debug)]
pub struct Capture(Arc<Shared>);

impl Capture {
    /// Start a capture with a bounded per-producer pending queue.
    #[must_use]
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self(Arc::new(Shared {
            epoch: Instant::now(),
            active: AtomicBool::new(true),
            sources: Mutex::new(Vec::new()),
            capacity,
            next_clock: AtomicU64::new(1),
        }))
    }

    /// Pause or resume admission of new scopes and external events.
    pub fn set_recording(&self, active: bool) {
        self.0.active.store(active, Ordering::Relaxed);
    }

    /// Allocate an independent timestamp domain for a new GPU or external clock.
    #[must_use]
    pub fn new_clock(&self) -> Clock {
        Clock(self.0.next_clock.fetch_add(1, Ordering::Relaxed))
    }

    /// Whether new scopes and external events are being admitted.
    #[must_use]
    pub fn recording(&self) -> bool {
        self.0.active.load(Ordering::Relaxed)
    }

    /// Host-relative monotonic nanoseconds.
    #[must_use]
    pub fn now(&self) -> u64 {
        u64::try_from(self.0.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Register the calling thread under its Rust name and thread identity.
    #[must_use]
    pub fn thread(&self) -> Producer {
        let thread = std::thread::current();
        self.lane(LaneInfo {
            name: Arc::from(format!(
                "{} ({:?})",
                thread.name().unwrap_or("CPU thread"),
                thread.id()
            )),
            kind: LaneKind::Cpu,
            clock: Clock::CPU,
        })
    }

    /// Register an independent source. Keep its producer for its lifetime.
    #[must_use]
    pub fn lane(&self, info: LaneInfo) -> Producer {
        let (sender, receiver) = mpsc::sync_channel(self.0.capacity.get());
        let dropped = Arc::new(AtomicU64::new(0));
        self.0
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Lane {
                source: Source {
                    info,
                    receiver,
                    dropped: Arc::clone(&dropped),
                },
                history: VecDeque::new(),
                rows: BTreeMap::new(),
                evicted: 0,
            });
        Producer {
            capture: self.clone(),
            sender,
            dropped,
            depth: Cell::new(0),
        }
    }

    /// Move newly registered producers to the sole history owner.
    fn take_sources(&self) -> Vec<Lane> {
        std::mem::take(
            &mut *self
                .0
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

/// Single-thread producer. Scope recording never locks the registration
/// mutex, allocates labels or waits for the consumer.
#[derive(Debug)]
pub struct Producer {
    capture: Capture,
    sender: SyncSender<Span>,
    dropped: Arc<AtomicU64>,
    depth: Cell<u16>,
}

impl Producer {
    /// Record a completed interval from an external clock or subsystem.
    pub fn record(&self, span: Span) {
        if self.capture.0.active.load(Ordering::Relaxed) {
            self.send(span);
        }
    }

    /// Count samples lost upstream, e.g. when a GPU timestamp ring fills.
    pub fn report_dropped(&self, count: u64) {
        self.dropped.fetch_add(count, Ordering::Relaxed);
    }

    fn send(&self, span: Span) {
        if span.end < span.start || self.sender.try_send(span).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Measure a nested closure, including unwinding. The closure boundary
    /// enforces stack discipline even when the caller uses early returns.
    pub fn scope<R>(&self, name: &'static str, color: u32, work: impl FnOnce() -> R) -> R {
        let _scope = self.begin_scope(name, color);
        work()
    }

    fn begin_scope(&self, name: &'static str, color: u32) -> Scope<'_> {
        let depth = self.depth.get();
        let start = if self.capture.0.active.load(Ordering::Relaxed) && depth < u16::MAX {
            self.depth.set(depth + 1);
            Some(self.capture.now())
        } else {
            None
        };
        Scope {
            producer: self,
            name,
            color,
            depth,
            start,
        }
    }
}

/// Scope ending on drop, including unwinding.
#[derive(Debug)]
struct Scope<'a> {
    producer: &'a Producer,
    name: &'static str,
    color: u32,
    depth: u16,
    start: Option<u64>,
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            self.producer
                .depth
                .set(self.producer.depth.get().saturating_sub(1));
            self.producer.send(Span {
                start,
                end: self.producer.capture.now(),
                name: self.name,
                depth: self.depth,
                color: self.color,
            });
        }
    }
}

// A time-ordered deque and prefix maximum index. In the common case of
// sequential, non-overlapping scopes, insertion and FIFO eviction are O(1).
#[derive(Debug, Default)]
struct Row {
    spans: VecDeque<Span>,
    max_end: VecDeque<u64>,
}

impl Row {
    fn insert(&mut self, span: Span) {
        let index = if self
            .spans
            .back()
            .is_none_or(|last| last.start <= span.start)
        {
            self.spans.len()
        } else {
            self.spans.partition_point(|s| s.start <= span.start)
        };
        self.spans.insert(index, span);
        self.max_end.insert(index, 0);
        self.reindex_from(index);
    }

    fn remove(&mut self, span: Span) {
        let start = self.spans.partition_point(|s| s.start < span.start);
        let index = self
            .spans
            .iter()
            .skip(start)
            .take_while(|s| s.start == span.start)
            .position(|s| *s == span)
            .map(|offset| start + offset)
            .expect("history and row index agree");
        self.spans.remove(index);
        let removed = self.max_end.remove(index);
        if self.max_end.get(index).copied() == removed {
            self.reindex_from(index);
        }
    }

    fn reindex_from(&mut self, index: usize) {
        let mut end = index.checked_sub(1).map_or(0, |i| self.max_end[i]);
        for (span, maximum) in self.spans.iter().zip(&mut self.max_end).skip(index) {
            end = end.max(span.end);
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

/// History of one producer, indexed by nesting depth.
#[derive(Debug)]
pub struct Lane {
    source: Source,
    history: VecDeque<Span>,
    rows: BTreeMap<u16, Row>,
    evicted: u64,
}

impl Lane {
    /// Lane identity and clock.
    #[must_use]
    pub const fn info(&self) -> &LaneInfo {
        &self.source.info
    }

    /// Producer-side loss, including queue overflow.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.source.dropped.load(Ordering::Relaxed)
    }

    /// History loss due to the configured capacity.
    #[must_use]
    pub const fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Observed nesting rows, in depth order. Empty rows are retained to avoid reflow.
    pub fn depths(&self) -> impl Iterator<Item = u16> + '_ {
        self.rows.keys().copied()
    }

    /// Latest retained interval end in this lane.
    #[must_use]
    pub fn latest(&self) -> Option<u64> {
        self.rows
            .values()
            .filter_map(|row| row.max_end.back().copied())
            .max()
    }

    /// Query only intervals intersecting a time range, including long spans
    /// beginning before the viewport and asynchronously delivered spans.
    pub fn visible(&self, depth: u16, start: u64, end: u64) -> impl Iterator<Item = &Span> {
        self.rows
            .get(&depth)
            .into_iter()
            .flat_map(move |row| row.visible(start, end))
    }

    fn evict_oldest(&mut self) {
        if let Some(old) = self.history.pop_front() {
            self.rows
                .get_mut(&old.depth)
                .expect("retained span has row")
                .remove(old);
            self.evicted = self.evicted.saturating_add(1);
        }
    }

    fn drain(&mut self, capacity: usize) -> bool {
        let mut changed = false;
        while self.history.len() > capacity {
            self.evict_oldest();
            changed = true;
        }
        // Bound consumer work even if producers continuously refill.
        for _ in 0..capacity {
            let Ok(span) = self.source.receiver.try_recv() else {
                break;
            };
            if self.history.len() == capacity {
                self.evict_oldest();
            }
            self.rows.entry(span.depth).or_default().insert(span);
            self.history.push_back(span);
            changed = true;
        }
        changed
    }
}

/// Sole consumer of a capture. History is bounded independently per lane.
#[derive(Debug)]
pub struct History {
    capture: Capture,
    lanes: Vec<Lane>,
    capacity: NonZeroUsize,
    revision: u64,
    identity: u64,
}

impl History {
    /// Attach the sole history consumer.
    #[must_use]
    pub fn new(capture: Capture, capacity: NonZeroUsize) -> Self {
        static IDENTITIES: AtomicU64 = AtomicU64::new(0);
        Self {
            capture,
            lanes: Vec::new(),
            capacity,
            revision: 0,
            identity: IDENTITIES.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Drain pending producers and report whether retained content changed.
    pub fn collect(&mut self) -> bool {
        let sources = self.capture.take_sources();
        let mut changed = !sources.is_empty();
        self.lanes.extend(sources);
        for lane in &mut self.lanes {
            changed |= lane.drain(self.capacity.get());
        }
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    /// Stable registration-ordered lanes.
    #[must_use]
    pub fn lanes(&self) -> &[Lane] {
        &self.lanes
    }

    /// Latest retained end in a single clock domain.
    #[must_use]
    pub fn latest(&self, clock: Clock) -> Option<u64> {
        self.lanes
            .iter()
            .filter(|lane| lane.info().clock == clock)
            .filter_map(Lane::latest)
            .max()
    }

    /// Content revision for retained rendering.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    const fn identity(&self) -> u64 {
        self.identity
    }
}

impl Drop for History {
    fn drop(&mut self) {
        // Closing the window must not disconnect already-instrumented threads.
        let mut sources = self
            .capture
            .0
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.lanes.append(&mut sources);
        *sources = std::mem::take(&mut self.lanes);
    }
}

static GLOBAL: OnceLock<Capture> = OnceLock::new();
thread_local! {
    static CPU_LANE: OnceCell<Producer> = const { OnceCell::new() };
}

/// Enable the process's native instrumentation once, returning the capture
/// to attach to the application's sole history consumer.
#[must_use]
pub fn global_capture(capacity: NonZeroUsize) -> Capture {
    GLOBAL.get_or_init(|| Capture::new(capacity)).clone()
}

/// Record an instrumented scope on the calling thread when the global
/// capture is enabled. No clock read, allocation or registration when disabled.
pub fn profile<R>(name: &'static str, color: u32, work: impl FnOnce() -> R) -> R {
    let Some(capture) = GLOBAL.get() else {
        return work();
    };
    if !capture.0.active.load(Ordering::Relaxed) {
        return work();
    }
    CPU_LANE.with(|lane| {
        lane.get_or_init(|| capture.thread())
            .scope(name, color, work)
    })
}

/// Explicit tick-to-nanosecond transform. Never infer CPU/GPU synchronization
/// from submission or asynchronous completion times.
#[derive(Clone, Copy, Debug)]
pub struct GpuClock {
    /// Device timestamp anchor.
    pub tick_origin: u64,
    /// Corresponding nanosecond value in the lane's declared clock domain.
    pub ns_origin: u64,
    /// GPU tick period in nanoseconds.
    pub period_ns: f64,
}

impl GpuClock {
    /// Convert a GPU timestamp relative to the anchor without first rounding
    /// the potentially very large absolute tick value.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Subtract integer ticks before converting a finite, checked, nonnegative duration."
    )]
    pub fn nanoseconds(self, tick: u64) -> Option<u64> {
        if !self.period_ns.is_finite() || self.period_ns <= 0.0 {
            return None;
        }
        let offset = (tick.abs_diff(self.tick_origin) as f64 * self.period_ns).round();
        if !offset.is_finite() || offset >= u64::MAX as f64 {
            return None;
        }
        let offset = offset as u64;
        if tick >= self.tick_origin {
            self.ns_origin.checked_add(offset)
        } else {
            self.ns_origin.checked_sub(offset)
        }
    }

    /// Convert and record one raw GPU timestamp pair.
    /// Returns false for an invalid clock, wrap or out-of-domain pair.
    pub fn record(
        self,
        producer: &Producer,
        ticks: [u64; 2],
        name: &'static str,
        depth: u16,
        color: u32,
    ) -> bool {
        let Some(start) = self.nanoseconds(ticks[0]) else {
            return false;
        };
        let Some(end) = self.nanoseconds(ticks[1]) else {
            return false;
        };
        if ticks[1] < ticks[0] || end < start {
            return false;
        }
        producer.record(Span {
            start,
            end,
            name,
            depth,
            color,
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_out_of_order_history_and_clock_domains() {
        let capture = Capture::new(NonZeroUsize::new(3).unwrap());
        let mut history = History::new(capture.clone(), NonZeroUsize::new(2).unwrap());
        let gpu = capture.lane(LaneInfo {
            name: Arc::from("GPU"),
            kind: LaneKind::Gpu,
            clock: Clock(1),
        });
        let span = |start, end| Span {
            start,
            end,
            name: "test",
            depth: 0,
            color: 0,
        };
        gpu.record(span(40, 50));
        gpu.record(span(20, 100));
        gpu.record(span(30, 35));
        gpu.record(span(0, 5));
        assert!(history.collect(), "initial registration and events");
        assert!(history.collect(), "bounded drain leaves one event");
        let lane = &history.lanes()[0];
        assert_eq!(lane.dropped(), 1, "overflow reported");
        assert_eq!(lane.evicted(), 1, "history capped");
        assert_eq!(
            lane.visible(0, 45, 46).copied().collect::<Vec<_>>(),
            [span(20, 100)],
            "long interval remains visible"
        );
        assert_eq!(lane.info().clock, Clock(1), "GPU clock not fabricated");
    }

    #[test]
    fn reopen_preserves_producers_and_history() {
        let capture = Capture::new(NonZeroUsize::new(8).unwrap());
        let cpu = capture.thread();
        {
            let mut first = History::new(capture.clone(), NonZeroUsize::new(8).unwrap());
            cpu.scope("before", 0, || {});
            assert!(first.collect());
        }
        cpu.scope("after", 0, || {});
        let mut second = History::new(capture, NonZeroUsize::new(8).unwrap());
        assert!(second.collect());
        assert_eq!(second.lanes()[0].visible(0, 0, u64::MAX).count(), 2);
    }

    #[test]
    fn gpu_tick_precision() {
        let clock = GpuClock {
            tick_origin: u64::MAX - 100,
            ns_origin: 1000,
            period_ns: 2.5,
        };
        assert_eq!(clock.nanoseconds(u64::MAX - 98), Some(1005));
        assert_eq!(clock.nanoseconds(u64::MAX - 102), Some(995));
    }

    #[test]
    fn nested_scopes_and_pause() {
        let capture = Capture::new(NonZeroUsize::new(8).unwrap());
        let mut history = History::new(capture.clone(), NonZeroUsize::new(8).unwrap());
        let cpu = capture.thread();
        {
            cpu.scope("outer", 0, || cpu.scope("inner", 0, || {}));
        }
        capture.set_recording(false);
        cpu.scope("paused", 0, || {});
        assert!(history.collect(), "scopes collected");
        let lane = &history.lanes()[0];
        let outer = lane.visible(0, 0, u64::MAX).next().unwrap();
        let inner = lane.visible(1, 0, u64::MAX).next().unwrap();
        assert!(
            outer.start <= inner.start && inner.end <= outer.end,
            "nested clock bounds"
        );
        assert_eq!(
            lane.visible(0, 0, u64::MAX).count(),
            1,
            "paused scope omitted"
        );
    }
}
