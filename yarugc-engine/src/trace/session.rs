// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Host-owned direct capture session shared by application and profiler view.

use super::{
    FrameBoundary, GpuTraceFrame, GpuTraceRing, Interval, LaneInfo, RecorderConfig, ScopeInfo,
    TraceChunk, TraceHistory, TraceRecorder,
};
use crate::{
    gpu_work::{GpuContext, Recording},
    upload::LeasePlacement,
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::{Ref, RefCell},
    num::{NonZeroU32, NonZeroUsize},
    rc::Rc,
    time::Duration,
};

/// Physical memory ceiling and circular-buffer configuration.
///
/// All lanes have equal slot size. The byte ceiling includes the maximum
/// CPU write-ring allocation, the discrete resident mirror and GPU timestamps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureOptions {
    /// Maximum total trace buffer bytes, excluding driver metadata.
    pub bytes: NonZeroUsize,
    /// Maximum elapsed history duration.
    pub duration: Duration,
    /// Maximum number of retained host frame epochs.
    pub frames: NonZeroU32,
    /// Maximum registered CPU lanes.
    pub lanes: NonZeroUsize,
    /// Maximum GPU scope pairs per host frame.
    pub gpu_pairs: NonZeroU32,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            bytes: NonZeroUsize::new(64 * 1024 * 1024).unwrap_or(NonZeroUsize::MIN),
            duration: Duration::from_secs(10),
            frames: NonZeroU32::new(600).unwrap_or(NonZeroU32::MIN),
            lanes: NonZeroUsize::new(16).unwrap_or(NonZeroUsize::MIN),
            gpu_pairs: NonZeroU32::new(128).unwrap_or(NonZeroU32::MIN),
        }
    }
}

impl CaptureOptions {
    fn recorder(
        self,
        gpu: GpuContext<'_>,
        placement: LeasePlacement,
        gpu_bytes: usize,
    ) -> Result<RecorderConfig> {
        ensure!(!self.duration.is_zero(), "trace duration must be positive");
        let frames = usize::try_from(self.frames.get())?;
        let slots = match placement {
            LeasePlacement::Shared => frames.checked_add(2).context("shared ring slot overflow")?,
            LeasePlacement::Staging => 3,
        };
        let resident_slots = if placement == LeasePlacement::Staging {
            frames
        } else {
            0
        };
        let unit = slots
            .checked_add(resident_slots)
            .and_then(|count| count.checked_mul(self.lanes.get()))
            .and_then(|count| count.checked_mul(size_of::<Interval>()))
            .context("trace allocation denominator overflow")?;
        let remaining = self
            .bytes
            .get()
            .checked_sub(gpu_bytes)
            .context("GPU trace exceeds memory budget")?;
        let limit = gpu
            .device
            .limits()
            .max_buffer_size
            .min(gpu.device.limits().max_storage_buffer_binding_size);
        let per_lane_slots = if placement == LeasePlacement::Staging {
            frames
        } else {
            1
        };
        let divisor = u64::try_from(
            size_of::<Interval>()
                .checked_mul(per_lane_slots)
                .context("trace lane size overflow")?,
        )?;
        let max_records = usize::try_from(limit / divisor).unwrap_or(usize::MAX);
        let records = (remaining / unit)
            .min(max_records)
            .min(u32::MAX as usize / frames);
        let config = RecorderConfig {
            records_per_slot: NonZeroUsize::new(records)
                .context("trace budget too small for one record per lane/frame")?,
            slots_per_lane: NonZeroUsize::new(slots).context("invalid trace slots")?,
            max_lanes: self.lanes,
            placement,
        };
        config.validate(gpu.device)?;
        Ok(config)
    }
}

/// A snapshot of actual retained occupancy and bounded admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureStats {
    /// Number of registered CPU lanes, including currently idle workers.
    pub lanes: usize,
    /// Physical trace allocation on active lanes and GPU timestamp storage.
    pub allocated_bytes: u64,
    /// Logical bytes of retained interval records.
    pub retained_bytes: u64,
    /// CPU events omitted because of capacity or concurrent handoff.
    pub omitted_cpu: u64,
    /// GPU scopes omitted because of query capacity.
    pub omitted_gpu: u64,
    /// Delayed CPU intervals arriving after their epoch expired.
    pub expired_cpu: u64,
}

#[derive(Debug)]
struct State {
    recorder: TraceRecorder,
    history: TraceHistory,
    gpu: Option<GpuTraceRing>,
    chunks: Vec<TraceChunk>,
    options: CaptureOptions,
    config: RecorderConfig,
    epoch: u64,
    revision: u64,
    generation: u64,
    flush_pending: bool,
    omitted_cpu: u64,
    omitted_gpu: u64,
}

#[derive(Debug)]
struct Session {
    device: wgpu::Device,
    queue: wgpu::Queue,
    state: RefCell<State>,
}

/// One shared native recording session on the host's existing device.
///
/// The CPU writes directly into mapped leases and the GPU resolves its own
/// timestamps. The frame boundary submits one ordered tail command buffer
/// containing only trace transfers and timestamp resolution. Presentation
/// and application encoders can be submitted separately before that boundary.
#[derive(Clone, Debug)]
pub struct TraceCapture(Rc<Session>);

fn allocate_history(
    gpu: GpuContext<'_>,
    placement: LeasePlacement,
    options: CaptureOptions,
) -> Result<(RecorderConfig, TraceHistory, Option<GpuTraceRing>)> {
    let supported = gpu
        .device
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY);
    let gpu_bytes = if supported {
        GpuTraceRing::required_bytes(options.frames, options.gpu_pairs)?
    } else {
        0
    };
    let config = options.recorder(gpu, placement, usize::try_from(gpu_bytes)?)?;
    let timestamps = supported
        .then(|| GpuTraceRing::new(gpu, options.frames, options.gpu_pairs))
        .transpose()?;
    let history = TraceHistory::new(
        gpu.device,
        config,
        NonZeroUsize::try_from(usize::try_from(options.frames.get())?)?,
        options.duration,
    )?;
    Ok((config, history, timestamps))
}

impl TraceCapture {
    /// Optional host-device features for shared memory, hardware timing and
    /// batched access to independent shared-memory leases.
    #[must_use = "Include supported features when creating the host device"]
    pub fn optional_features(adapter: &wgpu::Adapter) -> wgpu::Features {
        let arrays = if super::geometry::batch::available(adapter) {
            super::geometry::batch::ARRAY_FEATURES
                | (adapter.features() & wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY)
        } else {
            wgpu::Features::empty()
        };
        arrays
            | LeasePlacement::optional_features(adapter)
            | (adapter.features()
                & (wgpu::Features::TIMESTAMP_QUERY
                    | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS))
    }

    /// Raise the host's descriptor array limit for native shared leases.
    /// Call alongside [`Self::optional_features`] before opening the device.
    pub fn configure_limits(adapter: &wgpu::Adapter, limits: &mut wgpu::Limits) {
        limits.max_binding_array_elements_per_shader_stage = limits
            .max_binding_array_elements_per_shader_stage
            .max(super::geometry::batch::array_limit(adapter));
    }

    /// Create a bounded session and begin host epoch zero.
    ///
    /// # Errors
    /// Device capabilities or requested retention exceed the memory ceiling,
    /// or another native recorder is attached.
    pub fn new(
        gpu: GpuContext<'_>,
        adapter: &wgpu::Adapter,
        options: CaptureOptions,
    ) -> Result<Self> {
        let placement = LeasePlacement::for_device(adapter, gpu.device);
        let (config, history, mut timestamps) = allocate_history(gpu, placement, options)?;
        let recorder = TraceRecorder::new(gpu.device, config)?;
        if let Some(ring) = &mut timestamps {
            let _frame = ring.begin_frame(0)?;
        }
        Ok(Self(Rc::new(Session {
            device: gpu.device.clone(),
            queue: gpu.queue.clone(),
            state: RefCell::new(State {
                recorder,
                history,
                gpu: timestamps,
                chunks: Vec::new(),
                options,
                config,
                epoch: 0,
                revision: 0,
                generation: 0,
                flush_pending: false,
                omitted_cpu: 0,
                omitted_gpu: 0,
            }),
        })))
    }

    /// The enabled capture options, including the actual allocation ceiling.
    #[must_use = "Use configured capture options"]
    pub fn options(&self) -> CaptureOptions {
        self.0.state.borrow().options
    }

    /// Actual fixed CPU lane/slot dimensions derived from the budget.
    #[must_use = "Use actual buffer dimensions"]
    pub fn recorder_config(&self) -> RecorderConfig {
        self.0.state.borrow().config
    }

    /// Identity of the physical history buffers. Viewers invalidate their
    /// bindings and selection when this changes.
    #[must_use = "Invalidate stale bindings after storage replacement"]
    pub fn generation(&self) -> u64 {
        self.0.state.borrow().generation
    }

    /// Register the calling thread before the measured workload begins.
    #[must_use = "Check that the calling thread has a recording lane"]
    pub fn prepare_current_thread(&self) -> bool {
        self.0.state.borrow().recorder.prepare_current_thread()
    }

    /// Apply capture options between host submissions. A duration-only edit
    /// preserves retained data; a physical ring resize discards old history.
    /// Unsubmitted commands must not refer to the replaced buffers.
    ///
    /// # Errors
    /// The new configuration cannot fit its physical budget or device limits.
    pub fn reconfigure(&self, options: CaptureOptions) -> Result<()> {
        let mut state = self.0.state.borrow_mut();
        if state.options == options {
            return Ok(());
        }
        ensure!(
            !options.duration.is_zero(),
            "trace duration must be positive"
        );
        if (CaptureOptions {
            duration: options.duration,
            ..state.options
        }) == options
        {
            state.history.set_duration_after_submit(options.duration);
            if let Some(oldest) = state.history.frames().front().map(|frame| frame.epoch)
                && let Some(ring) = &mut state.gpu
            {
                ring.expire_before(oldest);
            }
            state.options = options;
            state.revision = state.revision.wrapping_add(1);
            return Ok(());
        }
        let gpu = GpuContext {
            device: &self.0.device,
            queue: &self.0.queue,
        };
        let (config, history, mut timestamps) =
            allocate_history(gpu, state.config.placement, options)?;
        let recording = state.recorder.recording();
        if recording && let Some(ring) = &mut timestamps {
            let _frame = ring.begin_frame(0)?;
        }
        state.history.clear_after_submit();
        state.recorder.restart(config)?;
        state.chunks.clear();
        state.history = history;
        state.gpu = timestamps;
        state.options = options;
        state.config = config;
        state.epoch = 0;
        state.flush_pending = false;
        state.omitted_cpu = 0;
        state.omitted_gpu = 0;
        state.generation = state.generation.wrapping_add(1);
        state.revision = state.revision.wrapping_add(1);
        drop(state);
        Ok(())
    }

    /// Whether new instrumentation is being accepted.
    #[must_use = "Use the capture state"]
    pub fn recording(&self) -> bool {
        self.0.state.borrow().recorder.recording()
    }

    /// Snapshot revision for redraw coalescing.
    #[must_use = "Use the retained snapshot revision"]
    pub fn revision(&self) -> u64 {
        self.0.state.borrow().revision
    }

    /// Pause without expiring retained data. The next frame boundary flushes
    /// the last active epoch once; later paused boundaries are no-ops.
    ///
    /// # Errors
    /// The timestamp ring cannot open the next epoch.
    pub fn set_recording(&self, active: bool) -> Result<()> {
        let mut state = self.0.state.borrow_mut();
        if state.recorder.recording() == active {
            return Ok(());
        }
        if active {
            let epoch = state.epoch;
            if !state.flush_pending
                && let Some(ring) = &mut state.gpu
            {
                let _frame = ring.begin_frame(epoch)?;
            }
        } else {
            state.flush_pending = true;
        }
        state.recorder.set_recording(active);
        state.revision = state.revision.wrapping_add(1);
        drop(state);
        Ok(())
    }

    /// Read-only metadata and GPU buffer directory for the CPU lanes.
    #[must_use = "Use the retained CPU history"]
    pub fn history(&self) -> Ref<'_, TraceHistory> {
        Ref::map(self.0.state.borrow(), |state| &state.history)
    }

    /// Read-only GPU timestamp directory and resident storage.
    #[must_use = "Use the resident GPU history"]
    pub fn gpu_history(&self) -> Option<Ref<'_, GpuTraceRing>> {
        Ref::filter_map(self.0.state.borrow(), |state| state.gpu.as_ref()).ok()
    }

    /// Visit registered CPU lane identities without touching intervals.
    pub fn visit_lanes(&self, visit: impl FnMut(&LaneInfo)) {
        self.0.state.borrow().recorder.visit_lanes(visit);
    }

    /// Visit only newly registered static scope metadata.
    #[must_use = "Advance the metadata cursor"]
    pub fn visit_scopes_since(cursor: usize, visit: impl FnMut(ScopeInfo)) -> usize {
        TraceRecorder::visit_scopes_since(cursor, visit)
    }

    /// Actual allocation and interval admission statistics.
    #[must_use = "Report actual storage and omitted events"]
    pub fn stats(&self) -> CaptureStats {
        let state = self.0.state.borrow();
        let mut lanes = 0;
        state.recorder.visit_lanes(|_| lanes += 1);
        let cpu_bytes = u64::try_from(state.config.records_per_slot.get())
            .unwrap_or(u64::MAX)
            .saturating_mul(size_of::<Interval>() as u64)
            .saturating_mul(state.config.slots_per_lane.get() as u64)
            .saturating_mul(lanes as u64);
        let gpu_bytes = state.gpu.as_ref().map_or(0, GpuTraceRing::allocated_bytes);
        let gpu_records = state.gpu.as_ref().map_or(0, GpuTraceRing::retained_records);
        CaptureStats {
            lanes,
            allocated_bytes: cpu_bytes
                .saturating_add(state.history.device_bytes())
                .saturating_add(gpu_bytes),
            retained_bytes: (state.history.bytes() as u64)
                .saturating_add(gpu_records * size_of::<Interval>() as u64),
            omitted_cpu: state.omitted_cpu,
            omitted_gpu: state.omitted_gpu,
            expired_cpu: state.history.expired_records(),
        }
    }

    /// Instrument an encoder region without holding a session borrow across
    /// the application closure. Nested instrumented regions remain valid.
    pub fn encode_gpu<T>(
        capture: Option<&Self>,
        label: &'static str,
        encoder: &mut wgpu::CommandEncoder,
        encode: impl FnOnce(&mut wgpu::CommandEncoder) -> T,
    ) -> T {
        Self::encode_region(capture, label, encoder, |encoder| encoder, encode)
    }

    /// Instrument a tracked recording while preserving its ownership identity.
    /// The closure receives the same recording, not an independently paired token.
    pub fn encode_recorded<T>(
        capture: Option<&Self>,
        label: &'static str,
        recording: &mut Recording,
        encode: impl FnOnce(&mut Recording) -> T,
    ) -> T {
        Self::encode_region(capture, label, recording, Recording::encoder, encode)
    }

    fn encode_region<E, T>(
        capture: Option<&Self>,
        label: &'static str,
        recording: &mut E,
        raw: impl for<'a> Fn(&'a mut E) -> &'a mut wgpu::CommandEncoder,
        encode: impl FnOnce(&mut E) -> T,
    ) -> T {
        let region = capture.and_then(|capture| {
            let mut state = capture.0.state.borrow_mut();
            if !state.recorder.recording() {
                return None;
            }
            state
                .gpu
                .as_mut()?
                .resume_frame()?
                .begin_region(label, raw(recording))
        });
        let result = encode(recording);
        if let Some((capture, region)) = capture.zip(region)
            && let Some(mut frame) = capture
                .0
                .state
                .borrow_mut()
                .gpu
                .as_mut()
                .and_then(GpuTraceRing::resume_frame)
        {
            frame.end_region(&region, raw(recording));
        }
        result
    }

    /// Borrow the active GPU frame for a pass timestamp descriptor. The
    /// closure should encode the pass immediately, without reentering capture.
    /// CPU-only or paused sessions supply None.
    pub fn with_gpu_frame<T>(&self, encode: impl FnOnce(Option<&mut GpuTraceFrame<'_>>) -> T) -> T {
        let mut state = self.0.state.borrow_mut();
        let mut frame = if state.recorder.recording() {
            state.gpu.as_mut().and_then(GpuTraceRing::resume_frame)
        } else {
            None
        };
        encode(frame.as_mut())
    }

    /// Submit the final host encoder, including the trace frame boundary.
    ///
    /// Append timestamp resolution and staged lease copies to already
    /// recorded application/overlay commands. Publication and remapping
    /// happen only after submission, preserving queue ordering.
    /// A paused capture still submits the application's commands.
    ///
    /// # Errors
    /// A frame is inconsistent, an encoder region is left open, or submission fails.
    pub fn submit_frame(
        &self,
        recording: Recording,
    ) -> Result<(Option<wgpu::SubmissionIndex>, Option<FrameBoundary>)> {
        let mut state = self.0.state.borrow_mut();
        if !state.needs_boundary() {
            drop(state);
            return Ok((recording.submit(&self.0.queue)?, None));
        }
        let gpu = GpuContext {
            device: &self.0.device,
            queue: &self.0.queue,
        };
        let (submission, boundary) = state.submit_frame(gpu, recording)?;
        drop(state);
        // Drive asynchronous ownership return, never wait for completion.
        gpu.device.poll(wgpu::PollType::Poll)?;
        Ok((submission, Some(boundary)))
    }

    /// Finish a host frame whose application commands were already submitted.
    ///
    /// Prefer [`Self::submit_frame`] when a final encoder is available.
    ///
    /// # Errors
    /// A frame is inconsistent or an encoder region is left open.
    pub fn finish_frame(&self) -> Result<Option<FrameBoundary>> {
        if !self.0.state.borrow().needs_boundary() {
            return Ok(None);
        }
        let encoder = self
            .0
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("direct trace frame boundary"),
            });
        let (_, boundary) = self.submit_frame(Recording::new(encoder))?;
        Ok(boundary)
    }
}

impl State {
    const fn needs_boundary(&self) -> bool {
        self.recorder.recording() || self.flush_pending
    }

    fn submit_frame(
        &mut self,
        gpu: GpuContext<'_>,
        mut recording: Recording,
    ) -> Result<(Option<wgpu::SubmissionIndex>, FrameBoundary)> {
        let boundary = self.recorder.finish_frame(&mut self.chunks);
        ensure!(
            boundary.epoch == self.epoch,
            "CPU trace frame epoch mismatch"
        );
        self.history
            .ingest(gpu.device, recording.encoder(), boundary, &mut self.chunks)?;
        let resolved = self
            .gpu
            .as_mut()
            .and_then(GpuTraceRing::resume_frame)
            .map(|frame| frame.resolve(gpu.queue, recording.encoder()))
            .transpose()?;
        let submission = recording.submit(gpu.queue)?;
        self.history.retire_after_submit();
        if let Some(resolved) = resolved {
            resolved.publish_after_submit();
        }
        self.omitted_cpu = self.omitted_cpu.saturating_add(boundary.omitted);
        self.epoch = self.epoch.checked_add(1).context("trace epoch overflow")?;
        if let Some(ring) = &mut self.gpu {
            if let Some(frame) = ring.frames().next_back() {
                self.omitted_gpu = self.omitted_gpu.saturating_add(frame.omitted);
            }
            if let Some(oldest) = self.history.frames().front() {
                ring.expire_before(oldest.epoch);
            }
            if self.recorder.recording() {
                let _frame = ring.begin_frame(self.epoch)?;
            }
        }
        self.flush_pending = false;
        self.revision = self.revision.wrapping_add(1);
        Ok((submission, boundary))
    }
}
