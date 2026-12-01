// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Bounded ownership of asynchronous generated resource payloads.

use super::{Cancellation, SharedCompute, Ticket, WorkClass};
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    fmt::Debug,
    hash::Hash,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

#[derive(Debug)]
enum Mailbox<V> {
    Waiting,
    Ready(Result<V>),
    Revoked,
}

#[derive(Debug)]
struct Pending<V> {
    ticket: Ticket,
    mailbox: Arc<Mutex<Mailbox<V>>>,
}

fn count_stale(stale: &AtomicU64) {
    let _ = stale.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        Some(n.saturating_add(1))
    });
}

fn publish<V>(mailbox: &Mutex<Mailbox<V>>, result: Result<V>, stale: &AtomicU64) {
    // No application code runs under this lock. The only possible writers
    // are this one-shot producer and the resource-owning thread.
    if let Ok(mut state) = mailbox.lock()
        && matches!(*state, Mailbox::Waiting)
    {
        *state = Mailbox::Ready(result);
        return;
    }
    count_stale(stale);
}

fn revoke<V>(mailbox: &Mutex<Mailbox<V>>, stale: &AtomicU64) {
    if let Ok(mut state) = mailbox.lock() {
        let old = std::mem::replace(&mut *state, Mailbox::Revoked);
        drop(state);
        if matches!(old, Mailbox::Ready(_)) {
            count_stale(stale);
        }
        // Drop the generated payload outside the lock.
        drop(old);
    }
}

/// The outcome of a cooperative resource generation slice.
#[derive(Debug)]
pub enum GenerationStep<V> {
    /// Preserve the closure's continuation and yield the CPU slot.
    Yield,
    /// Publish the complete resource payload.
    Complete(V),
    /// Stop because the reservation has been cancelled.
    Cancelled,
}

fn run_slice<K: Debug, V>(
    key: K,
    cancel: &Cancellation,
    output: &Mutex<Mailbox<V>>,
    stale: &AtomicU64,
    generate: impl FnOnce(Cancellation) -> Result<GenerationStep<V>>,
) -> bool {
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| generate(cancel.clone())))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("resource generation panicked for {key:?}")));
    if cancel.cancelled() {
        return false;
    }
    match result {
        Ok(GenerationStep::Yield) => true,
        Ok(GenerationStep::Complete(value)) => {
            publish(output, Ok(value), stale);
            false
        }
        Ok(GenerationStep::Cancelled) => {
            publish(
                output,
                Err(anyhow::anyhow!("generation stopped without cancellation")),
                stale,
            );
            false
        }
        Err(error) => {
            publish(output, Err(error), stale);
            false
        }
    }
}

/// Owns a bounded set of one-shot or resumable resource generation jobs.
///
/// The engine's shared executor performs all work. Workers return owned
/// payloads instead of writing to reusable resource slots. Cancellation
/// removes ownership immediately; late completions cannot publish into a
/// recycled key, even if the new request has exactly the same identity.
#[derive(Debug)]
pub struct GenerationQueue<K, V> {
    scheduler: Arc<SharedCompute>,
    class: WorkClass,
    owner: Arc<AtomicBool>,
    capacity: usize,
    pending: HashMap<K, Pending<V>>,
    stale: Arc<AtomicU64>,
    cancelled: u64,
}

impl<K, V> GenerationQueue<K, V>
where
    K: Copy + Eq + Hash + Debug + Send + 'static,
    V: Send + 'static,
{
    /// Create a bounded resource generation client of the shared executor.
    ///
    /// # Errors
    /// Reports an invalid capacity or executor initialization failure.
    pub fn new(class: WorkClass, capacity: usize) -> Result<Self> {
        Self::with_scheduler(SharedCompute::global()?, class, capacity)
    }

    fn with_scheduler(
        scheduler: Arc<SharedCompute>,
        class: WorkClass,
        capacity: usize,
    ) -> Result<Self> {
        ensure!(capacity > 0, "generation queue capacity must be positive");
        Ok(Self {
            scheduler,
            class,
            owner: Arc::new(AtomicBool::new(false)),
            capacity,
            pending: HashMap::new(),
            stale: Arc::new(AtomicU64::new(0)),
            cancelled: 0,
        })
    }

    /// Submit an owned generation job under a unique currently pending key.
    ///
    /// The generator may return no payload only after cooperative
    /// cancellation. Panics become typed completion errors.
    /// # Errors
    /// Rejects duplicate keys, exhausted capacity and scheduler errors.
    pub fn submit(
        &mut self,
        key: K,
        priority: f64,
        generate: impl FnOnce(Cancellation) -> Result<Option<V>> + Send + 'static,
    ) -> Result<()> {
        self.admit(key, |queue, output, stale| {
            queue
                .scheduler
                .submit(&queue.owner, queue.class, priority, move |cancel| {
                    run_slice(key, &cancel, &output, &stale, |cancel| {
                        Ok(generate(cancel)?
                            .map_or(GenerationStep::Cancelled, GenerationStep::Complete))
                    });
                })
        })
    }

    /// Submit a cooperative job that preserves its reservation across slices.
    ///
    /// The generator's closure owns its continuation. Yielded work returns
    /// to the same fair scheduler, retaining its original ticket and current
    /// priority. Only a terminal step can publish a resource.
    /// # Errors
    /// Rejects duplicate keys, exhausted capacity and scheduler errors.
    pub fn submit_resumable(
        &mut self,
        key: K,
        priority: f64,
        mut generate: impl FnMut(Cancellation) -> Result<GenerationStep<V>> + Send + 'static,
    ) -> Result<()> {
        self.admit(key, |queue, output, stale| {
            queue
                .scheduler
                .submit_resumable(&queue.owner, queue.class, priority, move |cancel| {
                    run_slice(key, &cancel, &output, &stale, &mut generate)
                })
        })
    }

    fn admit(
        &mut self,
        key: K,
        enqueue: impl FnOnce(&Self, Arc<Mutex<Mailbox<V>>>, Arc<AtomicU64>) -> Result<Ticket>,
    ) -> Result<()> {
        ensure!(
            !self.pending.contains_key(&key),
            "duplicate pending generation key {key:?}"
        );
        ensure!(
            self.pending.len() < self.capacity,
            "generation queue capacity exhausted"
        );
        let mailbox = Arc::new(Mutex::new(Mailbox::Waiting));
        let ticket = enqueue(self, Arc::clone(&mailbox), Arc::clone(&self.stale))?;
        self.pending.insert(key, Pending { ticket, mailbox });
        Ok(())
    }

    /// Cancel obsolete keys and retarget remaining work in one transaction.
    ///
    /// Return None for keys that no longer belong to the requested cut.
    /// The returned cancelled keys let the resource owner revoke its slots.
    /// # Errors
    /// Rejects invalid priority scores or executor coordination failure.
    pub fn retarget(&mut self, mut priority: impl FnMut(K) -> Option<f64>) -> Result<Vec<K>> {
        let mut obsolete = Vec::new();
        let mut priorities = Vec::new();
        for (&key, pending) in &self.pending {
            if let Some(value) = priority(key) {
                priorities.push((pending.ticket.id(), value));
            } else {
                obsolete.push(key);
            }
        }
        // Validate scores and cancel every obsolete task before admitting
        // new work. Keep ownership intact on a rejected priority update.
        self.scheduler.retarget(
            obsolete
                .iter()
                .filter_map(|key| self.pending.get(key).map(|p| &p.ticket)),
            priorities,
        )?;
        for key in &obsolete {
            if let Some(pending) = self.pending.remove(key) {
                revoke(&pending.mailbox, &self.stale);
            }
        }
        self.cancelled = self
            .cancelled
            .saturating_add(u64::try_from(obsolete.len())?);
        Ok(obsolete)
    }

    /// Pump the shared executor once, then consume every ready owned payload.
    ///
    /// A current error still returns its key so the owner can release its
    /// reservation. Returning an error from the consumer stops collection
    /// without removing other completed jobs. Cancelled jobs cannot store
    /// a result in the new key's mailbox or accumulate a stale payload queue.
    /// # Errors
    /// Reports executor coordination, mailbox or consumer failures.
    pub fn collect(
        &mut self,
        mut consume: impl FnMut(K, Result<V>) -> Result<()>,
    ) -> Result<usize> {
        self.scheduler.pump()?;
        let mut count = 0;
        let completed = self.pending.extract_if(|_, pending| {
            // A poisoned mailbox is a failed generation, not a
            // permanently pending reservation.
            pending
                .mailbox
                .lock()
                .map_or(true, |state| matches!(*state, Mailbox::Ready(_)))
        });
        for (key, pending) in completed {
            let result = pending.mailbox.lock().map_or_else(
                |_| Err(anyhow::anyhow!("generation mailbox poisoned")),
                |mut state| match std::mem::replace(&mut *state, Mailbox::Revoked) {
                    Mailbox::Ready(result) => result,
                    _ => Err(anyhow::anyhow!("generation mailbox lost its ready payload")),
                },
            );
            consume(key, result)?;
            count += 1;
        }
        Ok(count)
    }

    /// Whether a key currently owns an uncollected generation request.
    #[must_use = "Avoid duplicate admission of an already pending resource"]
    pub fn contains(&self, key: &K) -> bool {
        self.pending.contains_key(key)
    }

    /// Iterate over resource keys whose reservations remain owned.
    #[must_use = "Use current reservations to coalesce resource requests"]
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.pending.keys()
    }

    /// Number of currently owned, uncollected jobs.
    #[must_use = "Use pending work to enforce the resource admission budget"]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether there are no outstanding generation jobs.
    #[must_use = "Use pending work to decide whether generation is complete"]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Number of jobs revoked by retargeting.
    #[must_use = "Report generation cancellation activity"]
    pub const fn cancelled(&self) -> u64 {
        self.cancelled
    }

    /// Number of discarded late completions.
    #[must_use = "Report stale generation activity"]
    pub fn stale(&self) -> u64 {
        self.stale.load(Ordering::Relaxed)
    }
}

impl<K, V> Drop for GenerationQueue<K, V> {
    fn drop(&mut self) {
        self.owner.store(true, Ordering::Relaxed);
        for pending in self.pending.values() {
            revoke(&pending.mailbox, &self.stale);
        }
        let _ = self
            .scheduler
            .retarget(self.pending.values().map(|p| &p.ticket), Vec::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn queue() -> Result<GenerationQueue<u32, u32>> {
        GenerationQueue::with_scheduler(Arc::new(SharedCompute::new()?), WorkClass::Terrain, 1)
    }

    #[test]
    fn cancelled_generation_cannot_publish_into_reused_key() -> Result<()> {
        let mut queue = queue()?;
        let wait_for_cancellation = |cancel: Cancellation| {
            while !cancel.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(None)
        };
        queue.submit(7, 0.0, wait_for_cancellation)?;
        let old = Arc::clone(&queue.pending[&7].mailbox);
        assert!(
            queue.submit(7, 0.0, |_| Ok(Some(2))).is_err(),
            "duplicate live key"
        );
        assert!(
            queue.submit(8, 0.0, |_| Ok(Some(2))).is_err(),
            "bounded live queue"
        );
        assert_eq!(
            queue.retarget(|_| None)?,
            vec![7],
            "cancelled owner key returned"
        );
        queue.submit(7, 0.0, |_| Ok(Some(3)))?;
        publish(&old, Err(anyhow::anyhow!("old failure")), &queue.stale);
        assert_eq!(queue.len(), 1, "replacement reservation remains live");
        let (key, value) = receive(&mut queue)?;
        assert_eq!((key, value?), (7, 3), "current generation accepted");
        assert!(queue.is_empty(), "completed slot released");
        assert_eq!(queue.cancelled(), 1, "one cancellation");
        assert_eq!(queue.stale(), 1, "one stale completion");
        Ok(())
    }

    fn receive(queue: &mut GenerationQueue<u32, u32>) -> Result<(u32, Result<u32>)> {
        let start = Instant::now();
        loop {
            let mut received = None;
            queue.collect(|key, result| {
                received = Some((key, result));
                Ok(())
            })?;
            if let Some(result) = received {
                return Ok(result);
            }
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "generation test timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn revoking_ready_payload_releases_storage_and_rejects_late_results() {
        let stale = AtomicU64::new(0);
        let mailbox = Mutex::new(Mailbox::Waiting);
        let value = Arc::new(42);
        publish(&mailbox, Ok(Arc::clone(&value)), &stale);
        assert_eq!(
            Arc::strong_count(&value),
            2,
            "completed payload owned by mailbox"
        );
        revoke(&mailbox, &stale);
        assert_eq!(
            Arc::strong_count(&value),
            1,
            "revocation immediately drops completed payload"
        );
        publish(&mailbox, Ok(Arc::clone(&value)), &stale);
        assert_eq!(Arc::strong_count(&value), 1, "late payload not retained");
        assert_eq!(
            stale.load(Ordering::Relaxed),
            2,
            "both discarded completions counted"
        );
    }

    #[test]
    fn actual_worker_completion_releases_key_on_success_and_error() -> Result<()> {
        let mut queue = queue()?;
        for failure in [false, true] {
            queue.submit(1, 1.0, move |_| {
                if failure {
                    anyhow::bail!("generation failed");
                }
                Ok(Some(42))
            })?;
            let (key, value) = receive(&mut queue)?;
            assert_eq!(key, 1, "completion carries original resource key");
            assert_eq!(value.is_err(), failure, "preserve generator result");
            assert!(
                queue.is_empty(),
                "both success and failure release ownership"
            );
        }
        Ok(())
    }

    #[test]
    fn consumer_failure_leaves_other_ready_jobs_owned() -> Result<()> {
        let mut queue = GenerationQueue::with_scheduler(
            Arc::new(SharedCompute::new()?),
            WorkClass::Terrain,
            2,
        )?;
        queue.submit(1_u32, 0.0, |_| Ok(Some(1_u32)))?;
        queue.submit(2, 0.0, |_| Ok(Some(2)))?;
        let start = Instant::now();
        loop {
            queue.scheduler.pump()?;
            if queue.pending.values().all(|pending| {
                pending
                    .mailbox
                    .lock()
                    .is_ok_and(|state| matches!(*state, Mailbox::Ready(_)))
            }) {
                break;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "two jobs must become ready"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            queue
                .collect(|_, _| Err(anyhow::anyhow!("consumer failed")))
                .is_err(),
            "consumer error propagated"
        );
        assert_eq!(queue.len(), 1, "other ready result must remain available");
        let (key, value) = receive(&mut queue)?;
        assert_eq!(key, value?, "remaining result has its original key");
        assert!(queue.is_empty(), "all results accounted for");
        Ok(())
    }

    #[test]
    fn resumable_job_publishes_only_terminal_payload() -> Result<()> {
        let mut queue = queue()?;
        let mut steps = 0;
        queue.submit_resumable(9, 0.0, move |_| {
            steps += 1;
            Ok(if steps < 4 {
                GenerationStep::Yield
            } else {
                GenerationStep::Complete(steps)
            })
        })?;
        let (key, value) = receive(&mut queue)?;
        assert_eq!(
            (key, value?),
            (9, 4),
            "continuation state survives all slices"
        );
        assert!(queue.is_empty(), "terminal completion releases ownership");
        Ok(())
    }

    #[test]
    fn resumable_cancellation_revokes_continuation_and_allows_same_key() -> Result<()> {
        let mut queue = queue()?;
        let steps = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&steps);
        queue.submit_resumable(9, 0.0, move |cancel| {
            count.fetch_add(1, Ordering::Relaxed);
            while !cancel.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(GenerationStep::Yield)
        })?;
        let start = Instant::now();
        while steps.load(Ordering::Relaxed) == 0 {
            queue.scheduler.pump()?;
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "first slice must run"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            queue.retarget(|_| None)?,
            vec![9],
            "revoked resumable owner"
        );
        queue.submit(9, 0.0, |_| Ok(Some(42)))?;
        let (key, value) = receive(&mut queue)?;
        assert_eq!(
            (key, value?),
            (9, 42),
            "replacement owns the only published result"
        );
        let start = Instant::now();
        while Arc::strong_count(&steps) != 1 {
            queue.scheduler.pump()?;
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "revoked continuation must be dropped"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            steps.load(Ordering::Relaxed),
            1,
            "revoked continuation cannot resume"
        );
        Ok(())
    }

    #[test]
    fn unexpected_cancel_and_panics_are_keyed_terminal_errors() -> Result<()> {
        let mut queue = queue()?;
        queue.submit_resumable(3, 0.0, |_| Ok(GenerationStep::Cancelled))?;
        let (key, value) = receive(&mut queue)?;
        assert_eq!(key, 3, "cancelled result retains key");
        assert!(
            value.is_err(),
            "uncancelled reservation cannot silently disappear"
        );
        queue.submit_resumable(4, 0.0, |_| panic!("test generator panic"))?;
        let (key, value) = receive(&mut queue)?;
        assert_eq!(key, 4, "panic retains key");
        assert!(value.is_err(), "panic converted to terminal error");
        assert!(queue.is_empty(), "errors release reservation");
        Ok(())
    }

    #[test]
    fn invalid_retarget_preserves_pending_ownership() -> Result<()> {
        let mut queue = queue()?;
        queue.submit(1, 0.0, |_| Ok(Some(1)))?;
        assert!(
            queue.retarget(|_| Some(f64::NAN)).is_err(),
            "nonfinite priority rejected"
        );
        assert_eq!(queue.len(), 1, "failed retarget does not revoke work");
        Ok(())
    }
}
