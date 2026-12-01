// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared blocking readbacks for native GPU diagnostics, not the engine runtime.

use std::{error::Error, io};
use yarugc_engine::readback::RecordedReadback;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Submit one encoder and retrieve both snapshots after a single device wait.
///
/// # Errors
/// Returns submission completion or mapping errors, or missing snapshots.
pub fn read_pair<A: bytemuck::Pod, B: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: wgpu::CommandEncoder,
    first: RecordedReadback<A>,
    second: RecordedReadback<B>,
) -> Result<(Vec<A>, Vec<B>)> {
    queue.submit([encoder.finish()]);
    let mut first = first.begin();
    let mut second = second.begin();
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok((
        first
            .try_take()?
            .ok_or_else(|| io::Error::other("first diagnostic snapshot unfinished"))?,
        second
            .try_take()?
            .ok_or_else(|| io::Error::other("second diagnostic snapshot unfinished"))?,
    ))
}
