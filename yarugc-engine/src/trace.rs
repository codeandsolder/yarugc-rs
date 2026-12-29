// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Fixed-record native instrumentation into GPU-owned memory.
//!
//! Scope exit appends a 24-byte interval to a small per-thread write
//! combiner, flushed into its current mapped allocation. Frame publication
//! exchanges ownership of buffers rather than parsing or collecting events.

mod frame_directory;
mod geometry;
mod gpu;
pub use gpu::{
    GpuInterval, GpuPassTimestamps, GpuTraceBlock, GpuTraceFrame, GpuTraceRing, ResolvedGpuTrace,
};
mod history;
pub use geometry::{
    PendingTraceHit, RecordedTraceHit, TraceGeometry, TraceGlyphRange, TraceGpuView, TraceHit,
    TraceLabelOutput, TraceLabels, TraceLaneRows, TracePick, TraceScene, TraceScopeStyle,
    TraceViewport,
};
mod producer;
mod session;
pub use history::{TraceBlock, TraceHistory};
pub use session::{CaptureOptions, CaptureStats, TraceCapture};

use crate::upload::{LeasePlacement, PublishedLease};
use anyhow::{Context, Result, ensure};
use std::{
    num::NonZeroUsize,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};

pub use producer::{ScopeSite, TraceScope};

static ACTIVE_TOKEN: AtomicU64 = AtomicU64::new(0);
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
static SESSION: Mutex<Option<Weak<Shared>>> = Mutex::new(None);
static SITES: Mutex<Vec<ScopeInfo>> = Mutex::new(Vec::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn next_token() -> u64 {
    NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
}

/// Register the calling worker with the active native capture, if any.
/// Use before a measured region to keep first-use allocation outside it.
#[must_use = "Check that the worker has a recording lane"]
pub fn prepare_thread() -> bool {
    producer::prepare_current_thread(ACTIVE_TOKEN.load(Ordering::Acquire))
}

/// Monotonic host timestamp in nanoseconds, relative to a process-local origin.
#[must_use = "Use the host trace timestamp"]
pub fn now_ns() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    u64::try_from(ORIGIN.get_or_init(Instant::now).elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// GPU record layout. Thread/lane identity is implicit in the containing buffer.
/// The two timestamps are portable as pairs of u32 words in WGSL.
#[derive(Clone, Copy, Debug, Eq, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Interval {
    /// Original monotonic host start, even for scopes crossing frames.
    pub start_ns: u64,
    /// Host completion timestamp.
    pub end_ns: u64,
    /// Process-stable call-site metadata index.
    pub scope_id: u32,
    /// Nesting row within the thread's lane.
    pub depth: u32,
}

const _: () = assert!(size_of::<Interval>() == 24, "GPU interval layout");

/// Immutable, once-registered call-site metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScopeInfo {
    /// Stable index, used directly by the GPU label table.
    pub id: u32,
    /// Function or explicit scope name.
    pub name: &'static str,
    /// Source file.
    pub file: &'static str,
    /// Source line.
    pub line: u32,
}

/// Look up immutable callsite metadata for a targeted inspection.
#[must_use = "Use selected scope metadata"]
pub fn scope_info(id: u32) -> Option<ScopeInfo> {
    lock(&SITES).get(id as usize).copied()
}

fn register_site(name: &'static str, file: &'static str, line: u32) -> Option<u32> {
    let mut sites = lock(&SITES);
    let id = u32::try_from(sites.len()).ok()?;
    sites.push(ScopeInfo {
        id,
        name,
        file,
        line,
    });
    drop(sites);
    Some(id)
}

/// Retained maximum nesting depth, with exact removal on frame eviction.
#[derive(Debug, Default)]
struct DepthCounts(std::collections::BTreeMap<u32, usize>);

impl DepthCounts {
    fn insert(&mut self, depth: u32) {
        *self.0.entry(depth).or_default() += 1;
    }

    fn remove(&mut self, depth: u32) {
        if let std::collections::btree_map::Entry::Occupied(mut count) = self.0.entry(depth) {
            if *count.get() == 1 {
                count.remove();
            } else {
                *count.get_mut() -= 1;
            }
        }
    }

    fn maximum(&self) -> u32 {
        self.0.last_key_value().map_or(0, |(&depth, _)| depth)
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// Immutable metadata for one registered CPU lane.
#[derive(Debug)]
pub struct LaneInfo {
    /// Stable session-local lane index.
    pub id: u32,
    /// Thread name (possibly empty for unnamed workers).
    pub name: Box<str>,
}

/// Explicit equal-sized per-thread ring allocation budget.
#[derive(Clone, Copy, Debug)]
pub struct RecorderConfig {
    /// Records that fit in a single frame buffer.
    pub records_per_slot: NonZeroUsize,
    /// Number of independently owned buffers per thread.
    pub slots_per_lane: NonZeroUsize,
    /// Maximum number of registered threads during this session.
    pub max_lanes: NonZeroUsize,
    /// Integrated primary memory or portable staging placement.
    pub placement: LeasePlacement,
}

impl RecorderConfig {
    fn slot_bytes(self) -> Result<usize> {
        self.records_per_slot
            .get()
            .checked_mul(size_of::<Interval>())
            .context("trace slot size overflow")
    }

    /// Maximum mapped-buffer allocation, excluding driver metadata.
    ///
    /// # Errors
    /// The product exceeds the host address space.
    pub fn allocation_budget(self) -> Result<usize> {
        self.slot_bytes()?
            .checked_mul(self.slots_per_lane.get())
            .and_then(|bytes| bytes.checked_mul(self.max_lanes.get()))
            .context("trace allocation budget overflow")
    }

    fn validate(self, device: &wgpu::Device) -> Result<()> {
        self.allocation_budget()?;
        ensure!(
            u32::try_from(self.max_lanes.get()).is_ok()
                && u32::try_from(self.records_per_slot.get()).is_ok(),
            "trace index exceeds GPU representation"
        );
        let bytes = u64::try_from(self.slot_bytes()?)?;
        ensure!(
            bytes <= device.limits().max_buffer_size,
            "trace slot exceeds device buffer limit"
        );
        if self.placement == LeasePlacement::Shared {
            ensure!(
                device
                    .features()
                    .contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS)
                    && bytes <= device.limits().max_storage_buffer_binding_size,
                "trace shared primary buffer not supported"
            );
        }
        Ok(())
    }
}

/// A completed batch of one thread's fixed-layout interval records.
/// No CPU readback or decoding is needed to bind this data for rendering.
#[derive(Debug)]
pub struct TraceChunk {
    /// Original recording epoch, even if publication was delayed.
    pub epoch: u64,
    /// Lane owning these records.
    pub lane: u32,
    /// Maximum recorded nesting depth in this chunk.
    pub max_depth: u32,
    /// Smallest start and largest end in the buffer, for block-level culling.
    pub bounds: [u64; 2],
    /// Number of complete GPU interval records.
    pub records: u32,
    /// GPU ownership. Retain on shared memory; copy and retire on discrete.
    pub lease: PublishedLease,
}

/// Host frame timing and admission counters, not a decoded event snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameBoundary {
    /// Closed recording epoch.
    pub epoch: u64,
    /// Host start/end timestamps.
    pub cpu: [u64; 2],
    /// Events lost since the previous boundary because of admission pressure.
    pub omitted: u64,
}

#[derive(Debug)]
struct RecordingState {
    epoch: AtomicU64,
    token: AtomicU64,
    omitted: AtomicU64,
    closed: AtomicBool,
}

impl RecordingState {
    fn omit(&self) {
        self.omitted.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct Shared {
    device: wgpu::Device,
    config: RecorderConfig,
    state: Arc<RecordingState>,
    lanes: Mutex<Vec<Arc<producer::Lane>>>,
    next_lane: AtomicUsize,
}

impl Shared {
    fn new(device: &wgpu::Device, config: RecorderConfig, token: u64) -> Self {
        Self {
            device: device.clone(),
            config,
            state: Arc::new(RecordingState {
                epoch: AtomicU64::new(0),
                token: AtomicU64::new(token),
                omitted: AtomicU64::new(0),
                closed: AtomicBool::new(false),
            }),
            lanes: Mutex::new(Vec::new()),
            next_lane: AtomicUsize::new(0),
        }
    }

    fn close(&self) {
        self.state.token.store(0, Ordering::Release);
        self.state.closed.store(true, Ordering::Release);
        // Worker TLS may outlive the session; release mapped allocations.
        for lane in lock(&self.lanes).iter() {
            lane.close();
        }
    }

    fn register_lane(&self, token: u64) -> Option<Arc<producer::Lane>> {
        let index = self
            .next_lane
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |index| {
                (index < self.config.max_lanes.get()).then_some(index + 1)
            })
            .ok()?;
        let lane = Arc::new(
            producer::Lane::new(
                &self.device,
                self.config,
                Arc::clone(&self.state),
                u32::try_from(index).ok()?,
            )
            .ok()?,
        );
        // Allocate outside the registration lock, so the frame thread never
        // waits for driver resource creation.
        let mut lanes = lock(&self.lanes);
        if self.state.closed.load(Ordering::Acquire)
            || self.state.token.load(Ordering::Acquire) != token
        {
            return None;
        }
        lanes.push(Arc::clone(&lane));
        drop(lanes);
        Some(lane)
    }
}

/// One process-local, host-owned native capture session.
///
/// A render-thread boundary rotates quiescent lanes and drains only buffer
/// descriptors. Active writers are never interrupted; they observe the new
/// epoch on their next scope exit, preserving their original timestamps.
#[derive(Debug)]
pub struct TraceRecorder {
    shared: Arc<Shared>,
    previous_boundary: u64,
    token: u64,
    sealed: Vec<producer::SealedChunk>,
}

impl TraceRecorder {
    /// Start a session on the host's existing device.
    ///
    /// # Errors
    /// Another session is attached or its ring configuration is invalid.
    pub fn new(device: &wgpu::Device, config: RecorderConfig) -> Result<Self> {
        config.validate(device)?;
        let mut current = lock(&SESSION);
        ensure!(
            current.as_ref().and_then(Weak::upgrade).is_none(),
            "native trace already attached"
        );
        let token = next_token();
        let shared = Arc::new(Shared::new(device, config, token));
        let previous_boundary = now_ns();
        *current = Some(Arc::downgrade(&shared));
        ACTIVE_TOKEN.store(token, Ordering::Release);
        drop(current);
        Ok(Self {
            shared,
            previous_boundary,
            token,
            sealed: Vec::new(),
        })
    }

    /// Restart the fixed per-thread rings after a physical budget change.
    /// Existing history must be retired by the host first. Static scope IDs
    /// survive; old guards cannot write into the new recording generation.
    ///
    /// # Errors
    /// The new configuration exceeds device limits.
    pub fn restart(&mut self, config: RecorderConfig) -> Result<()> {
        config.validate(&self.shared.device)?;
        let token = if self.recording() { next_token() } else { 0 };
        {
            let shared = Arc::new(Shared::new(&self.shared.device, config, token));
            ACTIVE_TOKEN.store(0, Ordering::Release);
            self.shared.close();
            self.sealed.clear();
            *lock(&SESSION) = Some(Arc::downgrade(&shared));
            self.shared = shared;
        }
        self.previous_boundary = now_ns();
        self.token = token;
        ACTIVE_TOKEN.store(token, Ordering::Release);
        Ok(())
    }

    /// Pause or resume without discarding published history. A scope spanning
    /// a pause/resume is not attributed to the new recording generation.
    pub fn set_recording(&mut self, active: bool) {
        if active == self.recording() {
            return;
        }
        self.token = if active { next_token() } else { 0 };
        if active {
            self.previous_boundary = now_ns();
        }
        self.shared.state.token.store(self.token, Ordering::Release);
        ACTIVE_TOKEN.store(self.token, Ordering::Release);
    }

    /// Whether new scopes are being recorded.
    #[must_use = "Use the recording state"]
    pub const fn recording(&self) -> bool {
        self.token != 0
    }

    /// Register the calling thread ahead of its first measured scope. This
    /// performs the one-time allocation of that thread's equal-sized ring.
    #[must_use = "Check thread registration before measuring its work"]
    pub fn prepare_current_thread(&self) -> bool {
        producer::prepare_current_thread(self.token)
    }

    /// Visit registered lane metadata. Call when metadata/layout changes.
    pub fn visit_lanes(&self, mut visit: impl FnMut(&LaneInfo)) {
        for lane in lock(&self.shared.lanes).iter() {
            visit(&lane.info);
        }
    }

    /// Visit newly registered callsites and return the next metadata cursor.
    /// This does not inspect interval records or require GPU readback.
    #[must_use = "Advance the metadata cursor"]
    pub fn visit_scopes_since(cursor: usize, mut visit: impl FnMut(ScopeInfo)) -> usize {
        let sites = lock(&SITES);
        for &site in sites.iter().skip(cursor) {
            visit(site);
        }
        sites.len()
    }

    /// Close one frame and append available device-owned chunks to a caller's
    /// retained directory. Live boundaries never wait on producer locks.
    ///
    /// A busy lane can publish late, with its original epoch. The actual
    /// interval timestamps, not the delivery epoch, define visibility.
    /// After pausing, the final boundary drains all in-flight lane writes
    /// once, so an idle host does not strand completed records.
    pub fn finish_frame(&mut self, completed: &mut Vec<TraceChunk>) -> FrameBoundary {
        let boundary = now_ns();
        let epoch = self.shared.state.epoch.fetch_add(1, Ordering::AcqRel);
        {
            let final_boundary = !self.recording();
            let lanes = if final_boundary {
                Some(lock(&self.shared.lanes))
            } else {
                match self.shared.lanes.try_lock() {
                    Ok(lanes) => Some(lanes),
                    Err(TryLockError::Poisoned(error)) => Some(error.into_inner()),
                    Err(TryLockError::WouldBlock) => None,
                }
            };
            if let Some(lanes) = lanes {
                for lane in lanes.iter() {
                    lane.seal(epoch.wrapping_add(1), &mut self.sealed, final_boundary);
                }
            }
        }
        completed.extend(
            self.sealed
                .drain(..)
                .filter_map(producer::SealedChunk::publish),
        );
        FrameBoundary {
            epoch,
            cpu: [
                std::mem::replace(&mut self.previous_boundary, boundary),
                boundary,
            ],
            omitted: self.shared.state.omitted.swap(0, Ordering::AcqRel),
        }
    }
}

impl Drop for TraceRecorder {
    fn drop(&mut self) {
        ACTIVE_TOKEN.store(0, Ordering::Release);
        *lock(&SESSION) = None;
        self.shared.close();
    }
}

/// Instrument a named static scope, with one metadata registration per callsite.
#[macro_export]
macro_rules! trace_scope {
    ($name:expr) => {
        let _yarugc_trace_scope = $crate::trace_scope_guard!($name);
    };
}

/// Instrument a named scope and return its optional same-thread RAII guard.
#[macro_export]
macro_rules! trace_scope_guard {
    ($name:expr) => {{
        static SITE: $crate::trace::ScopeSite = $crate::trace::ScopeSite::new();
        SITE.enter(|| $name, file!(), line!())
    }};
}

/// Conditionally instrument a named scope.
#[macro_export]
macro_rules! trace_scope_if {
    ($condition:expr, $name:expr) => {
        let _yarugc_trace_scope = if $condition {
            $crate::trace_scope_guard!($name)
        } else {
            None
        };
    };
}

/// Instrument a function, lazily obtaining its qualified static name.
#[macro_export]
macro_rules! trace_function {
    () => {
        let _yarugc_trace_scope = {
            const fn __yarugc_trace_marker() {}
            static SITE: $crate::trace::ScopeSite = $crate::trace::ScopeSite::new();
            SITE.enter(
                || {
                    let name = std::any::type_name_of_val(&__yarugc_trace_marker);
                    name.strip_suffix("::__yarugc_trace_marker").unwrap_or(name)
                },
                file!(),
                line!(),
            )
        };
    };
}
