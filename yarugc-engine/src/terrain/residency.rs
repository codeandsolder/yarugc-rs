// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Engine-owned cube-sphere residency with bounded asynchronous generation.
//!
//! Planetmap supplies pure refinement, fallback topology and slot allocation.
//! The engine owns payloads, generation lifetimes and published render cuts.

use crate::compute::{Cancellation, WorkClass, generation::GenerationQueue};
use anyhow::{Context, Result, ensure};
use nalgebra::Point3;
use planetmap::{
    CacheManager, Chunk,
    cache::{Allocation, Config, RenderableChunk},
    cubemap::Face,
};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

/// Resource budgets and pure quadtree selection configuration.
#[derive(Clone, Debug)]
pub struct ResidencyConfig {
    /// Physical slots, including retained parent fallback.
    pub slots: usize,
    /// Maximum uncollected generation reservations.
    pub max_pending: usize,
    /// Maximum new reservations admitted in one update.
    pub admissions_per_tick: usize,
    /// Planetmap's maximum depth and neighborhood policy.
    pub selection: Config,
}

/// Timing of the individual residency update stages.
#[derive(Clone, Copy, Debug, Default)]
pub struct AdvanceTiming {
    /// Collection and payload publication.
    pub collect: Duration,
    /// Initial quadtree selection.
    pub select: Duration,
    /// Cancellation, reprioritization and refreshed selection.
    pub retarget: Duration,
    /// Ranking new requests.
    pub rank: Duration,
    /// Slot reservation and job admission.
    pub admit: Duration,
    /// Final render-cut publication.
    pub publish: Duration,
    /// Total engine update time.
    pub total: Duration,
}

/// Result of one nonblocking residency update.
#[derive(Clone, Copy, Debug, Default)]
pub struct AdvanceReport {
    /// Number of visited quadtree chunks.
    pub visited: usize,
    /// Requested chunks for which slots can be made available.
    pub requested: usize,
    /// Newly admitted jobs.
    pub admitted: usize,
    /// Chunks in the published render cut.
    pub visible: usize,
    /// Whether the published cut differs from the previous update.
    pub changed: bool,
    /// Stage measurements.
    pub timing: AdvanceTiming,
}

// Retain the previously validated ranking policy. Depth is the primary
// admission criterion, while the shared scheduler also gives roots
// absolute priority among already queued terrain tasks.
#[expect(
    clippy::suboptimal_flops,
    reason = "preserve established separately rounded ranking and tie ordering"
)]
fn patch_priority(chunk: Chunk, eye: &Point3<f64>) -> f64 {
    let center = chunk.origin::<f64>().into_inner();
    let distance = (center - eye.coords).norm().max(1.0e-6);
    let projected = chunk.edge_length::<f64>() / distance;
    let facing = eye
        .coords
        .try_normalize(1.0e-12)
        .map_or(0.0, |direction| center.dot(&direction));
    f64::from(chunk.depth() == 0) * 1.0e9 + projected * 100_000.0 + facing * 1_000.0
}

fn rank_admissions(requests: &[Chunk], eye: &Point3<f64>, limit: usize) -> Vec<(Chunk, f64)> {
    if limit == 0 {
        return Vec::new();
    }
    let mut ranked = requests
        .iter()
        .copied()
        .enumerate()
        .map(|(index, chunk)| (chunk, patch_priority(chunk, eye), index))
        .collect::<Vec<_>>();
    let compare = |a: &(Chunk, f64, usize), b: &(Chunk, f64, usize)| {
        a.0.depth()
            .cmp(&b.0.depth())
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    };
    if ranked.len() > limit {
        ranked.select_nth_unstable_by(limit, compare);
        ranked.truncate(limit);
    }
    ranked.sort_unstable_by(compare);
    ranked
        .into_iter()
        .map(|(chunk, priority, _)| (chunk, priority))
        .collect()
}

type Generator<P> = dyn Fn(Chunk, Cancellation) -> Result<Option<P>> + Send + Sync;

/// Bounded resident payloads for a single immutable planet source.
///
/// The generator produces owned CPU data; the engine's application thread
/// adopts it only for the current allocation generation. All six roots
/// must be ready before the first render cut becomes visible. Refinement is
/// caller-supplied and may change each update, but the source is immutable
/// for this controller's lifetime.
pub struct PlanetmapResidency<P> {
    cache: CacheManager,
    jobs: GenerationQueue<(Allocation, Chunk), P>,
    generator: Arc<Generator<P>>,
    slots: HashMap<u32, (Chunk, P)>,
    ready_roots: usize,
    max_pending: usize,
    admissions_per_tick: usize,
    requests: Vec<Chunk>,
    visited: Vec<Chunk>,
    wanted: HashSet<Chunk>,
    cut: Vec<RenderableChunk>,
    needs_work: bool,
    unreported_cut_change: bool,
}

impl<P> fmt::Debug for PlanetmapResidency<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlanetmapResidency")
            .field("resident", &self.slots.len())
            .field("ready_roots", &self.ready_roots)
            .field("visible", &self.cut.len())
            .field("max_pending", &self.max_pending)
            .finish_non_exhaustive()
    }
}

impl<P: Send + 'static> PlanetmapResidency<P> {
    /// Create residency for a fixed source and explicit resource budgets.
    ///
    /// The generator must return None only when cancelled, and must not
    /// write to externally reused physical slots.
    /// # Errors
    /// Rejects invalid capacity or executor initialization.
    pub fn new(
        config: ResidencyConfig,
        generate: impl Fn(Chunk, Cancellation) -> Result<Option<P>> + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!(
            config.slots >= Face::iter().count(),
            "planet residency requires every root slot"
        );
        ensure!(
            config.max_pending > 0 && config.max_pending <= config.slots,
            "invalid planet generation capacity"
        );
        ensure!(
            config.admissions_per_tick > 0,
            "planet residency needs a positive admission budget"
        );
        Ok(Self {
            cache: CacheManager::new(config.slots, config.selection)?,
            jobs: GenerationQueue::new(WorkClass::Terrain, config.max_pending)?,
            generator: Arc::new(generate),
            slots: HashMap::new(),
            ready_roots: 0,
            max_pending: config.max_pending,
            admissions_per_tick: config.admissions_per_tick,
            requests: Vec::new(),
            visited: Vec::new(),
            wanted: HashSet::new(),
            cut: Vec::new(),
            needs_work: true,
            unreported_cut_change: false,
        })
    }

    /// Collect all current finished payloads without waiting for generation.
    ///
    /// # Errors
    /// Reports generator, scheduler or allocation failures. A failed
    /// generator's reservation is revoked before propagating its error.
    pub fn collect(&mut self) -> Result<usize> {
        let cache = &mut self.cache;
        let slots = &mut self.slots;
        let roots = &mut self.ready_roots;
        let result = self.jobs.collect(|(allocation, chunk), result| {
            let payload = match result {
                Ok(payload) => payload,
                Err(error) => {
                    ensure!(
                        cache.cancel(allocation)? == chunk,
                        "failed generation changed slot owner"
                    );
                    return Err(error).with_context(|| format!("generate terrain chunk {chunk:?}"));
                }
            };
            ensure!(
                !slots.contains_key(&allocation.slot()),
                "completed allocation still has previous payload"
            );
            cache.release(allocation)?;
            slots.insert(allocation.slot(), (chunk, payload));
            *roots += usize::from(chunk.depth() == 0);
            Ok(())
        });
        if result.is_err() {
            self.needs_work = true;
        }
        result
    }

    fn select(&mut self, refine: &impl Fn(&Chunk) -> bool) -> Result<()> {
        let slots = &mut self.slots;
        let roots = &mut self.ready_roots;
        let mut invalid = None;
        self.cache.update(
            refine,
            &mut self.requests,
            Some(&mut self.visited),
            |slot, chunk| {
                if slots.remove(&slot).is_some_and(|(owner, _)| owner == chunk) {
                    *roots -= usize::from(chunk.depth() == 0);
                } else {
                    invalid = Some((slot, chunk));
                }
            },
        );
        ensure!(
            invalid.is_none(),
            "evicted allocation has no matching resident payload: {invalid:?}"
        );
        Ok(())
    }

    fn retarget(&mut self, eye: &Point3<f64>) -> Result<bool> {
        self.wanted.clear();
        self.wanted.extend(self.visited.iter().copied());
        let obsolete = self.jobs.retarget(|(_, chunk)| {
            self.wanted
                .contains(&chunk)
                .then(|| patch_priority(chunk, eye))
        })?;
        let changed = !obsolete.is_empty();
        for (allocation, chunk) in obsolete {
            ensure!(
                self.cache.cancel(allocation)? == chunk,
                "cancelled allocation changed owner"
            );
        }
        Ok(changed)
    }

    fn admit(&mut self, ranked: Vec<(Chunk, f64)>) -> Result<usize> {
        let mut admitted = 0;
        for (chunk, priority) in ranked {
            let allocation = self
                .cache
                .allocate(chunk)
                .with_context(|| format!("allocate terrain chunk {chunk:?}"))?;
            ensure!(
                !self.slots.contains_key(&allocation.slot()),
                "reused slot still contains evicted payload"
            );
            let generate = Arc::clone(&self.generator);
            if let Err(error) = self
                .jobs
                .submit((allocation, chunk), priority, move |cancel| {
                    generate(chunk, cancel)
                })
            {
                ensure!(
                    self.cache.cancel(allocation)? == chunk,
                    "failed submission changed slot owner"
                );
                return Err(error);
            }
            admitted += 1;
        }
        Ok(admitted)
    }

    fn publish(&mut self) -> bool {
        let next = if self.ready_roots == Face::iter().count() {
            self.cache.renderable()
        } else {
            &[]
        };
        if self.cut == next {
            return false;
        }
        self.cut.clear();
        self.cut.extend_from_slice(next);
        true
    }

    /// Collect, refine, revoke obsolete work, admit and publish a new cut.
    ///
    /// The refinement predicate must be deterministic for this update.
    /// The eye is expressed relative to the planet's unit radius.
    /// # Errors
    /// Rejects nonfinite eye coordinates and propagates generation or
    /// allocation failures.
    pub fn advance(
        &mut self,
        refine: impl Fn(&Chunk) -> bool,
        eye: &Point3<f64>,
    ) -> Result<AdvanceReport> {
        ensure!(
            eye.coords.iter().all(|value| value.is_finite()),
            "nonfinite terrain viewpoint"
        );
        self.needs_work = true;
        let started = Instant::now();
        self.collect()?;
        let collected = started.elapsed();
        self.select(&refine)?;
        let selected = started.elapsed();
        let retarget = self.retarget(eye);
        if retarget.is_err() {
            // Selection may already have evicted previous cut payloads.
            // Preserve a coherent cut even on an admission/retarget error.
            self.unreported_cut_change |= self.publish();
        }
        if retarget? {
            // Cancellation can make new slots available within this update.
            self.select(&refine)?;
        }
        let retargeted = started.elapsed();
        let limit = self
            .admissions_per_tick
            .min(self.max_pending.saturating_sub(self.jobs.len()));
        let ranked = rank_admissions(&self.requests, eye, limit);
        let ranked_at = started.elapsed();
        let admitted = self.admit(ranked);
        let admitted_at = started.elapsed();
        self.unreported_cut_change |= self.publish();
        let admitted = admitted?;
        let changed = std::mem::take(&mut self.unreported_cut_change);
        self.needs_work = self.requests.len() > admitted;
        let total = started.elapsed();
        Ok(AdvanceReport {
            visited: self.visited.len(),
            requested: self.requests.len(),
            admitted,
            visible: self.cut.len(),
            changed,
            timing: AdvanceTiming {
                collect: collected,
                select: selected.saturating_sub(collected),
                retarget: retargeted.saturating_sub(selected),
                rank: ranked_at.saturating_sub(retargeted),
                admit: admitted_at.saturating_sub(ranked_at),
                publish: total.saturating_sub(admitted_at),
                total,
            },
        })
    }

    /// Most recently published complete render cut.
    #[must_use = "Use the published cut, not the unready request tree"]
    pub fn cut(&self) -> &[RenderableChunk] {
        &self.cut
    }

    /// Retrieve a resident payload by physical slot and expected identity.
    ///
    /// # Errors
    /// Rejects absent slots and mismatched owners.
    pub fn payload(&self, slot: u32, chunk: Chunk) -> Result<&P> {
        let (owner, payload) = self
            .slots
            .get(&slot)
            .context("missing resident terrain payload")?;
        ensure!(*owner == chunk, "resident terrain slot owner mismatch");
        Ok(payload)
    }

    /// Whether work is pending or more admissions are possible.
    #[must_use = "Keep driving residency until no work remains"]
    pub fn pending_or_unloaded(&self) -> bool {
        !self.jobs.is_empty() || self.needs_work
    }

    /// Whether another update can admit work immediately.
    #[must_use = "Avoid unnecessary update work while generation is full"]
    pub fn needs_admission(&self) -> bool {
        self.needs_work && self.jobs.len() < self.max_pending
    }

    /// Number of actual ready payloads, excluding evicted slots.
    #[must_use = "Report resident terrain capacity"]
    pub fn resident_count(&self) -> usize {
        self.slots.len()
    }

    /// Number of owned pending generation jobs.
    #[must_use = "Report pending generation"]
    pub fn pending_count(&self) -> usize {
        self.jobs.len()
    }

    /// Number of obsolete generation jobs cancelled.
    #[must_use = "Report cancelled generation"]
    pub const fn cancelled_count(&self) -> u64 {
        self.jobs.cancelled()
    }

    /// Number of discarded stale results.
    #[must_use = "Report stale generation"]
    pub fn stale_count(&self) -> u64 {
        self.jobs.stale()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn config(slots: usize, admissions: usize, depth: u8) -> Result<ResidencyConfig> {
        Ok(ResidencyConfig {
            slots,
            max_pending: admissions,
            admissions_per_tick: admissions,
            selection: Config::new(depth, 1)?,
        })
    }

    fn settle<P: Send + 'static>(
        stream: &mut PlanetmapResidency<P>,
        refine: impl Fn(&Chunk) -> bool,
    ) -> Result<()> {
        let start = Instant::now();
        loop {
            stream.advance(&refine, &Point3::new(1.01, 0.0, 0.0))?;
            if !stream.pending_or_unloaded() {
                return Ok(());
            }
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "terrain residency did not converge"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn bounded_root_coverage_and_eviction_release_payloads() -> Result<()> {
        let mut stream =
            PlanetmapResidency::new(config(10, 1, 1)?, |chunk, _| Ok(Some(Arc::new(chunk))))?;
        let refine =
            |face| move |chunk: &Chunk| chunk.depth() == 0 && chunk.coords().face() == face;
        stream.advance(refine(Face::Px), &Point3::new(1.01, 0.0, 0.0))?;
        assert!(stream.cut().is_empty(), "partial roots cannot publish");
        settle(&mut stream, refine(Face::Px))?;
        assert_eq!(
            stream.resident_count(),
            10,
            "six roots and four children resident"
        );
        let prior = stream
            .cut()
            .iter()
            .filter(|entry| entry.chunk.depth() == 1)
            .map(|entry| {
                Ok((
                    entry.slot,
                    entry.chunk,
                    Arc::downgrade(stream.payload(entry.slot, entry.chunk)?),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(prior.len(), 4, "first face fully refined");
        stream.advance(refine(Face::Nx), &Point3::new(-1.01, 0.0, 0.0))?;
        assert_eq!(
            stream.resident_count(),
            6,
            "all departed payloads released at eviction, not later reuse"
        );
        for (slot, chunk, weak) in prior {
            assert!(
                weak.upgrade().is_none(),
                "eviction drops actual owned payload"
            );
            assert!(
                stream.payload(slot, chunk).is_err(),
                "evicted slot cannot return old data"
            );
        }
        assert_eq!(
            stream.cut().len(),
            6,
            "roots cover every face during refinement"
        );
        settle(&mut stream, refine(Face::Nx))?;
        assert_eq!(stream.resident_count(), 10, "new children resident");
        for entry in stream.cut() {
            assert_eq!(
                **stream.payload(entry.slot, entry.chunk)?,
                entry.chunk,
                "visible cut references exact payload"
            );
        }
        Ok(())
    }

    #[test]
    fn failed_generation_revokes_reservation_and_can_retry() -> Result<()> {
        let fail = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&fail);
        let mut stream = PlanetmapResidency::new(config(6, 1, 0)?, move |chunk, _| {
            if chunk.coords().face() == Face::Nx && flag.swap(false, Ordering::Relaxed) {
                anyhow::bail!("final root generation fails");
            }
            Ok(Some(chunk))
        })?;
        let start = Instant::now();
        while stream.resident_count() < 5 {
            stream.advance(|_| false, &Point3::new(1.0, 0.0, 0.0))?;
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "five roots must settle"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(stream.pending_count(), 1, "last root admitted");
        assert!(!stream.needs_work, "all requested slots were admitted");
        loop {
            if stream.collect().is_err() {
                break;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "final root failure must be delivered"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(stream.pending_count(), 0, "failed job releases reservation");
        assert!(
            stream.resident_count() < 6,
            "failed root cannot become resident"
        );
        assert!(
            stream.pending_or_unloaded(),
            "failure must leave residency retryable"
        );
        assert!(
            stream.needs_admission(),
            "failed final reservation may be readmitted"
        );
        settle(&mut stream, |_| false)?;
        assert_eq!(stream.cut().len(), 6, "same cache can recover all roots");
        Ok(())
    }

    #[test]
    fn teleport_cancels_pending_child_before_reusing_slot() -> Result<()> {
        let started = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&started);
        let mut stream = PlanetmapResidency::new(config(10, 1, 1)?, move |chunk, cancel| {
            if chunk.depth() == 1 && chunk.coords().face() == Face::Px {
                flag.store(true, Ordering::Release);
                while !cancel.cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                return Ok(None);
            }
            Ok(Some(chunk))
        })?;
        settle(&mut stream, |_| false)?;
        let refine =
            |face| move |chunk: &Chunk| chunk.depth() == 0 && chunk.coords().face() == face;
        stream.advance(refine(Face::Px), &Point3::new(1.0, 0.0, 0.0))?;
        let start = Instant::now();
        while !started.load(Ordering::Acquire) {
            stream.collect()?;
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "old child must begin"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        stream.advance(refine(Face::Nx), &Point3::new(-1.0, 0.0, 0.0))?;
        assert_eq!(stream.cancelled_count(), 1, "departed child revoked");
        assert_eq!(stream.cut().len(), 6, "complete root fallback persists");
        settle(&mut stream, refine(Face::Nx))?;
        assert_eq!(
            stream.resident_count(),
            10,
            "replacement children use released slots"
        );
        for entry in stream.cut() {
            assert_eq!(
                *stream.payload(entry.slot, entry.chunk)?,
                entry.chunk,
                "late old generation cannot corrupt new payload"
            );
        }
        Ok(())
    }

    #[test]
    fn limited_rank_matches_full_sort_and_camera_retarget() -> Result<()> {
        let eye = Point3::new(1.0005, 0.03, 0.02);
        let mut requests = Face::iter().map(Chunk::root).collect::<Vec<_>>();
        let east = Chunk::root(Face::Px).children().context("root children")?;
        let west = Chunk::root(Face::Nx).children().context("root children")?;
        requests.extend(east);
        requests.extend(west[0].children().context("first-level children")?);
        requests.reverse();
        let mut expected = requests
            .iter()
            .copied()
            .map(|chunk| (chunk, patch_priority(chunk, &eye)))
            .collect::<Vec<_>>();
        expected.sort_by(|a, b| {
            a.0.depth()
                .cmp(&b.0.depth())
                .then_with(|| b.1.total_cmp(&a.1))
        });
        for limit in 0..=requests.len() + 1 {
            assert_eq!(
                rank_admissions(&requests, &eye, limit),
                expected[..limit.min(expected.len())],
                "partial rank must preserve exact stable order"
            );
        }
        assert_eq!(
            rank_admissions(&[east[0], west[0]], &Point3::new(1.001, 0.0, 0.0), 1)[0].0,
            east[0],
            "east priority"
        );
        assert_eq!(
            rank_admissions(&[east[0], west[0]], &Point3::new(-1.001, 0.0, 0.0), 1)[0].0,
            west[0],
            "west priority"
        );
        Ok(())
    }
}
