// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-authoritative regional surface and its incremental seam dependencies.

use super::{
    TerrainGpu, TerrainPointRequest, TerrainRequest, TerrainSample,
    arena::{PatchAnchor, PatchArena, PatchLayout},
    cut::{CutCache, DirtyCut, Perimeter, Tile, Topology},
    slots::{SlotPayload, SlotPlan, UploadMode, UploadStats},
    storage_chunks,
};
use crate::{
    geometry::SurfaceVertex,
    gpu_work::{GpuContext, Submission, SubmissionStamp, SubmissionState},
    kernel::Kernel,
};
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use i_love_proland::terrain::Region;
use planetmap::{Chunk, grid::PatchGrid};
use std::{collections::HashSet, sync::Arc};

/// Regional field refinement and seam shader. Specialize SIDE for the grid.
pub const WGSL: &str = concat!(
    include_str!("../geometry/position.wgsl"),
    include_str!("patch_anchor.wgsl"),
    include_str!("sample.wgsl"),
    include_str!("regional.wgsl")
);

/// Radial direction and chart blend weight for one coarse surface vertex.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct RegionalPoint {
    /// Unit radial direction (xyz), regional blend weight (w).
    pub radial_weight: [f32; 4],
}

/// Immutable paired surface source, with one identity for geometry and samples.
///
/// The vertex allocation is created here, so changing sample coordinates or
/// weights requires a new source identity even when coarse bytes are equal.
#[derive(Debug)]
pub struct RegionalInput {
    bytes: Arc<[u8]>,
    addresses: Vec<[u32; 2]>,
    points: Vec<RegionalPoint>,
    covered: bool,
}

impl RegionalInput {
    /// Create a paired land/water source in the packed surface vertex ABI.
    /// # Errors
    /// Rejects inconsistent or empty extents, nonfinite radial coordinates
    /// and weights outside the unit interval.
    pub fn new(
        bytes: Vec<u8>,
        addresses: Vec<[u32; 2]>,
        points: Vec<RegionalPoint>,
    ) -> Result<Self> {
        ensure!(
            !points.is_empty()
                && points.len() == addresses.len()
                && points.len().checked_mul(2 * size_of::<SurfaceVertex>()) == Some(bytes.len()),
            "invalid paired terrain source extent"
        );
        ensure!(
            points
                .iter()
                .all(|p| p.radial_weight.iter().all(|v| v.is_finite())
                    && (0.0..=1.0).contains(&p.radial_weight[3])),
            "invalid regional point"
        );
        let covered = points.iter().any(|p| p.radial_weight[3] > 0.0);
        Ok(Self {
            bytes: bytes.into(),
            addresses,
            points,
            covered,
        })
    }

    /// Immutable coarse geometry shared by the slot owner and renderer.
    #[must_use = "Retain source identity when the samples are unchanged"]
    pub const fn bytes(&self) -> &Arc<[u8]> {
        &self.bytes
    }

    /// Canonical lattice coordinates in source vertex order.
    #[must_use = "Use source addresses to compare canonical field samples"]
    pub fn addresses(&self) -> &[[u32; 2]] {
        &self.addresses
    }

    /// Radial directions and blend factors in source vertex order.
    #[must_use = "Use the same blend factors for source diagnostics"]
    pub fn points(&self) -> &[RegionalPoint] {
        &self.points
    }

    /// Whether this patch intersects the regional field.
    #[must_use = "Skip field evaluation for entirely stock patches"]
    pub const fn covered(&self) -> bool {
        self.covered
    }
}

/// A visible regional tile borrowing its immutable source and topology.
#[derive(Clone, Copy, Debug)]
pub struct RegionalTile<'a> {
    /// Physical patch slot.
    pub slot: u32,
    /// Stable chunk identity.
    pub chunk: Chunk,
    /// Split position and material phase.
    pub anchor: PatchAnchor,
    /// Coarse geometry and sampling input.
    pub source: &'a RegionalInput,
    /// Exact cut dependencies.
    pub topology: &'a Topology,
}

/// Fixed mesh/evaluator capacity and application-selected water convention.
#[derive(Clone, Copy, Debug)]
pub struct RegionalConfig {
    /// Exact cube-sphere grid.
    pub grid: PatchGrid,
    /// Number of visual slots.
    pub capacity: u32,
    /// Disjoint canonical recipe scratch slots.
    pub scratch_slots: u32,
    /// Coarse sea level in metres.
    pub sea_level: f32,
    /// Positive dry-sample offset below the bed.
    pub dry_depth: f32,
}

/// Canonical lattice pages and their contiguous GPU destination.
#[derive(Clone, Copy, Debug)]
pub struct Regeneration<'a> {
    /// Chart-space page origins in sixteenths of a metre.
    pub origins: &'a [[u32; 2]],
    /// Sample spacing in chart ticks.
    pub spacing_ticks: u32,
    /// Destination buffer with copy destination usage.
    pub staging: &'a wgpu::Buffer,
    /// Destination byte offset.
    pub offset: u64,
}

/// Independent source transfer and derived geometry work counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionalUpdate {
    /// Host source uploads.
    pub uploads: UploadStats,
    /// Stitched slot count.
    pub stitched_slots: usize,
    /// Slots whose published normals were welded.
    pub welded_slots: usize,
    /// Bytes of seam and normal records uploaded, excluding slot IDs.
    pub topology_upload_bytes: u64,
    /// Number of boundary vertices visited by the weld dispatch.
    pub welded_vertices: u64,
}

/// Regional raw geometry, displaced normals, evaluator and published cut cache.
///
/// Move this owner with the producer during a display/physics handoff.
/// The old arena retains independent final geometry and anchor buffers.
#[derive(Debug)]
pub struct RegionalSurface {
    terrain: TerrainGpu,
    raw: wgpu::Buffer,
    normals: wgpu::Buffer,
    refine: Kernel,
    stitch: Kernel,
    weld: Kernel,
    cut: CutCache,
    revision: Option<Arc<()>>,
    recording: Option<SubmissionStamp>,
    layout: PatchLayout,
    config: RegionalConfig,
}

struct PreparedCut<'a> {
    sources: SlotPlan<Chunk, PatchAnchor>,
    topology: Vec<Tile<'a>>,
    dirty: DirtyCut,
}

impl RegionalSurface {
    /// Allocate the paired surface and specialize all kernels to its grid.
    /// # Errors
    /// Rejects invalid dimensions, water parameters or device limits.
    pub fn new(device: &wgpu::Device, region: &Region, config: RegionalConfig) -> Result<Self> {
        let side = config
            .grid
            .cells()
            .checked_add(1)
            .context("regional grid side overflow")?;
        ensure!((2..=257).contains(&side), "invalid regional grid side");
        let layout = PatchLayout::new(
            u32::from(config.grid.cells()),
            2,
            size_of::<SurfaceVertex>(),
        )?;
        let limits = device.limits();
        ensure!(
            config.capacity > 0
                && config
                    .capacity
                    .checked_mul(u32::try_from(config.grid.points())?)
                    .and_then(|count| count.checked_mul(2))
                    .is_some()
                && config.scratch_slots > 0
                && config.capacity.max(config.scratch_slots)
                    <= limits.max_compute_workgroups_per_dimension,
            "invalid regional dispatch capacity"
        );
        ensure!(
            config.sea_level.is_finite() && config.dry_depth.is_finite() && config.dry_depth > 0.0,
            "invalid regional water parameters"
        );
        let slots = config
            .capacity
            .checked_add(config.scratch_slots)
            .context("regional sample slot overflow")?;
        let raw_bytes = u64::from(config.capacity) * u64::try_from(layout.slot_bytes())?;
        let normal_bytes =
            u64::from(config.capacity) * u64::try_from(Perimeter::new(config.grid).len())? * 16;
        ensure!(
            raw_bytes
                <= limits
                    .max_buffer_size
                    .min(limits.max_storage_buffer_binding_size),
            "regional mesh exceeds GPU storage limit"
        );
        let storage = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let terrain = TerrainGpu::new(device, region, side, slots)?;
        let grid = [("SIDE", f64::from(side))];
        let refinement = [
            grid[0],
            ("SEA_LEVEL", f64::from(config.sea_level)),
            ("DRY_DEPTH", f64::from(config.dry_depth)),
        ];
        Ok(Self {
            terrain,
            layout,
            config,
            raw: storage("unstitched refined terrain vertices", raw_bytes),
            normals: storage("regional displaced vertex normals", normal_bytes),
            refine: Kernel::specialized(
                device,
                "regional refinement",
                WGSL,
                "refine_vertices",
                &refinement,
            ),
            stitch: Kernel::specialized(
                device,
                "regional seam positions",
                WGSL,
                "stitch_vertices",
                &grid,
            ),
            weld: Kernel::specialized(
                device,
                "regional welded normals",
                WGSL,
                "weld_normals",
                &grid,
            ),
            cut: CutCache::new(config.grid),
            revision: None,
            recording: None,
        })
    }

    /// Borrow the canonical evaluator for diagnostic or collision consumers.
    #[must_use = "Bind the canonical sample field without a host copy"]
    pub const fn terrain(&self) -> &TerrainGpu {
        &self.terrain
    }

    /// Resident boundary-normal scratch allocation in bytes.
    #[must_use = "Inspect the compact normal scratch size"]
    pub fn normal_scratch_bytes(&self) -> u64 {
        self.normals.size()
    }

    fn prepare<'a>(
        &self,
        arena: &PatchArena<Chunk, PatchAnchor>,
        tiles: &[RegionalTile<'a>],
    ) -> Result<PreparedCut<'a>> {
        ensure!(
            arena.layout() == self.layout && arena.capacity() == self.config.capacity,
            "regional arena layout differs from evaluator"
        );
        ensure!(
            tiles
                .iter()
                .all(|tile| tile.source.points.len() == self.config.grid.points()),
            "regional source does not match patch grid"
        );
        ensure!(
            self.recording
                .as_ref()
                .is_none_or(|stamp| stamp.state() != SubmissionState::Recording),
            "previous regional cut is still recording"
        );
        let recovering = self
            .recording
            .as_ref()
            .is_some_and(|stamp| stamp.state() == SubmissionState::Abandoned);
        ensure!(
            recovering
                || self.revision.as_ref().map_or_else(
                    || arena.sources().is_empty(),
                    |revision| Arc::ptr_eq(revision, arena.sources().revision())
                ),
            "regional evaluator does not own this arena revision"
        );
        let plan = arena.sources().plan_with_baseline(
            tiles.iter().map(|tile| {
                (
                    tile.slot,
                    SlotPayload {
                        identity: tile.chunk,
                        anchor: tile.anchor,
                        bytes: Arc::clone(tile.source.bytes()),
                    },
                )
            }),
            UploadMode::RawSource,
            !recovering && !arena.sources().is_abandoned(),
        )?;
        arena.check_mode(UploadMode::RawSource, &plan)?;
        let topology = tiles
            .iter()
            .map(|tile| Tile {
                slot: tile.slot,
                topology: tile.topology,
            })
            .collect::<Vec<_>>();
        let dirty = self.cut.plan(&topology, plan.geometry())?;
        Ok(PreparedCut {
            sources: plan,
            topology,
            dirty,
        })
    }

    /// Preview the exact derived geometry change closure.
    /// # Errors
    /// Rejects incompatible sources, layouts or invalid seam dependencies.
    pub fn changed_cut(
        &self,
        arena: &PatchArena<Chunk, PatchAnchor>,
        tiles: &[RegionalTile<'_>],
    ) -> Result<HashSet<u32>> {
        Ok(self
            .prepare(arena, tiles)?
            .dirty
            .weld
            .into_iter()
            .map(|index| tiles[index].slot)
            .collect())
    }

    /// Encode regional field evaluation, refinement, stitching and welding.
    ///
    /// The caller submits the encoder after the queue source writes.
    /// # Errors
    /// Rejects incompatible sources, layouts or invalid field/topology input.
    pub fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
        submission: &Submission,
        arena: &mut PatchArena<Chunk, PatchAnchor>,
        tiles: &[RegionalTile<'_>],
    ) -> Result<RegionalUpdate> {
        let prepared = self.prepare(arena, tiles)?;
        self.encode_prepared(gpu, encoder, submission, arena, tiles, prepared)
    }

    /// Fork a published regional cut with the same plan used for all
    /// copies, field refinement and seam updates. The previous arena stays
    /// immutable and the evaluator advances to the new producer revision.
    /// # Errors
    /// Rejects incompatible sources, layouts, ownership or dependencies.
    pub fn fork(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
        submission: &Submission,
        anchor_layout: &wgpu::BindGroupLayout,
        arena: &PatchArena<Chunk, PatchAnchor>,
        tiles: &[RegionalTile<'_>],
    ) -> Result<(PatchArena<Chunk, PatchAnchor>, RegionalUpdate)> {
        let prepared = self.prepare(arena, tiles)?;
        let rewritten = prepared
            .dirty
            .stitch
            .iter()
            .map(|&index| tiles[index].slot)
            .collect::<HashSet<_>>();
        let (mut next, copies) = arena.fork_plan(
            gpu.device,
            encoder,
            anchor_layout,
            &prepared.sources,
            &rewritten,
        )?;
        let mut stats =
            self.encode_prepared(gpu, encoder, submission, &mut next, tiles, prepared)?;
        stats.uploads.copies = copies;
        next.record_sources(submission);
        self.recording = Some(submission.stamp());
        Ok((next, stats))
    }

    fn encode_prepared(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
        submission: &Submission,
        arena: &mut PatchArena<Chunk, PatchAnchor>,
        tiles: &[RegionalTile<'_>],
        prepared: PreparedCut<'_>,
    ) -> Result<RegionalUpdate> {
        let PreparedCut {
            sources: plan,
            topology,
            dirty,
        } = prepared;
        let mut changed = tiles
            .iter()
            .zip(plan.uploads())
            .filter_map(|(tile, entry)| {
                (entry.vertices.is_some() && tile.source.covered()).then_some(tile)
            })
            .collect::<Vec<_>>();
        changed.sort_unstable_by_key(|tile| tile.slot);
        self.refine_changed(gpu.device, encoder, submission, &changed)?;
        self.encode_cut(gpu.device, encoder, tiles, &dirty, arena)?;
        let uploads = arena.upload_raw(
            gpu.queue,
            plan,
            &self.raw,
            dirty.weld.iter().map(|&index| tiles[index].slot),
        )?;
        self.cut.commit(&topology);
        self.revision = Some(Arc::clone(arena.sources().revision()));
        // A no-op cut is immediately reusable. Compute-written geometry
        // belongs only to its producing recording until submission.
        if dirty.stitch.is_empty() && dirty.weld.is_empty() {
            self.recording = None;
        } else {
            arena.record_sources(submission);
            self.recording = Some(submission.stamp());
        }
        let boundary = u64::try_from(Perimeter::new(self.config.grid).len())?;
        Ok(RegionalUpdate {
            uploads,
            stitched_slots: dirty.stitch.len(),
            welded_slots: dirty.weld.len(),
            topology_upload_bytes: boundary
                * (u64::try_from(dirty.stitch.len())? + u64::try_from(dirty.weld.len())?)
                * 16,
            welded_vertices: boundary * u64::try_from(dirty.weld.len())?,
        })
    }

    fn groups(&self, count: usize) -> Result<[u32; 3]> {
        Ok([
            u32::try_from(self.config.grid.points())?.div_ceil(64),
            u32::try_from(count)?,
            1,
        ])
    }

    fn refine_changed(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        submission: &Submission,
        changed: &[&RegionalTile<'_>],
    ) -> Result<()> {
        if changed.is_empty() {
            return Ok(());
        }
        let requests = changed
            .iter()
            .map(|tile| TerrainPointRequest {
                slot: tile.slot,
                addresses: tile.source.addresses(),
            })
            .collect::<Vec<_>>();
        let slots = storage_chunks(
            device,
            "regional refinement slots",
            requests
                .iter()
                .map(|request| bytemuck::bytes_of(&request.slot)),
        )?;
        let points = storage_chunks(
            device,
            "regional refinement blend",
            changed
                .iter()
                .map(|tile| bytemuck::cast_slice(tile.source.points())),
        )?;
        self.terrain
            .encode_points(device, encoder, submission, &requests)?;
        self.refine.encode(
            device,
            encoder,
            "refine paired surface",
            &[&self.raw, self.terrain.samples(), &points, &slots],
            self.groups(requests.len())?,
        )?;
        Ok(())
    }

    fn topology_inputs<T: Pod>(
        device: &wgpu::Device,
        tiles: &[RegionalTile<'_>],
        dirty: &[usize],
        field: impl Fn(&Topology) -> &[T],
    ) -> Result<(wgpu::Buffer, wgpu::Buffer)> {
        Ok((
            storage_chunks(
                device,
                "regional dirty slots",
                dirty
                    .iter()
                    .map(|&index| bytemuck::bytes_of(&tiles[index].slot)),
            )?,
            storage_chunks(
                device,
                "regional cut topology",
                dirty
                    .iter()
                    .map(|&index| bytemuck::cast_slice(field(tiles[index].topology))),
            )?,
        ))
    }

    fn encode_cut(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        tiles: &[RegionalTile<'_>],
        dirty: &DirtyCut,
        arena: &PatchArena<Chunk, PatchAnchor>,
    ) -> Result<()> {
        if !dirty.stitch.is_empty() {
            let (slots, seams) =
                Self::topology_inputs(device, tiles, &dirty.stitch, Topology::stitch_records)?;
            let bind = self.stitch.bind_numbered(
                device,
                "stitch terrain resources",
                &[
                    (0, &self.raw),
                    (4, &seams),
                    (5, arena.anchors()),
                    (6, arena.vertices()),
                    (7, &self.normals),
                    (8, &slots),
                ],
            );
            self.stitch.dispatch(
                encoder,
                "stitch terrain vertices",
                &bind,
                self.groups(dirty.stitch.len())?,
            );
        }
        if !dirty.weld.is_empty() {
            let (slots, groups) =
                Self::topology_inputs(device, tiles, &dirty.weld, Topology::normal_records)?;
            let bind = self.weld.bind_numbered(
                device,
                "weld terrain resources",
                &[
                    (6, arena.vertices()),
                    (7, &self.normals),
                    (8, &slots),
                    (9, &groups),
                ],
            );
            self.weld.dispatch(
                encoder,
                "weld terrain normals",
                &bind,
                [
                    u32::try_from(Perimeter::new(self.config.grid).len())?.div_ceil(64),
                    u32::try_from(dirty.weld.len())?,
                    1,
                ],
            );
        }
        Ok(())
    }

    /// Regenerate canonical grid pages in disjoint scratch slots, copying
    /// each batch to the requested output before scratch reuse.
    ///
    /// # Errors
    /// Rejects invalid lattice coordinates, output range or buffer usage.
    pub fn regenerate(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        submission: &Submission,
        request: Regeneration<'_>,
    ) -> Result<()> {
        let Regeneration {
            origins,
            spacing_ticks,
            staging,
            offset,
        } = request;
        let stride = u64::from(self.terrain.samples_per_slot()) * size_of::<TerrainSample>() as u64;
        let size = u64::try_from(origins.len())?
            .checked_mul(stride)
            .context("regional recipe output overflow")?;
        ensure!(
            offset.is_multiple_of(4)
                && offset
                    .checked_add(size)
                    .is_some_and(|end| end <= staging.size())
                && staging.usage().contains(wgpu::BufferUsages::COPY_DST),
            "invalid regional recipe destination"
        );
        let base = self.config.capacity;
        ensure!(
            origins
                .iter()
                .all(|&origin_ticks| self.terrain.valid_request(TerrainRequest {
                    origin_ticks,
                    spacing_ticks,
                    slot: base
                })),
            "invalid regional recipe lattice"
        );
        let batch_size = usize::try_from(self.config.scratch_slots)?;
        for (batch, origins) in origins.chunks(batch_size).enumerate() {
            let requests = origins
                .iter()
                .enumerate()
                .map(|(i, &origin_ticks)| {
                    Ok(TerrainRequest {
                        origin_ticks,
                        spacing_ticks,
                        slot: base + u32::try_from(i)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            self.terrain
                .encode(device, encoder, submission, &requests)?;
            encoder.copy_buffer_to_buffer(
                self.terrain.samples(),
                u64::from(base) * stride,
                staging,
                offset + u64::try_from(batch * batch_size)? * stride,
                u64::try_from(requests.len())? * stride,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn production_wgsl_regional_surface_is_valid() -> Result<()> {
        let module = naga::front::wgsl::parse_str(WGSL)
            .map_err(|error| anyhow::anyhow!(error.emit_to_string(WGSL)))?;
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)?;
        Ok(())
    }
    #[test]
    fn sampling_input_identity_covers_coordinates_and_weights() -> Result<()> {
        let points = vec![RegionalPoint {
            radial_weight: [0., 0., 1., 0.],
        }];
        let bytes = vec![0; 2 * size_of::<SurfaceVertex>()];
        let a = RegionalInput::new(bytes.clone(), vec![[0, 0]], points.clone())?;
        let b = RegionalInput::new(bytes, vec![[1, 0]], points)?;
        assert!(
            !Arc::ptr_eq(a.bytes(), b.bytes()),
            "equal coarse bytes with changed coordinates have distinct identities"
        );
        assert!(!a.covered(), "zero blend source is stock only");
        assert!(
            RegionalInput::new(
                vec![0; 128],
                vec![[0, 0]],
                vec![RegionalPoint {
                    radial_weight: [0., 0., 1., f32::NAN]
                }]
            )
            .is_err(),
            "nonfinite blend rejected"
        );
        Ok(())
    }
}
