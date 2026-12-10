// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Verify that a host and its secondary window share one retained epoch.

use super::{Result, device_with_features};
use std::{
    num::{NonZeroU32, NonZeroUsize},
    time::Duration,
};
use yarugc_engine::{
    gpu_work::GpuContext,
    trace::{CaptureOptions, GpuPassTimestamps, TraceCapture},
    trace_scope,
};

fn encode_pass(encoder: &mut wgpu::CommandEncoder, capture: &TraceCapture, label: &'static str) {
    capture.with_gpu_frame(|frame| {
        let _pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            timestamp_writes: frame
                .and_then(|frame| frame.pass_timestamps(label))
                .map(GpuPassTimestamps::compute),
            ..Default::default()
        });
    });
}

fn submit_application(gpu: GpuContext<'_>, capture: &TraceCapture) -> Result<()> {
    trace_scope!("application CPU");
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    TraceCapture::encode_gpu(Some(capture), "application GPU", &mut encoder, |encoder| {
        TraceCapture::encode_gpu(Some(capture), "nested GPU", encoder, |encoder| {
            capture.with_gpu_frame(|frame| {
                let _pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    timestamp_writes: frame
                        .and_then(|frame| frame.pass_timestamps("application pass"))
                        .map(GpuPassTimestamps::compute),
                    ..Default::default()
                });
            });
        });
    });
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn host_and_overlay_share_direct_capture_epoch() -> Result<()> {
    let (adapter, device, queue) = device_with_features(
        wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
    )?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let options = CaptureOptions {
        bytes: NonZeroUsize::new(1024 * 1024).ok_or("memory budget")?,
        duration: Duration::from_secs(10),
        frames: NonZeroU32::new(3).ok_or("frame capacity")?,
        lanes: NonZeroUsize::new(2).ok_or("lane capacity")?,
        gpu_pairs: NonZeroU32::new(8).ok_or("query capacity")?,
    };
    let capture = TraceCapture::new(gpu, &adapter, options)?;
    let viewer = capture.clone();
    for epoch in 0..5 {
        submit_application(gpu, &capture)?;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            trace_scope!("overlay CPU");
            encode_pass(&mut encoder, &viewer, "overlay GPU");
        }
        let boundary = if epoch % 2 == 0 {
            let (_, boundary) =
                capture.submit_frame(yarugc_engine::gpu_work::Recording::new(encoder))?;
            boundary
        } else {
            let _ = yarugc_engine::upload::submit_commands(&queue, [encoder.finish()])?;
            capture.finish_frame()?
        }
        .ok_or("missing frame boundary")?;
        assert_eq!(
            boundary.epoch, epoch,
            "single host epoch per application and overlay"
        );
        let history = viewer.history();
        assert_eq!(
            history.frames().back().map(|frame| frame.epoch),
            Some(epoch),
            "viewer sees same CPU directory"
        );
        drop(history);
        let gpu_history = viewer.gpu_history().ok_or("missing GPU history")?;
        let block = gpu_history
            .frames()
            .next_back()
            .ok_or("missing device frame")?;
        assert_eq!(block.epoch, epoch, "CPU/GPU frame identity");
        let regions = u32::from(
            device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
        ) * 2;
        assert_eq!(
            block.records,
            2 + regions,
            "two submissions and nested regions in one epoch"
        );
        drop(gpu_history);
        assert!(
            capture.stats().allocated_bytes <= options.bytes.get() as u64,
            "physical budget"
        );
    }
    device.poll(wgpu::PollType::wait_indefinitely())?;
    assert_eq!(capture.history().frames().len(), 3, "bounded frame count");
    verify_pause_resume(gpu, &capture, &viewer)?;
    drop(viewer);
    verify_reconfiguration(gpu, &capture, options)
}

fn verify_pause_resume(
    gpu: GpuContext<'_>,
    capture: &TraceCapture,
    viewer: &TraceCapture,
) -> Result<()> {
    // The final paused boundary must publish both a full combiner batch
    // and its partial tail from a worker which has already exited.
    std::thread::scope(|threads| {
        threads
            .spawn(|| {
                for index in 0..37 {
                    trace_scope!("last worker frame");
                    std::hint::black_box(index);
                }
            })
            .join()
            .map_err(|_| "last trace worker panicked")
    })?;
    capture.set_recording(false)?;
    let flushed = capture
        .finish_frame()?
        .ok_or("flush last recording epoch")?;
    assert_eq!(
        capture
            .history()
            .blocks()
            .filter(|block| block.epoch == flushed.epoch)
            .map(|block| block.records)
            .sum::<u32>(),
        37,
        "paused boundary drains completed worker records exactly once"
    );
    let revision = capture.revision();
    for _ in 0..3 {
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encode_pass(&mut encoder, viewer, "paused pass");
        let (_, boundary) =
            capture.submit_frame(yarugc_engine::gpu_work::Recording::new(encoder))?;
        assert!(
            boundary.is_none() && capture.finish_frame()?.is_none(),
            "paused host boundaries are no-ops"
        );
    }
    assert_eq!(
        capture.revision(),
        revision,
        "paused snapshot remains stable"
    );
    capture.set_recording(true)?;
    submit_application(gpu, capture)?;
    let resumed = capture.finish_frame()?.ok_or("resumed frame")?;
    assert_eq!(
        resumed.epoch,
        flushed.epoch + 1,
        "resume advances exactly once"
    );
    Ok(())
}

fn verify_reconfiguration(
    gpu: GpuContext<'_>,
    capture: &TraceCapture,
    options: CaptureOptions,
) -> Result<()> {
    let generation = capture.generation();
    let retained = capture.history().frames().len();
    capture.reconfigure(CaptureOptions {
        duration: Duration::from_secs(20),
        ..options
    })?;
    assert_eq!(
        capture.generation(),
        generation,
        "duration-only change retains allocation"
    );
    assert_eq!(
        capture.history().frames().len(),
        retained,
        "duration-only change preserves retained frames"
    );
    let resized = CaptureOptions {
        bytes: NonZeroUsize::new(2 * 1024 * 1024).ok_or("resized budget")?,
        ..options
    };
    capture.reconfigure(resized)?;
    assert_eq!(
        capture.generation(),
        generation + 1,
        "physical resize invalidates bindings"
    );
    assert!(
        capture.history().frames().is_empty(),
        "old ring data cannot survive physical replacement"
    );
    assert!(capture.recording(), "resize preserves recording state");
    submit_application(gpu, capture)?;
    assert_eq!(
        capture.finish_frame()?.ok_or("new frame")?.epoch,
        0,
        "new physical ring begins a new epoch"
    );
    assert!(
        capture.stats().allocated_bytes <= resized.bytes.get() as u64,
        "new physical ceiling"
    );
    capture.set_recording(false)?;
    capture.reconfigure(options)?;
    assert!(!capture.recording(), "resize preserves paused state");
    assert!(
        capture.finish_frame()?.is_none(),
        "paused replacement does not manufacture frames"
    );
    gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}
