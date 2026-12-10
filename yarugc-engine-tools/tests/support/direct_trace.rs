// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Verify direct per-thread GPU recording and retained ownership.

use super::{Result, device};
use std::{num::NonZeroUsize, sync::mpsc, time::Duration};
use yarugc_engine::{
    readback::PendingMap,
    trace::{FrameBoundary, Interval, RecorderConfig, TraceChunk, TraceHistory, TraceRecorder},
    trace_scope, trace_scope_guard,
    upload::LeasePlacement,
};

fn nz(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap_or(NonZeroUsize::MIN)
}

fn config(placement: LeasePlacement) -> RecorderConfig {
    RecorderConfig {
        records_per_slot: nz(4),
        slots_per_lane: nz(if placement == LeasePlacement::Shared {
            4
        } else {
            3
        }),
        max_lanes: nz(3),
        placement,
    }
}

fn close_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    recorder: &mut TraceRecorder,
    history: &mut TraceHistory,
    chunks: &mut Vec<TraceChunk>,
) -> Result<FrameBoundary> {
    let boundary = recorder.finish_frame(chunks);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    history.ingest(device, &mut encoder, boundary, chunks)?;
    assert!(chunks.is_empty(), "history consumed ownership");
    let _ = yarugc_engine::upload::submit_commands(queue, [encoder.finish()])?;
    history.retire_after_submit();
    // Only tests wait for deterministic verification. The application polls.
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(boundary)
}

#[derive(Debug)]
struct Snapshot {
    lane: u32,
    epoch: u64,
    intervals: Vec<Interval>,
}

fn snapshots(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    history: &TraceHistory,
) -> Result<Vec<Snapshot>> {
    let size = u64::try_from(history.bytes())?;
    if size == 0 {
        return Ok(Vec::new());
    }
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("direct trace diagnostic readback"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let mut offset = 0;
    for block in history.blocks() {
        let bytes = u64::from(block.records) * size_of::<Interval>() as u64;
        encoder.copy_buffer_to_buffer(
            block.buffer,
            u64::from(block.first_record) * size_of::<Interval>() as u64,
            &output,
            offset,
            bytes,
        );
        offset += bytes;
    }
    assert_eq!(offset, size, "directory accounts every GPU interval");
    let _ = yarugc_engine::upload::submit_commands(queue, [encoder.finish()])?;
    let bytes = PendingMap::begin(&output, 0..size)?.wait(device, <[u8]>::to_vec)?;
    let (records, remainder) = bytes.as_chunks::<{ size_of::<Interval>() }>();
    assert!(
        remainder.is_empty(),
        "readback contains only complete intervals"
    );
    let mut records = records.iter();
    Ok(history
        .blocks()
        .map(|block| Snapshot {
            lane: block.lane,
            epoch: block.epoch,
            intervals: records
                .by_ref()
                .take(block.records as usize)
                .map(|record| bytemuck::pod_read_unaligned(record))
                .collect(),
        })
        .collect())
}

fn scope_id(name: &str) -> Result<u32> {
    let mut id = None;
    let _ = TraceRecorder::visit_scopes_since(0, |site| {
        if site.name == name {
            id = Some(site.id);
        }
    });
    Ok(id.ok_or("missing callsite metadata")?)
}

fn overflowing_worker() {
    for index in 0..6 {
        trace_scope!("overflow work");
        std::hint::black_box(index);
    }
}

fn cross_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    recorder: &mut TraceRecorder,
    history: &mut TraceHistory,
    chunks: &mut Vec<TraceChunk>,
) -> Result<FrameBoundary> {
    std::thread::scope(|threads| {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = threads.spawn(move || {
            trace_scope!("cross frame");
            {
                trace_scope!("inner before boundary");
                std::hint::black_box(123);
            }
            ready_tx.send(())?;
            release_rx.recv()?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        });
        ready_rx.recv()?;
        threads
            .spawn(overflowing_worker)
            .join()
            .map_err(|_| "overflow worker panicked")?;
        let first = close_frame(device, queue, recorder, history, chunks)?;
        assert_eq!(
            first.omitted, 2,
            "one full fixed-size slot accounts overflow"
        );
        let initial = snapshots(device, queue, history)?;
        let inner = scope_id("inner before boundary")?;
        let overflow = scope_id("overflow work")?;
        assert_eq!(initial.len(), 2, "distinct lanes have their own buffers");
        assert_ne!(
            initial[0].lane, initial[1].lane,
            "distinct thread identities"
        );
        assert!(
            initial.iter().all(|block| block.epoch == first.epoch),
            "original frame retained"
        );
        assert_eq!(
            initial
                .iter()
                .map(|block| block.intervals.len())
                .sum::<usize>(),
            5,
            "closed scopes only"
        );
        assert!(
            initial
                .iter()
                .flat_map(|block| &block.intervals)
                .any(|event| event.scope_id == inner && event.depth == 1),
            "nested scope visible before outer exits"
        );
        assert_eq!(
            initial
                .iter()
                .flat_map(|block| &block.intervals)
                .filter(|event| event.scope_id == overflow)
                .count(),
            4,
            "bounded producer writes"
        );
        release_tx.send(())?;
        worker.join().map_err(|_| "cross-frame worker panicked")??;
        Ok(first)
    })
}

fn verify_crossing(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    history: &TraceHistory,
    first: FrameBoundary,
    second: FrameBoundary,
) -> Result<()> {
    let crossing = scope_id("cross frame")?;
    let inner = scope_id("inner before boundary")?;
    let snapshot = snapshots(device, queue, history)?;
    let (lane, event) = snapshot
        .iter()
        .filter(|block| block.epoch == second.epoch)
        .find_map(|block| {
            block
                .intervals
                .iter()
                .find(|event| event.scope_id == crossing)
                .map(|event| (block.lane, event))
        })
        .ok_or("missing cross-frame scope")?;
    assert_eq!(event.depth, 0, "outer scope remains depth zero");
    assert!(
        event.start_ns <= first.cpu[1] && event.end_ns >= first.cpu[1],
        "scope retains actual timestamps across the boundary"
    );
    assert!(
        snapshot
            .iter()
            .filter(|block| block.epoch == first.epoch && block.lane == lane)
            .flat_map(|block| &block.intervals)
            .any(|event| event.scope_id == inner),
        "nested scope retains lane identity"
    );
    Ok(())
}

fn exercise(device: &wgpu::Device, queue: &wgpu::Queue, placement: LeasePlacement) -> Result<()> {
    let config = config(placement);
    let mut recorder = TraceRecorder::new(device, config)?;
    let mut history = TraceHistory::new(device, config, nz(2), Duration::from_secs(60))?;
    let mut chunks = Vec::new();
    let first = cross_frame(device, queue, &mut recorder, &mut history, &mut chunks)?;
    let second = close_frame(device, queue, &mut recorder, &mut history, &mut chunks)?;
    verify_crossing(device, queue, &history, first, second)?;
    let third = close_frame(device, queue, &mut recorder, &mut history, &mut chunks)?;
    assert_eq!(
        history.frames().front().map(|frame| frame.epoch),
        Some(second.epoch),
        "oldest epoch expires"
    );
    assert!(
        history.blocks().all(|block| block.epoch >= second.epoch),
        "expired shared or device slot leaves directory"
    );
    assert_eq!(
        history.bytes(),
        size_of::<Interval>(),
        "logical occupancy excludes expired records"
    );
    assert_eq!(
        history.device_bytes() == 0,
        placement == LeasePlacement::Shared,
        "shared history never allocates a VRAM mirror"
    );

    let old = trace_scope_guard!("across pause");
    recorder.set_recording(false);
    {
        trace_scope!("disabled scope");
        std::hint::black_box(0);
    }
    recorder.set_recording(true);
    drop(old);
    {
        trace_scope!("after resume");
        std::hint::black_box(1);
    }
    let fourth = close_frame(device, queue, &mut recorder, &mut history, &mut chunks)?;
    assert_eq!(
        fourth.epoch,
        third.epoch + 1,
        "frame identity remains monotonic"
    );
    let after_resume = scope_id("after resume")?;
    let snapshot = snapshots(device, queue, &history)?;
    assert_eq!(
        snapshot
            .iter()
            .map(|block| block.intervals.len())
            .sum::<usize>(),
        1,
        "no stale pause generation"
    );
    assert_eq!(
        snapshot[0].intervals[0].scope_id, after_resume,
        "only new scope recorded"
    );
    assert_eq!(snapshot[0].intervals[0].depth, 0, "pause resets nesting");

    // Repeatedly publish more than either ring's capacity and verify that
    // modulo reuse never exposes an old record or fails due to ownership.
    for index in 0..8 {
        {
            trace_scope!("recycled frame");
            std::hint::black_box(index);
        }
        let boundary = close_frame(device, queue, &mut recorder, &mut history, &mut chunks)?;
        assert_eq!(
            boundary.omitted, 0,
            "reclaimed slots sustain continuous recording"
        );
        assert_eq!(history.frames().len(), 2, "fixed retention");
    }
    drop(recorder);
    let recycled = scope_id("recycled frame")?;
    let snapshot = snapshots(device, queue, &history)?;
    assert_eq!(snapshot.len(), 2, "two retained epochs of one lane");
    assert!(
        snapshot
            .iter()
            .flat_map(|block| &block.intervals)
            .all(|event| event.scope_id == recycled),
        "no stale ring contents"
    );
    history.clear_after_submit();
    assert_eq!(history.bytes(), 0, "clear retires retained leases");
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}

fn exercise_batch(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    placement: LeasePlacement,
) -> Result<()> {
    // Includes complete write batches and a partial tail in an intentionally
    // non-aligned slot. The original small-ring test covers shorter slots.
    let config = RecorderConfig {
        records_per_slot: nz(37),
        max_lanes: nz(1),
        ..config(placement)
    };
    let mut recorder = TraceRecorder::new(device, config)?;
    let mut history = TraceHistory::new(device, config, nz(2), Duration::from_secs(60))?;
    let mut chunks = Vec::new();
    for count in [1_usize, 16, 17, 39, 3, 37] {
        for index in 0..count {
            let outer = trace_scope_guard!("batched scope");
            if index % 2 == 0 {
                trace_scope!("batched nested scope");
                std::hint::black_box(index);
            }
            drop(outer);
        }
        let admitted = (count + count.div_ceil(2)).min(37);
        let boundary = close_frame(device, queue, &mut recorder, &mut history, &mut chunks)?;
        assert_eq!(
            boundary.omitted,
            (count + count.div_ceil(2) - admitted) as u64,
            "batch capacity is exact"
        );
        let snapshot = snapshots(device, queue, &history)?;
        let records = &snapshot
            .last()
            .ok_or("missing batched interval block")?
            .intervals;
        assert_eq!(
            records.len(),
            admitted,
            "full batches and partial tails retained"
        );
        let outer_id = scope_id("batched scope")?;
        let inner_id = scope_id("batched nested scope")?;
        let expected = (0..count)
            .flat_map(|index| {
                (index % 2 == 0)
                    .then_some((inner_id, 1))
                    .into_iter()
                    .chain([(outer_id, 0)])
            })
            .take(admitted);
        assert!(
            records
                .iter()
                .map(|event| (event.scope_id, event.depth))
                .eq(expected),
            "exact producer completion order across batch boundaries"
        );
        assert!(
            records
                .windows(2)
                .all(|pair| pair[0].end_ns <= pair[1].end_ns),
            "timestamps preserve completion ordering"
        );
    }
    drop(recorder);
    history.clear_after_submit();
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn direct_trace_recording_retains_and_recycles() -> Result<()> {
    let (adapter, device, queue) = device()?;
    exercise(&device, &queue, LeasePlacement::Staging)?;
    exercise_batch(&device, &queue, LeasePlacement::Staging)?;
    if LeasePlacement::for_device(&adapter, &device) == LeasePlacement::Shared {
        exercise(&device, &queue, LeasePlacement::Shared)?;
        exercise_batch(&device, &queue, LeasePlacement::Shared)?;
    }
    Ok(())
}
