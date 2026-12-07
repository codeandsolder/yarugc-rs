// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Generate canonical grid pages directly into consumer-owned storage.

use super::{TerrainGpu, TerrainRequest, TerrainSample, invalid, lattice, storage};
use crate::gpu_work::{Recording, StorageAccess, TrackedStorage};
use std::{io, num::NonZeroU64};

const SAMPLE_BYTES: u64 = size_of::<TerrainSample>() as u64;

// A destination is a sample index relative to the bound output window,
// not a visual slot. Both resident and externally addressed grids use this ABI.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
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
    direct: bool,
) -> io::Result<Vec<Window>> {
    let alignment = if direct {
        u64::from(limits.min_storage_buffer_offset_alignment).max(SAMPLE_BYTES)
    } else {
        SAMPLE_BYTES
    };
    let limit = limits
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size)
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
    pub(super) fn bind_grid_jobs(
        &self,
        device: &wgpu::Device,
        jobs: &[GridJob],
        destination: wgpu::BindingResource<'_>,
    ) -> io::Result<wgpu::BindGroup> {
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
        Ok(self
            .pipeline
            .bind_entries(device, "terrain grid resources", &entries))
    }

    /// Generate ordered canonical pages without touching resident terrain.
    ///
    /// Storage destinations are written directly. Copy-only destinations
    /// (including portable `MAP_READ` buffers) use one recording-local bounded
    /// scratch allocation and ordered GPU copies, never resident slots.
    ///
    /// # Errors
    /// Rejects invalid lattice coordinates, output range, usage, GPU limits,
    /// or pending destination hazards before recording any dispatch.
    pub fn encode_pages(
        &self,
        device: &wgpu::Device,
        recording: &mut Recording,
        request: PageOutput<'_>,
    ) -> io::Result<()> {
        let PageOutput {
            origins,
            spacing_ticks,
            destination,
            offset,
        } = request;
        let points = u64::from(self.samples_per_slot());
        let stride = points * SAMPLE_BYTES;
        let count = u64::try_from(origins.len()).map_err(io::Error::other)?;
        let size = count
            .checked_mul(stride)
            .ok_or_else(|| invalid("terrain page extent overflow"))?;
        let buffer = destination.buffer();
        let direct = buffer.usage().contains(wgpu::BufferUsages::STORAGE);
        if (!direct && !buffer.usage().contains(wgpu::BufferUsages::COPY_DST))
            || buffer == self.samples()
            || !offset.is_multiple_of(SAMPLE_BYTES)
            || offset
                .checked_add(size)
                .is_none_or(|end| end > buffer.size())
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
            return Err(invalid("invalid terrain page request"));
        }
        if origins.is_empty() {
            return Ok(());
        }
        let limits = device.limits();
        if self.samples_per_slot().div_ceil(64) > limits.max_compute_workgroups_per_dimension {
            return Err(invalid("terrain page dispatch exceeds device limit"));
        }
        let windows = plan_windows(offset, count, stride, &limits, direct)?;
        let scratch = if direct {
            None
        } else {
            let bytes = windows
                .iter()
                .map(|w| u64::from(w.pages) * stride)
                .max()
                .ok_or_else(|| invalid("empty terrain page plan"))?;
            Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("portable terrain page staging"),
                size: bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }))
        };
        let batches = self.page_batches(device, request, &windows, scratch.as_ref())?;
        let access = if offset == 0 && size == buffer.size() {
            StorageAccess::Write(destination)
        } else {
            StorageAccess::ReadWrite(destination)
        };
        recording.encode_storage(&[access], |encoder| {
            let mut cursor = offset;
            for (bind, pages, bytes) in batches {
                self.pipeline.dispatch(
                    encoder,
                    "generate canonical terrain pages",
                    &bind,
                    [self.samples_per_slot().div_ceil(64), pages, 1],
                );
                if let Some(scratch) = &scratch {
                    encoder.copy_buffer_to_buffer(scratch, 0, buffer, cursor, bytes);
                }
                cursor += bytes;
            }
        })
    }
    fn page_batches(
        &self,
        device: &wgpu::Device,
        request: PageOutput<'_>,
        windows: &[Window],
        scratch: Option<&wgpu::Buffer>,
    ) -> io::Result<Vec<(wgpu::BindGroup, u32, u64)>> {
        let PageOutput {
            origins,
            spacing_ticks,
            destination,
            ..
        } = request;
        let direct = scratch.is_none();
        let stride = u64::from(self.samples_per_slot()) * SAMPLE_BYTES;
        let mut origins = origins.iter();
        // Prebuild all bindings before reserving the destination. A rejected
        // request cannot leave partially initialized tracked storage.
        windows
            .iter()
            .map(|window| {
                let first_sample = if direct { window.first_sample } else { 0 };
                let bytes = u64::from(window.pages) * stride;
                let jobs = (0..window.pages)
                    .zip(&mut origins)
                    .map(|(i, &origin)| GridJob {
                        origin,
                        spacing: spacing_ticks,
                        first_sample: first_sample + i * self.samples_per_slot(),
                    })
                    .collect::<Vec<_>>();
                let binding = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: scratch.unwrap_or_else(|| destination.buffer()),
                    offset: if direct { window.offset } else { 0 },
                    size: NonZeroU64::new(if direct { window.bytes } else { bytes }),
                });
                Ok((
                    self.bind_grid_jobs(device, &jobs, binding)?,
                    window.pages,
                    bytes,
                ))
            })
            .collect()
    }
}

/// A contiguous sequence of canonical lattice pages, independent of visual slots.
#[derive(Clone, Copy, Debug)]
pub struct PageOutput<'a> {
    /// Chart-space page origins in sixteenths of a metre.
    pub origins: &'a [[u32; 2]],
    /// Sample spacing in chart ticks.
    pub spacing_ticks: u32,
    /// Shared destination owner, with storage or copy destination usage.
    pub destination: &'a TrackedStorage,
    /// Byte offset, aligned to one terrain sample.
    pub offset: u64,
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
        let windows = plan_windows(144, 7, 144, &limits, true)?;
        let mut cursor = 144;
        for window in windows {
            assert_eq!(window.offset % 256, 0, "storage binding alignment");
            assert!(window.bytes <= 1024, "storage binding size limit");
            assert!(window.pages <= 2, "dispatch dimension limit");
            assert_eq!(
                window.offset + u64::from(window.first_sample) * SAMPLE_BYTES,
                cursor,
                "first sample starts exactly at the next page"
            );
            cursor += u64::from(window.pages) * 144;
            assert_eq!(
                window.offset + window.bytes,
                cursor,
                "binding ends with the final page"
            );
        }
        assert_eq!(cursor, 144 + 7 * 144, "all seven pages covered");
        assert!(
            plan_windows(240, 1, 1024, &limits, true).is_err(),
            "aligned binding prefix can make a page too large"
        );
        assert_eq!(
            plan_windows(240, 1, 1024, &limits, false)?.len(),
            1,
            "portable scratch has no destination prefix"
        );
        Ok(())
    }
}
