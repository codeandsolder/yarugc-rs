// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Verify device-resident GPU timestamps and history reuse.

use super::{Result, device_with_features};
use std::num::NonZeroU32;
use yarugc_engine::{
    gpu_work::GpuContext,
    readback::PendingMap,
    trace::{GpuInterval, GpuPassTimestamps, GpuTraceRing, TraceRecorder},
};

pub(super) fn capture(
    gpu: GpuContext<'_>,
    ring: &mut GpuTraceRing,
    epoch: u64,
    overflow: bool,
) -> Result<()> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let mut frame = ring.begin_frame(epoch)?;
    frame.encode_scope("GPU outer region", &mut encoder, |frame, encoder| {
        for _ in 0..2 {
            let _pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                timestamp_writes: frame
                    .pass_timestamps("GPU nested pass")
                    .map(GpuPassTimestamps::compute),
                ..Default::default()
            });
        }
    });
    if overflow {
        for _ in 0..3 {
            let _pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                timestamp_writes: frame
                    .pass_timestamps("GPU overflow pass")
                    .map(GpuPassTimestamps::compute),
                ..Default::default()
            });
        }
    }
    let resolved = frame.resolve(gpu.queue, &mut encoder)?;
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    resolved.publish_after_submit();
    Ok(())
}

pub(super) fn readback(gpu: GpuContext<'_>, ring: &GpuTraceRing) -> Result<Vec<GpuInterval>> {
    let size = ring.buffer().size();
    let output = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("GPU timestamp diagnostic readback"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_buffer_to_buffer(ring.buffer(), 0, &output, 0, size);
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    Ok(
        PendingMap::begin(&output, 0..size)?.wait(gpu.device, |bytes| {
            let (records, remainder) = bytes.as_chunks::<{ size_of::<GpuInterval>() }>();
            assert!(
                remainder.is_empty(),
                "readback contains only complete GPU intervals"
            );
            records
                .iter()
                .map(|record| bytemuck::pod_read_unaligned(record))
                .collect()
        })?,
    )
}

fn exercise(gpu: GpuContext<'_>) -> Result<()> {
    let mut ring = GpuTraceRing::new(
        gpu,
        NonZeroU32::new(2).unwrap_or(NonZeroU32::MIN),
        NonZeroU32::new(4).unwrap_or(NonZeroU32::MIN),
    )?;
    let encoder_timestamps = gpu
        .device
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);
    let count = if encoder_timestamps { 3 } else { 2 };
    for epoch in 0..5 {
        // Queue multiple frames without polling or collecting any timestamps.
        capture(gpu, &mut ring, epoch, epoch == 3)?;
    }
    assert_eq!(
        ring.frames().map(|block| block.epoch).collect::<Vec<_>>(),
        [3, 4],
        "bounded modulo history"
    );
    verify_resolved_frames(gpu, &ring, encoder_timestamps, count)?;
    // Empty frames advance retention but do not expose stale slot data.
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let empty = ring.begin_frame(5)?.resolve(gpu.queue, &mut encoder)?;
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    empty.publish_after_submit();
    assert_eq!(
        ring.frames()
            .next_back()
            .ok_or("missing empty frame")?
            .records,
        0,
        "empty frame cannot expose old ticks"
    );
    ring.expire_before(6);
    assert_eq!(
        ring.frames().len(),
        0,
        "CPU retention can expire GPU directory"
    );
    Ok(())
}

fn verify_resolved_frames(
    gpu: GpuContext<'_>,
    ring: &GpuTraceRing,
    encoder_timestamps: bool,
    count: u32,
) -> Result<()> {
    let records = readback(gpu, ring)?;
    let mut nested_id = None;
    let mut outer_id = None;
    let _ = TraceRecorder::visit_scopes_since(0, |site| {
        if site.name == "GPU nested pass" {
            nested_id = Some(site.id);
        }
        if site.name == "GPU outer region" {
            outer_id = Some(site.id);
        }
    });
    for block in ring.frames() {
        let start = block.first_record as usize;
        let intervals = &records[start..start + block.records as usize];
        let summary = records[block.summary_record as usize];
        assert_eq!(
            block.records,
            if block.epoch == 3 { 4 } else { count },
            "bounded reservations"
        );
        assert_eq!(
            block.omitted,
            if block.epoch == 3 {
                u64::from(count - 1)
            } else {
                0
            },
            "overflow accounted"
        );
        assert_eq!(
            summary.scope_id, block.records,
            "all real query pairs resolved"
        );
        assert_eq!(
            summary.start_tick,
            intervals
                .iter()
                .map(|event| event.start_tick)
                .min()
                .ok_or("missing timestamps")?,
            "GPU summary minimum"
        );
        assert_eq!(
            summary.end_tick,
            intervals
                .iter()
                .map(|event| event.end_tick)
                .max()
                .ok_or("missing timestamps")?,
            "GPU summary maximum"
        );
        assert!(
            intervals
                .iter()
                .all(|event| event.start_tick <= event.end_tick),
            "nonnegative exact tick intervals"
        );
        let nested = intervals
            .iter()
            .filter(|event| Some(event.scope_id) == nested_id)
            .collect::<Vec<_>>();
        assert_eq!(nested.len(), 2, "both passes share stable callsite ID");
        assert!(
            nested
                .iter()
                .all(|event| event.depth == u32::from(encoder_timestamps)),
            "nesting depends on actual supported regions"
        );
        if encoder_timestamps {
            assert_eq!(Some(intervals[0].scope_id), outer_id, "outer region");
            assert!(
                nested
                    .iter()
                    .all(|event| event.start_tick >= intervals[0].start_tick
                        && event.end_tick <= intervals[0].end_tick),
                "pass timestamps within outer encoder region"
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires GPU timestamp support"]
fn gpu_timestamps_stay_resident() -> Result<()> {
    let (_, device, queue) = device_with_features(
        wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
    )?;
    exercise(GpuContext {
        device: &device,
        queue: &queue,
    })?;
    // Explicit pass-only device exercises portable timestamp path.
    let (_, device, queue) = device_with_features(wgpu::Features::TIMESTAMP_QUERY)?;
    exercise(GpuContext {
        device: &device,
        queue: &queue,
    })
}
