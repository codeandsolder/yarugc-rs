// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! One shared, bounded application CPU executor.
//!
//! Tokio drives task admission on the calling/main thread (current-thread
//! runtime, ZERO Tokio background workers). Rayon owns exactly TWO named
//! CPU worker threads for terrain, scatter and simulation. Results are sent back to the
//! owning subsystem; render/GPU operations stay on the render thread.
//!
//! Only admitted tasks occupy Rayon threads. Pending work remains in the
//! re-prioritizable Tokio scheduling queue, so a large batch of obsolete
//! terrain requests cannot fill an opaque Rayon work queue.
/// Bounded resource generation ownership and cancellation.
pub mod generation;

use anyhow::{Context, Result, ensure};
use rayon::ThreadPool;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::mpsc,
};

/// Default native worker budget shared across engine subsystems.
pub const CPU_WORKERS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// Scheduling classes with causal deadlines ahead of optional replay.
pub enum WorkClass {
    /// Terrain generation and refinement.
    Terrain,
    /// Procedural object generation.
    Scatter,
    /// Speculative simulation prediction.
    Prediction,
    /// Work blocking authoritative simulation progress.
    Causal,
    /// Optional presentation reconstruction.
    Replay,
}
/// Cooperative cancellation for an individual job and its owner.
#[derive(Clone, Debug)]
pub struct Cancellation {
    job: Arc<AtomicBool>,
    owner: Arc<AtomicBool>,
}
impl Cancellation {
    /// Whether either the job or its owning subsystem was cancelled.
    #[must_use = "Stop obsolete work at a safe cancellation boundary"]
    pub fn cancelled(&self) -> bool {
        self.job.load(Ordering::Relaxed) || self.owner.load(Ordering::Relaxed)
    }
}
/// Stable identity and cancellation handle for a submitted job.
#[derive(Debug)]
pub struct Ticket {
    id: u64,
    job: Arc<AtomicBool>,
    scheduler: Arc<SharedCompute>,
}
impl Ticket {
    /// Cancel this queued or cooperative running task.
    ///
    /// # Errors
    /// Reports executor coordination failures.
    pub fn cancel(&self) -> Result<()> {
        self.scheduler.retarget(std::iter::once(self), Vec::new())
    }
    /// Return the identity of this job across resumable slices.
    #[must_use = "Use the stable task identity for retargeting"]
    pub const fn id(&self) -> u64 {
        self.id
    }
}
/// Only resumable work can yield and be admitted again. A one-shot job
/// is consumed by the scheduler on its first execution.
enum Work {
    Once(Box<dyn FnOnce(Cancellation) + Send + 'static>),
    Resumable(Box<dyn FnMut(Cancellation) -> bool + Send + 'static>),
}
type CompletionWaker = Arc<dyn Fn() + Send + Sync>;
struct Finished {
    id: u64,
    continuation: Option<Task>,
}
struct Task {
    id: u64,
    class: WorkClass,
    priority: f64,
    token: Cancellation,
    run: Work,
}
impl Task {
    fn step(self) -> Option<Self> {
        #[cfg(not(test))]
        crate::trace_function!();
        let Self {
            id,
            class,
            priority,
            token,
            run,
        } = self;
        if token.cancelled() {
            return None;
        }
        // Each call site has its own static native scope ID. A dynamic
        // string argument to a named scope would only register its first value.
        let _task_scope = match class {
            WorkClass::Terrain => crate::trace_scope_guard!("Terrain"),
            WorkClass::Scatter => crate::trace_scope_guard!("Scatter"),
            WorkClass::Prediction => crate::trace_scope_guard!("Prediction"),
            WorkClass::Causal => crate::trace_scope_guard!("Causal simulation"),
            WorkClass::Replay => crate::trace_scope_guard!("Replay"),
        };
        match run {
            Work::Once(run) => {
                run(token);
                None
            }
            Work::Resumable(mut run) => {
                if run(token.clone()) && !token.cancelled() {
                    Some(Self {
                        id,
                        class,
                        priority,
                        token,
                        run: Work::Resumable(run),
                    })
                } else {
                    None
                }
            }
        }
    }
}
enum Command {
    Submit(Task),
    Retarget(Vec<(u64, f64)>),
    PromoteCausal(Vec<u64>),
}

struct Dispatcher {
    queued: Vec<Task>,
    running: HashMap<u64, WorkClass>,
    last: WorkClass,
    cpu: Arc<ThreadPool>,
    done: mpsc::UnboundedSender<Finished>,
    wake: Arc<OnceLock<CompletionWaker>>,
    active: Arc<AtomicUsize>,
    highwater: Arc<AtomicUsize>,
}
impl Dispatcher {
    fn add(&mut self, command: Command) {
        match command {
            Command::Submit(task) => {
                if !task.token.cancelled() {
                    self.queued.push(task);
                }
            }
            Command::Retarget(values) => {
                let values = values.into_iter().collect::<HashMap<_, _>>();
                for task in &mut self.queued {
                    if let Some(&value) = values.get(&task.id) {
                        task.priority = value;
                    }
                }
            }
            Command::PromoteCausal(mut ids) => {
                ids.sort_unstable();
                for task in &mut self.queued {
                    if task.class == WorkClass::Prediction && ids.binary_search(&task.id).is_ok() {
                        task.class = WorkClass::Causal;
                    }
                }
            }
        }
    }
    fn finish(&mut self, finished: Finished) {
        self.running.remove(&finished.id);
        if let Some(task) = finished.continuation
            && !task.token.cancelled()
        {
            self.queued.push(task);
        }
    }
    fn dispatch(&mut self) {
        #[cfg(not(test))]
        crate::trace_function!();
        self.queued.retain(|task| !task.token.cancelled());
        while self.running.len() < CPU_WORKERS && !self.queued.is_empty() {
            let Some(index) = select_next(&self.queued, &self.running, self.last) else {
                break;
            };
            let task = self.queued.swap_remove(index);
            self.last = task.class;
            self.running.insert(task.id, task.class);
            let done = self.done.clone();
            let wake = Arc::clone(&self.wake);
            let active = Arc::clone(&self.active);
            let highwater = Arc::clone(&self.highwater);
            self.cpu.spawn_fifo(move || {
                let count = active.fetch_add(1, Ordering::AcqRel) + 1;
                highwater.fetch_max(count, Ordering::AcqRel);
                debug_assert!(
                    count <= CPU_WORKERS,
                    "admitted more work than the shared worker budget"
                );
                let id = task.id;
                let class = task.class;
                // Every admitted task MUST release the global CPU slot,
                // even if an unexpected panic slips past its caller's typed
                // error boundary. Otherwise a single bad tile could freeze
                // all further engine work.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task.step()));
                active.fetch_sub(1, Ordering::AcqRel);
                let panicked = result.is_err();
                let continuation = result.ok().flatten();
                let _ = done.send(Finished { id, continuation });
                if let Some(wake) = wake.get() {
                    wake();
                }
                if panicked {
                    eprintln!("YARUGC_CPU_TASK_PANIC id={id} class={class:?}");
                }
            });
        }
    }
}

/// Pure admission policy: global two-slot cap enforced by Dispatcher, give
/// each foreground class a fair opportunity, prioritize causal barriers,
/// and reserve replay for spare capacity (at most one replay worker).
/// Within each class, tie-break by oldest task ID.
fn select_next(
    queued: &[Task],
    running: &HashMap<u64, WorkClass>,
    last: WorkClass,
) -> Option<usize> {
    let foreground = [
        WorkClass::Terrain,
        WorkClass::Scatter,
        WorkClass::Prediction,
    ];
    let queued_class = |class| queued.iter().any(|task| task.class == class);
    let running_count = |class| running.values().filter(|&&value| value == class).count();
    let preferred = if queued_class(WorkClass::Causal) {
        WorkClass::Causal
    } else {
        let start = foreground
            .iter()
            .position(|&class| class == last)
            .map_or(0, |index| (index + 1) % foreground.len());
        let chosen = (0..foreground.len())
            .map(|offset| foreground[(start + offset) % foreground.len()])
            .filter(|&class| queued_class(class))
            .min_by_key(|&class| running_count(class));
        if let Some(class) = chosen {
            class
        } else if queued_class(WorkClass::Replay) && running_count(WorkClass::Replay) == 0 {
            WorkClass::Replay
        } else {
            return None;
        }
    };
    queued
        .iter()
        .enumerate()
        .filter(|(_, task)| task.class == preferred)
        .max_by(|(_, a), (_, b)| {
            a.priority
                .total_cmp(&b.priority)
                .then_with(|| b.id.cmp(&a.id))
        })
        .map(|(index, _)| index)
}

/// One bounded native CPU coordinator shared by all engine work classes.
pub struct SharedCompute {
    // This is a current-thread Tokio runtime. Tokio never creates a thread:
    // it is driven by short pump() calls on the main/application thread.
    runtime: Mutex<Runtime>,
    commands: mpsc::UnboundedSender<Command>,
    next_id: AtomicU64,
    wake: Arc<OnceLock<CompletionWaker>>,
    #[cfg(test)]
    active: Arc<AtomicUsize>,
    #[cfg(test)]
    highwater: Arc<AtomicUsize>,
}
impl std::fmt::Debug for SharedCompute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedCompute")
            .field("workers", &CPU_WORKERS)
            .finish_non_exhaustive()
    }
}
impl SharedCompute {
    fn new() -> Result<Self> {
        let runtime = Builder::new_current_thread()
            .build()
            .context("build current-thread Tokio coordination runtime")?;
        let cpu = Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(CPU_WORKERS)
                .thread_name(|i| format!("yarugc-cpu-{i}"))
                .build()
                .context("spawn shared two-thread Rayon CPU pool")?,
        );
        let (commands, mut rx) = mpsc::unbounded_channel();
        let (done, mut done_rx) = mpsc::unbounded_channel();
        let wake = Arc::new(OnceLock::new());
        let active = Arc::new(AtomicUsize::new(0));
        let highwater = Arc::new(AtomicUsize::new(0));
        let mut dispatcher = Dispatcher {
            queued: Vec::new(),
            running: HashMap::new(),
            last: WorkClass::Scatter,
            cpu,
            done,
            wake: Arc::clone(&wake),
            active: Arc::clone(&active),
            highwater: Arc::clone(&highwater),
        };
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    next = rx.recv() => {
                        let Some(next) = next else { break };
                        dispatcher.add(next);
                    }
                    next = done_rx.recv() => {
                        let Some(id) = next else { break };
                        dispatcher.finish(id);
                    }
                }
                // Apply all queued reprioritization and cancellation
                // messages BEFORE dispatching a replacement worker job.
                while let Ok(command) = rx.try_recv() {
                    dispatcher.add(command);
                }
                while let Ok(id) = done_rx.try_recv() {
                    dispatcher.finish(id);
                }
                dispatcher.dispatch();
            }
        });
        Ok(Self {
            runtime: Mutex::new(runtime),
            commands,
            next_id: AtomicU64::new(0),
            wake,
            #[cfg(test)]
            active,
            #[cfg(test)]
            highwater,
        })
    }
    /// Return the single process-wide two-worker executor.
    ///
    /// # Errors
    /// Reports runtime or worker initialization failure.
    pub fn global() -> Result<Arc<Self>> {
        static GLOBAL: OnceLock<std::result::Result<Arc<SharedCompute>, String>> = OnceLock::new();
        GLOBAL
            .get_or_init(|| Self::new().map(Arc::new).map_err(|err| format!("{err:#}")))
            .as_ref()
            .map(Arc::clone)
            .map_err(|error| anyhow::anyhow!("{error}"))
    }
    /// A live event loop installs its completion notification once. The
    /// callback never performs application work on a CPU worker.
    ///
    /// # Errors
    /// Rejects a second installation.
    pub fn set_completion_waker(&self, wake: CompletionWaker) -> Result<()> {
        self.wake
            .set(wake)
            .map_err(|_| anyhow::anyhow!("CPU completion waker already installed"))
    }

    fn send(&self, command: Command) -> Result<()> {
        self.commands
            .send(command)
            .map_err(|_| anyhow::anyhow!("Tokio CPU coordinator disconnected"))?;
        self.pump()
    }
    /// Mark every obsolete ticket before pumping the dispatcher, then
    /// apply current queued priorities in the same admission transaction.
    /// Otherwise canceling one request could admit another obsolete one.
    ///
    /// # Errors
    /// Rejects nonfinite scores, foreign tickets or coordination errors.
    pub fn retarget<'a>(
        &self,
        cancelled: impl IntoIterator<Item = &'a Ticket>,
        priorities: Vec<(u64, f64)>,
    ) -> Result<()> {
        ensure!(
            priorities.iter().all(|(_, value)| value.is_finite()),
            "nonfinite CPU task priority"
        );
        let mut changed = !priorities.is_empty();
        for ticket in cancelled {
            ensure!(
                std::ptr::eq(self, Arc::as_ptr(&ticket.scheduler)),
                "CPU task belongs to another scheduler"
            );
            ticket.job.store(true, Ordering::Relaxed);
            changed = true;
        }
        if changed {
            self.send(Command::Retarget(priorities))?;
        }
        Ok(())
    }

    /// Promote queued one-shot forecasts when their deadline becomes
    /// causal. Already executing jobs are already admitted.
    ///
    /// # Errors
    /// Rejects tickets from another executor or a failed dispatcher.
    pub fn promote_causal(&self, tickets: &[&Ticket]) -> Result<()> {
        ensure!(
            tickets
                .iter()
                .all(|ticket| std::ptr::eq(self, Arc::as_ptr(&ticket.scheduler))),
            "CPU task belongs to another scheduler"
        );
        if !tickets.is_empty() {
            self.send(Command::PromoteCausal(
                tickets.iter().map(|ticket| ticket.id).collect(),
            ))?;
        }
        Ok(())
    }

    /// Process currently ready coordination work without waiting for jobs.
    ///
    /// # Errors
    /// Reports coordination lock failures.
    pub fn pump(&self) -> Result<()> {
        #[cfg(not(test))]
        crate::trace_function!();
        let runtime = self
            .runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("Tokio CPU runtime lock poisoned"))?;
        // Only process ready coordination tasks; do not wait for compute.
        runtime.block_on(async { tokio::task::yield_now().await });
        drop(runtime);
        Ok(())
    }
    /// Submit a one-shot CPU task to the shared executor.
    ///
    /// # Errors
    /// Rejects invalid scores, closed owners or coordination failures.
    pub fn submit(
        self: &Arc<Self>,
        owner: &Arc<AtomicBool>,
        class: WorkClass,
        priority: f64,
        run: impl FnOnce(Cancellation) + Send + 'static,
    ) -> Result<Ticket> {
        self.enqueue(owner, class, priority, Work::Once(Box::new(run)))
    }

    /// Submit a cooperative task that yields between work slices.
    ///
    /// # Errors
    /// Rejects invalid scores, closed owners or coordination failures.
    pub fn submit_resumable(
        self: &Arc<Self>,
        owner: &Arc<AtomicBool>,
        class: WorkClass,
        priority: f64,
        run: impl FnMut(Cancellation) -> bool + Send + 'static,
    ) -> Result<Ticket> {
        self.enqueue(owner, class, priority, Work::Resumable(Box::new(run)))
    }

    fn enqueue(
        self: &Arc<Self>,
        owner: &Arc<AtomicBool>,
        class: WorkClass,
        priority: f64,
        run: Work,
    ) -> Result<Ticket> {
        #[cfg(not(test))]
        crate::trace_function!();
        ensure!(priority.is_finite(), "nonfinite CPU task priority");
        ensure!(!owner.load(Ordering::Relaxed), "CPU task owner shut down");
        let id = self
            .next_id
            .fetch_add(1, Ordering::Relaxed)
            .checked_add(1)
            .context("CPU task ID overflow")?;
        let job = Arc::new(AtomicBool::new(false));
        let ticket = Ticket {
            id,
            job: Arc::clone(&job),
            scheduler: Arc::clone(self),
        };
        self.send(Command::Submit(Task {
            id,
            class,
            priority,
            token: Cancellation {
                job,
                owner: Arc::clone(owner),
            },
            run,
        }))?;
        Ok(ticket)
    }
    /// Return the number of active worker jobs.
    #[cfg(test)]
    #[must_use = "Inspect the current shared-worker count"]
    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
    /// Return peak worker occupancy.
    #[cfg(test)]
    #[must_use = "Inspect peak shared-worker occupancy"]
    pub fn peak_active(&self) -> usize {
        self.highwater.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    #[test]
    fn one_shot_is_consumed_and_resumable_preserves_owned_state() {
        let token = Cancellation {
            job: Arc::new(AtomicBool::new(false)),
            owner: Arc::new(AtomicBool::new(false)),
        };
        let counter = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&counter);
        let once = Task {
            id: 1,
            class: WorkClass::Terrain,
            priority: 4.0,
            token: token.clone(),
            run: Work::Once(Box::new(move |_| {
                observed.fetch_add(1, Ordering::Relaxed);
            })),
        };
        assert!(once.step().is_none(), "one-shot job yielded unexpectedly");
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        let mut count = 0;
        let resume = Task {
            id: 2,
            class: WorkClass::Scatter,
            priority: 3.0,
            token: token.clone(),
            run: Work::Resumable(Box::new(move |_| {
                count += 1;
                count < 2
            })),
        };
        let next = resume.step().unwrap();
        assert_eq!(next.id, 2);
        assert_eq!(next.class, WorkClass::Scatter);
        assert_eq!(next.priority, 3.0);
        assert!(
            next.step().is_none(),
            "resumable job did not finish its final slice"
        );
        token.job.store(true, Ordering::Relaxed);
        let cancelled = Task {
            id: 3,
            class: WorkClass::Terrain,
            priority: 0.0,
            token,
            run: Work::Once(Box::new(|_| panic!("cancelled task executed"))),
        };
        assert!(
            cancelled.step().is_none(),
            "cancelled task remained eligible"
        );
    }
    #[test]
    fn priority_and_interclass_fairness_are_independent_of_worker_timing() {
        let owner = Arc::new(AtomicBool::new(false));
        let make = |id, class, priority| Task {
            id,
            class,
            priority,
            token: Cancellation {
                job: Arc::new(AtomicBool::new(false)),
                owner: Arc::clone(&owner),
            },
            run: Work::Once(Box::new(|_| {})),
        };
        let queued = vec![
            make(1, WorkClass::Terrain, 1.0),
            make(2, WorkClass::Terrain, 50.0),
            make(3, WorkClass::Scatter, -1.0),
            make(4, WorkClass::Scatter, -2.0),
        ];
        let mut running = HashMap::new();
        assert_eq!(select_next(&queued, &running, WorkClass::Scatter), Some(1));
        assert_eq!(select_next(&queued, &running, WorkClass::Terrain), Some(2));
        running.insert(99, WorkClass::Terrain);
        assert_eq!(select_next(&queued, &running, WorkClass::Terrain), Some(2));
        running.clear();
        running.insert(99, WorkClass::Scatter);
        assert_eq!(select_next(&queued, &running, WorkClass::Scatter), Some(1));
        assert_eq!(
            select_next(&queued[..2], &HashMap::new(), WorkClass::Terrain),
            Some(1)
        );
        assert_eq!(
            select_next(&queued[2..], &HashMap::new(), WorkClass::Scatter),
            Some(0)
        );
        assert_eq!(select_next(&[], &HashMap::new(), WorkClass::Scatter), None);
    }

    #[test]
    fn causal_deadlines_preempt_optional_replay_admission() {
        let owner = Arc::new(AtomicBool::new(false));
        let make = |id, class| Task {
            id,
            class,
            priority: 0.0,
            token: Cancellation {
                job: Arc::new(AtomicBool::new(false)),
                owner: Arc::clone(&owner),
            },
            run: Work::Once(Box::new(|_| {})),
        };
        let queued = [
            make(1, WorkClass::Replay),
            make(2, WorkClass::Prediction),
            make(3, WorkClass::Causal),
        ];
        let mut running = HashMap::new();
        assert_eq!(select_next(&queued, &running, WorkClass::Scatter), Some(2));
        assert_eq!(
            select_next(&queued[..2], &running, WorkClass::Scatter),
            Some(1)
        );
        assert_eq!(
            select_next(&queued[..1], &running, WorkClass::Prediction),
            Some(0)
        );
        running.insert(99, WorkClass::Replay);
        assert_eq!(select_next(&queued[..1], &running, WorkClass::Replay), None);
        assert_eq!(select_next(&queued, &running, WorkClass::Replay), Some(2));
    }

    #[test]
    fn continuation_preserves_ticket_and_wakes_dispatcher_each_slice() {
        let pool = Arc::new(SharedCompute::new().unwrap());
        let owner = Arc::new(AtomicBool::new(false));
        let (wake_tx, wake_rx) = mpsc::channel();
        pool.set_completion_waker(Arc::new(move || {
            let _ = wake_tx.send(());
        }))
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let mut slice = 0;
        let ticket = pool
            .submit_resumable(&owner, WorkClass::Terrain, 1.0, move |_| {
                slice += 1;
                tx.send(slice).unwrap();
                slice < 4
            })
            .unwrap();
        for expected in 1..=4 {
            wake_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), expected);
            pool.pump().unwrap();
        }
        ticket.cancel().unwrap();
        assert!(rx.try_recv().is_err(), "unexpected extra task result");
        assert!(
            pool.peak_active() <= CPU_WORKERS,
            "worker admission exceeded budget"
        );
    }

    #[test]
    fn cancelled_continuation_never_runs_again() {
        let pool = Arc::new(SharedCompute::new().unwrap());
        let owner = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (wake_tx, wake_rx) = mpsc::channel();
        pool.set_completion_waker(Arc::new(move || {
            let _ = wake_tx.send(());
        }))
        .unwrap();
        let mut first = true;
        let ticket = pool
            .submit_resumable(&owner, WorkClass::Terrain, 1.0, move |_| {
                tx.send(()).unwrap();
                // Cancellation is cooperative. Hold the first slice until
                // the test has cancelled it, rather than racing the automatic
                // dispatcher after an already-completed slice.
                if std::mem::take(&mut first) {
                    gate.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                true
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        ticket.cancel().unwrap();
        release.send(()).unwrap();
        wake_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        pool.pump().unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(30)).is_err(),
            "obsolete task executed"
        );
    }

    #[test]
    fn retarget_drops_all_obsolete_jobs_before_admitting_new_priorities() {
        let pool = Arc::new(SharedCompute::new().unwrap());
        let owner = Arc::new(AtomicBool::new(false));
        let (wake_tx, wake_rx) = mpsc::channel();
        pool.set_completion_waker(Arc::new(move || {
            let _ = wake_tx.send(());
        }))
        .unwrap();
        let (release_a, gate_a) = mpsc::channel();
        let (release_b, gate_b) = mpsc::channel();
        for gate in [gate_a, gate_b] {
            pool.submit(&owner, WorkClass::Scatter, 0.0, move |_| {
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            })
            .unwrap();
        }
        let (tx, rx) = mpsc::channel();
        let submit = |value, score| {
            let tx = tx.clone();
            pool.submit(&owner, WorkClass::Scatter, score, move |_| {
                tx.send(value).unwrap();
            })
            .unwrap()
        };
        let obsolete_a = submit(1, 100.0);
        let obsolete_b = submit(2, 90.0);
        let old_near = submit(3, 50.0);
        let new_near = submit(4, 10.0);
        pool.retarget(
            [&obsolete_a, &obsolete_b],
            vec![(old_near.id(), -1.0), (new_near.id(), 0.0)],
        )
        .unwrap();
        release_a.send(()).unwrap();
        wake_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        pool.pump().unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 4);
        wake_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        pool.pump().unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
        release_b.send(()).unwrap();
        wake_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        pool.pump().unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(30)).is_err(),
            "obsolete task executed"
        );
    }

    #[test]
    fn worker_panic_releases_slot_for_next_task() {
        let pool = SharedCompute::global().unwrap();
        let owner = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        pool.submit(&owner, WorkClass::Terrain, 99.0, |_| {
            panic!("synthetic CPU job panic, handled by scheduler");
        })
        .unwrap();
        pool.submit(&owner, WorkClass::Scatter, 1.0, move |_| {
            tx.send(()).unwrap();
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            pool.pump().unwrap();
            if rx.try_recv().is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "worker slot lost on panic");
            std::thread::yield_now();
        }
        assert!(
            pool.peak_active() <= CPU_WORKERS,
            "worker admission exceeded budget"
        );
    }

    #[test]
    fn both_work_classes_share_exactly_two_worker_threads() {
        let pool = SharedCompute::global().unwrap();
        let owner = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let mut tickets = Vec::new();
        for class in [
            WorkClass::Terrain,
            WorkClass::Scatter,
            WorkClass::Terrain,
            WorkClass::Scatter,
        ] {
            let tx = tx.clone();
            tickets.push(
                pool.submit(&owner, class, 0.0, move |token| {
                    if !token.cancelled() {
                        std::thread::sleep(Duration::from_millis(8));
                        let _ = tx.send(class);
                    }
                })
                .unwrap(),
            );
        }
        let timeout = Instant::now() + Duration::from_secs(5);
        let mut received = Vec::new();
        while received.len() < 4 {
            pool.pump().unwrap();
            while let Ok(class) = rx.try_recv() {
                received.push(class);
            }
            assert!(
                Instant::now() < timeout,
                "shared worker jobs did not finish"
            );
            std::thread::yield_now();
        }
        assert!(
            received.contains(&WorkClass::Terrain),
            "terrain work was starved"
        );
        assert!(
            received.contains(&WorkClass::Scatter),
            "scatter work was starved"
        );
        assert!(pool.peak_active() <= 2, "peak worker budget exceeded");
        assert!(pool.active() <= 2, "active worker budget exceeded");
        for ticket in tickets {
            ticket.cancel().unwrap();
        }
    }
}
