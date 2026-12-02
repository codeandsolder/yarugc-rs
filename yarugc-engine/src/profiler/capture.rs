// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Frame boundary adapter for the upstream Puffin and wgpu profilers.

use std::{
    cell::{Cell, Ref, RefCell},
    collections::{BTreeMap, HashMap, VecDeque},
    fmt,
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use puffin::{
    FrameData, FrameSinkId, GlobalProfiler, Reader, ScopeCollection, ScopeId, Stream, ThreadInfo,
};
use wgpu_profiler::{GpuProfiler, GpuProfilerSettings, GpuTimerQueryResult};

use super::{
    Clock, FrameSummary, GpuFrame, History, HistoryLimits, LaneInfo, LaneKind, ScopeLabel, Span,
};
use crate::gpu_work::GpuContext;

static CAPTURE_ATTACHED: AtomicBool = AtomicBool::new(false);
const PENDING_GPU_FRAMES: usize = 3;
const GPU_OFFSET: u64 = 1 << 50;

type Mailbox = Arc<Mutex<Option<Arc<FrameData>>>>;

/// Host-owned capture session. CPU recording is provided by Puffin's
/// thread-local instrumentation. Only the frame-boundary adapter runs here.
#[derive(Clone, Debug)]
pub struct Capture(Rc<Session>);

struct Session {
    mailbox: Mailbox,
    sink: FrameSinkId,
    history: RefCell<History>,
    cpu: RefCell<CpuReader>,
    gpu: RefCell<Option<GpuReader>>,
    gpu_used: Cell<bool>,
    recording: Cell<bool>,
    awaiting_scope_snapshot: Cell<bool>,
    previous_boundary: Cell<u64>,
    next_frame: Cell<u64>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureSession")
            .field("next_frame", &self.next_frame)
            .field("recording", &puffin::are_scopes_on())
            .finish_non_exhaustive()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        puffin::set_scopes_on(false);
        let _ = GlobalProfiler::lock().remove_sink(self.sink);
        CAPTURE_ATTACHED.store(false, Ordering::Release);
    }
}

impl Capture {
    /// Start the process's single embedded capture session.
    ///
    /// # Errors
    /// Another capture already owns the Puffin frame boundary.
    pub fn new(limits: HistoryLimits) -> Result<Self> {
        anyhow::ensure!(
            CAPTURE_ATTACHED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "a native capture is already attached"
        );
        let mailbox = Mailbox::default();
        let receiver = Arc::clone(&mailbox);
        let mut profiler = GlobalProfiler::lock();
        let sink = profiler.add_sink(Box::new(move |frame| {
            *receiver
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(frame);
        }));
        profiler.emit_scope_snapshot();
        drop(profiler);
        puffin::set_scopes_on(true);
        Ok(Self(Rc::new(Session {
            mailbox,
            sink,
            history: RefCell::new(History::new(limits)),
            cpu: RefCell::new(CpuReader::default()),
            gpu: RefCell::new(None),
            gpu_used: Cell::new(false),
            recording: Cell::new(true),
            awaiting_scope_snapshot: Cell::new(true),
            previous_boundary: Cell::new(now()),
            next_frame: Cell::new(0),
        })))
    }

    /// Whether CPU and newly opened GPU scopes are being recorded.
    #[must_use = "Use the recording state."]
    pub fn recording(&self) -> bool {
        self.0.recording.get()
    }

    /// Pause or resume capture. Existing GPU queries are still resolved.
    pub fn set_recording(&self, active: bool) {
        if active && !self.recording() {
            self.0.previous_boundary.set(now());
        }
        self.0.recording.set(active);
        puffin::set_scopes_on(active);
    }

    /// Access the retained frame index without copying the capture.
    #[must_use = "Inspect the retained trace."]
    pub fn history(&self) -> Ref<'_, History> {
        self.0.history.borrow()
    }

    /// Set global decoded-history limits at runtime.
    ///
    /// # Errors
    /// Reports an inconsistent retained index.
    pub fn set_limits(&self, limits: HistoryLimits) -> Result<()> {
        let mut history = self.0.history.borrow_mut();
        let boundary = history
            .frames()
            .next_back()
            .map_or_else(now, |frame| frame.cpu[1]);
        history.set_limits(limits, boundary)
    }

    /// Attach the shared application GPU. With no timestamp feature, CPU-only
    /// capture continues without allocating query resources.
    ///
    /// # Errors
    /// The capture already has a GPU, or profiler initialization failed.
    pub fn attach_gpu(&self, context: GpuContext<'_>) -> Result<()> {
        let device = context.device;
        let mut gpu = self.0.gpu.borrow_mut();
        anyhow::ensure!(gpu.is_none(), "GPU capture already attached");
        if device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            let profiler = GpuProfiler::new(
                device,
                GpuProfilerSettings {
                    enable_timer_queries: true,
                    enable_debug_groups: false,
                    max_num_pending_frames: PENDING_GPU_FRAMES,
                },
            )?;
            let lane = self.0.history.borrow_mut().register_lane(LaneInfo {
                name: "GPU queue (independent clock)".into(),
                kind: LaneKind::Gpu,
                clock: Clock::Gpu,
            });
            *gpu = Some(GpuReader {
                profiler,
                queue: context.queue.clone(),
                lane,
                pending: VecDeque::with_capacity(PENDING_GPU_FRAMES),
                anchor: None,
                labels: HashMap::new(),
            });
        }
        Ok(())
    }

    /// Open GPU queries on this frame. Drop the borrow before resolving
    /// the encoder. All application and overlay passes use this same instance.
    #[must_use = "Use the active GPU profiler to instrument a pass."]
    pub fn gpu_profiler(&self) -> Option<Ref<'_, GpuProfiler>> {
        if !self.recording() {
            return None;
        }
        let profiler = Ref::filter_map(self.0.gpu.borrow(), |gpu| {
            gpu.as_ref().map(|gpu| &gpu.profiler)
        })
        .ok()?;
        self.0.gpu_used.set(true);
        Some(profiler)
    }

    /// Instrument an encoder region, closing its timestamp scope even if
    /// the encoding closure returns an error. When recording is off or the
    /// adapter cannot timestamp inside encoders, only the closure runs.
    pub fn encode_gpu<T>(
        capture: Option<&Self>,
        label: &'static str,
        encoder: &mut wgpu::CommandEncoder,
        encode: impl FnOnce(&mut wgpu::CommandEncoder) -> T,
    ) -> T {
        if let Some(profiler) = capture.and_then(Self::gpu_profiler) {
            let scope = profiler.scope(label, encoder);
            encode(scope.recorder)
        } else {
            encode(encoder)
        }
    }

    /// Resolve queries in an encoder immediately before its submission.
    pub fn resolve_gpu(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.0.gpu_used.get()
            && let Some(gpu) = self.0.gpu.borrow_mut().as_mut()
        {
            gpu.profiler.resolve_queries(encoder);
        }
    }

    /// Whether submitted GPU queries still need asynchronous collection.
    #[must_use = "Use the pending GPU state to schedule nonblocking polling."]
    pub fn has_pending_gpu(&self) -> bool {
        self.0
            .gpu
            .borrow()
            .as_ref()
            .is_some_and(|gpu| !gpu.pending.is_empty())
    }

    /// Collect completed GPU results after the host has polled the device.
    /// Returns whether retained history changed; never waits for GPU work.
    /// An idle inspector can refresh its existing snapshot without recording
    /// another application frame.
    ///
    /// # Errors
    /// Reports an invalid GPU timestamp or frame association.
    pub fn collect_gpu(&self) -> Result<bool> {
        if let Some(gpu) = self.0.gpu.borrow_mut().as_mut() {
            if gpu.pending.is_empty() {
                return Ok(false);
            }
            let mut history = self.0.history.borrow_mut();
            let revision = history.revision();
            gpu.collect(&mut history)?;
            return Ok(history.revision() != revision);
        }
        Ok(false)
    }

    /// Close exactly one host frame, after all game and profiler passes have
    /// been submitted and their CPU scopes have exited. The next redraw uses
    /// the retained previous frame. Poll the device non-blockingly in the host.
    ///
    /// GPU results may become available later; they are attached to the original
    /// host frame ID rather than the frame in which readback finished.
    ///
    /// # Errors
    /// Reports malformed upstream data or unclosed/unresolved GPU queries.
    pub fn finish_frame(&self) -> Result<()> {
        let boundary = now();
        let start = self.0.previous_boundary.replace(boundary);
        let id = self.0.next_frame.get();
        self.0.next_frame.set(id.wrapping_add(1));
        {
            let mut profiler = GlobalProfiler::lock();
            // Puffin consumes its full-snapshot request even if the frame has
            // no completed scopes. Retry until a nonempty snapshot arrives.
            if self.0.awaiting_scope_snapshot.get() {
                profiler.emit_scope_snapshot();
            }
            profiler.new_frame();
        }
        // This work belongs to the new frame, not the snapshot just closed.
        puffin::profile_scope!("Profiler process frame");
        let cpu_frame = self
            .0
            .mailbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut history = self.0.history.borrow_mut();
        let mut gpu = self.0.gpu.borrow_mut();
        let has_gpu = self.0.gpu_used.replace(false);
        if self.recording() || cpu_frame.is_some() || has_gpu {
            history.begin_frame(FrameSummary {
                id,
                cpu: [start, boundary],
                gpu: if has_gpu {
                    GpuFrame::Pending
                } else {
                    GpuFrame::Unavailable
                },
                lost_spans: 0,
            })?;
        }
        if let Some(frame) = cpu_frame {
            if frame.full_delta {
                self.0.awaiting_scope_snapshot.set(false);
            }
            self.0.cpu.borrow_mut().ingest(&frame, id, &mut history)?;
        }
        if let Some(gpu) = gpu.as_mut() {
            gpu.collect(&mut history)?;
            if has_gpu {
                gpu.end_frame(id, &mut history)?;
                gpu.collect(&mut history)?;
            }
        }
        // Paused traces remain available for inspection; only explicit budget
        // changes or recording advancement expire the rolling window.
        if self.recording() || has_gpu {
            history.evict(boundary)?;
        }
        Ok(())
    }
}

fn now() -> u64 {
    u64::try_from(puffin::now_ns()).unwrap_or(0)
}

#[derive(Default)]
struct CpuReader {
    scopes: ScopeCollection,
    labels: HashMap<ScopeId, Rc<ScopeLabel>>,
    unresolved: Vec<ScopeId>,
    lanes: BTreeMap<ThreadInfo, usize>,
}

impl CpuReader {
    fn ingest(&mut self, frame: &FrameData, id: u64, history: &mut History) -> Result<()> {
        for detail in &frame.scope_delta {
            self.scopes.insert(Arc::clone(detail));
        }
        if !frame.scope_delta.is_empty() {
            self.unresolved.retain(|id| {
                let Some(detail) = self.scopes.fetch_by_id(id) else {
                    return true;
                };
                if let Some(label) = self.labels.get(id) {
                    label.resolve(detail);
                }
                false
            });
        }
        let unpacked = frame
            .unpacked()
            .map_err(|error| anyhow::anyhow!("Puffin frame: {error}"))?;
        for (thread, stream) in &unpacked.thread_streams {
            let lane = if let Some(&lane) = self.lanes.get(thread) {
                lane
            } else {
                let name = if thread.name.is_empty() {
                    "CPU thread"
                } else {
                    &thread.name
                };
                let lane = history.register_lane(LaneInfo {
                    name: format!("{name} #{}", history.lanes().len()).into(),
                    kind: LaneKind::Cpu,
                    clock: Clock::Cpu,
                });
                self.lanes.insert(thread.clone(), lane);
                lane
            };
            self.read_scopes(
                &stream.stream,
                Reader::from_start(&stream.stream),
                0,
                id,
                lane,
                history,
            )?;
        }
        Ok(())
    }

    fn read_scopes(
        &mut self,
        stream: &Stream,
        reader: Reader<'_>,
        depth: u16,
        frame: u64,
        lane: usize,
        history: &mut History,
    ) -> Result<()> {
        for scope in reader {
            let scope = scope.map_err(|error| anyhow::anyhow!("Puffin scope: {error:?}"))?;
            let label = self.labels.entry(scope.id).or_insert_with(|| {
                let label = Rc::new(ScopeLabel::default());
                if let Some(detail) = self.scopes.fetch_by_id(&scope.id) {
                    label.resolve(detail);
                } else {
                    self.unresolved.push(scope.id);
                }
                label
            });
            let start = u64::try_from(scope.record.start_ns)?;
            let end = u64::try_from(scope.record.stop_ns())?;
            history.add_span(
                frame,
                lane,
                Span {
                    start,
                    end,
                    label: Rc::clone(label),
                    depth,
                },
            )?;
            if scope.child_begin_position < scope.child_end_position {
                let children = Reader::with_offset(stream, scope.child_begin_position)
                    .map_err(|error| anyhow::anyhow!("Puffin child: {error:?}"))?;
                let depth = depth
                    .checked_add(1)
                    .context("CPU trace nesting exceeds index")?;
                self.read_scopes(stream, children, depth, frame, lane, history)?;
            }
        }
        Ok(())
    }
}

struct GpuReader {
    profiler: GpuProfiler,
    queue: wgpu::Queue,
    lane: usize,
    pending: VecDeque<u64>,
    anchor: Option<f64>,
    labels: HashMap<String, Weak<ScopeLabel>>,
}

impl GpuReader {
    fn end_frame(&mut self, id: u64, history: &mut History) -> Result<()> {
        self.profiler.end_frame()?;
        // Match upstream's exact overflow policy: discard the newest existing
        // pending frame, preserving the oldest in-flight result.
        if self.pending.len() == PENDING_GPU_FRAMES
            && let Some(dropped) = self.pending.pop_back()
        {
            history.discard_gpu(dropped);
        }
        self.pending.push_back(id);
        Ok(())
    }

    fn collect(&mut self, history: &mut History) -> Result<()> {
        while let Some(results) = self
            .profiler
            .process_finished_frame(self.queue.get_timestamp_period())
        {
            let id = self
                .pending
                .pop_front()
                .context("GPU result without host frame")?;
            if history.frame(id).is_none() {
                continue;
            }
            self.labels.retain(|_, label| label.strong_count() > 0);
            let mut range = None;
            self.read_queries(&results, 0, id, history, &mut range)?;
            history.finish_gpu(id, range.map_or(GpuFrame::Unavailable, GpuFrame::Ready));
        }
        Ok(())
    }

    fn read_queries(
        &mut self,
        queries: &[GpuTimerQueryResult],
        depth: u16,
        id: u64,
        history: &mut History,
        range: &mut Option<[u64; 2]>,
    ) -> Result<()> {
        for query in queries {
            if let Some(time) = &query.time {
                let anchor = *self.anchor.get_or_insert(time.start);
                let start = gpu_ns(anchor, time.start)?;
                let end = gpu_ns(anchor, time.end)?;
                if end >= start {
                    let bounds = range.get_or_insert([start, end]);
                    bounds[0] = bounds[0].min(start);
                    bounds[1] = bounds[1].max(end);
                    let label = self
                        .labels
                        .get(query.label.as_str())
                        .and_then(Weak::upgrade)
                        .unwrap_or_else(|| {
                            let label = ScopeLabel::new(&query.label, color(&query.label));
                            self.labels
                                .insert(query.label.clone(), Rc::downgrade(&label));
                            label
                        });
                    history.add_span(
                        id,
                        self.lane,
                        Span {
                            start,
                            end,
                            label,
                            depth,
                        },
                    )?;
                }
            }
            if !query.nested_queries.is_empty() {
                let depth = depth
                    .checked_add(1)
                    .context("GPU trace nesting exceeds index")?;
                self.read_queries(&query.nested_queries, depth, id, history, range)?;
            }
        }
        Ok(())
    }
}

fn gpu_ns(anchor: f64, seconds: f64) -> Result<u64> {
    let relative = seconds - anchor;
    let offset = u64::try_from(Duration::try_from_secs_f64(relative.abs())?.as_nanos())?;
    if relative.is_sign_negative() {
        GPU_OFFSET.checked_sub(offset)
    } else {
        GPU_OFFSET.checked_add(offset)
    }
    .context("GPU time outside representable domain")
}

pub(super) fn color(name: &str) -> u32 {
    const PALETTE: [[u8; 4]; 8] = [
        [59, 141, 216, 255],
        [45, 154, 117, 255],
        [144, 99, 202, 255],
        [187, 124, 66, 255],
        [65, 156, 169, 255],
        [189, 82, 124, 255],
        [112, 137, 200, 255],
        [125, 151, 77, 255],
    ];
    let hash = name
        .bytes()
        .fold(0_u8, |hash, byte| hash.rotate_left(5) ^ byte);
    u32::from_le_bytes(PALETTE[usize::from(hash) % PALETTE.len()])
}

// Only this test installs a global Puffin capture; the index tests are pure.
#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroUsize;

    // The macro's first caller holds an outer scope while a second
    // thread reports the same static ID. The metadata arrives later.
    fn shared_callsite() {
        puffin::profile_scope!("late metadata scope");
        std::hint::black_box(123);
    }
    fn verify_late_metadata(capture: &Capture) -> Result<()> {
        std::thread::scope(|threads| -> Result<()> {
            let (registered_tx, registered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let first = threads.spawn(move || -> Result<()> {
                puffin::profile_scope!("hold registration");
                shared_callsite();
                registered_tx.send(())?;
                release_rx.recv()?;
                Ok(())
            });
            registered_rx.recv()?;
            let second = threads.spawn(shared_callsite);
            second
                .join()
                .map_err(|_| anyhow::anyhow!("second worker panicked"))?;
            capture.finish_frame()?;
            let old = {
                let history = capture.history();
                let frame = history
                    .live_frame()
                    .context("missing delayed metadata frame")?;
                history
                    .lanes()
                    .iter()
                    .flat_map(|lane| lane.visible(0, frame.cpu[0], frame.cpu[1]))
                    .find(|span| span.name() == "Unresolved scope")
                    .cloned()
            };
            release_tx.send(())?;
            first
                .join()
                .map_err(|_| anyhow::anyhow!("first worker panicked"))??;
            capture.finish_frame()?;
            let old = old.context("missing unresolved label")?;
            assert_eq!(
                old.name(),
                "late metadata scope",
                "earlier events share resolved metadata"
            );
            assert!(!old.location().is_empty(), "source location available");
            Ok(())
        })
    }

    #[test]
    fn captures_completed_cpu_frames_and_distinct_workers() -> Result<()> {
        let capture = Capture::new(HistoryLimits::default())?;
        let workers = (0..2)
            .map(|i| {
                std::thread::Builder::new()
                    .name(format!("capture worker {i}"))
                    .spawn(|| {
                        puffin::profile_scope!("worker");
                        {
                            puffin::profile_scope!("nested worker");
                            std::hint::black_box(123);
                        }
                    })
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        for worker in workers {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("capture worker panicked"))?;
        }
        {
            puffin::profile_scope!("frame zero");
            std::hint::black_box(456);
        }
        capture.finish_frame()?;
        {
            let history = capture.history();
            let frame = history.live_frame().context("missing initial frame")?;
            assert_eq!(frame.id, 0, "first host frame");
            let workers = history
                .lanes()
                .iter()
                .filter(|lane| lane.info().name.starts_with("capture worker"))
                .collect::<Vec<_>>();
            assert_eq!(workers.len(), 2, "distinct lanes for worker threads");
            for lane in workers {
                assert!(
                    lane.visible(0, frame.cpu[0], frame.cpu[1])
                        .any(|span| span.name() == "worker"),
                    "outer worker scope"
                );
                assert!(
                    lane.visible(1, frame.cpu[0], frame.cpu[1])
                        .any(|span| span.name() == "nested worker"),
                    "inner worker scope"
                );
            }
        }
        {
            puffin::profile_scope!("frame one");
            std::hint::black_box(789);
        }
        capture.finish_frame()?;
        {
            let history = capture.history();
            let frame = history.live_frame().context("missing second frame")?;
            assert_eq!(frame.id, 1, "second host frame");
            assert!(
                history
                    .lanes()
                    .iter()
                    .flat_map(|lane| lane.visible(0, frame.cpu[0], frame.cpu[1]))
                    .any(|span| span.name() == "frame one"),
                "latest frame contains new work"
            );
        }
        verify_late_metadata(&capture)?;
        capture.set_recording(false);
        capture.finish_frame()?;
        let before = capture.history().frames().len();
        {
            puffin::profile_scope!("paused");
            std::hint::black_box(42);
        }
        capture.finish_frame()?;
        assert_eq!(
            capture.history().frames().len(),
            before,
            "paused capture is stable"
        );
        capture.set_limits(HistoryLimits {
            bytes: NonZeroUsize::new(1024).context("history budget")?,
            duration: Duration::from_secs(10),
        })?;
        assert!(capture.history().bytes() <= 1024, "global budget enforced");
        drop(capture);
        let reopened = Capture::new(HistoryLimits::default())?;
        // A newly attached sink can encounter an empty boundary before
        // any existing static callsite is executed again.
        reopened.finish_frame()?;
        shared_callsite();
        reopened.finish_frame()?;
        let history = reopened.history();
        let frame = history.live_frame().context("missing reopened frame")?;
        assert!(
            history
                .lanes()
                .iter()
                .flat_map(|lane| lane.visible(0, frame.cpu[0], frame.cpu[1]))
                .any(|span| span.name() == "late metadata scope"),
            "empty boundary must not lose the new sink's scope snapshot"
        );
        Ok(())
    }
}
