// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Non-preemptible GPU work is admitted only after foreground completion.
//!
//! Different optional workloads have independent timing estimates. The
//! owner chooses the most useful ready work; this lane decides whether
//! another bounded submission fits the current presentation deadline.
use anyhow::Result;
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use web_time::Instant;

/// Independent cost estimates for optional GPU work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum GpuWorkClass {
    /// Speculative physics or event prediction.
    Prediction,
    /// Ahead-of-demand terrain generation.
    TerrainPrefetch,
    /// Replay scene preparation.
    ReplayPrepare,
    /// Replay camera rendering.
    ReplayFrame,
}
const CLASSES: usize = 4;

/// Borrowed device and its submission queue.
#[derive(Clone, Copy, Debug)]
pub struct GpuContext<'a> {
    /// Device used to encode work.
    pub device: &'a wgpu::Device,
    /// Queue belonging to the device.
    pub queue: &'a wgpu::Queue,
}

/// Class and deadline used for admission of optional work.
#[derive(Clone, Copy, Debug)]
pub struct WorkBudget {
    /// Timing estimate category.
    pub class: GpuWorkClass,
    /// None when the application is idle and has no presentation deadline.
    pub deadline: Option<Instant>,
}

/// Whether commands that produce a cached GPU resource have been submitted.
///
/// Submission is sufficient for later work on the same ordered queue;
/// actual asynchronous completion remains the responsibility of `GpuReceipt`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubmissionState {
    /// Commands are still being recorded.
    Recording,
    /// Commands were submitted to the queue.
    Submitted,
    /// The owner discarded the recording before submitting it.
    Abandoned,
}

const RECORDING: u8 = 0;
const SUBMITTED: u8 = 1;
const ABANDONED: u8 = 2;

/// Shared, allocation-specific identity of one command recording.
#[derive(Clone, Debug)]
pub struct SubmissionStamp(Arc<AtomicU8>);

impl SubmissionStamp {
    /// State of the recording that produces the tracked resource.
    #[must_use = "Do not reuse derived contents from an abandoned recording"]
    pub fn state(&self) -> SubmissionState {
        match self.0.load(Ordering::Acquire) {
            SUBMITTED => SubmissionState::Submitted,
            ABANDONED => SubmissionState::Abandoned,
            _ => SubmissionState::Recording,
        }
    }

    /// Whether this recording has entered its ordered GPU queue.
    #[must_use = "Only submitted contents are reusable by a later recording"]
    pub fn is_submitted(&self) -> bool {
        self.state() == SubmissionState::Submitted
    }

    fn same_recording(&self, submission: &Submission) -> bool {
        Arc::ptr_eq(&self.0, &submission.stamp.0)
    }

    /// Whether the resource is available in this particular recording.
    #[must_use = "Reject dependencies on unrelated or abandoned recordings"]
    pub fn available_in(&self, submission: &Submission) -> bool {
        match self.state() {
            SubmissionState::Submitted => true,
            SubmissionState::Recording => self.same_recording(submission),
            SubmissionState::Abandoned => false,
        }
    }
}

/// Borrowed publication identity of an owned command recording.
///
/// Constructed only by the recording owner; resource producers retain
/// stamps but cannot publish them separately from queue submission.
#[derive(Debug)]
pub struct Submission {
    stamp: SubmissionStamp,
}

impl Submission {
    fn new() -> Self {
        Self {
            stamp: SubmissionStamp(Arc::new(AtomicU8::new(RECORDING))),
        }
    }

    /// A shared identity to retain alongside recorded GPU resource state.
    #[must_use = "Track the producing command recording"]
    pub fn stamp(&self) -> SubmissionStamp {
        self.stamp.clone()
    }

    fn publish(self) {
        self.stamp.0.store(SUBMITTED, Ordering::Release);
    }
}

/// A command encoder and its unique publication owner.
///
/// No independently owned token or command buffer can escape. On early
/// return, dropping the recording abandons its pending resource writes.
/// Tracked GPU entrypoints borrow this owner, never a detached encoder and token.
#[derive(Debug)]
#[must_use = "Submit the recording or explicitly abandon it"]
pub struct Recording {
    encoder: wgpu::CommandEncoder,
    submission: Submission,
}

impl Recording {
    /// Adopt an encoder before recording tracked resource accesses.
    pub fn new(encoder: wgpu::CommandEncoder) -> Self {
        Self {
            encoder,
            submission: Submission::new(),
        }
    }

    /// Borrow the encoder for operations not requiring publication tracking.
    pub const fn encoder(&mut self) -> &mut wgpu::CommandEncoder {
        &mut self.encoder
    }

    /// Inspect the recording identity without changing encoded commands.
    #[must_use = "Use the identity of this recording for resource dependencies"]
    pub const fn submission(&self) -> &Submission {
        &self.submission
    }

    /// Submit this recording's own commands and publish their identity.
    /// WebGPU accepts asynchronous submissions without exposing a wait index.
    ///
    /// # Errors
    /// Returns an error when the native queue rejects the submission. Pending
    /// resource stamps are abandoned rather than published in that case.
    pub fn submit(self, queue: &wgpu::Queue) -> std::io::Result<Option<wgpu::SubmissionIndex>> {
        let index = queue.submit([self.encoder.finish()]);
        let accepted = index.is_some();
        #[cfg(all(target_arch = "wasm32", not(target_os = "emscripten")))]
        let accepted = accepted || queue.as_webgpu().is_some();
        if !accepted {
            return Err(std::io::Error::other("GPU queue rejected recording"));
        }
        self.submission.publish();
        Ok(index)
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        let _ = self.stamp.0.compare_exchange(
            RECORDING,
            ABANDONED,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
}

/// CPU metadata for GPU-only writes whose previous contents survive abandonment.
///
/// Multiple changes can share a recording. The submitted baseline advances
/// only when its recording has actually entered the queue. Unlike a resource
/// modified by immediate queue writes, a discarded encoder needs no repair.
#[derive(Debug)]
pub(crate) struct RecordedValue<T> {
    baseline: T,
    pending: Option<(SubmissionStamp, T)>,
}

impl<T: Copy> RecordedValue<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            baseline: value,
            pending: None,
        }
    }

    pub(crate) fn submitted(&self) -> T {
        self.pending
            .as_ref()
            .filter(|(stamp, _)| stamp.is_submitted())
            .map_or(self.baseline, |(_, value)| *value)
    }

    pub(crate) fn available(&self, submission: Option<&Submission>) -> std::io::Result<T> {
        let Some((stamp, value)) = &self.pending else {
            return Ok(self.baseline);
        };
        match stamp.state() {
            SubmissionState::Submitted => Ok(*value),
            SubmissionState::Recording
                if submission.is_some_and(|owner| stamp.same_recording(owner)) =>
            {
                Ok(*value)
            }
            SubmissionState::Recording => Err(std::io::Error::other(
                "metadata belongs to another recording",
            )),
            SubmissionState::Abandoned => Ok(self.baseline),
        }
    }

    // Call after validating availability and successfully encoding the write.
    pub(crate) fn record(&mut self, submission: &Submission, value: T) {
        self.baseline = self.submitted();
        self.pending = Some((submission.stamp(), value));
    }
}

/// Pending readers of a GPU allocation or independently addressable region.
#[derive(Debug, Default)]
struct ReaderSet(Vec<SubmissionStamp>);

impl ReaderSet {
    fn reserve(&mut self, submission: &Submission) {
        self.0
            .retain(|stamp| stamp.state() == SubmissionState::Recording);
        if !self.0.iter().any(|stamp| stamp.same_recording(submission)) {
            self.0.push(submission.stamp());
        }
    }

    fn prepare_write(&mut self, submission: &Submission) -> std::io::Result<()> {
        self.0
            .retain(|stamp| stamp.state() == SubmissionState::Recording);
        if self.0.iter().any(|stamp| {
            stamp.state() == SubmissionState::Recording && !stamp.same_recording(submission)
        }) {
            return Err(std::io::Error::other(
                "resource has readers in another recording",
            ));
        }
        Ok(())
    }
}

/// Read reservations for a resource with a unique, mutable producer.
#[derive(Debug, Default)]
pub(crate) struct ReadReservations(Mutex<ReaderSet>);

impl ReadReservations {
    pub(crate) fn reserve(&self, submission: &Submission) -> std::io::Result<()> {
        let mut readers = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("poisoned GPU read reservations"))?;
        readers.reserve(submission);
        drop(readers);
        Ok(())
    }

    pub(crate) fn prepare_write(&mut self, submission: &Submission) -> std::io::Result<()> {
        self.0
            .get_mut()
            .map_err(|_| std::io::Error::other("poisoned GPU read reservations"))?
            .prepare_write(submission)
    }
}

mod storage;
pub use storage::{StorageAccess, TrackedStorage};

/// Completion of an ordered GPU submission, without a host-side wait.
#[derive(Clone, Debug)]
pub struct GpuReceipt {
    complete: Arc<OnceLock<Instant>>,
    started: Instant,
}
impl GpuReceipt {
    fn after(queue: &wgpu::Queue, started: Instant, keep: impl Send + 'static) -> Self {
        let complete = Arc::new(OnceLock::new());
        let signal = Arc::clone(&complete);
        queue.on_submitted_work_done(move || {
            drop(keep);
            let _ = signal.set(Instant::now());
        });
        Self { complete, started }
    }

    /// Whether completion has been observed.
    #[must_use = "Do not consume GPU work until its ordered submission completed"]
    pub fn ready(&self) -> bool {
        self.complete.get().is_some()
    }

    /// Elapsed time including encoding and callback latency, if complete.
    #[must_use = "Measure completion including encoding and observed callback latency"]
    pub fn elapsed(&self) -> Option<Duration> {
        self.complete
            .get()
            .map(|finished| finished.saturating_duration_since(self.started))
    }
}
#[derive(Clone, Copy, Debug)]
struct TimingEstimate {
    measured: Duration,
    observed: Option<Instant>,
}
impl TimingEstimate {
    const fn new(initial: Duration) -> Self {
        Self {
            measured: initial,
            observed: None,
        }
    }

    fn at(self, now: Instant, initial: Duration) -> Duration {
        // A single expensive frame (or delayed host callback) must not
        // permanently poison admission when all later frames have less
        // slack. A stale conservative estimate halves each second down
        // to the initial probe cost. New observations restore the bound.
        let seconds = self.observed.map_or(0, |observed| {
            now.saturating_duration_since(observed).as_secs()
        });
        let shift = u32::try_from(seconds.min(31)).unwrap_or(31);
        (self.measured / (1_u32 << shift)).max(initial)
    }

    fn observe(&mut self, now: Instant, elapsed: Duration, initial: Duration) {
        let prior = self.at(now, initial);
        self.measured = elapsed.max(prior.saturating_sub(prior / 10));
        self.observed = Some(now);
    }
}

#[derive(Debug)]
struct Flight {
    class: GpuWorkClass,
    receipt: GpuReceipt,
}

/// One render-thread optional submission lane.
///
/// Foreground work is always admitted by its owner. Optional work cannot
/// preempt it or accumulate an unbounded command-buffer backlog.
#[derive(Debug)]
pub struct GpuWorkLane {
    foreground: Option<GpuReceipt>,
    optional: Option<Flight>,
    estimates: [TimingEstimate; CLASSES],
    initial_estimate: Duration,
    guard: Duration,
}
impl GpuWorkLane {
    /// Construct a lane with a probe estimate and presentation safety margin.
    #[must_use = "Use one optional GPU admission lane per device"]
    pub const fn new(initial_estimate: Duration, guard: Duration) -> Self {
        Self {
            foreground: None,
            optional: None,
            estimates: [TimingEstimate::new(initial_estimate); CLASSES],
            initial_estimate,
            guard,
        }
    }

    /// Mark the most recent submitted foreground or causal work.
    #[must_use = "Use the receipt to monitor foreground frame deadlines"]
    pub fn foreground_submitted(&mut self, queue: &wgpu::Queue, started: Instant) -> GpuReceipt {
        let receipt = GpuReceipt::after(queue, started, ());
        self.foreground = Some(receipt.clone());
        receipt
    }

    /// Conservative estimated cost of a bounded unit of this class.
    #[must_use = "Use this class-specific estimate to choose a bounded work unit"]
    pub fn estimate(&self, class: GpuWorkClass) -> Duration {
        self.estimate_at(class, Instant::now())
    }

    fn estimate_at(&self, class: GpuWorkClass, now: Instant) -> Duration {
        self.estimates[class as usize].at(now, self.initial_estimate)
    }

    /// Poll callbacks without blocking. Include encode/submission time
    /// and observed completion latency in the conservative estimate.
    ///
    /// # Errors
    /// Reports device polling failure.
    pub fn poll(&mut self, device: &wgpu::Device) -> Result<()> {
        device.poll(wgpu::PollType::Poll)?;
        self.collect(Instant::now());
        Ok(())
    }

    fn collect(&mut self, now: Instant) {
        if let Some(flight) = &self.optional
            && let Some(elapsed) = flight.receipt.elapsed()
        {
            let estimate = &mut self.estimates[flight.class as usize];
            estimate.observe(now, elapsed, self.initial_estimate);
            self.optional = None;
        }
        if self.foreground.as_ref().is_some_and(GpuReceipt::ready) {
            self.foreground = None;
        }
    }

    fn allows(&self, budget: WorkBudget, now: Instant) -> bool {
        self.foreground.is_none()
            && self.optional.is_none()
            && budget.deadline.is_none_or(|deadline| {
                deadline.saturating_duration_since(now)
                    >= self
                        .estimate_at(budget.class, now)
                        .saturating_add(self.guard)
            })
    }

    /// Encode and submit one bounded optional unit if admitted.
    ///
    /// Call `poll()` first. The closure may issue queue writes for this unit
    /// but must not submit or wait independently. A keepalive value is
    /// retained until completion, including when the receipt is dropped.
    ///
    /// # Errors
    /// Reports encoder/scene errors. No work is submitted on such an error.
    pub fn submit<T>(
        &mut self,
        gpu: GpuContext<'_>,
        budget: WorkBudget,
        keep: impl Send + 'static,
        encode: impl FnOnce(&mut Recording) -> Result<T>,
    ) -> Result<Option<(T, GpuReceipt)>> {
        let started = Instant::now();
        if !self.allows(budget, started) {
            return Ok(None);
        }
        let mut recording = Recording::new(gpu.device.create_command_encoder(
            &wgpu::CommandEncoderDescriptor {
                label: Some("bounded optional GPU work"),
            },
        ));
        let value = encode(&mut recording)?;
        let _ = recording.submit(gpu.queue)?;
        let receipt = GpuReceipt::after(gpu.queue, started, keep);
        self.optional = Some(Flight {
            class: budget.class,
            receipt: receipt.clone(),
        });
        Ok(Some((value, receipt)))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    #[test]
    fn recording_publication_distinguishes_submission_and_abandonment() {
        let first = Submission::new();
        let pending = first.stamp();
        assert_eq!(pending.state(), SubmissionState::Recording);
        let second = Submission::new();
        let published = second.stamp();
        second.publish();
        assert_eq!(published.state(), SubmissionState::Submitted);
        drop(first);
        assert_eq!(pending.state(), SubmissionState::Abandoned);
        assert_eq!(published.state(), SubmissionState::Submitted);
    }

    #[test]
    fn recorded_value_rolls_back_only_discarded_writes() -> std::io::Result<()> {
        let mut value = RecordedValue::new(0);
        let first = Submission::new();
        value.record(&first, 1);
        assert_eq!(value.available(Some(&first))?, 1);
        assert_eq!(value.submitted(), 0);
        let other = Submission::new();
        assert!(value.available(Some(&other)).is_err());
        value.record(&first, 2);
        first.publish();
        assert_eq!(value.submitted(), 2);
        assert_eq!(value.available(Some(&other))?, 2);
        value.record(&other, 3);
        value.record(&other, 4);
        drop(other);
        let retry = Submission::new();
        assert_eq!(value.submitted(), 2);
        assert_eq!(value.available(Some(&retry))?, 2);
        value.record(&retry, 5);
        retry.publish();
        assert_eq!(value.submitted(), 5);
        Ok(())
    }

    #[test]
    fn stale_completion_outlier_does_not_permanently_block_optional_work() {
        let initial = Duration::from_millis(2);
        let mut lane = GpuWorkLane::new(initial, Duration::from_millis(1));
        let now = Instant::now();
        let class = GpuWorkClass::ReplayFrame;
        let estimate = &mut lane.estimates[class as usize];
        estimate.observe(now, Duration::from_millis(64), initial);
        let budget = |time: Instant| WorkBudget {
            class,
            deadline: Some(time + Duration::from_millis(12)),
        };
        assert!(!lane.allows(budget(now), now));
        let later = now + Duration::from_secs(3);
        assert!(lane.allows(budget(later), later));
        assert_eq!(lane.estimate_at(class, later), Duration::from_millis(8));
        let much_later = now + Duration::from_secs(30);
        assert_eq!(lane.estimate_at(class, much_later), initial);
        lane.estimates[class as usize].observe(later, Duration::from_millis(40), initial);
        assert!(!lane.allows(budget(later), later));
    }

    #[test]
    fn optional_submission_blocks_admission_until_collected() {
        let now = Instant::now();
        let mut lane = GpuWorkLane::new(Duration::from_millis(1), Duration::ZERO);
        let receipt = GpuReceipt {
            complete: Arc::new(OnceLock::new()),
            started: now,
        };
        lane.optional = Some(Flight {
            class: GpuWorkClass::TerrainPrefetch,
            receipt: receipt.clone(),
        });
        let budget = WorkBudget {
            class: GpuWorkClass::Prediction,
            deadline: None,
        };
        assert!(!receipt.ready(), "new receipt is not complete");
        assert!(
            !lane.allows(budget, now),
            "a second optional job must not be admitted"
        );
        receipt
            .complete
            .set(now + Duration::from_millis(7))
            .expect("first completion");
        assert_eq!(receipt.elapsed(), Some(Duration::from_millis(7)));
        assert!(
            !lane.allows(budget, now),
            "completion must be collected before admission"
        );
        lane.collect(now + Duration::from_millis(7));
        assert!(
            lane.allows(budget, now + Duration::from_millis(7)),
            "completed work must release the optional lane"
        );
        assert_eq!(
            lane.estimate_at(
                GpuWorkClass::TerrainPrefetch,
                now + Duration::from_millis(7)
            ),
            Duration::from_millis(7)
        );
        assert_eq!(
            lane.estimate_at(GpuWorkClass::Prediction, now + Duration::from_millis(7)),
            Duration::from_millis(1)
        );
    }

    #[test]
    fn admission_respects_foreground_and_class_specific_guard() {
        let mut lane = GpuWorkLane::new(Duration::from_millis(3), Duration::from_millis(1));
        let now = Instant::now();
        let budget = |class, ms| WorkBudget {
            class,
            deadline: Some(now + Duration::from_millis(ms)),
        };
        assert!(!lane.allows(budget(GpuWorkClass::ReplayFrame, 3), now));
        assert!(lane.allows(budget(GpuWorkClass::ReplayFrame, 4), now));
        lane.estimates[GpuWorkClass::Prediction as usize].observe(
            now,
            Duration::from_millis(9),
            lane.initial_estimate,
        );
        assert!(!lane.allows(budget(GpuWorkClass::Prediction, 4), now));
        assert!(lane.allows(budget(GpuWorkClass::ReplayFrame, 4), now));
        lane.foreground = Some(GpuReceipt {
            started: now,
            complete: Arc::new(OnceLock::new()),
        });
        assert!(!lane.allows(
            WorkBudget {
                class: GpuWorkClass::ReplayFrame,
                deadline: None
            },
            now
        ));
    }
}
