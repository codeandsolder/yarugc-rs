// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Real Vulkan smoke test for previous-frame capture and self-profiled rendering.

use anyhow::{Context, Result};
use std::{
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

fn verify_frame(
    capture: &Capture,
    frame_id: u64,
    overlay_cpu: Duration,
    adapter_name: &str,
) -> Result<()> {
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
    let overlay_gpu = overlay.end.saturating_sub(overlay.start);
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
    #[expect(
        clippy::print_stdout,
        reason = "The executable reports actual device and trace results."
    )]
    {
        println!(
            "frame {frame_id}: CPU {} ns, GPU {} ns, overlay CPU {:?}, overlay GPU {overlay_gpu} ns, {} GPU scopes, {} retained bytes, adapter {adapter_name}",
            frame.duration_ns(),
            end - start,
            overlay_cpu,
            spans.len(),
            history.bytes(),
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let (adapter, device, queue) = device()?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let capture = Capture::new(HistoryLimits::default())?;
    capture.attach_gpu(gpu)?;
    let (mut panel, target) = setup_panel(gpu, &capture)?;
    let adapter_name = adapter.get_info().name;
    for frame_id in 0..3 {
        {
            puffin::profile_scope!("Application simulation");
            std::hint::black_box(frame_id);
        }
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
        let overlay_cpu = overlay_started.elapsed();
        if frame_id > 0 {
            anyhow::ensure!(
                panel.view().frame == Some(frame_id - 1),
                "viewer must show previous completed frame"
            );
            let [rects, glyphs] = panel.instance_counts();
            anyhow::ensure!(
                rects > 0 && glyphs > 0,
                "profiler must draw rectangles and glyphs"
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
        verify_frame(&capture, frame_id, overlay_cpu, &adapter_name)?;
    }
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    panel.encode(
        gpu,
        &mut encoder,
        &target,
        wgpu::LoadOp::Load,
        OverlayMode::Inspection,
    )?;
    let submission = queue.submit([encoder.finish()]);
    device.poll(wgpu::PollType::Wait {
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
        capture.history().frames().count() == 3,
        "inspection must not manufacture a host frame"
    );
    Ok(())
}
