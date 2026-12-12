// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

#![recursion_limit = "256"]

//! Hardware contract for the shared streaming-memory ownership ring.

use std::{error::Error, num::NonZeroUsize};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
use yarugc_engine::{
    readback::PendingMap,
    upload::{LeasePlacement, PublishedLease, WriteRing},
};

const SLOT_BYTES: usize = 16;

fn ring(device: &wgpu::Device, placement: LeasePlacement) -> Result<WriteRing> {
    Ok(WriteRing::new(
        device,
        "lease contract",
        placement,
        wgpu::BufferUsages::STORAGE,
        SLOT_BYTES,
        NonZeroUsize::new(3).unwrap_or(NonZeroUsize::MIN),
    )?)
}

fn producer(ring: &mut WriteRing, value: u32) -> Result<PublishedLease> {
    let mut lease = ring.try_acquire()?.ok_or("ring exhausted")?;
    // This is the ordinary producer hot path. The final byte intentionally
    // needs copy-word padding. A failed append cannot advance the cursor.
    assert!(lease.push(&[value, value + 1, value + 2]), "record fits");
    assert!(lease.append(&[0x5a]), "partial final word fits");
    assert!(!lease.append(&[0; 4]), "full slot returns backpressure");
    assert_eq!(lease.len(), 13, "failed append leaves length unchanged");
    Ok(lease.publish().ok_or("missing published lease")?)
}

fn readback(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    leases: &[PublishedLease],
) -> Result<Vec<u8>> {
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("lease verification"),
        size: u64::try_from(SLOT_BYTES * leases.len())?,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    for (index, lease) in leases.iter().enumerate() {
        lease.copy_to(&mut encoder, &output, u64::try_from(index * SLOT_BYTES)?)?;
    }
    let _ = yarugc_engine::upload::submit_commands(queue, [encoder.finish()])?;
    Ok(PendingMap::begin(&output, 0..output.size())?.wait(device, <[u8]>::to_vec)?)
}

fn exercise(device: &wgpu::Device, queue: &wgpu::Queue, placement: LeasePlacement) -> Result<()> {
    let mut ring = ring(device, placement)?;
    assert_eq!(
        ring.allocated_bytes(),
        3 * SLOT_BYTES,
        "fixed allocation budget"
    );
    // Discarding an unpublished write does not unmap or lose the slot.
    {
        let mut unused = ring.try_acquire()?.ok_or("empty ring")?;
        assert!(unused.append(&[0xff; SLOT_BYTES]), "fill discarded slot");
        drop(unused);
    }
    let published = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                (0..3)
                    .map(|i| producer(&mut ring, i * 10))
                    .collect::<Result<Vec<_>>>()
            })
            .join()
            .map_err(|_| "producer panicked")?
    })?;
    assert!(
        ring.try_acquire()?.is_none(),
        "retained leases cannot be overwritten"
    );
    let bytes = readback(device, queue, &published)?;
    let (slots, remainder) = bytes.as_chunks::<SLOT_BYTES>();
    assert!(
        remainder.is_empty(),
        "readback contains only complete slots"
    );
    for (index, chunk) in slots.iter().enumerate() {
        let value = u32::try_from(index)? * 10;
        assert_eq!(
            &chunk[..12],
            bytemuck::bytes_of(&[value, value + 1, value + 2]),
            "direct mapped records survive submission"
        );
        assert_eq!(
            &chunk[12..],
            &[0x5a, 0, 0, 0],
            "copy padding does not expose stale bytes"
        );
    }
    // Shared history can remain GPU-owned over several submissions.
    assert_eq!(
        readback(device, queue, &published)?,
        bytes,
        "retained buffers remain readable"
    );
    for lease in published {
        lease.retire();
    }
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let reused = producer(&mut ring, 100)?;
    let bytes = readback(device, queue, std::slice::from_ref(&reused))?;
    assert_eq!(
        &bytes[..12],
        bytemuck::bytes_of(&[100_u32, 101, 102]),
        "remapped slot is writable"
    );
    reused.retire();
    device.poll(wgpu::PollType::wait_indefinitely())?;
    assert_eq!(
        ring.failed_slots(),
        0,
        "successful remaps recycle all slots"
    );
    // A caller which abandons a published lease without a known last
    // submission forfeits that slot. It must not be handed to the CPU.
    drop(producer(&mut ring, 200)?);
    assert_eq!(ring.failed_slots(), 1, "abandoned device lease quarantined");
    Ok(())
}

fn device() -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    device_with_features(wgpu::Features::empty())
}

fn device_with_features(
    features: wgpu::Features,
) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    device_with_trace_arrays(features, false)
}

fn device_with_trace_arrays(
    features: wgpu::Features,
    arrays: bool,
) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let mut required_features =
        LeasePlacement::optional_features(&adapter) | (features & adapter.features());
    let mut required_limits = wgpu::Limits::default();
    if arrays {
        required_features |= yarugc_engine::trace::TraceCapture::optional_features(&adapter);
        yarugc_engine::trace::TraceCapture::configure_limits(&adapter, &mut required_limits);
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features,
        required_limits,
        ..Default::default()
    }))?;
    Ok((adapter, device, queue))
}

#[path = "support/upload_telemetry.rs"]
mod upload_telemetry;

#[path = "support/upload_failure.rs"]
mod upload_failure;

#[path = "support/resident_physics.rs"]
mod resident_physics;

#[path = "support/inspection.rs"]
mod inspection;

#[path = "support/direct_trace.rs"]
mod direct_trace;
#[path = "support/gpu_trace.rs"]
mod gpu_trace;
#[path = "support/trace_geometry.rs"]
mod trace_geometry;
#[path = "support/trace_session.rs"]
mod trace_session;

#[test]
#[ignore = "requires a working wgpu adapter"]
fn rotating_mapped_memory_ownership() -> Result<()> {
    let (adapter, device, queue) = device()?;
    exercise(&device, &queue, LeasePlacement::Staging)?;
    if LeasePlacement::for_device(&adapter, &device) == LeasePlacement::Shared {
        exercise(&device, &queue, LeasePlacement::Shared)?;
    }
    Ok(())
}
