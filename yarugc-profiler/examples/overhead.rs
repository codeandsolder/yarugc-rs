// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Measure capture overhead with real multithreaded frame-shaped workloads.
//! Run in release mode on an otherwise idle machine.

#[path = "support/adapter.rs"]
mod adapter;

use anyhow::{Context, Result};
use std::{
    num::{NonZeroU32, NonZeroUsize},
    sync::Barrier,
    time::{Duration, Instant},
};
use yarugc_engine::{
    buffer::LeasePlacement,
    device::NativeInstance,
    gpu_work::GpuContext,
    trace::{CaptureOptions, TraceCapture, prepare_thread},
    trace_scope,
};

const FRAMES: u32 = 120;

#[derive(Debug)]
struct Measurement {
    work: Duration,
    worker_work: Duration,
    handoff: Duration,
    bytes: u64,
    omitted: u64,
}

fn measure(
    gpu: GpuContext<'_>,
    adapter: &wgpu::Adapter,
    threads: usize,
    scopes: u32,
    enabled: bool,
) -> Result<Measurement> {
    let capture = TraceCapture::new(
        gpu,
        adapter,
        CaptureOptions {
            frames: NonZeroU32::new(FRAMES).context("frame count")?,
            lanes: NonZeroUsize::new(threads).context("lane count")?,
            ..CaptureOptions::default()
        },
    )?;
    if !enabled {
        capture.set_recording(false)?;
        capture.finish_frame()?;
    }
    let barrier = Barrier::new(threads + 1);
    let mut work = Duration::ZERO;
    let mut handoff = Duration::ZERO;
    let mut error = None;
    let worker_work = std::thread::scope(|group| -> Result<Duration> {
        let mut workers = Vec::with_capacity(threads);
        for _ in 0..threads {
            let barrier = &barrier;
            workers.push(group.spawn(move || {
                let mut active = Duration::ZERO;
                if enabled {
                    let _prepared = prepare_thread();
                }
                barrier.wait();
                for _ in 0..FRAMES {
                    barrier.wait();
                    let start = Instant::now();
                    {
                        trace_scope!("Worker frame");
                        for item in 0..scopes {
                            trace_scope!("Task");
                            std::hint::black_box(item.wrapping_mul(17));
                        }
                    }
                    active += start.elapsed();
                    barrier.wait();
                }
                active
            }));
        }
        // Exclude one-time lane allocation from the measured steady state.
        barrier.wait();
        for _ in 0..FRAMES {
            let start = Instant::now();
            barrier.wait();
            barrier.wait();
            work += start.elapsed();
            let start = Instant::now();
            if let Err(failure) = capture.finish_frame() {
                error.get_or_insert(failure);
            }
            handoff += start.elapsed();
            // The benchmark isolates recording and handoff, rather than
            // queue backlog. Complete remaps outside measured work.
            if let Err(failure) = gpu.device.poll(wgpu::PollType::wait_indefinitely()) {
                error.get_or_insert_with(|| failure.into());
            }
        }
        workers
            .into_iter()
            .try_fold(Duration::ZERO, |total, worker| {
                Ok(total
                    + worker
                        .join()
                        .map_err(|_| anyhow::anyhow!("capture benchmark worker panicked"))?)
            })
    })?;
    if let Some(error) = error {
        return Err(error);
    }
    let stats = capture.stats();
    Ok(Measurement {
        work,
        worker_work,
        handoff,
        bytes: stats.retained_bytes,
        omitted: stats.omitted_cpu,
    })
}

fn adapter_name() -> Result<Option<String>> {
    let mut args = std::env::args().skip(1);
    let Some(flag) = args.next() else {
        return Ok(None);
    };
    anyhow::ensure!(flag == "--adapter", "unknown option: {flag}");
    let name = args.next().context("missing adapter name")?;
    anyhow::ensure!(args.next().is_none(), "unexpected extra option");
    Ok(Some(name))
}

fn main() -> Result<()> {
    let name = adapter_name()?;
    let instance = NativeInstance::new(wgpu::Backends::VULKAN);
    let adapter = adapter::select(&instance, name.as_deref(), None, wgpu::Features::empty())?;
    // CPU-only recorder benchmark, with the appropriate host memory placement.
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: LeasePlacement::optional_features(&adapter),
        ..Default::default()
    }))?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    #[expect(
        clippy::print_stdout,
        reason = "Identify the actual device and memory placement used by the benchmark."
    )]
    {
        println!(
            "CAPTURE_BENCH adapter={} placement={:?}",
            adapter.get_info().name,
            LeasePlacement::for_device(&adapter, &device)
        );
    }
    for threads in [1, 4, 16] {
        for scopes in [64, 512] {
            let disabled = measure(gpu, &adapter, threads, scopes, false)?;
            let enabled = measure(gpu, &adapter, threads, scopes, true)?;
            let scopes_per_frame = u32::try_from(threads)?
                .checked_mul(scopes + 1)
                .context("scope count")?;
            let work_delta = enabled.work.saturating_sub(disabled.work) / FRAMES;
            let handoff_delta = enabled.handoff.saturating_sub(disabled.handoff) / FRAMES;
            let active_delta = enabled
                .worker_work
                .saturating_sub(disabled.worker_work)
                .as_nanos()
                / (u128::from(FRAMES) * u128::from(scopes_per_frame));
            #[expect(
                clippy::print_stdout,
                reason = "The executable reports measured profiling cost."
            )]
            {
                println!(
                    "{threads} threads, {scopes_per_frame} scopes/frame: disabled work {:?}, enabled work {:?}, capture work delta {work_delta:?}/frame, handoff delta {handoff_delta:?}/frame, worker delta {active_delta} ns/scope, {} retained bytes, {} omitted",
                    disabled.work / FRAMES,
                    enabled.work / FRAMES,
                    enabled.bytes,
                    enabled.omitted
                );
            }
        }
    }
    Ok(())
}
