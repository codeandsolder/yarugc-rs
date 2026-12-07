// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Generate canonical grid pages directly into consumer-owned storage.

use super::{TerrainGpu, TerrainRequest, TerrainSample, invalid, lattice, storage};
use std::{io, num::NonZeroU64};

const SAMPLE_BYTES: u64 = size_of::<TerrainSample>() as u64;

// A destination is a sample index relative to the bound output window,
// not a visual slot. Both resident and externally addressed grids use this ABI.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct GridJob {
    pub(super) origin: [u32; 2],
    pub(super) spacing: u32,
    pub(super) first_sample: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct Window {
    offset: u64,
    bytes: u64,
    first_sample: u32,
    pages: u32,
}

// Partition the output into legal storage bindings, even when the overall
// buffer exceeds max_storage_buffer_binding_size or the initial offset is
// not binding-aligned. Each dispatch writes complete, disjoint pages.
fn plan_windows(
    offset: u64,
    pages: u64,
    stride: u64,
    limits: &wgpu::Limits,
) -> io::Result<Vec<Window>> {
    let alignment = u64::from(limits.min_storage_buffer_offset_alignment).max(SAMPLE_BYTES);
    let limit = limits
        .max_storage_buffer_binding_size
        .min(u64::from(u32::MAX) * SAMPLE_BYTES);
    let jobs = u64::from(limits.max_compute_workgroups_per_dimension)
        .min(limits.max_storage_buffer_binding_size / size_of::<GridJob>() as u64);
    let mut windows = Vec::new();
    let mut cursor = offset;
    let mut remaining = pages;
    while remaining > 0 {
        let base = cursor / alignment * alignment;
        let prefix = cursor - base;
        let count = remaining
            .min(jobs)
            .min(limit.saturating_sub(prefix) / stride);
        if count == 0 {
            return Err(invalid(
                "terrain page exceeds aligned storage binding limit",
            ));
        }
        let bytes = count * stride;
        windows.push(Window {
            offset: base,
            bytes: prefix + bytes,
            first_sample: u32::try_from(prefix / SAMPLE_BYTES).map_err(io::Error::other)?,
            pages: u32::try_from(count).map_err(io::Error::other)?,
        });
        cursor = cursor
            .checked_add(bytes)
            .ok_or_else(|| invalid("terrain output range overflow"))?;
        remaining -= count;
    }
    Ok(windows)
}

impl TerrainGpu {
    pub(super) fn encode_grid_jobs(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        jobs: &[GridJob],
        destination: wgpu::BindingResource<'_>,
    ) -> io::Result<()> {
        let count = u32::try_from(jobs.len()).map_err(io::Error::other)?;
        let jobs = storage(device, "terrain grid jobs", bytemuck::cast_slice(jobs))?;
        let entries = [
            &self.source.config,
            &self.source.controls,
            &self.source.reaches,
            &self.source.bins,
            &jobs,
        ]
        .map(wgpu::Buffer::as_entire_binding);
        let [config, controls, reaches, bins, jobs] = entries;
        let entries = [config, controls, reaches, bins, jobs, destination];
        let entries = entries
            .into_iter()
            .zip(0_u32..)
            .map(|(resource, binding)| wgpu::BindGroupEntry { binding, resource })
            .collect::<Vec<_>>();
        let bind = self
            .pipeline
            .bind_entries(device, "terrain grid resources", &entries);
        self.pipeline.dispatch(
            encoder,
            "generate canonical terrain grids",
            &bind,
            [self.samples_per_slot().div_ceil(64), count, 1],
        );
        Ok(())
    }

    /// Generate ordered canonical pages directly into a storage buffer.
    ///
    /// The sample-aligned byte offset need not be storage-binding-aligned.
    /// The destination can exceed the storage-binding limit: disjoint windows
    /// are bound as needed. No resident slot, intermediate copy or readback
    /// is used. On an enabled mappable primary buffer the consumer can map the
    /// same allocation after submission. The destination must be distinct
    /// from the resident sample pool.
    ///
    /// # Errors
    /// Rejects invalid lattice coordinates, output range or GPU limits before
    /// encoding any work. The caller must provide an unmapped storage buffer.
    pub fn encode_pages(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        origins: &[[u32; 2]],
        spacing_ticks: u32,
        destination: &wgpu::Buffer,
        offset: u64,
    ) -> io::Result<()> {
        let points = u64::from(self.samples_per_slot());
        let stride = points * SAMPLE_BYTES;
        let count = u64::try_from(origins.len()).map_err(io::Error::other)?;
        let size = count
            .checked_mul(stride)
            .ok_or_else(|| invalid("terrain page extent overflow"))?;
        if !destination.usage().contains(wgpu::BufferUsages::STORAGE)
            || destination == self.samples()
            || !offset.is_multiple_of(SAMPLE_BYTES)
            || offset
                .checked_add(size)
                .is_none_or(|end| end > destination.size())
            || origins.iter().any(|&origin_ticks| {
                !lattice::request_fits(
                    TerrainRequest {
                        origin_ticks,
                        spacing_ticks,
                        slot: 0,
                    },
                    self.side(),
                    self.config.extent_ticks,
                )
            })
        {
            return Err(invalid("invalid direct terrain page request"));
        }
        let windows = plan_windows(offset, count, stride, &device.limits())?;
        let mut origins = origins.iter();
        for window in windows {
            let jobs = (0..window.pages)
                .zip(&mut origins)
                .map(|(i, &origin)| GridJob {
                    origin,
                    spacing: spacing_ticks,
                    first_sample: window.first_sample + i * self.samples_per_slot(),
                })
                .collect::<Vec<_>>();
            let binding = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: destination,
                offset: window.offset,
                size: NonZeroU64::new(window.bytes),
            });
            self.encode_grid_jobs(device, encoder, &jobs, binding)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_bound_only_aligned_ranges_and_preserve_every_page() -> io::Result<()> {
        let limits = wgpu::Limits {
            min_storage_buffer_offset_alignment: 256,
            max_storage_buffer_binding_size: 1024,
            max_compute_workgroups_per_dimension: 2,
            ..Default::default()
        };
        let windows = plan_windows(144, 7, 144, &limits)?;
        let mut cursor = 144;
        for window in windows {
            assert_eq!(window.offset % 256, 0);
            assert!(window.bytes <= 1024);
            assert!(window.pages <= 2);
            assert_eq!(
                window.offset + u64::from(window.first_sample) * SAMPLE_BYTES,
                cursor
            );
            cursor += u64::from(window.pages) * 144;
            assert_eq!(window.offset + window.bytes, cursor);
        }
        assert_eq!(cursor, 144 + 7 * 144);
        assert!(plan_windows(240, 1, 1024, &limits).is_err());
        Ok(())
    }
}
