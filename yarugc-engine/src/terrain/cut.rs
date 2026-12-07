// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared terrain cut topology and dependency-driven incremental updates.

/// Incremental packed patch normal welding.
pub mod boundary;

use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use planetmap::{
    Chunk,
    cache::RenderableChunk,
    cubemap::Edge,
    grid::{GridKey, PatchGrid, coarse_neighbors},
};
use std::collections::{HashMap, HashSet};

/// Read two raw vertices and interpolate the second with the given weight.
/// The same addressing applies independently to each surface layer.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Stitch {
    /// First source point address.
    pub a: u32,
    /// Second source point address.
    pub b: u32,
    /// Interpolation weight of the second point.
    pub weight: f32,
    /// Explicit ABI alignment word.
    pub padding: u32,
}

/// Up to four incident terrain samples at the same exact cube lattice key.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NormalGroup {
    /// Source addresses, with `u32::MAX` marking unused entries.
    pub sources: [u32; 4],
}

// The compact perimeter has exactly the order of PatchGrid::boundary:
// top row, alternating left/right sides, bottom row. Match regional.wgsl.
#[derive(Clone, Copy, Debug)]
pub(super) struct Perimeter {
    side: usize,
}

impl Perimeter {
    pub(super) const fn new(grid: PatchGrid) -> Self {
        Self {
            side: grid.cells() as usize + 1,
        }
    }

    pub(super) const fn len(self) -> usize {
        4 * (self.side - 1)
    }

    pub(super) const fn index(self, vertex: usize) -> Option<usize> {
        let row = vertex / self.side;
        let col = vertex % self.side;
        if row >= self.side {
            return None;
        }
        if row == 0 {
            Some(col)
        } else if row == self.side - 1 {
            Some(3 * self.side - 4 + col)
        } else if col == 0 || col == self.side - 1 {
            Some(self.side + 2 * (row - 1) + col / (self.side - 1))
        } else {
            None
        }
    }

    // Only called with an index in 0..len().
    const fn vertex(self, boundary: usize) -> usize {
        let bottom = 3 * self.side - 4;
        if boundary < self.side {
            boundary
        } else if boundary >= bottom {
            (self.side - 1) * self.side + boundary - bottom
        } else {
            let edge = boundary - self.side;
            (edge / 2 + 1) * self.side + edge % 2 * (self.side - 1)
        }
    }
}

/// GPU-ready seam and boundary normal topology for one visible slot.
///
/// Only perimeter vertices have records. Interior seams are identity
/// mappings and interior normals need no welding. Iterators expose the
/// original row-major vertex addresses, not compact storage indices.
#[derive(Clone, Debug)]
pub struct Topology {
    grid: PatchGrid,
    stitches: Vec<Stitch>,
    normals: Vec<NormalGroup>,
}

impl Topology {
    /// Construct authored perimeter topology in row-major boundary order.
    ///
    /// # Errors
    /// Rejects inconsistent perimeter lengths. Cut planning validates all
    /// addresses, weights and referenced visible slots before GPU use.
    pub fn new(grid: PatchGrid, stitches: Vec<Stitch>, normals: Vec<NormalGroup>) -> Result<Self> {
        let count = Perimeter::new(grid).len();
        ensure!(
            stitches.len() == count && normals.len() == count,
            "invalid terrain perimeter topology"
        );
        Ok(Self {
            grid,
            stitches,
            normals,
        })
    }

    /// The closed patch grid addressed by these boundary records.
    #[must_use = "Use the same grid when consuming boundary records"]
    pub const fn grid(&self) -> PatchGrid {
        self.grid
    }

    /// Boundary interpolation records with their full local vertex indices.
    #[must_use = "Iterate the compact seam records with their full vertex indices"]
    pub fn boundary_stitches(&self) -> impl ExactSizeIterator<Item = (usize, &Stitch)> {
        let perimeter = Perimeter::new(self.grid);
        self.stitches
            .iter()
            .enumerate()
            .map(move |(i, seam)| (perimeter.vertex(i), seam))
    }

    /// Boundary coincident groups with their full local vertex indices.
    #[must_use = "Iterate the compact normal groups with their full vertex indices"]
    pub fn boundary_normals(&self) -> impl ExactSizeIterator<Item = (usize, &NormalGroup)> {
        let perimeter = Perimeter::new(self.grid);
        self.normals
            .iter()
            .enumerate()
            .map(move |(i, group)| (perimeter.vertex(i), group))
    }

    pub(super) const fn stitch_records(&self) -> &[Stitch] {
        self.stitches.as_slice()
    }

    pub(super) const fn normal_records(&self) -> &[NormalGroup] {
        self.normals.as_slice()
    }
}

fn address(grid: PatchGrid, slot: u32, index: usize) -> Result<u32> {
    let count = u32::try_from(grid.points())?;
    ensure!(index < grid.points(), "terrain vertex outside patch grid");
    slot.checked_mul(count)
        .and_then(|base| base.checked_add(u32::try_from(index).ok()?))
        .filter(|&value| value != u32::MAX)
        .context("terrain point address overflow or reserved sentinel")
}

fn validate_cut(cut: &[RenderableChunk]) -> Result<HashMap<Chunk, usize>> {
    let mut order = HashMap::with_capacity(cut.len());
    let mut slots = HashSet::with_capacity(cut.len());
    for (index, item) in cut.iter().enumerate() {
        ensure!(
            order.insert(item.chunk, index).is_none(),
            "duplicate visible terrain chunk"
        );
        ensure!(slots.insert(item.slot), "duplicate visible terrain slot");
    }
    for item in cut {
        ensure!(
            !item
                .chunk
                .path()
                .skip(1)
                .any(|ancestor| order.contains_key(&ancestor)),
            "overlapping terrain cut ancestor"
        );
    }
    Ok(order)
}

/// Construct GPU-ready topology from the ordered visible cut.
///
/// All interpolation uses Planetmap's exact integer seam mapping. Normal
/// source order follows the cut order, then row-major boundary order.
/// # Errors
/// Rejects duplicate slots/chunks, overflowing point addresses, invalid
/// coarse dependencies and more than four coincident boundary samples.
pub fn build(grid: PatchGrid, cut: &[RenderableChunk]) -> Result<Vec<Topology>> {
    let visible = validate_cut(cut)?;
    let perimeter = Perimeter::new(grid);
    let mut incidence = HashMap::<GridKey, NormalGroup>::new();
    for item in cut {
        address(grid, item.slot, grid.points() - 1)?;
        for (index, key) in grid.boundary(item.chunk) {
            let group = incidence.entry(key).or_insert(NormalGroup {
                sources: [u32::MAX; 4],
            });
            let point = group
                .sources
                .iter_mut()
                .find(|source| **source == u32::MAX)
                .context("more than four incident terrain vertices")?;
            *point = address(grid, item.slot, index)?;
        }
    }
    let mut output = Vec::with_capacity(cut.len());
    for item in cut {
        let mut stitches = (0..perimeter.len())
            .map(|boundary| {
                let a = address(grid, item.slot, perimeter.vertex(boundary))?;
                Ok(Stitch {
                    a,
                    b: a,
                    weight: 0.0,
                    padding: 0,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let coarse = coarse_neighbors(item.chunk, |chunk| visible.contains_key(&chunk));
        for edge in Edge::iter() {
            if let Some(neighbor) = coarse[edge as usize] {
                let slot = cut[visible[&neighbor]].slot;
                for sample in grid
                    .seam(item.chunk, edge, neighbor)
                    .context("invalid coarse edge in visible cut")?
                {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "GPU interpolation uses rounded f32 of a bounded exact dyadic weight"
                    )]
                    let weight = sample.weight as f32;
                    let boundary = perimeter
                        .index(sample.vertex)
                        .context("seam vertex outside perimeter")?;
                    stitches[boundary] = Stitch {
                        a: address(grid, slot, sample.first)?,
                        b: address(grid, slot, sample.last)?,
                        weight,
                        padding: 0,
                    };
                }
            }
        }
        let normals = grid
            .boundary(item.chunk)
            .map(|(_, key)| incidence[&key])
            .collect();
        output.push(Topology::new(grid, stitches, normals)?);
    }
    Ok(output)
}

/// Borrowed slot topology. Geometry payloads remain with their owner.
#[derive(Clone, Copy, Debug)]
pub struct Tile<'a> {
    /// Physical slot in the point buffer.
    pub slot: u32,
    /// Current seam and normal topology.
    pub topology: &'a Topology,
}

/// Indices into the supplied ordered tile slice requiring GPU work.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DirtyCut {
    /// Recompute stitched positions and original normals.
    pub stitch: Vec<usize>,
    /// Recompute final welded normals.
    pub weld: Vec<usize>,
}

/// Tracks previously published seam and normal dependencies.
///
/// The stitch pass reads only raw vertices. The weld pass reads only
/// pre-weld normals; its invalidation is exactly one dependency hop.
#[derive(Debug)]
pub struct CutCache {
    grid: PatchGrid,
    previous: HashMap<u32, Topology>,
}

impl CutCache {
    /// Create an empty cache for one fixed patch grid.
    #[must_use = "Retain the cache across cut updates"]
    pub fn new(grid: PatchGrid) -> Self {
        Self {
            grid,
            previous: HashMap::new(),
        }
    }

    /// Preview the exact invalidation closure, without changing the cache.
    ///
    /// The geometry set contains slots whose raw geometry or anchors have
    /// changed, including recycled physical slots.
    /// # Errors
    /// Rejects inconsistent dimensions, duplicate slots, invalid weights
    /// and references outside the visible cut.
    pub fn plan(&self, tiles: &[Tile<'_>], geometry: &HashSet<u32>) -> Result<DirtyCut> {
        let slots: HashSet<_> = tiles.iter().map(|tile| tile.slot).collect();
        ensure!(slots.len() == tiles.len(), "duplicate terrain cut slot");
        let points = u32::try_from(self.grid.points())?;
        let perimeter = Perimeter::new(self.grid);
        let mut dirty = DirtyCut::default();
        let mut changed_normals = HashSet::new();
        for (index, tile) in tiles.iter().enumerate() {
            address(self.grid, tile.slot, self.grid.points() - 1)?;
            let topology = tile.topology;
            ensure!(
                topology.grid == self.grid
                    && topology.stitches.len() == perimeter.len()
                    && topology.normals.len() == perimeter.len(),
                "invalid terrain topology size"
            );
            let mut source_changed = false;
            for seam in &topology.stitches {
                ensure!(
                    (0.0..=1.0).contains(&seam.weight),
                    "invalid seam interpolation weight"
                );
                for point in [seam.a, seam.b] {
                    ensure!(
                        point != u32::MAX && slots.contains(&(point / points)),
                        "seam references invisible slot"
                    );
                    source_changed |= geometry.contains(&(point / points));
                }
            }
            if geometry.contains(&tile.slot)
                || source_changed
                || self
                    .previous
                    .get(&tile.slot)
                    .is_none_or(|old| old.stitches != topology.stitches)
            {
                changed_normals.insert(tile.slot);
                dirty.stitch.push(index);
            }
        }
        for (index, tile) in tiles.iter().enumerate() {
            let mut source_changed = false;
            for point in tile
                .topology
                .normals
                .iter()
                .flat_map(|group| group.sources)
                .filter(|&point| point != u32::MAX)
            {
                ensure!(
                    slots.contains(&(point / points))
                        && perimeter.index((point % points) as usize).is_some(),
                    "normal group references invisible slot or interior vertex"
                );
                source_changed |= changed_normals.contains(&(point / points));
            }
            if changed_normals.contains(&tile.slot)
                || source_changed
                || self
                    .previous
                    .get(&tile.slot)
                    .is_none_or(|old| old.normals != tile.topology.normals)
            {
                dirty.weld.push(index);
            }
        }
        Ok(dirty)
    }

    /// Validate dependencies and commit the new topology.
    ///
    /// # Errors
    /// Invalid cuts leave the previously published cache unchanged.
    pub fn update(&mut self, tiles: &[Tile<'_>], geometry: &HashSet<u32>) -> Result<DirtyCut> {
        let dirty = self.plan(tiles, geometry)?;
        self.commit(tiles);
        Ok(dirty)
    }

    // Only called after a successful complete-cut plan.
    pub(super) fn commit(&mut self, tiles: &[Tile<'_>]) {
        let slots: HashSet<_> = tiles.iter().map(|tile| tile.slot).collect();
        self.previous.retain(|slot, _| slots.contains(slot));
        for tile in tiles {
            let previous = self
                .previous
                .entry(tile.slot)
                .or_insert_with(|| tile.topology.clone());
            if previous.stitches != tile.topology.stitches {
                previous.stitches.clone_from_slice(&tile.topology.stitches);
            }
            if previous.normals != tile.topology.normals {
                previous.normals.clone_from_slice(&tile.topology.normals);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetmap::{cache::Neighborhood, cubemap::Face};

    fn tile(slot: u32, coarse: Option<u32>, normal: Option<u32>) -> Topology {
        let grid = PatchGrid::new(1).expect("unit grid");
        let start = slot * 4;
        let mut stitches = (0..4)
            .map(|i| Stitch {
                a: start + i,
                b: start + i,
                weight: 0.0,
                padding: 0,
            })
            .collect::<Vec<_>>();
        if let Some(coarse) = coarse {
            stitches[0] = Stitch {
                a: coarse * 4,
                b: coarse * 4 + 1,
                weight: 0.5,
                padding: 0,
            };
        }
        let mut normals = vec![
            NormalGroup {
                sources: [u32::MAX; 4]
            };
            grid.points()
        ];
        if let Some(normal) = normal {
            normals[0].sources = [start, normal * 4, u32::MAX, u32::MAX];
        }
        Topology {
            grid,
            stitches,
            normals,
        }
    }

    fn refs(topology: &[Topology]) -> Vec<Tile<'_>> {
        topology
            .iter()
            .enumerate()
            .map(|(slot, topology)| Tile {
                slot: u32::try_from(slot).expect("test slot"),
                topology,
            })
            .collect()
    }

    #[test]
    fn exact_dependency_closure_and_recycled_slots() -> Result<()> {
        let mut cache = CutCache::new(PatchGrid::new(1).context("grid")?);
        let mut topology = vec![
            tile(0, None, None),
            tile(1, Some(0), None),
            tile(2, None, Some(1)),
            tile(3, None, None),
        ];
        let empty = HashSet::new();
        let first = cache.update(&refs(&topology), &empty)?;
        assert_eq!(
            first,
            DirtyCut {
                stitch: vec![0, 1, 2, 3],
                weld: vec![0, 1, 2, 3]
            },
            "initial complete cut"
        );
        assert_eq!(
            cache.update(&refs(&topology), &empty)?,
            DirtyCut::default(),
            "no changes"
        );
        assert_eq!(
            cache.update(&refs(&topology), &HashSet::from([0]))?,
            DirtyCut {
                stitch: vec![0, 1],
                weld: vec![0, 1, 2]
            },
            "exact two-pass closure"
        );
        topology[2] = tile(2, None, None);
        assert_eq!(
            cache.update(&refs(&topology), &empty)?,
            DirtyCut {
                stitch: vec![],
                weld: vec![2]
            },
            "departed neighbor restores normal"
        );
        topology.pop();
        assert_eq!(
            cache.update(&refs(&topology), &empty)?,
            DirtyCut::default(),
            "retire unused topology"
        );
        topology.push(tile(3, None, None));
        assert_eq!(
            cache.update(&refs(&topology), &empty)?,
            DirtyCut {
                stitch: vec![3],
                weld: vec![3]
            },
            "recycled slot invalidated"
        );
        Ok(())
    }

    #[test]
    fn invalid_cut_is_transactional() -> Result<()> {
        let mut cache = CutCache::new(PatchGrid::new(1).context("grid")?);
        let mut topology = vec![tile(0, None, None), tile(1, None, None)];
        let empty = HashSet::new();
        cache.update(&refs(&topology), &empty)?;
        topology[0].stitches[0].a = 100;
        assert!(
            cache.update(&refs(&topology), &empty).is_err(),
            "invisible source rejected"
        );
        topology[0] = tile(0, None, None);
        assert_eq!(
            cache.update(&refs(&topology), &empty)?,
            DirtyCut::default(),
            "invalid update did not mutate cache"
        );
        topology[0].stitches[0].weight = f32::NAN;
        assert!(
            cache.update(&refs(&topology), &empty).is_err(),
            "nonfinite weight rejected"
        );
        Ok(())
    }

    #[test]
    fn rejects_overlapping_ancestor_and_duplicate_physical_slot() -> Result<()> {
        let grid = PatchGrid::new(1).context("grid")?;
        let root = Chunk::root(Face::Px);
        let child = root.children().context("children")?[0];
        let item = |chunk, slot| RenderableChunk {
            chunk,
            slot,
            neighborhood: Neighborhood::default(),
        };
        assert!(
            build(grid, &[item(root, 0), item(child, 1)]).is_err(),
            "ancestor overlap rejected"
        );
        assert!(
            build(grid, &[item(root, 0), item(Chunk::root(Face::Nx), 0)]).is_err(),
            "duplicate physical slot rejected"
        );
        Ok(())
    }

    #[test]
    fn compact_perimeter_matches_planetmap_boundary_for_all_supported_grid_sizes() -> Result<()> {
        let chunk = Chunk::root(Face::Px);
        for cells in [1, 2, 3, 8, 16, 64, 128, 256, u16::MAX - 1] {
            let grid = PatchGrid::new(cells).context("grid")?;
            let perimeter = Perimeter::new(grid);
            assert_eq!(perimeter.len(), usize::from(cells) * 4);
            for (boundary, (vertex, _)) in grid.boundary(chunk).enumerate() {
                assert_eq!(perimeter.index(vertex), Some(boundary));
                assert_eq!(perimeter.vertex(boundary), vertex);
            }
            assert_eq!(perimeter.index(grid.points()), None);
            if cells > 1 {
                assert_eq!(perimeter.index(usize::from(cells) + 2), None);
            }
        }
        Ok(())
    }

    #[test]
    fn interior_normal_reference_cannot_enter_compact_weld() -> Result<()> {
        let grid = PatchGrid::new(2).context("grid")?;
        let chunk = Chunk::root(Face::Px);
        let cut = [RenderableChunk {
            chunk,
            slot: 0,
            neighborhood: Neighborhood::default(),
        }];
        let mut topology = build(grid, &cut)?;
        let mut cache = CutCache::new(grid);
        cache.update(&refs(&topology), &HashSet::new())?;
        topology[0].normals[0].sources[0] = 4;
        assert!(cache.update(&refs(&topology), &HashSet::new()).is_err());
        let original = build(grid, &cut)?;
        assert_eq!(
            cache.update(&refs(&original), &HashSet::new())?,
            DirtyCut::default()
        );
        Ok(())
    }

    #[test]
    fn mixed_depth_cross_face_cut_uses_exact_seams_and_incidence() -> Result<()> {
        let grid = PatchGrid::new(8).context("grid")?;
        let mut chunks = Face::iter().map(Chunk::root).collect::<Vec<_>>();
        chunks.retain(|chunk| chunk.coords().face() != Face::Px);
        chunks.extend(Chunk::root(Face::Px).children().context("children")?);
        let cut = chunks
            .iter()
            .enumerate()
            .map(|(i, &chunk)| RenderableChunk {
                chunk,
                neighborhood: Neighborhood::default(),
                slot: u32::try_from(i).expect("test slot"),
            })
            .collect::<Vec<_>>();
        let topology = build(grid, &cut)?;
        let mut cache = CutCache::new(grid);
        assert_eq!(
            cache
                .update(&refs(&topology), &HashSet::new())?
                .stitch
                .len(),
            cut.len(),
            "initial cut fully computed"
        );
        let count = u32::try_from(grid.points())?;
        for (item, topology) in cut.iter().zip(&topology) {
            for (index, key) in grid.boundary(item.chunk) {
                let group = topology.normals[Perimeter::new(grid)
                    .index(index)
                    .context("boundary index")?]
                .sources;
                assert!(
                    group.contains(&address(grid, item.slot, index)?),
                    "boundary includes self"
                );
                for source in group.into_iter().filter(|&point| point != u32::MAX) {
                    let source_chunk = cut[usize::try_from(source / count)?].chunk;
                    let local = usize::try_from(source % count)?;
                    let match_key = grid
                        .boundary(source_chunk)
                        .find(|&(i, _)| i == local)
                        .context("source boundary")?
                        .1;
                    assert_eq!(key, match_key, "normal groups use exact identities");
                }
            }
        }
        assert!(
            topology
                .iter()
                .flat_map(|tile| &tile.stitches)
                .any(|seam| seam.weight.to_bits() == 0.5_f32.to_bits()),
            "fine edges contain interpolated samples"
        );
        Ok(())
    }
}
