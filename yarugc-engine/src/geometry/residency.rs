// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Stable dense GPU slots for changing sorted canonical populations.
//!
//! The identity is independent of the slot. Surviving identities retain their
//! slot whenever it fits within the new dense extent. Plan before packing or
//! uploading records, then publish the plan only after validation succeeds.

use anyhow::{Context, Result, ensure};
use std::sync::Arc;

const UNASSIGNED: usize = usize::MAX;

/// Inverse maps between immutable sorted identities and dense GPU slots.
#[derive(Debug)]
pub struct DenseSlots<K> {
    ids: Arc<[K]>,
    source_slots: Vec<usize>,
    slot_sources: Vec<usize>,
}

/// A replacement dense allocation and its changed slots, in GPU slot order.
#[derive(Debug)]
pub struct DenseSlotPlan<K> {
    slots: DenseSlots<K>,
    dirty: Vec<bool>,
}

fn validate<K: Ord>(ids: &[K]) -> Result<()> {
    u32::try_from(ids.len()).context("dense slot count exceeds GPU index range")?;
    ensure!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "dense source identities must be strictly increasing"
    );
    Ok(())
}

impl<K: Ord> DenseSlots<K> {
    /// Allocate the initial contiguous identity-ordered cut.
    ///
    /// # Errors
    /// Rejects duplicate or unordered identities and nonrepresentable counts.
    pub fn new(ids: Arc<[K]>) -> Result<Self> {
        validate(&ids)?;
        let n = ids.len();
        Ok(Self {
            ids,
            source_slots: (0..n).collect(),
            slot_sources: (0..n).collect(),
        })
    }

    /// The current canonical identity at a dense slot.
    #[must_use = "Use canonical identity rather than dense slot identity."]
    pub fn id(&self, slot: usize) -> Option<&K> {
        self.slot_sources.get(slot).map(|&source| &self.ids[source])
    }

    /// The GPU slot corresponding to a sorted source index.
    #[must_use = "Use the slot assigned to this source record."]
    pub fn slot(&self, source: usize) -> Option<usize> {
        self.source_slots.get(source).copied()
    }

    /// Plan the next dense cut without mutating the current one.
    ///
    /// The callback compares source payloads for a retained identity using old
    /// and new sorted indices. Return true only if its GPU representation
    /// can be reused. New and relocated identities always require a write.
    /// No hashing, sorting, or source-record copying is required.
    ///
    /// # Errors
    /// Rejects invalid canonical ordering and nonrepresentable counts.
    pub fn plan(
        &self,
        ids: Arc<[K]>,
        mut unchanged: impl FnMut(usize, usize) -> bool,
    ) -> Result<DenseSlotPlan<K>> {
        validate(&ids)?;
        let n = ids.len();
        let mut source_slots = vec![UNASSIGNED; n];
        let mut slot_sources = vec![UNASSIGNED; n];
        let mut dirty = vec![true; n];
        let mut old = 0;
        for (new, id) in ids.iter().enumerate() {
            while self.ids.get(old).is_some_and(|previous| previous < id) {
                old += 1;
            }
            if self.ids.get(old) == Some(id) {
                let slot = self.source_slots[old];
                if slot < n {
                    source_slots[new] = slot;
                    slot_sources[slot] = new;
                    dirty[slot] = !unchanged(old, new);
                }
                old += 1;
            }
        }

        // Fill holes in ascending slot order from unassigned sources in
        // canonical order, including survivors relocated by a shrinking cut.
        let mut holes = slot_sources
            .iter_mut()
            .enumerate()
            .filter(|(_, source)| **source == UNASSIGNED);
        for (new, slot) in source_slots.iter_mut().enumerate() {
            if *slot == UNASSIGNED {
                let (index, source) = holes.next().context("dense slot bijection exhausted")?;
                *slot = index;
                *source = new;
            }
        }
        ensure!(holes.next().is_none(), "unassigned dense slots");
        Ok(DenseSlotPlan {
            slots: Self {
                ids,
                source_slots,
                slot_sources,
            },
            dirty,
        })
    }
}

impl<K> DenseSlotPlan<K> {
    /// Changed slots paired with sorted source indices in ascending slot order.
    /// A removed trailing slot never requires a write.
    pub fn changes(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.slots
            .slot_sources
            .iter()
            .zip(&self.dirty)
            .enumerate()
            .filter(|(_, (_, dirty))| **dirty)
            .map(|(slot, (&source, _))| (slot, source))
    }

    /// Publish this allocation after successfully preparing the changed records.
    #[must_use = "Install the validated allocation after preparing records."]
    pub fn finish(self) -> DenseSlots<K> {
        self.slots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_slots_preserve_every_in_range_survivor() -> Result<()> {
        let mut ids: Arc<[u32]> = (0..32).collect();
        let mut slots = DenseSlots::new(Arc::clone(&ids))?;
        let mut records: Vec<_> = ids.iter().map(|&id| (id, 0)).collect();
        for epoch in 1..96 {
            let size = if epoch % 11 == 0 {
                0
            } else {
                12 + epoch * 13 % 37
            };
            let next: Arc<[u32]> = (epoch..epoch + size * 2)
                .filter(|id| (id + epoch) % 3 != 0)
                .collect();
            let next_value = |id| (id, u32::from(id % 5 == epoch % 5));
            let plan = slots.plan(Arc::clone(&next), |old, new| {
                slots
                    .slot(old)
                    .is_some_and(|slot| records[slot] == next_value(next[new]))
            })?;
            let n = next.len();
            records.resize(n, (0, 0));
            for (slot, source) in plan.changes() {
                records[slot] = next_value(next[source]);
            }
            let updated = plan.finish();
            for (source, id) in next.iter().enumerate() {
                let slot = updated.slot(source).context("missing new slot")?;
                assert_eq!(updated.id(slot), Some(id));
                assert_eq!(records[slot], next_value(*id));
                if let Ok(old) = ids.binary_search(id)
                    && let Some(previous) = slots.slot(old)
                    && previous < n
                {
                    assert_eq!(slot, previous);
                }
            }
            assert_eq!(
                updated
                    .plan(Arc::clone(&next), |_, _| true)?
                    .changes()
                    .count(),
                0
            );
            ids = next;
            slots = updated;
        }
        Ok(())
    }

    #[test]
    fn invalid_source_does_not_change_residency() -> Result<()> {
        let ids = Arc::from([1, 3, 5]);
        let slots = DenseSlots::new(ids)?;
        assert!(DenseSlots::new(Arc::from([3, 1])).is_err());
        assert!(slots.plan(Arc::from([1, 1]), |_, _| true).is_err());
        assert!(slots.plan(Arc::from([5, 3]), |_, _| true).is_err());
        assert_eq!(slots.id(1), Some(&3));
        assert_eq!(slots.slot(3), None);
        let plan = slots.plan(Arc::from([1, 5]), |_, _| true)?;
        assert_eq!(plan.changes().collect::<Vec<_>>(), vec![(1, 1)]);
        assert_eq!(slots.id(1), Some(&3));
        assert_eq!(plan.finish().id(1), Some(&5));
        Ok(())
    }
}
