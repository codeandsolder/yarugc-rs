// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Direct initialization from borrowed producer allocations.

use anyhow::{Context, Result, ensure};

const _: () = assert!(
    wgpu::COPY_BUFFER_ALIGNMENT == 4,
    "padding assumes a four-byte copy word"
);

/// Initialize one GPU allocation from discontiguous borrowed byte slices.
///
/// Measure the exact extent, map once at creation, then write each chunk
/// directly into the mapped allocation. No intermediate concatenation or
/// host shadow is retained. The backend may still stage the data when the
/// final GPU memory is not host-visible. A final partial copy word is zeroed.
///
/// # Errors
/// Rejects empty payloads, mapping usages, overflow and insufficient device
/// limits. The cloned iterator must describe the same extent as the original.
#[track_caller]
pub fn init_from_chunks<'a>(
    device: &wgpu::Device,
    label: &str,
    usage: wgpu::BufferUsages,
    chunks: impl Iterator<Item = &'a [u8]> + Clone,
) -> Result<wgpu::Buffer> {
    ensure!(
        !usage.is_empty()
            && !usage.intersects(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::MAP_WRITE),
        "invalid initialized GPU buffer usage"
    );
    let logical = chunks.clone().try_fold(0_usize, |total, chunk| {
        total
            .checked_add(chunk.len())
            .context("GPU upload extent overflow")
    })?;
    ensure!(logical > 0, "empty GPU upload");
    let alignment = usize::try_from(wgpu::COPY_BUFFER_ALIGNMENT)?;
    let padded = logical
        .checked_next_multiple_of(alignment)
        .context("GPU upload alignment overflow")?;
    let size = u64::try_from(padded)?;
    let limits = device.limits();
    ensure!(
        size <= limits.max_buffer_size
            && (!usage.contains(wgpu::BufferUsages::STORAGE)
                || size <= limits.max_storage_buffer_binding_size)
            && (!usage.contains(wgpu::BufferUsages::UNIFORM)
                || size <= limits.max_uniform_buffer_binding_size),
        "initialized GPU buffer exceeds device limits"
    );
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: true,
    });
    let mut view = buffer.get_mapped_range_mut(..)?;
    let mut cursor = 0_usize;
    for chunk in chunks {
        let end = cursor
            .checked_add(chunk.len())
            .filter(|&end| end <= logical)
            .context("GPU upload changed extent between sizing and initialization")?;
        if end != cursor {
            view.slice(cursor..end).copy_from_slice(chunk);
        }
        cursor = end;
    }
    ensure!(
        cursor == logical,
        "GPU upload changed extent between sizing and initialization"
    );
    if padded != logical {
        view.slice(logical..padded)
            .copy_from_slice(&[0; 3][..padded - logical]);
    }
    drop(view);
    buffer.unmap();
    crate::record(
        crate::UploadSource::at(
            std::panic::Location::caller(),
            crate::UploadKind::Initialize,
        ),
        logical as u64,
        Some(label),
    );
    Ok(buffer)
}
