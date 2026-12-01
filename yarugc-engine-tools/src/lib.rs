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

#[cfg(test)]
mod tests {
    use super::*;
    use yarugc_engine::readback::PendingMap;

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn staging_maps_release_on_success_error_and_cancellation() -> Result<()> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback ownership regression"),
            size: 32,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let pattern: [u8; 32] = std::array::from_fn(|i| u8::try_from(i).unwrap_or_default());
        queue.write_buffer(&staging, 0, &pattern);
        queue.submit([]);

        let mut mapping = PendingMap::begin(&staging, 8..20)?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        assert_eq!(
            mapping.try_read(<[u8]>::to_vec)?,
            Some(pattern[8..20].to_vec()),
            "mapped subrange must preserve GPU-written bytes"
        );
        assert!(
            mapping.try_read(<[u8]>::to_vec).is_err(),
            "mapping must be consumed exactly once"
        );

        let rejected = PendingMap::begin(&staging, 0..32)?.wait(&device, |_| {
            Err::<(), _>(io::Error::other("decoder rejected data"))
        })?;
        assert!(rejected.is_err(), "decoder failure must be returned");

        let cancelled = PendingMap::begin(&staging, 0..32)?;
        drop(cancelled);
        queue.write_buffer(&staging, 0, &[73; 32]);
        queue.submit([]);
        let recovered = PendingMap::begin(&staging, 0..32)?.wait(&device, <[u8]>::to_vec)?;
        assert_eq!(
            recovered,
            vec![73; 32],
            "cancelled map must release staging buffer for GPU reuse"
        );
        Ok(())
    }
}
