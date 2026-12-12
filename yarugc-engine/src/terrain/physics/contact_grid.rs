// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Canonical contact-grid sources.
//!
//! Regional detail stays on the GPU; external authored height fields can upload
//! exact immutable lattice samples without building a second procedural terrain
//! generator.
use super::{TerrainRequest, invalid};
use crate::terrain::{GridProjection, TerrainSample, lattice};
use crate::{gpu_work::Submission, terrain::TerrainGpu};
use i_love_proland::terrain::RegionChart;
use std::io;
use yarugc_upload::DeviceUploadExt;

/// A resident physical lattice with a stable slot identity and projection.
///
/// The caller must retain its ownership throughout every in-flight batch.
pub trait ContactGrid {
    /// Resident terrain sample storage.
    fn samples(&self) -> &wgpu::Buffer;
    /// Chart-space request occupying the specified slot, if present.
    /// A missing recording selects only submitted contents; a still-recording
    /// writer must be resolved first. This is a metadata query; consumers
    /// of sample contents must reserve the grid before encoding reads.
    ///
    /// # Errors
    /// Rejects a slot being written by an unrelated pending recording.
    fn grid_request(
        &self,
        slot: u32,
        submission: Option<&Submission>,
    ) -> io::Result<Option<TerrainRequest>>;
    /// Reserve an exact physical grid for the consuming command recording.
    ///
    /// # Errors
    /// Rejects stale grid addresses and unrelated pending writes.
    fn reserve_grid(&self, request: TerrainRequest, submission: &Submission) -> io::Result<()>;

    /// Projection defining the slot's local spherical geometry.
    ///
    /// # Errors
    /// Rejects a slot without a valid contact projection or with unrelated
    /// pending writes.
    fn grid_projection(
        &self,
        slot: u32,
        submission: Option<&Submission>,
    ) -> io::Result<GridProjection>;
    /// Number of samples along one edge of a slot.
    fn side(&self) -> u32;
}

impl ContactGrid for TerrainGpu {
    fn samples(&self) -> &wgpu::Buffer {
        self.samples()
    }
    fn grid_request(
        &self,
        slot: u32,
        submission: Option<&Submission>,
    ) -> io::Result<Option<TerrainRequest>> {
        self.grid_request(slot, submission)
    }
    fn reserve_grid(&self, request: TerrainRequest, submission: &Submission) -> io::Result<()> {
        if self.grid_request(request.slot, Some(submission))? != Some(request) {
            return Err(invalid("stale physical terrain grid"));
        }
        self.read_slot(request.slot, submission)
    }
    fn grid_projection(
        &self,
        slot: u32,
        submission: Option<&Submission>,
    ) -> io::Result<GridProjection> {
        self.grid_projection(slot, submission)
    }
    fn side(&self) -> u32 {
        self.side()
    }
}

/// One immutable canonical sample grid provided by an authored terrain field.
#[derive(Debug)]
pub struct PinnedGrid {
    samples: wgpu::Buffer,
    request: TerrainRequest,
    projection: GridProjection,
    side: u32,
}

impl PinnedGrid {
    /// Upload the precise canonical samples; no hidden procedural perturbation.
    ///
    /// # Errors
    /// Rejects invalid bounds, counts, heights or adapter storage limits.
    pub fn upload(
        device: &wgpu::Device,
        chart: RegionChart,
        request: TerrainRequest,
        side: u32,
        samples: &[TerrainSample],
    ) -> io::Result<Self> {
        if !(2..=257).contains(&side)
            || request.slot != 0
            || usize::try_from(side.pow(2)).map_err(io::Error::other)? != samples.len()
        {
            return Err(invalid("invalid pinned terrain dimensions"));
        }
        let extent = lattice::chart_extent_ticks(chart)?;
        if !lattice::request_fits(request, side, extent)
            || samples
                .iter()
                .any(|s| !s.bed_m.is_finite() || !s.water_m.is_finite() || s.water_kind > 2)
        {
            return Err(invalid("invalid pinned terrain sample or address"));
        }
        let elevation = samples
            .iter()
            .map(|s| f64::from(s.bed_m.abs()))
            .fold(0.0, f64::max);
        let projection = GridProjection::new(chart, request, side, elevation)?;
        let bytes = bytemuck::cast_slice(samples);
        if u64::try_from(bytes.len()).map_err(io::Error::other)?
            > device
                .limits()
                .max_buffer_size
                .min(device.limits().max_storage_buffer_binding_size)
        {
            return Err(invalid("pinned terrain exceeds adapter storage limit"));
        }
        Ok(Self {
            samples: device.init_buffer(&wgpu::util::BufferInitDescriptor {
                label: Some("immutable authored contact grid"),
                contents: bytes,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::VERTEX
                    | wgpu::BufferUsages::COPY_SRC,
            })?,
            request,
            projection,
            side,
        })
    }
}

impl ContactGrid for PinnedGrid {
    fn samples(&self) -> &wgpu::Buffer {
        &self.samples
    }
    fn grid_request(
        &self,
        slot: u32,
        _submission: Option<&Submission>,
    ) -> io::Result<Option<TerrainRequest>> {
        Ok((slot == 0).then_some(self.request))
    }
    fn reserve_grid(&self, request: TerrainRequest, _submission: &Submission) -> io::Result<()> {
        if request == self.request {
            Ok(())
        } else {
            Err(invalid("stale pinned terrain grid"))
        }
    }
    fn grid_projection(
        &self,
        slot: u32,
        _submission: Option<&Submission>,
    ) -> io::Result<GridProjection> {
        if slot != 0 {
            return Err(invalid("unknown pinned terrain slot"));
        }
        Ok(self.projection)
    }
    fn side(&self) -> u32 {
        self.side
    }
}
