// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Paired diagnostic measurements of exact CPU and GPU event inspection.

use anyhow::{Context, Result, ensure};
use std::{
    io::Write,
    time::{Duration, Instant},
};
use yarugc_engine::{
    gpu_work::GpuContext,
    readback::PendingMap,
    trace::{
        TraceCapture, TraceGeometry, TraceGpuView, TraceHit, TraceLaneRows, TracePick, TraceScene,
        TraceViewport,
    },
};

use super::support;
use yarugc_engine::timing::TimestampPeriod;

const WIDTH: u32 = 1280;
const LEFT: u32 = 300;
const ROW_HEIGHT: u32 = 24;

struct Queries {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    staging: wgpu::Buffer,
}

impl Queries {
    fn new(device: &wgpu::Device) -> Self {
        Self {
            set: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("inspection A/B timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: 4,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("inspection A/B resolved timestamps"),
                size: 32,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            staging: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("inspection A/B timestamp readback"),
                size: 32,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
        }
    }

    fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        encoder.resolve_query_set(&self.set, 0..4, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.staging, 0, 32);
    }

    fn times(&self, gpu: GpuContext<'_>) -> Result<[Duration; 2]> {
        let ticks = PendingMap::begin(&self.staging, 0..32)?
            .wait(gpu.device, bytemuck::pod_read_unaligned::<[u64; 4]>)?;
        let period = TimestampPeriod::new(gpu.queue.get_timestamp_period())?;
        Ok([
            period.duration(ticks[1].saturating_sub(ticks[0]))?,
            period.duration(ticks[3].saturating_sub(ticks[2]))?,
        ])
    }
}

fn gpu_view<'a>(
    gpu: GpuContext<'_>,
    capture: &TraceCapture,
    ring: &'a yarugc_engine::trace::GpuTraceRing,
    top: u32,
) -> Result<TraceGpuView<'a>> {
    let first = ring
        .frames()
        .find(|frame| frame.records != 0)
        .context("missing initial device frame")?;
    let last = ring
        .frames()
        .rev()
        .find(|frame| frame.records != 0)
        .context("missing final device frame")?;
    let start = support::gpu_intervals(gpu, capture, first.epoch)?
        .iter()
        .filter(|event| event.scope_id != 0 && event.end_tick >= event.start_tick)
        .map(|event| event.start_tick)
        .min()
        .context("missing device anchor timestamp")?;
    let end = support::gpu_intervals(gpu, capture, last.epoch)?
        .iter()
        .filter(|event| event.scope_id != 0 && event.end_tick >= event.start_tick)
        .map(|event| event.end_tick)
        .max()
        .context("missing final device timestamp")?;
    let depth = ring
        .frames()
        .map(|frame| frame.max_depth)
        .max()
        .unwrap_or(0);
    Ok(TraceGpuView {
        ring,
        anchor_epoch: first.epoch,
        ticks: [0, i64::try_from(end.saturating_sub(start))?.max(1)],
        frame_only: false,
        first_depth: 0,
        count: depth.saturating_add(1),
        top,
    })
}

struct Pair {
    reference: TraceGeometry,
    prepared: TraceGeometry,
    queries: Queries,
}

impl Pair {
    fn new(gpu: GpuContext<'_>, scene: TraceScene<'_>) -> Result<Self> {
        let mut reference = TraceGeometry::new(gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let mut prepared = TraceGeometry::new(gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        // Same scene, exact sparse scan as reference. Only the prepared
        // geometry has a resident screen-space winner tree.
        reference.prepare(gpu, scene)?;
        prepared.prepare(gpu, scene)?;
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        prepared.encode(gpu, &mut encoder, None)?;
        let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
        gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
        Ok(Self {
            reference,
            prepared,
            queries: Queries::new(gpu.device),
        })
    }

    fn measure(
        &mut self,
        gpu: GpuContext<'_>,
        point: [u32; 2],
    ) -> Result<([Duration; 2], [Duration; 2], Option<TraceHit>)> {
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.write_timestamp(&self.queries.set, 0);
        let start = Instant::now();
        let original = self.reference.encode_pick(gpu, &mut encoder, point)?;
        let original_cpu = start.elapsed();
        encoder.write_timestamp(&self.queries.set, 1);
        encoder.write_timestamp(&self.queries.set, 2);
        let start = Instant::now();
        let optimized = self.prepared.encode_pick(gpu, &mut encoder, point)?;
        let optimized_cpu = start.elapsed();
        encoder.write_timestamp(&self.queries.set, 3);
        self.queries.resolve(&mut encoder);
        let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
        let mut original = original.begin()?;
        let mut optimized = optimized.begin()?;
        let times = self.queries.times(gpu)?;
        let TracePick::Ready(original) = original.try_take()? else {
            anyhow::bail!("reference pick unfinished");
        };
        let TracePick::Ready(optimized) = optimized.try_take()? else {
            anyhow::bail!("prepared pick unfinished");
        };
        ensure!(
            original == optimized,
            "exact pick mismatch at {point:?}: {original:?} vs {optimized:?}"
        );
        Ok(([original_cpu, optimized_cpu], times, optimized))
    }
}

#[derive(Default)]
struct Samples {
    cpu: [Vec<Duration>; 2],
    gpu: [Vec<Duration>; 2],
    hits: u32,
}

impl Samples {
    fn record(&mut self, cpu: [Duration; 2], gpu: [Duration; 2], hit: Option<TraceHit>) {
        for index in 0..2 {
            self.cpu[index].push(cpu[index]);
            self.gpu[index].push(gpu[index]);
        }
        self.hits += u32::from(hit.is_some());
    }

    fn report(
        &mut self,
        domain: &str,
        candidates: u32,
        instances: u32,
        output: &mut impl Write,
    ) -> Result<()> {
        if self.cpu[0].is_empty() {
            return Ok(());
        }
        let count = self.cpu[0].len();
        let p50 = count.div_ceil(2) - 1;
        let p95 = count.saturating_mul(95).div_ceil(100) - 1;
        for times in self.cpu.iter_mut().chain(&mut self.gpu) {
            times.sort_unstable();
        }
        writeln!(
            output,
            "INSPECTION_BENCH domain={domain} samples={count} hits={} candidates={candidates} instances={instances} SCAN_CPU_p50={:?} LOOKUP_CPU_p50={:?} SCAN_GPU_p50={:?} LOOKUP_GPU_p50={:?} SCAN_GPU_p95={:?} LOOKUP_GPU_p95={:?}",
            self.hits,
            self.cpu[0][p50],
            self.cpu[1][p50],
            self.gpu[0][p50],
            self.gpu[1][p50],
            self.gpu[0][p95],
            self.gpu[1][p95]
        )?;
        Ok(())
    }
}

pub(super) fn benchmark(
    gpu: GpuContext<'_>,
    capture: &TraceCapture,
    count: u32,
    output: &mut impl Write,
) -> Result<()> {
    ensure!(
        gpu.device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
        "inspection benchmark requires encoder timestamp queries"
    );
    let history = capture.history();
    let first = history.frames().front().context("empty CPU history")?;
    let last = history.frames().back().context("empty CPU history")?;
    let depth = history.max_depth(0).saturating_add(1);
    let gpu_top = depth * ROW_HEIGHT;
    let device_history = capture.gpu_history().context("missing GPU history")?;
    let device_view = gpu_view(gpu, capture, &device_history, gpu_top)?;
    let rows = [TraceLaneRows {
        lane: 0,
        first_depth: 0,
        count: depth,
        top: 0,
    }];
    let scene = TraceScene {
        history: &history,
        rows: &rows,
        styles: &[],
        view: TraceViewport {
            origin_ns: first.cpu[0],
            duration_ns: last.cpu[1].saturating_sub(first.cpu[0]).max(10),
            extent: [WIDTH, (depth + device_view.count) * ROW_HEIGHT],
            left: LEFT,
            row_height: ROW_HEIGHT,
        },
        gpu: Some(device_view),
    };
    let mut pair = Pair::new(gpu, scene)?;
    let mut samples = [Samples::default(), Samples::default()];
    for index in 0..count.saturating_add(10) {
        let x = LEFT + (index.wrapping_mul(137) % (WIDTH - LEFT));
        for (domain, top) in [0, gpu_top].into_iter().enumerate() {
            let (cpu, device, hit) = pair.measure(gpu, [x, top + ROW_HEIGHT / 2])?;
            if index >= 10 {
                samples[domain].record(cpu, device, hit);
            }
        }
    }
    for (sample, domain) in samples.iter_mut().zip(["CPU", "GPU"]) {
        sample.report(
            domain,
            pair.prepared.candidate_count(),
            pair.prepared.instance_count(),
            output,
        )?;
    }
    Ok(())
}
