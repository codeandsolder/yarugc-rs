// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Real Vulkan smoke test for previous-frame capture and self-profiled rendering.

use anyhow::{Context, Result};
use std::{
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};
use yarugc::masonry_imaging::texture_render::{Backend, Renderer};
use yarugc_engine::gpu_work::GpuContext;
use yarugc_profiler::{
    OverlayMode, PanelOptions, ProfilerPanel,
    profiler::{Capture, Clock, GpuFrame, HistoryLimits, wgpu_profiler::GpuProfiler},
};

fn device() -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    anyhow::ensure!(
        adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY),
        "adapter lacks timestamps"
    );
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: adapter.features() & GpuProfiler::ALL_WGPU_TIMER_FEATURES,
        ..Default::default()
    }))?;
    Ok((adapter, device, queue))
}

fn setup_panel(
    gpu: GpuContext<'_>,
    capture: &Capture,
) -> Result<(ProfilerPanel, wgpu::TextureView)> {
    let mut imaging = Renderer::new(Backend::VelloHybrid)?;
    let font = peniko::FontData::new(
        peniko::Blob::new(Arc::new(include_bytes!(
            "../../masonry_testing/resources/fonts/roboto/Roboto-Regular.ttf"
        ))),
        0,
    );
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let extent = [1280, 720];
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("profiler smoke target"),
        size: wgpu::Extent3d {
            width: extent[0],
            height: extent[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let panel = ProfilerPanel::new(
        gpu,
        &mut imaging,
        &font,
        format,
        capture.clone(),
        PanelOptions {
            extent,
            ..PanelOptions::default()
        },
    )?;
    Ok((panel, target))
}

fn encode_application(
    capture: &Capture,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
) -> Result<()> {
    let profiler = capture
        .gpu_profiler()
        .context("GPU profiler not attached")?;
    let query = profiler.begin_pass_query("Application render", encoder);
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("application clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            timestamp_writes: query.render_pass_timestamp_writes(),
            ..Default::default()
        });
    }
    profiler.end_query(encoder, query);

    Ok(())
}

fn verify_frame(capture: &Capture, frame_id: u64) -> Result<Duration> {
    let history = capture.history();
    let frame = history.frame(frame_id).context("missing host frame")?;
    let GpuFrame::Ready([start, end]) = frame.gpu else {
        anyhow::bail!("GPU frame did not resolve: {:?}", frame.gpu);
    };
    let gpu_lane = history
        .lanes()
        .iter()
        .find(|lane| lane.info().clock == Clock::Gpu)
        .context("missing GPU lane")?;
    let spans = gpu_lane.visible(0, start, end).collect::<Vec<_>>();
    anyhow::ensure!(
        spans.iter().any(|span| span.name() == "Application render"),
        "missing application GPU query"
    );
    let overlay = spans
        .iter()
        .find(|span| span.name() == "Profiler overlay")
        .context("missing profiler self-query")?;
    let device_time = overlay.end.saturating_sub(overlay.start);
    let cpu = history
        .lanes()
        .iter()
        .filter(|lane| lane.info().clock == Clock::Cpu)
        .flat_map(|lane| lane.visible(0, frame.cpu[0], frame.cpu[1]));
    anyhow::ensure!(
        cpu.into_iter()
            .any(|span| span.name() == "Application simulation"),
        "missing CPU scope"
    );
    Ok(Duration::from_nanos(device_time))
}

#[derive(Clone, Copy)]
struct Options {
    frames: u32,
    scopes: u32,
    warmup: u32,
}

fn options() -> Result<Options> {
    let mut options = Options {
        frames: 3,
        scopes: 1,
        warmup: 0,
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args.next().context("missing option value")?;
        match flag.as_str() {
            "--frames" => options.frames = value.parse::<NonZeroU32>()?.get(),
            "--scopes" => options.scopes = value.parse::<NonZeroU32>()?.get(),
            "--warmup" => options.warmup = value.parse()?,
            _ => anyhow::bail!("unknown option: {flag}"),
        }
    }
    anyhow::ensure!(
        options.warmup < options.frames,
        "warmup must be shorter than run"
    );
    Ok(options)
}

fn workload(frame_id: u64, scopes: u32) {
    puffin::profile_scope!("Application simulation");
    for i in 0..scopes {
        puffin::profile_scope!("Simulation task");
        std::hint::black_box(frame_id.wrapping_add(u64::from(i)));
    }
}

#[derive(Debug, Default)]
struct Measurements {
    cpu: Vec<Duration>,
    gpu: Vec<Duration>,
    peak_rects: u32,
    peak_cells: u32,
}

impl Measurements {
    fn record(&mut self, cpu: Duration, gpu: Duration, [rects, cells]: [u32; 2]) {
        self.cpu.push(cpu);
        self.gpu.push(gpu);
        self.peak_rects = self.peak_rects.max(rects);
        self.peak_cells = self.peak_cells.max(cells);
    }

    fn report(mut self, options: Options, adapter: &str) -> Result<()> {
        self.cpu.sort_unstable();
        self.gpu.sort_unstable();
        let samples = self.cpu.len();
        anyhow::ensure!(samples > 0, "missing measurement samples");
        let p50 = samples.div_ceil(2) - 1;
        let p95 = samples.saturating_mul(95).div_ceil(100) - 1;
        #[expect(
            clippy::print_stdout,
            reason = "The executable reports actual device measurements."
        )]
        {
            println!(
                "OVERLAY_BENCH adapter={adapter} samples={samples} warmup={} scopes={} peak_rects={} peak_cells={} CPU_p50={:?} CPU_p95={:?} GPU_p50={:?} GPU_p95={:?}",
                options.warmup,
                options.scopes,
                self.peak_rects,
                self.peak_cells,
                self.cpu[p50],
                self.cpu[p95],
                self.gpu[p50],
                self.gpu[p95]
            );
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let options = options()?;
    let (adapter, device, queue) = device()?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let capture = Capture::new(HistoryLimits::default())?;
    capture.attach_gpu(gpu)?;
    let (mut panel, target) = setup_panel(gpu, &capture)?;
    let adapter_name = adapter.get_info().name;
    let mut measurements = Measurements::default();
    for frame_id in 0..u64::from(options.frames) {
        workload(frame_id, options.scopes);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encode_application(&capture, &mut encoder, &target)?;
        let overlay_started = Instant::now();
        panel.encode(
            gpu,
            &mut encoder,
            &target,
            wgpu::LoadOp::Load,
            OverlayMode::Frame,
        )?;
        let encoding_time = overlay_started.elapsed();
        if frame_id > 0 {
            anyhow::ensure!(
                panel.view().frame == Some(frame_id - 1),
                "viewer must show previous completed frame"
            );
            let [rects, cells] = panel.instance_counts();
            anyhow::ensure!(
                rects > 0 && cells > 0,
                "profiler must draw rectangles and candidate glyph cells"
            );
        }
        capture.resolve_gpu(&mut encoder);
        let submission = queue.submit([encoder.finish()]);
        capture.finish_frame()?;
        // A blocking wait is used ONLY by this deterministic smoke test.
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(10)),
        })?;
        capture.collect_gpu()?;
        let device_time = verify_frame(&capture, frame_id)?;
        if frame_id >= u64::from(options.warmup) {
            measurements.record(encoding_time, device_time, panel.instance_counts());
        }
    }
    measurements.report(options, &adapter_name)?;
    verify_inspection(gpu, &capture, &mut panel, &target)
}

fn verify_inspection(
    gpu: GpuContext<'_>,
    capture: &Capture,
    panel: &mut ProfilerPanel,
    target: &wgpu::TextureView,
) -> Result<()> {
    let retained = capture.history().frames().count();
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    panel.encode(
        gpu,
        &mut encoder,
        target,
        wgpu::LoadOp::Load,
        OverlayMode::Inspection,
    )?;
    let submission = gpu.queue.submit([encoder.finish()]);
    gpu.device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(10)),
    })?;
    anyhow::ensure!(
        !capture.has_pending_gpu(),
        "inspection must not start a GPU frame"
    );
    anyhow::ensure!(
        !capture.collect_gpu()?,
        "inspection must not publish a trace"
    );
    anyhow::ensure!(
        capture.history().frames().count() == retained,
        "inspection must not manufacture a host frame"
    );
    Ok(())
}
