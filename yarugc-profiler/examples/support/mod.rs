// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Explicit diagnostic verification for examples, outside measured rendering.

use anyhow::{Context, Result};
use yarugc_engine::{
    gpu_work::GpuContext,
    readback::PendingMap,
    trace::{GpuInterval, TraceCapture, scope_info},
};

#[expect(
    clippy::redundant_pub_crate,
    reason = "Internal example helpers must remain crate-visible under unreachable_pub."
)]
pub(crate) fn gpu_intervals(
    gpu: GpuContext<'_>,
    capture: &TraceCapture,
    epoch: u64,
) -> Result<Vec<GpuInterval>> {
    let history = capture
        .gpu_history()
        .context("missing device timestamp ring")?;
    let block = history
        .frames()
        .find(|block| block.epoch == epoch)
        .context("missing GPU frame")?;
    if block.records == 0 {
        return Ok(Vec::new());
    }
    let stride = size_of::<GpuInterval>() as u64;
    let size = u64::from(block.records) * stride;
    let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("example GPU interval verification"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_buffer_to_buffer(
        history.buffer(),
        u64::from(block.first_record) * stride,
        &staging,
        0,
        size,
    );
    gpu.queue.submit([encoder.finish()]);
    Ok(
        PendingMap::begin(&staging, 0..size)?.wait(gpu.device, |bytes| {
            bytes
                .as_chunks::<{ size_of::<GpuInterval>() }>()
                .0
                .iter()
                .map(|record| bytemuck::pod_read_unaligned(record))
                .collect()
        })?,
    )
}

#[expect(
    clippy::redundant_pub_crate,
    reason = "Internal example helpers must remain crate-visible under unreachable_pub."
)]
pub(crate) fn named_interval(intervals: &[GpuInterval], name: &str) -> Option<GpuInterval> {
    intervals
        .iter()
        .copied()
        .find(|event| scope_info(event.scope_id).is_some_and(|site| site.name == name))
}
