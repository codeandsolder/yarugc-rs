// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Compare the actual compact history capture with full rigid-body copies.

use std::{
    error::Error,
    io::{self, Write},
};
use yarugc_engine::{
    device::{AdapterSelection, DeviceRequest, ENCODER_TIMESTAMPS, NativeInstance},
    gpu_work::{Recording, TrackedStorage},
    terrain::physics::{PresentationHistory, RigidBody},
    timing::TimestampRing,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const ROUNDS: usize = 15;
const REPEATS: u32 = 32;

struct Workload {
    source: TrackedStorage,
    dense: [wgpu::Buffer; 2],
    history: PresentationHistory,
    next: usize,
}

impl Workload {
    fn new(device: &wgpu::Device, bodies: u32) -> Result<Self> {
        let size = u64::from(bodies) * u64::try_from(size_of::<RigidBody>())?;
        let source = TrackedStorage::zeroed(
            device,
            &wgpu::BufferDescriptor {
                label: Some("authoritative capture benchmark bodies"),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            },
        );
        let dense = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("legacy dense history snapshot"),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let history = PresentationHistory::new(device, &source)?;
        Ok(Self {
            source,
            dense,
            history,
            next: 0,
        })
    }

    fn encode(&mut self, encoder: &mut Recording, compact: bool) -> Result<()> {
        for _ in 0..REPEATS {
            if compact {
                self.history.capture(encoder)?;
            } else {
                self.source.reserve_read(encoder)?;
                encoder.encoder().copy_buffer_to_buffer(
                    self.source.buffer(),
                    0,
                    &self.dense[self.next],
                    0,
                    self.source.buffer().size(),
                );
                self.next ^= 1;
            }
        }
        Ok(())
    }
}

fn measure(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bodies: u32,
    out: &mut impl Write,
) -> Result<()> {
    let mut workload = Workload::new(device, bodies)?;
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let encoder = &mut recording;
    // Materialize the source and both destinations, including lazy GPU zero
    // initialization, outside the measured region.
    workload.encode(encoder, false)?;
    workload.encode(encoder, true)?;
    let _ = recording.submit(queue)?;
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let mut ring = TimestampRing::new(device, queue, 1, 2, "presentation capture benchmark")?;
    let mut samples: [Vec<f64>; 2] = std::array::from_fn(|_| Vec::with_capacity(ROUNDS));
    for round in 0..ROUNDS {
        let mut token = ring
            .reserve(round)
            .ok_or_else(|| io::Error::other("benchmark ring full"))?;
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut recording;
        for index in [round % 2, 1 - round % 2] {
            let query = token.query_base() + u32::try_from(index)? * 2;
            encoder.encoder().write_timestamp(ring.query_set(), query);
            workload.encode(encoder, index == 1)?;
            encoder
                .encoder()
                .write_timestamp(ring.query_set(), query + 1);
        }
        ring.resolve(encoder.encoder(), &mut token)?;
        let _ = recording.submit(queue)?;
        ring.submitted(token)?;
        ring.finish(device, |sample| {
            for (output, elapsed) in samples.iter_mut().zip(sample.milliseconds) {
                if elapsed.is_finite() && elapsed > 0. {
                    output.push(elapsed * 1000. / f64::from(REPEATS));
                }
            }
        })?;
    }
    for (mode, sample) in ["dense_dma", "compact_compute"]
        .into_iter()
        .zip(&mut samples)
    {
        if sample.len() < ROUNDS / 2 {
            return Err(io::Error::other("insufficient valid timestamp samples").into());
        }
        sample.sort_by(f64::total_cmp);
        writeln!(
            out,
            "CAPTURE_GPU_BENCH bodies={bodies} mode={mode} samples={} median_us={:.4} min_us={:.4} max_us={:.4}",
            sample.len(),
            sample[sample.len() / 2],
            sample[0],
            sample[sample.len() - 1]
        )?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let instance = NativeInstance::new(wgpu::Backends::VULKAN);
    let adapter = pollster::block_on(instance.select(
        AdapterSelection::Power(wgpu::PowerPreference::None),
        None,
        ENCODER_TIMESTAMPS,
    ))?;
    let (device, queue) = pollster::block_on(
        DeviceRequest {
            descriptor: wgpu::DeviceDescriptor {
                required_features: ENCODER_TIMESTAMPS,
                ..Default::default()
            },
            ..Default::default()
        }
        .open(&adapter),
    )?;
    let mut out = io::stdout().lock();
    writeln!(out, "CAPTURE_GPU_DEVICE {:?}", adapter.get_info())?;
    for bodies in [1, 64, 1_024, 16_384, 131_072] {
        measure(&device, &queue, bodies, &mut out)?;
    }
    Ok(())
}
