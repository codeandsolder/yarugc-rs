// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-generated regional terrain.
//!
//! Render/scatter consumers can bind the resident sample buffer directly;
//! diagnostic consumers can request asynchronous snapshots.
//! The chart lattice is integer-addressed (1/16 m), not camera-relative.
use i_love_proland::terrain::TERRAIN_TICKS_PER_METRE as TICKS_PER_METRE;
use i_love_proland::terrain::{REFINEMENT_AMPLITUDES, Region, RegionChart};
use std::{io, ops::Range};
use yarugc_upload::DeviceUploadExt;
mod lattice;
mod pages;
pub use pages::PageOutput;
mod points;
mod projection;
use crate::readback::{PendingReadback, RecordedReadback};
use crate::{
    gpu_work::{ReadReservations, RecordedValue, Recording, Submission},
    kernel::Kernel,
};
pub use lattice::TerrainGridBounds;
pub use points::TerrainPointRequest;
pub use projection::{GRID_PROJECTION_WGSL, GridProjection};
/// GPU patch buffers, shared index patterns and immutable cut forks.
pub mod arena;
/// Shared exact seam topology and dependency-driven cut invalidation.
pub mod cut;
/// Shared indexed GPU endpoint morph and immutable handoff ownership.
pub mod morph;
/// Regional field refinement, seam welding and scratch recipe generation.
pub mod regional;
/// Resident terrain payload ownership and exact local dependency versions.
pub mod slots;
/// GPU visual support queries against the displayed terrain triangles.
pub mod support;

/// Native asynchronous cube-sphere terrain residency and cut publication.
#[cfg(not(target_arch = "wasm32"))]
pub mod residency;

/// Resident collision meshes, contact queries and sweep prediction.
pub mod mesh_contacts;
/// Fixed-step rigid-body integration and presentation snapshots.
pub mod physics;

/// Shared GPU terrain sample ABI for downstream storage-buffer consumers.
pub const SAMPLE_WGSL: &str = include_str!("sample.wgsl");

/// Complete regional field evaluation shader.
pub const WGSL: &str = concat!(include_str!("sample.wgsl"), include_str!("field.wgsl"));

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// One sample, shared by the renderer, scatter and collision readback.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TerrainSample {
    /// Solid ground elevation in metres.
    pub bed_m: f32,
    /// Water surface elevation in metres.
    pub water_m: f32,
    /// Linear RGBA8, little-endian channels.
    pub rgba: u32,
    /// 0 dry, 1 standing water, 2 river.
    pub water_kind: u32,
}

const SAMPLE_BYTES: u64 = size_of::<TerrainSample>() as u64;
const _: () = assert!(SAMPLE_BYTES == 16, "TerrainSample must match the WGSL ABI");

/// Square grid request in 1/16 metre chart ticks.
///
/// Adjacent or nested grids must use matching integer addresses. Each job
/// replaces one resident slot.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TerrainRequest {
    /// Chart coordinates of the first sample, in sixteenths of a metre.
    pub origin_ticks: [u32; 2],
    /// Spacing between neighboring samples, in chart ticks.
    pub spacing_ticks: u32,
    /// Destination slot in the resident sample pool.
    pub slot: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Config {
    extent_ticks: u32,
    control_side: u32,
    bin_side: u32,
    grid_side: u32,
    spacing_m: f32,
    padding: [u32; 3],
    relief: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PackedReach {
    ends: [f32; 4],
    stage_width: [f32; 4],
    bend_valley: [f32; 4],
}

#[derive(Debug)]
struct Source {
    controls: wgpu::Buffer,
    reaches: wgpu::Buffer,
    bins: wgpu::Buffer,
    config: wgpu::Buffer,
}

fn storage(device: &wgpu::Device, label: &str, contents: &[u8]) -> io::Result<wgpu::Buffer> {
    if contents.is_empty()
        || u64::try_from(contents.len()).map_err(io::Error::other)?
            > device
                .limits()
                .max_storage_buffer_binding_size
                .min(device.limits().max_buffer_size)
    {
        return Err(invalid("terrain storage exceeds device binding limits"));
    }
    device.init_buffer(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents,
        usage: wgpu::BufferUsages::STORAGE,
    })
}

// Concatenate existing producer slices directly into one mapped allocation.
#[track_caller]
fn storage_chunks<'a>(
    device: &wgpu::Device,
    label: &str,
    chunks: impl Iterator<Item = &'a [u8]> + Clone,
) -> io::Result<wgpu::Buffer> {
    let size = chunks.clone().try_fold(0_u64, |total, chunk| {
        total
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| invalid("terrain storage extent overflow"))
    })?;
    if size == 0
        || size
            .checked_next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
            .is_none_or(|padded| padded > device.limits().max_storage_buffer_binding_size)
    {
        return Err(invalid("terrain storage exceeds device binding limits"));
    }
    crate::upload::init_from_chunks(device, label, wgpu::BufferUsages::STORAGE, chunks)
}

fn compact_index(buckets: &[Vec<usize>]) -> io::Result<Vec<u32>> {
    // Absolute offsets into one flat word array: [offsets..., reach IDs...].
    let mut offset = buckets
        .len()
        .checked_add(1)
        .ok_or_else(|| invalid("channel index overflow"))?;
    let mut result = Vec::with_capacity(offset);
    for bucket in buckets {
        result.push(u32::try_from(offset).map_err(io::Error::other)?);
        offset = offset
            .checked_add(bucket.len())
            .ok_or_else(|| invalid("channel index overflow"))?;
    }
    result.push(u32::try_from(offset).map_err(io::Error::other)?);
    for bucket in buckets {
        for &index in bucket {
            result.push(u32::try_from(index).map_err(io::Error::other)?);
        }
    }
    Ok(result)
}

impl Source {
    fn new(device: &wgpu::Device, region: &Region, config: Config) -> io::Result<Self> {
        let cells: Vec<_> = region.control_words().collect();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "validated regional metric coordinates and heights fit f32 GPU storage"
        )]
        let mut reaches: Vec<_> = region
            .reaches()
            .iter()
            .map(|r| PackedReach {
                ends: [r.a.xy[0], r.a.xy[1], r.b.xy[0], r.b.xy[1]].map(|v| v as f32),
                stage_width: [r.a.stage, r.b.stage, r.a.width, r.b.width].map(|v| v as f32),
                bend_valley: [r.a.bend, r.b.bend, r.valley, 0.0].map(|v| v as f32),
            })
            .collect();
        if reaches.is_empty() {
            reaches.push(bytemuck::Zeroable::zeroed());
        }
        let (_, buckets) = region.channel_bins();
        let bins = compact_index(buckets)?;
        Ok(Self {
            controls: storage(
                device,
                "terrain macro controls",
                bytemuck::cast_slice(&cells),
            )?,
            reaches: storage(
                device,
                "terrain drainage reaches",
                bytemuck::cast_slice(&reaches),
            )?,
            bins: storage(device, "terrain channel index", bytemuck::cast_slice(&bins))?,
            config: device.init_buffer(&wgpu::util::BufferInitDescriptor {
                label: Some("terrain field configuration"),
                contents: bytemuck::bytes_of(&config),
                usage: wgpu::BufferUsages::UNIFORM,
            })?,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Resident {
    Grid(TerrainRequest),
    Points,
}

#[derive(Debug)]
struct RawSlot {
    contents: RecordedValue<Option<Resident>>,
    readers: ReadReservations,
}

impl RawSlot {
    fn new() -> Self {
        Self {
            contents: RecordedValue::new(None),
            readers: ReadReservations::default(),
        }
    }

    fn prepare_write(&mut self, submission: &Submission) -> io::Result<()> {
        self.contents.available(Some(submission))?;
        self.readers.prepare_write(submission)
    }
}

/// Fixed-size resident sample pool; both draw and scatter may consume it
/// without any copy to the CPU.
///
/// The caller owns slot lifetime and scheduling. Pending writes are visible
/// only in their producing recording. Discarding an encoder restores the
/// previous submitted slot metadata because generation writes are GPU-only.
/// Snapshots and contact-grid reads reserve their slots until submission or
/// abandonment. Direct raw buffer consumers must preserve queue ordering.
#[derive(Debug)]
pub struct TerrainGpu {
    source: Source,
    pipeline: Kernel,
    points_pipeline: Option<Kernel>,
    samples: wgpu::Buffer,
    config: Config,
    resident: Vec<RawSlot>,
    chart: RegionChart,
    elevation_bound: f64,
}

impl TerrainGpu {
    /// Exact local spherical mesh projection for a resident lattice.
    ///
    /// # Errors
    /// Rejects missing grids, unrelated pending writes and patches too large
    /// for bounded local contacts.
    pub fn grid_projection(
        &self,
        slot: u32,
        submission: Option<&Submission>,
    ) -> io::Result<GridProjection> {
        let request = self
            .grid_request(slot, submission)?
            .ok_or_else(|| invalid("terrain slot is not a regular grid"))?;
        GridProjection::new(self.chart, request, self.side(), self.elevation_bound)
    }

    /// Create a generator and resident pool for one region and grid size.
    ///
    /// A different collision grid resolution may use the same field in a
    /// separate pool on the same device. Both evaluate the canonical region.
    ///
    /// # Errors
    /// Rejects invalid configuration, chart extent, or device storage limits.
    pub fn new(device: &wgpu::Device, region: &Region, side: u16, slots: u32) -> io::Result<Self> {
        if !(2..=257).contains(&side) || slots == 0 {
            return Err(invalid("invalid GPU terrain pool dimensions"));
        }
        let chart = region.chart();
        let extent_ticks = lattice::chart_extent_ticks(chart)?;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "validated finite regional spacing and shader relief amplitudes"
        )]
        let config = Config {
            extent_ticks,
            control_side: u32::from(chart.cells) + 1,
            bin_side: u32::try_from(region.channel_bins().0).map_err(io::Error::other)?,
            grid_side: u32::from(side),
            spacing_m: chart.spacing_m as f32,
            padding: [0; 3],
            relief: REFINEMENT_AMPLITUDES.map(|v| v as f32),
        };
        let stride = u64::from(side).pow(2) * SAMPLE_BYTES;
        let bytes = stride * u64::from(slots);
        let limits = device.limits();
        if u64::from(side).pow(2) * u64::from(slots) > u64::from(u32::MAX)
            || bytes
                > limits
                    .max_buffer_size
                    .min(limits.max_storage_buffer_binding_size)
            || u32::from(side).pow(2).div_ceil(64) > limits.max_compute_workgroups_per_dimension
        {
            return Err(invalid("GPU terrain pool exceeds device limits"));
        }
        let source = Source::new(device, region, config)?;
        let pipeline = Kernel::new(device, "resident terrain generation", WGSL, "generate");
        let samples = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resident generated terrain"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Ok(Self {
            source,
            pipeline,
            points_pipeline: None,
            samples,
            config,
            resident: (0..slots).map(|_| RawSlot::new()).collect(),
            chart,
            elevation_bound: region.max_elevation().max(region.min_elevation().abs()),
        })
    }

    #[must_use = "Bind the resident terrain to downstream GPU consumers"]
    /// Resident storage shared with rendering and physics.
    pub const fn samples(&self) -> &wgpu::Buffer {
        &self.samples
    }

    #[must_use = "Use the grid side to address resident samples"]
    /// Number of samples along a grid edge.
    pub const fn side(&self) -> u32 {
        self.config.grid_side
    }

    #[must_use = "Use the sample count to address a resident slot"]
    /// Number of samples reserved per resident slot.
    pub const fn samples_per_slot(&self) -> u32 {
        self.side() * self.side()
    }

    /// Byte stride of each resident slot or canonical page.
    #[must_use = "Use the stride when addressing terrain storage"]
    pub const fn slot_bytes(&self) -> u64 {
        self.samples_per_slot() as u64 * SAMPLE_BYTES
    }

    // Validate the entire batch before touching the slot reservations. Grid
    // and explicit-point producers differ only in their payload validation.
    fn prepare_resident_batch<R>(
        &mut self,
        device: &wgpu::Device,
        submission: &Submission,
        requests: &[R],
        slot: impl Fn(&R) -> u32,
        valid: impl Fn(&Self, &R) -> bool,
    ) -> io::Result<u32> {
        let count = u32::try_from(requests.len()).map_err(io::Error::other)?;
        if count > device.limits().max_compute_workgroups_per_dimension
            || !requests
                .windows(2)
                .all(|pair| slot(&pair[0]) < slot(&pair[1]))
            || requests.iter().any(|request| {
                slot(request) as usize >= self.resident.len() || !valid(self, request)
            })
        {
            return Err(invalid("invalid resident terrain request batch"));
        }
        for request in requests {
            self.resident[slot(request) as usize].prepare_write(submission)?;
        }
        Ok(count)
    }

    fn record_resident_batch(
        &mut self,
        submission: &Submission,
        residents: impl Iterator<Item = (u32, Resident)>,
    ) {
        for (slot, resident) in residents {
            self.resident[slot as usize]
                .contents
                .record(submission, Some(resident));
        }
    }

    /// The canonical outward-facing solid grid topology.
    ///
    /// Reuse one index buffer for all slots having the same side length.
    #[must_use = "Render exactly the triangles used by terrain collision"]
    pub fn triangles(&self) -> impl Iterator<Item = [u32; 3]> {
        collision::grid_triangles(self.side())
    }

    /// Encode a batch of unique sorted slot replacements.
    ///
    /// No CPU evaluation of terrain detail and no implicit readback. Submit
    /// encoders in order.
    ///
    /// # Errors
    /// Rejects invalid coordinates, duplicate/unsorted slots, unrelated pending
    /// slot writes and device limits.
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        requests: &[TerrainRequest],
    ) -> io::Result<()> {
        if requests.is_empty() {
            return Ok(());
        }
        let count = self.prepare_resident_batch(
            device,
            encoder.submission(),
            requests,
            |request| request.slot,
            |terrain, request| {
                lattice::request_fits(*request, terrain.side(), terrain.config.extent_ticks)
            },
        )?;
        let jobs = requests
            .iter()
            .map(|request| pages::GridJob {
                origin: request.origin_ticks,
                spacing: request.spacing_ticks,
                first_sample: request.slot * self.samples_per_slot(),
            })
            .collect::<Vec<_>>();
        let bind = self.bind_grid_jobs(device, &jobs, self.samples.as_entire_binding())?;
        self.pipeline.dispatch(
            encoder.encoder(),
            "generate terrain slots",
            &bind,
            [self.samples_per_slot().div_ceil(64), count, 1],
        );
        self.record_resident_batch(
            encoder.submission(),
            requests
                .iter()
                .map(|request| (request.slot, Resident::Grid(*request))),
        );
        Ok(())
    }

    fn resident_in(
        &self,
        slot: u32,
        submission: Option<&Submission>,
    ) -> io::Result<Option<Resident>> {
        self.resident
            .get(slot as usize)
            .map_or(Ok(None), |entry| entry.contents.available(submission))
    }

    fn read_slot(&self, slot: u32, submission: &Submission) -> io::Result<()> {
        let entry = self
            .resident
            .get(slot as usize)
            .ok_or_else(|| invalid("terrain slot out of range"))?;
        entry
            .contents
            .available(Some(submission))?
            .ok_or_else(|| invalid("terrain slot not initialized"))?;
        entry.readers.reserve(submission)
    }

    fn grid_request(
        &self,
        slot: u32,
        submission: Option<&Submission>,
    ) -> io::Result<Option<TerrainRequest>> {
        Ok(match self.resident_in(slot, submission)? {
            Some(Resident::Grid(request)) => Some(request),
            _ => None,
        })
    }

    /// Capture one authoritative sample without copying the entire grid.
    ///
    /// # Errors
    /// Rejects uninitialized slots or an out-of-range sample index.
    pub fn snapshot_sample(
        &self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        slot: u32,
        index: u32,
    ) -> io::Result<RecordedReadback<TerrainSample>> {
        let end = index
            .checked_add(1)
            .ok_or_else(|| invalid("terrain sample index out of range"))?;
        self.snapshot_range(device, encoder, slot, index..end)
    }

    /// Capture raw samples from either kind of resident slot, in request order.
    ///
    /// # Errors
    /// Rejects uninitialized or out-of-range slots.
    pub fn snapshot_samples(
        &self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        slot: u32,
    ) -> io::Result<RecordedReadback<TerrainSample>> {
        self.snapshot_range(device, encoder, slot, 0..self.samples_per_slot())
    }

    /// Capture a nonempty contiguous range of raw samples within one resident
    /// slot. Indices are in the producer's sample order.
    ///
    /// # Errors
    /// Rejects empty or out-of-range intervals and unavailable resident slots.
    pub fn snapshot_range(
        &self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        slot: u32,
        range: Range<u32>,
    ) -> io::Result<RecordedReadback<TerrainSample>> {
        if range.is_empty() || range.end > self.samples_per_slot() {
            return Err(invalid("terrain sample range out of bounds"));
        }
        self.read_slot(slot, encoder.submission())?;
        let offset = u64::from(slot) * self.slot_bytes() + u64::from(range.start) * SAMPLE_BYTES;
        let bytes = u64::from(range.end - range.start) * SAMPLE_BYTES;
        Ok(RecordedReadback::copy(
            device,
            encoder,
            &self.samples,
            offset,
            bytes,
        ))
    }

    /// Copy exactly one initialized slot into its own staging buffer.
    ///
    /// The request is captured with the data, so later slot reuse cannot change
    /// the address attached to this collision mesh snapshot.
    ///
    /// # Errors
    /// Rejects uninitialized or out-of-range slots.
    pub fn snapshot(
        &self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        slot: u32,
    ) -> io::Result<TerrainSnapshot> {
        let request = self
            .grid_request(slot, Some(encoder.submission()))?
            .ok_or_else(|| invalid("collision snapshot requires a regular terrain grid"))?;
        let data = self.snapshot_samples(device, encoder, slot)?;
        Ok(TerrainSnapshot {
            request,
            side: self.side(),
            data,
        })
    }
}

/// A recorded copy. Submit its encoder before starting the asynchronous map.
#[derive(Debug)]
pub struct TerrainSnapshot {
    request: TerrainRequest,
    side: u32,
    data: RecordedReadback<TerrainSample>,
}

impl TerrainSnapshot {
    /// Begin mapping the recorded snapshot after submission.
    ///
    /// # Errors
    /// Rejects snapshots from unsubmitted or abandoned recordings.
    pub fn begin(self) -> io::Result<PendingTerrain> {
        Ok(PendingTerrain {
            request: self.request,
            side: self.side,
            data: self.data.begin()?,
        })
    }
}

/// A terrain snapshot awaiting asynchronous buffer mapping.
#[derive(Debug)]
pub struct PendingTerrain {
    request: TerrainRequest,
    side: u32,
    data: PendingReadback<TerrainSample>,
}

/// Immutable CPU-side collision grid, produced by the same GPU field.
#[derive(Debug)]
pub struct CollisionGrid {
    /// Original chart-space sample request.
    pub request: TerrainRequest,
    /// Number of samples along one edge.
    pub side: u32,
    /// Row-major terrain samples.
    pub samples: Vec<TerrainSample>,
}

impl PendingTerrain {
    /// Nonblocking completion probe; the application polls its device.
    ///
    /// # Errors
    /// Returns a mapping or readback error if the snapshot cannot complete.
    pub fn try_take(&mut self) -> io::Result<Option<CollisionGrid>> {
        Ok(self.data.try_take()?.map(|samples| CollisionGrid {
            request: self.request,
            side: self.side,
            samples,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_index_has_absolute_offsets() -> io::Result<()> {
        assert_eq!(
            compact_index(&[vec![3, 4], vec![], vec![7]])?,
            [4, 6, 6, 7, 3, 4, 7]
        );
        Ok(())
    }
}

mod collision;
