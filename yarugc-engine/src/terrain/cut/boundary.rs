// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Incremental ordered boundary incidence for CPU-generated packed geometry.

use anyhow::{Context, Result, ensure};
use planetmap::{
    Chunk,
    cache::RenderableChunk,
    grid::{GridKey, PatchGrid},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Immutable packed vertex payload with application-defined metadata.
#[derive(Debug)]
pub struct PackedPatch<M> {
    /// Source and rendering metadata, not changed by normal welding.
    pub metadata: M,
    /// Packed vertex records; snapshots retain this allocation until dropped.
    pub bytes: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug)]
struct Contribution {
    chunk: Chunk,
    vertex: usize,
    normal: [f32; 3],
}

/// Match the separately rounded scalar f32 normal sum used by the full
/// terrain preparation path. Cancellation/degenerate sums retain the
/// original normal rather than creating a spurious normal.
#[must_use = "Use the reconciled normal at the shared boundary"]
#[expect(
    clippy::suboptimal_flops,
    reason = "preserve the established separately rounded f32 normalization"
)]
pub fn welded_normal(original: [f32; 3], sum: [f32; 3], count: usize) -> [f32; 3] {
    if count > 1 {
        let squared = |[x, y, z]: [f32; 3]| x * x + y * y + z * z;
        let reciprocal = squared(sum).sqrt().recip();
        if reciprocal.is_finite() && reciprocal > 0.0 {
            let average = sum.map(|component| component * reciprocal);
            if squared(average) > 0.5 {
                return average;
            }
        }
    }
    original
}

/// Cache packed patches and their original, unwelded boundary normals.
///
/// Each update preserves unchanged payload allocations. Normal writes use
/// copy-on-write, so a held render snapshot cannot be mutated by a new cut.
/// The first surface layer contains the normal records; additional layers
/// may follow in the same packed buffer.
#[derive(Debug)]
pub struct BoundaryCache<M> {
    grid: PatchGrid,
    stride: usize,
    normal_offset: usize,
    patches: HashMap<Chunk, PackedPatch<M>>,
    boundaries: HashMap<GridKey, Vec<Contribution>>,
    order: HashMap<Chunk, usize>,
}

impl<M> BoundaryCache<M> {
    /// Construct a cache for the given fixed vertex layout.
    ///
    /// # Errors
    /// Rejects a stride or normal offset that cannot contain three f32s.
    pub fn new(grid: PatchGrid, stride: usize, normal_offset: usize) -> Result<Self> {
        ensure!(
            normal_offset
                .checked_add(12)
                .is_some_and(|end| end <= stride),
            "normal outside packed vertex stride"
        );
        ensure!(
            grid.points().checked_mul(stride).is_some(),
            "packed patch extent overflow"
        );
        Ok(Self {
            grid,
            stride,
            normal_offset,
            patches: HashMap::new(),
            boundaries: HashMap::new(),
            order: HashMap::new(),
        })
    }

    /// Access an immutable currently visible patch.
    #[must_use = "Use the current packed payload rather than a stale chunk"]
    pub fn get(&self, chunk: &Chunk) -> Option<&PackedPatch<M>> {
        self.patches.get(chunk)
    }

    /// Count currently visible payloads.
    #[must_use = "Report retained packed patch count"]
    pub fn patch_count(&self) -> usize {
        self.patches.len()
    }

    fn remove(&mut self, chunk: Chunk, touched: &mut HashSet<GridKey>) {
        if self.patches.remove(&chunk).is_some() {
            for (_, key) in self.grid.boundary(chunk) {
                if let Some(group) = self.boundaries.get_mut(&key) {
                    group.retain(|entry| entry.chunk != chunk);
                    touched.insert(key);
                }
            }
        }
    }

    /// Reconcile the ordered visible cut and install replacement payloads.
    ///
    /// Original normals are read from incoming packed bytes exactly once.
    /// Only changed incidence groups are welded, except when surviving
    /// chunks reorder and therefore change floating-point addition order.
    /// # Errors
    /// Rejects duplicate, missing, or malformed replacement patches before
    /// changing the currently published cache.
    pub fn update(
        &mut self,
        cut: &[RenderableChunk],
        replacements: Vec<(Chunk, PackedPatch<M>)>,
    ) -> Result<usize> {
        let next: HashMap<_, _> = cut
            .iter()
            .enumerate()
            .map(|(index, item)| (item.chunk, index))
            .collect();
        ensure!(next.len() == cut.len(), "duplicate chunk in boundary cut");
        let mut incoming = HashSet::with_capacity(replacements.len());
        let mut prepared = Vec::with_capacity(replacements.len());
        for (chunk, patch) in replacements {
            ensure!(
                next.contains_key(&chunk) && incoming.insert(chunk),
                "invalid replacement chunk"
            );
            ensure!(
                patch.bytes.len() >= self.grid.points() * self.stride
                    && patch.bytes.len().is_multiple_of(self.stride),
                "invalid packed boundary payload extent"
            );
            let mut original = Vec::new();
            for (vertex, key) in self.grid.boundary(chunk) {
                let start = vertex * self.stride + self.normal_offset;
                let normal =
                    bytemuck::pod_read_unaligned::<[f32; 3]>(&patch.bytes[start..start + 12]);
                ensure!(
                    normal.iter().all(|value| value.is_finite()),
                    "nonfinite boundary normal"
                );
                original.push((
                    key,
                    Contribution {
                        chunk,
                        vertex,
                        normal,
                    },
                ));
            }
            prepared.push((chunk, patch, original));
        }
        ensure!(
            next.keys()
                .all(|chunk| incoming.contains(chunk) || self.patches.contains_key(chunk)),
            "missing visible boundary payload"
        );
        let mut previous = None;
        let mut reordered = false;
        for item in cut {
            if let Some(&index) = self.order.get(&item.chunk) {
                reordered |= previous.is_some_and(|old| old >= index);
                previous = Some(index);
            }
        }
        let removed = self
            .patches
            .keys()
            .copied()
            .filter(|chunk| !next.contains_key(chunk))
            .collect::<Vec<_>>();
        let mut touched = HashSet::new();
        for chunk in removed {
            self.remove(chunk, &mut touched);
        }
        for (chunk, patch, original) in prepared {
            self.remove(chunk, &mut touched);
            for (key, contribution) in original {
                self.boundaries.entry(key).or_default().push(contribution);
                touched.insert(key);
            }
            self.patches.insert(chunk, patch);
        }
        self.order = next;
        if reordered {
            touched.extend(self.boundaries.keys().copied());
        }
        for key in &touched {
            let Some(group) = self.boundaries.get_mut(key) else {
                continue;
            };
            if group.is_empty() {
                self.boundaries.remove(key);
                continue;
            }
            group.sort_unstable_by_key(|entry| (self.order[&entry.chunk], entry.vertex));
            let sum = group.iter().fold([0.0; 3], |sum, entry| {
                std::array::from_fn(|axis| sum[axis] + entry.normal[axis])
            });
            let count = group.len();
            for entry in group {
                let normal = welded_normal(entry.normal, sum, count);
                let patch = self
                    .patches
                    .get_mut(&entry.chunk)
                    .context("missing boundary contribution payload")?;
                let start = entry.vertex * self.stride + self.normal_offset;
                let bytes = bytemuck::bytes_of(&normal);
                if patch.bytes[start..start + 12] != *bytes {
                    Arc::make_mut(&mut patch.bytes)[start..start + 12].copy_from_slice(bytes);
                }
            }
        }
        Ok(touched.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetmap::{cache::Neighborhood, cubemap::Face};

    fn patch(normal: [f32; 3]) -> PackedPatch<()> {
        PackedPatch {
            metadata: (),
            bytes: bytemuck::cast_slice(&[normal; 4]).to_vec().into(),
        }
    }

    fn tile(chunk: Chunk, slot: u32) -> RenderableChunk {
        RenderableChunk {
            chunk,
            slot,
            neighborhood: Neighborhood::default(),
        }
    }

    #[test]
    fn weld_and_eviction_preserve_old_snapshot_and_restore_original() -> Result<()> {
        let grid = PatchGrid::new(1).context("grid")?;
        let mut cache = BoundaryCache::new(grid, 12, 0)?;
        let a = Chunk::root(Face::Px);
        let b = Chunk::root(Face::Pz);
        let cut = [tile(a, 0), tile(b, 1)];
        cache.update(
            &cut,
            vec![(a, patch([1.0, 0.0, 0.0])), (b, patch([0.0, 1.0, 0.0]))],
        )?;
        let snapshot = Arc::clone(&cache.get(&a).context("first patch")?.bytes);
        let original = patch([1.0, 0.0, 0.0]).bytes;
        assert_ne!(snapshot, original, "shared edge normals welded");
        assert_eq!(
            cache.update(&cut, vec![])?,
            0,
            "unchanged cut touches no groups"
        );
        assert!(
            Arc::ptr_eq(&snapshot, &cache.get(&a).context("first patch")?.bytes),
            "unchanged payload retains identity"
        );
        cache.update(&cut[..1], vec![])?;
        assert_eq!(
            cache.get(&a).context("retained patch")?.bytes,
            original,
            "departed neighbor restores original normal"
        );
        assert_ne!(snapshot, original, "old snapshot is immutable");
        assert!(cache.get(&b).is_none(), "retired payload removed");
        Ok(())
    }

    #[test]
    fn invalid_replacements_leave_published_payloads_unchanged() -> Result<()> {
        let mut cache = BoundaryCache::new(PatchGrid::new(1).context("grid")?, 12, 0)?;
        let a = Chunk::root(Face::Px);
        let b = Chunk::root(Face::Pz);
        let cut = [tile(a, 0)];
        cache.update(&cut, vec![(a, patch([1.0, 0.0, 0.0]))])?;
        let old = Arc::clone(&cache.get(&a).context("first patch")?.bytes);
        assert!(
            cache.update(&[tile(a, 0), tile(b, 1)], vec![]).is_err(),
            "missing new patch rejected"
        );
        assert!(
            cache
                .update(&cut, vec![(a, patch([f32::NAN, 0.0, 0.0]))])
                .is_err(),
            "invalid original normals rejected"
        );
        assert!(
            Arc::ptr_eq(&old, &cache.get(&a).context("first patch")?.bytes),
            "failed validation retains exact payload"
        );
        Ok(())
    }
}
