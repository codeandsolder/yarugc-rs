// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Measure capture overhead with real multithreaded frame-shaped workloads.
//! Run in release mode on an otherwise idle machine.

use anyhow::{Context, Result};
use std::{
    sync::Barrier,
    time::{Duration, Instant},
};
use yarugc_profiler::profiler::{Capture, HistoryLimits};

const FRAMES: u32 = 120;

#[derive(Debug)]
struct Measurement {
    work: Duration,
    collect: Duration,
    bytes: usize,
}

fn measure(threads: usize, scopes: u32, enabled: bool) -> Result<Measurement> {
    let capture = Capture::new(HistoryLimits::default())?;
    capture.set_recording(enabled);
    let barrier = Barrier::new(threads + 1);
    let mut work = Duration::ZERO;
    let mut collect = Duration::ZERO;
    let mut error = None;
    std::thread::scope(|group| {
        for _ in 0..threads {
            let barrier = &barrier;
            group.spawn(move || {
                for _ in 0..FRAMES {
                    barrier.wait();
                    {
                        puffin::profile_scope!("Worker frame");
                        for item in 0..scopes {
                            puffin::profile_scope!("Task");
                            std::hint::black_box(item.wrapping_mul(17));
                        }
                    }
                    barrier.wait();
                }
            });
        }
        for _ in 0..FRAMES {
            let start = Instant::now();
            barrier.wait();
            barrier.wait();
            work += start.elapsed();
            let start = Instant::now();
            if let Err(failure) = capture.finish_frame() {
                error.get_or_insert(failure);
            }
            collect += start.elapsed();
        }
    });
    if let Some(error) = error {
        return Err(error);
    }
    let bytes = capture.history().bytes();
    Ok(Measurement {
        work,
        collect,
        bytes,
    })
}

fn main() -> Result<()> {
    for threads in [1, 4, 16] {
        for scopes in [64, 512] {
            let disabled = measure(threads, scopes, false)?;
            let enabled = measure(threads, scopes, true)?;
            let scopes_per_frame = u32::try_from(threads)?
                .checked_mul(scopes + 1)
                .context("scope count")?;
            let work_delta = enabled.work.saturating_sub(disabled.work) / FRAMES;
            let collect_delta = enabled.collect.saturating_sub(disabled.collect) / FRAMES;
            #[expect(
                clippy::print_stdout,
                reason = "The executable reports measured profiling cost."
            )]
            {
                println!(
                    "{threads} threads, {scopes_per_frame} scopes/frame: disabled work {:?}, enabled work {:?}, capture work delta {:?}/frame, collector delta {:?}/frame, {} retained bytes",
                    disabled.work / FRAMES,
                    enabled.work / FRAMES,
                    work_delta,
                    collect_delta,
                    enabled.bytes
                );
            }
        }
    }
    Ok(())
}
