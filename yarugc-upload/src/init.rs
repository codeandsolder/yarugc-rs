// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Direct initialization from borrowed producer allocations.

use std::io;
use wgpu::BufferUsages as Usage;

const COPY_ALIGNMENT: usize = 4;
const _: () = assert!(
    wgpu::COPY_BUFFER_ALIGNMENT == COPY_ALIGNMENT as u64,
    "padding assumes a four-byte copy word"
);

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Initialize one GPU allocation from discontiguous borrowed byte slices.
///
/// Measure the exact extent, map once at creation, then write each chunk
/// directly into the mapped allocation. No intermediate concatenation or
/// host shadow is retained. The backend may still stage the data when the
/// final GPU memory is not host-visible. A final partial copy word is zeroed.
///
/// # Errors
/// Invalid buffer usage, size, inconsistent iterator extent or unavailable
/// mapped GPU storage. Empty payloads allocate an unmapped zero-sized buffer.
/// Binding-specific extent restrictions belong to the consumer.
#[track_caller]
pub fn init_from_chunks<'a>(
    device: &wgpu::Device,
    label: &str,
    usage: wgpu::BufferUsages,
    chunks: impl Iterator<Item = &'a [u8]> + Clone,
) -> io::Result<wgpu::Buffer> {
    let logical = chunks.clone().try_fold(0_usize, |total, chunk| {
        total
            .checked_add(chunk.len())
            .ok_or_else(|| invalid("GPU upload extent overflow"))
    })?;
    initialize_chunks_at(
        device,
        Some(label),
        usage,
        logical,
        chunks,
        crate::UploadSource::at(
            std::panic::Location::caller(),
            crate::UploadKind::Initialize,
        ),
    )
}

pub(crate) fn initialize_chunks_at<'a>(
    device: &wgpu::Device,
    label: Option<&str>,
    usage: wgpu::BufferUsages,
    logical: usize,
    mut chunks: impl Iterator<Item = &'a [u8]>,
    source: crate::UploadSource,
) -> io::Result<wgpu::Buffer> {
    let padded = logical
        .checked_next_multiple_of(COPY_ALIGNMENT)
        .ok_or_else(|| invalid("GPU upload alignment overflow"))?;
    let size = u64::try_from(padded).map_err(io::Error::other)?;
    let restricted_mapping = !device
        .features()
        .contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS)
        && ((usage.contains(Usage::MAP_READ)
            && !(Usage::MAP_READ | Usage::COPY_DST).contains(usage))
            || (usage.contains(Usage::MAP_WRITE)
                && !(Usage::MAP_WRITE | Usage::COPY_SRC).contains(usage)));
    let unsupported_acceleration = usage.intersects(Usage::BLAS_INPUT | Usage::TLAS_INPUT)
        && !device.features().intersects(
            wgpu::Features::EXPERIMENTAL_RAY_QUERY
                | wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES,
        );
    if usage.is_empty()
        || !Usage::all().contains(usage)
        || restricted_mapping
        || unsupported_acceleration
        || size > device.limits().max_buffer_size
    {
        return Err(invalid("invalid GPU buffer usage or size"));
    }
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label,
        size,
        usage,
        mapped_at_creation: logical != 0,
    });
    if logical == 0 {
        if chunks.any(|chunk| !chunk.is_empty()) {
            return Err(invalid(
                "GPU upload changed extent between sizing and initialization",
            ));
        }
        return Ok(buffer);
    }
    let mut view = buffer.get_mapped_range_mut(..).map_err(io::Error::other)?;
    let mut cursor = 0_usize;
    for chunk in chunks {
        let end = cursor
            .checked_add(chunk.len())
            .filter(|&end| end <= logical)
            .ok_or_else(|| {
                invalid("GPU upload changed extent between sizing and initialization")
            })?;
        if end != cursor {
            view.slice(cursor..end).copy_from_slice(chunk);
        }
        cursor = end;
    }
    if cursor != logical {
        return Err(invalid(
            "GPU upload changed extent between sizing and initialization",
        ));
    }
    if padded != logical {
        view.slice(logical..padded)
            .copy_from_slice(&[0; 3][..padded - logical]);
    }
    drop(view);
    buffer.unmap();
    crate::record(source, logical as u64, label);
    Ok(buffer)
}
