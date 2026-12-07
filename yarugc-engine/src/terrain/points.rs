// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Irregular addresses for curved planet tiles, scatter and custom meshes.
//!
//! The caller owns the topology and projection; the field only returns
//! canonical samples in the requested order.
use super::{Kernel, Resident, TerrainGpu, WGSL, invalid, storage_chunks};
use crate::gpu_work::Recording;
use std::io;

/// A slot populated with caller-supplied chart lattice coordinates.
#[derive(Clone, Copy, Debug)]
pub struct TerrainPointRequest<'a> {
    /// Destination slot in the resident sample pool.
    pub slot: u32,
    /// Chart-space sample addresses in sixteenths of a metre.
    pub addresses: &'a [[u32; 2]],
}

impl TerrainGpu {
    /// Generate resident samples at explicit chart addresses instead of an
    /// axis-aligned collision grid.
    ///
    /// Output occupies the same sample buffer and order as the request;
    /// consumers supply their own topology.
    ///
    /// The grid dimension still determines the fixed slot capacity.
    /// All requests must fill one slot exactly. Collision-grid snapshots
    /// and rigid-body solvers deliberately reject these irregular slots.
    ///
    /// # Errors
    /// Rejects out-of-range coordinates, wrong sample counts, unordered or
    /// duplicate slots and device limits before changing resident ownership.
    pub fn encode_points(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        requests: &[TerrainPointRequest<'_>],
    ) -> io::Result<()> {
        if requests.is_empty() {
            return Ok(());
        }
        let count = u32::try_from(requests.len()).map_err(io::Error::other)?;
        if count > device.limits().max_compute_workgroups_per_dimension
            || !requests.windows(2).all(|pair| pair[0].slot < pair[1].slot)
            || requests.iter().any(|request| {
                request.slot as usize >= self.resident.len()
                    || request.addresses.len() != self.samples_per_slot() as usize
                    || request
                        .addresses
                        .iter()
                        .flatten()
                        .any(|&v| v > self.config.extent_ticks)
            })
        {
            return Err(invalid("invalid explicit terrain point batch"));
        }
        for request in requests {
            self.resident[request.slot as usize].prepare_write(encoder.submission())?;
        }
        // A separate compact slot array keeps point addresses naturally
        // vec2-aligned in the shader. Both allocations are initialized from
        // the borrowed requests without constructing flattened host arrays.
        let job_buffer = storage_chunks(
            device,
            "explicit terrain slots",
            requests
                .iter()
                .map(|request| bytemuck::bytes_of(&request.slot)),
        )?;
        let point_buffer = storage_chunks(
            device,
            "canonical terrain point addresses",
            requests
                .iter()
                .map(|request| bytemuck::cast_slice(request.addresses)),
        )?;
        let groups = [self.samples_per_slot().div_ceil(64), count, 1];
        let pipeline = self.points_pipeline.get_or_insert_with(|| {
            Kernel::new(
                device,
                "explicit terrain point generation",
                WGSL,
                "generate_points",
            )
        });
        let bind = pipeline.bind_numbered(
            device,
            "explicit terrain point resources",
            &[
                (0, &self.source.config),
                (1, &self.source.controls),
                (2, &self.source.reaches),
                (3, &self.source.bins),
                (5, &self.samples),
                (6, &point_buffer),
                (7, &job_buffer),
            ],
        );
        pipeline.dispatch(
            encoder.encoder(),
            "generate explicit terrain points",
            &bind,
            groups,
        );
        for request in requests {
            self.resident[request.slot as usize]
                .contents
                .record(encoder.submission(), Some(Resident::Points));
        }
        Ok(())
    }
}
