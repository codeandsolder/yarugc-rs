// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Real Vulkan smoke test for previous-frame capture and self-profiled rendering.

use anyhow::{Context, Result};
use std::{
    io::{Write, stdout},
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};
use yarugc::imaging::texture_render::{Backend, Renderer};
#[path = "support/adapter.rs"]
mod adapter;
#[path = "support/inspection.rs"]
mod inspection;
mod support;
use yarugc_engine::{
    device::NativeInstance,
    gpu_work::GpuContext,
    trace::{CaptureOptions, GpuPassTimestamps, Interval, TraceCapture, scope_info},
    trace_scope,
};
use yarugc_profiler::{OverlayMode, PanelOptions, ProfilerPanel};

fn device(name: Option<&str>) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let instance = NativeInstance::new(wgpu::Backends::VULKAN);
    let adapter = adapter::select(&instance, name, None, wgpu::Features::TIMESTAMP_QUERY)?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: TraceCapture::optional_features(&adapter),
        required_limits: {
            let mut limits = wgpu::Limits::default();
            TraceCapture::configure_limits(&adapter, &mut limits);
            limits
        },
        ..Default::default()
    }))?;
    Ok((adapter, device, queue))
}

fn setup_panel(
    gpu: GpuContext<'_>,
    capture: &TraceCapture,
) -> Result<(ProfilerPanel, wgpu::TextureView)> {
    let mut imaging = Renderer::new(Backend::VelloHybrid)?;
    let font = peniko::FontData::new(
        peniko::Blob::new(Arc::new(include_bytes!(
            "../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf"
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
        texture_binding_view_dimension: None,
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
    capture: &TraceCapture,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
) {
    capture.with_gpu_frame(|frame| {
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
            timestamp_writes: frame
                .and_then(|frame| frame.pass_timestamps("Application render"))
                .map(GpuPassTimestamps::render),
            ..Default::default()
        });
    });
}

fn verify_cpu(gpu: GpuContext<'_>, capture: &TraceCapture, frame_id: u64) -> Result<()> {
    use yarugc_engine::readback::PendingMap;
    let history = capture.history();
    let block = history
        .blocks()
        .find(|block| block.epoch == frame_id)
        .context("missing CPU frame records")?;
    let stride = size_of::<Interval>() as u64;
    let size = u64::from(block.records) * stride;
    let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("example CPU interval verification"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_buffer_to_buffer(
        block.buffer,
        u64::from(block.first_record) * stride,
        &staging,
        0,
        size,
    );
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    let found = PendingMap::begin(&staging, 0..size)?.wait(gpu.device, |bytes| {
        bytes
            .as_chunks::<{ size_of::<Interval>() }>()
            .0
            .iter()
            .map(|record| bytemuck::pod_read_unaligned::<Interval>(record))
            .any(|event| {
                scope_info(event.scope_id).is_some_and(|site| site.name == "Application simulation")
            })
    })?;
    anyhow::ensure!(found, "missing CPU scope");
    Ok(())
}

#[derive(Clone, Copy)]
struct GpuTiming {
    prepare: Duration,
    render: Duration,
}

fn verify_frame(gpu: GpuContext<'_>, capture: &TraceCapture, frame_id: u64) -> Result<GpuTiming> {
    anyhow::ensure!(
        capture
            .history()
            .frames()
            .back()
            .is_some_and(|frame| frame.epoch == frame_id),
        "missing host frame"
    );
    let intervals = support::gpu_intervals(gpu, capture, frame_id)?;
    anyhow::ensure!(
        support::named_interval(&intervals, "Application render").is_some(),
        "missing application GPU query"
    );
    let overlay = support::named_interval(&intervals, "Profiler overlay")
        .context("missing profiler self-query")?;
    let preparation = support::named_interval(&intervals, "Profiler GPU preparation")
        .map_or(0, |event| event.end_tick.saturating_sub(event.start_tick));
    let period = capture
        .gpu_history()
        .context("missing timestamp period")?
        .period();
    verify_cpu(gpu, capture, frame_id)?;
    Ok(GpuTiming {
        prepare: period.duration(preparation)?,
        render: period.duration(overlay.end_tick.saturating_sub(overlay.start_tick))?,
    })
}

struct Options {
    frames: u32,
    scopes: u32,
    warmup: u32,
    adapter: Option<String>,
    history: bool,
    pick_samples: u32,
}

fn options() -> Result<Options> {
    let mut options = Options {
        frames: 3,
        scopes: 1,
        warmup: 0,
        adapter: None,
        history: false,
        pick_samples: 0,
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--history" {
            options.history = true;
            continue;
        }
        let value = args.next().context("missing option value")?;
        match flag.as_str() {
            "--frames" => options.frames = value.parse::<NonZeroU32>()?.get(),
            "--scopes" => options.scopes = value.parse::<NonZeroU32>()?.get(),
            "--warmup" => options.warmup = value.parse()?,
            "--adapter" => options.adapter = Some(value),
            "--pick-samples" => options.pick_samples = value.parse()?,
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
    trace_scope!("Application simulation");
    for i in 0..scopes {
        trace_scope!("Simulation task");
        std::hint::black_box(frame_id.wrapping_add(u64::from(i)));
    }
}

#[derive(Debug, Default)]
struct Measurements {
    cpu: Vec<Duration>,
    gpu: Vec<Duration>,
    preparation: Vec<Duration>,
    render: Vec<Duration>,
    handoff: Vec<Duration>,
    peak_intervals: u32,
    peak_instances: u32,
    peak_dispatches: usize,
    peak_chrome: u32,
}

impl Measurements {
    fn record(
        &mut self,
        cpu: Duration,
        gpu: GpuTiming,
        handoff: Duration,
        [rects, cells]: [u32; 2],
        instances: u32,
        dispatches: usize,
    ) {
        self.cpu.push(cpu);
        self.gpu.push(gpu.prepare + gpu.render);
        self.preparation.push(gpu.prepare);
        self.render.push(gpu.render);
        self.handoff.push(handoff);
        self.peak_intervals = self.peak_intervals.max(rects);
        self.peak_instances = self.peak_instances.max(instances);
        self.peak_dispatches = self.peak_dispatches.max(dispatches);
        self.peak_chrome = self.peak_chrome.max(cells);
    }

    fn report(mut self, options: &Options, adapter: &str, output: &mut impl Write) -> Result<()> {
        self.cpu.sort_unstable();
        self.gpu.sort_unstable();
        self.preparation.sort_unstable();
        self.render.sort_unstable();
        self.handoff.sort_unstable();
        let samples = self.cpu.len();
        anyhow::ensure!(samples > 0, "missing measurement samples");
        let p50 = samples.div_ceil(2) - 1;
        let p95 = samples.saturating_mul(95).div_ceil(100) - 1;
        writeln!(
            output,
            "OVERLAY_BENCH adapter={adapter} samples={samples} warmup={} scopes={} view={} peak_intervals={} peak_instances={} peak_dispatches={} peak_chrome={} CPU_p50={:?} CPU_p95={:?} GPU_p50={:?} GPU_p95={:?} PREPARE_p50={:?} RENDER_p50={:?} HANDOFF_p50={:?} HANDOFF_p95={:?}",
            options.warmup,
            options.scopes,
            if options.history { "history" } else { "live" },
            self.peak_intervals,
            self.peak_instances,
            self.peak_dispatches,
            self.peak_chrome,
            self.cpu[p50],
            self.cpu[p95],
            self.gpu[p50],
            self.gpu[p95],
            self.preparation[p50],
            self.render[p50],
            self.handoff[p50],
            self.handoff[p95]
        )?;
        Ok(())
    }
}

fn main() -> Result<()> {
    let options = options()?;
    let (adapter, device, queue) = device(options.adapter.as_deref())?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let capture = TraceCapture::new(
        gpu,
        &adapter,
        CaptureOptions {
            lanes: std::num::NonZeroUsize::MIN,
            ..CaptureOptions::default()
        },
    )?;
    anyhow::ensure!(
        capture.prepare_current_thread(),
        "cannot prepare main trace lane"
    );
    let (mut panel, target) = setup_panel(gpu, &capture)?;
    let adapter_name = adapter.get_info().name;
    let mut measurements = Measurements::default();
    for frame_id in 0..u64::from(options.frames) {
        workload(frame_id, options.scopes);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encode_application(&capture, &mut encoder, &target);
        let overlay_started = Instant::now();
        if options.history {
            panel.fit_history();
        }
        panel.encode(
            gpu,
            &mut encoder,
            &target,
            wgpu::LoadOp::Load,
            OverlayMode::Frame,
        )?;
        let encoding_time = overlay_started.elapsed();
        if frame_id > 0 {
            verify_panel_view(&capture, &panel, frame_id, options.history)?;
        }
        let boundary_started = Instant::now();
        let (submission, boundary) =
            capture.submit_frame(yarugc_engine::gpu_work::Recording::new(encoder))?;
        let handoff_time = boundary_started.elapsed();
        anyhow::ensure!(
            boundary.is_some_and(|frame| frame.epoch == frame_id),
            "incorrect fused frame boundary"
        );
        panel.after_submit()?;
        // A blocking wait is used ONLY by this deterministic smoke test.
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(
                submission
                    .ok_or_else(|| std::io::Error::other("native submission has no wait index"))?,
            ),
            timeout: Some(Duration::from_secs(10)),
        })?;
        let device_time = verify_frame(gpu, &capture, frame_id)?;
        if frame_id >= u64::from(options.warmup) {
            measurements.record(
                encoding_time,
                device_time,
                handoff_time,
                panel.candidate_counts(),
                panel.interval_instances(),
                panel.interval_dispatches(),
            );
        }
    }
    measurements.report(&options, &adapter_name, &mut stdout().lock())?;
    verify_inspection(gpu, &capture, &mut panel, &target)?;
    if options.pick_samples != 0 {
        inspection::benchmark(gpu, &capture, options.pick_samples, &mut stdout().lock())?;
    }
    drop(panel);
    drop(capture);
    Ok(())
}

fn verify_panel_view(
    capture: &TraceCapture,
    panel: &ProfilerPanel,
    frame_id: u64,
    history_view: bool,
) -> Result<()> {
    if history_view {
        let history = capture.history();
        anyhow::ensure!(
            panel.view().frame.is_none()
                && history
                    .frames()
                    .front()
                    .is_some_and(|first| panel.view().origin == first.cpu[0])
                && history.frames().back().is_some_and(|last| panel
                    .view()
                    .origin
                    .saturating_add(panel.view().duration)
                    >= last.cpu[1]),
            "history view must cover every completed host frame"
        );
    } else {
        anyhow::ensure!(
            panel.view().frame == Some(frame_id - 1),
            "viewer must show previous completed frame"
        );
    }
    let [rects, cells] = panel.candidate_counts();
    anyhow::ensure!(
        rects > 0 && cells > 0,
        "profiler must draw interval candidates and chrome"
    );
    Ok(())
}

fn verify_inspection(
    gpu: GpuContext<'_>,
    capture: &TraceCapture,
    panel: &mut ProfilerPanel,
    target: &wgpu::TextureView,
) -> Result<()> {
    let retained = capture.history().frames().len();
    let revision = capture.revision();
    let mut timeline = None;
    for uploads in [false, true, false] {
        if panel.uploads_open() != uploads {
            panel.click([panel.view().extent[0] - 1, 0]);
        }
        anyhow::ensure!(
            panel.uploads_open() == uploads,
            "header control must switch profiler views"
        );
        anyhow::ensure!(
            panel.upload_deadline().is_some() == uploads,
            "sampling is scheduled only in the upload view"
        );
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        panel.encode(
            gpu,
            &mut encoder,
            target,
            wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            OverlayMode::Inspection,
        )?;
        let submission = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
        panel.after_submit()?;
        gpu.device.poll(wgpu::PollType::Wait {
            submission_index: Some(
                submission
                    .ok_or_else(|| std::io::Error::other("native submission has no wait index"))?,
            ),
            timeout: Some(Duration::from_secs(10)),
        })?;
        anyhow::ensure!(
            capture.revision() == revision && capture.history().frames().len() == retained,
            "inspection must not manufacture a host frame"
        );
        if let Some(timeline) = &timeline {
            anyhow::ensure!(
                panel.view() == timeline,
                "upload inspection must preserve the timing viewport"
            );
        } else {
            timeline = Some(panel.view().clone());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn measurement_report_preserves_output_and_propagates_write_error() -> Result<()> {
        let options = Options {
            frames: 1,
            scopes: 1,
            warmup: 0,
            adapter: None,
            history: false,
            pick_samples: 0,
        };
        let measurements = || Measurements {
            cpu: vec![Duration::from_nanos(10)],
            gpu: vec![Duration::from_nanos(20)],
            preparation: vec![Duration::from_nanos(5)],
            render: vec![Duration::from_nanos(15)],
            handoff: vec![Duration::from_nanos(2)],
            ..Measurements::default()
        };
        let mut output = Vec::new();
        measurements().report(&options, "test-adapter", &mut output)?;
        let report = String::from_utf8(output)?;
        assert!(report.starts_with("OVERLAY_BENCH adapter=test-adapter samples=1"));
        assert!(report.contains("CPU_p50=10ns"));
        assert!(report.contains("GPU_p50=20ns"));
        let error = measurements()
            .report(&options, "test-adapter", &mut ClosedPipe)
            .expect_err("closed output must return an error");
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::BrokenPipe)
        );
        Ok(())
    }
}
