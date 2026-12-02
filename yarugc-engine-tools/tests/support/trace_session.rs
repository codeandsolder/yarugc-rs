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

fn submit_pass(gpu: GpuContext<'_>, capture: &TraceCapture, label: &'static str) {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    capture.with_gpu_frame(|frame| {
        let _pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            timestamp_writes: frame
                .and_then(|frame| frame.pass_timestamps(label))
                .map(GpuPassTimestamps::compute),
            ..Default::default()
        });
    });
    gpu.queue.submit([encoder.finish()]);
}

fn submit_application(gpu: GpuContext<'_>, capture: &TraceCapture) {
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
    gpu.queue.submit([encoder.finish()]);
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
        submit_application(gpu, &capture);
        {
            trace_scope!("overlay CPU");
            submit_pass(gpu, &viewer, "overlay GPU");
        }
        let boundary = capture.finish_frame()?.ok_or("missing frame boundary")?;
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
        assert!(
            capture.stats().allocated_bytes <= options.bytes.get() as u64,
            "physical budget"
        );
    }
    device.poll(wgpu::PollType::wait_indefinitely())?;
    assert_eq!(capture.history().frames().len(), 3, "bounded frame count");
    capture.set_recording(false)?;
    let flushed = capture
        .finish_frame()?
        .ok_or("flush last recording epoch")?;
    let revision = capture.revision();
    for _ in 0..3 {
        submit_pass(gpu, &viewer, "paused pass");
        assert!(
            capture.finish_frame()?.is_none(),
            "paused host boundaries are no-ops"
        );
    }
    assert_eq!(
        capture.revision(),
        revision,
        "paused snapshot remains stable"
    );
    capture.set_recording(true)?;
    submit_application(gpu, &capture);
    let resumed = capture.finish_frame()?.ok_or("resumed frame")?;
    assert_eq!(
        resumed.epoch,
        flushed.epoch + 1,
        "resume advances exactly once"
    );
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}
