// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Bounded ownership of asynchronous generated resource payloads.

use super::{Cancellation, SharedCompute, Ticket, WorkClass};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    fmt::Debug,
    hash::Hash,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

#[derive(Debug)]
struct Pending {
    ticket: Ticket,
    generation: Arc<()>,
}

#[derive(Debug)]
struct Completion<K, V> {
    key: K,
    generation: Arc<()>,
    result: Result<V>,
}

/// Owns a bounded set of one-shot resource generation jobs.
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
    pending: HashMap<K, Pending>,
    sender: mpsc::Sender<Completion<K, V>>,
    receiver: mpsc::Receiver<Completion<K, V>>,
    stale: u64,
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
        let (sender, receiver) = mpsc::channel();
        Ok(Self {
            scheduler,
            class,
            owner: Arc::new(AtomicBool::new(false)),
            capacity,
            pending: HashMap::new(),
            sender,
            receiver,
            stale: 0,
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
        ensure!(
            !self.pending.contains_key(&key),
            "duplicate pending generation key {key:?}"
        );
        ensure!(
            self.pending.len() < self.capacity,
            "generation queue capacity exhausted"
        );
        let generation = Arc::new(());
        let identity = Arc::clone(&generation);
        let sender = self.sender.clone();
        let ticket = self
            .scheduler
            .submit(&self.owner, self.class, priority, move |cancel| {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    generate(cancel.clone())
                }))
                .unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("resource generation panicked for {key:?}"))
                });
                if !cancel.cancelled() {
                    let result = result.and_then(|payload| {
                        payload.context("generation stopped without cancellation")
                    });
                    let _ = sender.send(Completion {
                        key,
                        generation: identity,
                        result,
                    });
                }
            })?;
        self.pending.insert(key, Pending { ticket, generation });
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
            self.pending.remove(key);
        }
        self.cancelled = self
            .cancelled
            .saturating_add(u64::try_from(obsolete.len())?);
        Ok(obsolete)
    }

    fn accept(&mut self, completion: Completion<K, V>) -> Option<(K, Result<V>)> {
        if self
            .pending
            .get(&completion.key)
            .is_some_and(|pending| Arc::ptr_eq(&pending.generation, &completion.generation))
        {
            self.pending.remove(&completion.key);
            Some((completion.key, completion.result))
        } else {
            self.stale = self.stale.saturating_add(1);
            None
        }
    }

    /// Poll the shared executor and collect one current completed payload.
    ///
    /// Stale results, including errors, are discarded internally. A
    /// current error still returns its key so the owner can release
    /// the corresponding pending resource reservation.
    /// # Errors
    /// Reports executor coordination or channel failures.
    pub fn try_collect(&mut self) -> Result<Option<(K, Result<V>)>> {
        self.scheduler.pump()?;
        loop {
            match self.receiver.try_recv() {
                Ok(completion) => {
                    if let Some(result) = self.accept(completion) {
                        return Ok(Some(result));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(mpsc::TryRecvError::Disconnected) => {
                    anyhow::bail!("generation completion channel disconnected")
                }
            }
        }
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
    pub const fn stale(&self) -> u64 {
        self.stale
    }
}

impl<K, V> Drop for GenerationQueue<K, V> {
    fn drop(&mut self) {
        self.owner.store(true, Ordering::Relaxed);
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
        queue.submit(7, 0.0, |_| Ok(Some(1)))?;
        let old = Arc::clone(&queue.pending[&7].generation);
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
        assert!(
            queue
                .accept(Completion {
                    key: 7,
                    generation: old,
                    result: Err(anyhow::anyhow!("old failure"))
                })
                .is_none(),
            "old error cannot complete new request"
        );
        assert_eq!(queue.len(), 1, "replacement reservation remains live");
        let new = Arc::clone(&queue.pending[&7].generation);
        let (key, value) = queue
            .accept(Completion {
                key: 7,
                generation: new,
                result: Ok(3),
            })
            .context("current result")?;
        assert_eq!((key, value?), (7, 3), "current generation accepted");
        assert!(queue.is_empty(), "completed slot released");
        assert_eq!(queue.cancelled(), 1, "one cancellation");
        assert_eq!(queue.stale(), 1, "one stale completion");
        Ok(())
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
            let start = Instant::now();
            let (key, value) = loop {
                if let Some(result) = queue.try_collect()? {
                    break result;
                }
                ensure!(
                    start.elapsed() < Duration::from_secs(5),
                    "generation test timed out"
                );
                std::thread::sleep(Duration::from_millis(1));
            };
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
