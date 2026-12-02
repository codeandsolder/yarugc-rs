// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Live native profiler using real CPU work and asynchronous GPU timestamps.

use std::{
    num::{NonZeroU32, NonZeroUsize},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};
use yarugc::masonry_imaging::texture_render::{Backend, Renderer};
use yarugc_engine::gpu_work::GpuContext;
use yarugc_profiler::{
    PanelOptions, ProfilerWindow, WindowAction, WindowTarget,
    profiler::{Capture, HistoryLimits, wgpu_profiler::GpuProfiler},
};

const FRAME: Duration = Duration::from_millis(33);

struct GpuWork {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    binding: wgpu::BindGroup,
}

impl GpuWork {
    fn new(gpu: GpuContext<'_>) -> Self {
        let device = gpu.device;
        let queue = gpu.queue;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("example GPU workload"),
            source: wgpu::ShaderSource::Wgsl(include_str!("workload.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("example GPU workload"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("example GPU output"),
            size: 65_536,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("example GPU workload"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: output.as_entire_binding(),
            }],
        });
        Self {
            device: device.clone(),
            queue: queue.clone(),
            pipeline,
            binding,
        }
    }

    fn tick(&self, capture: &Capture) {
        puffin::profile_scope!("Host compute dispatch");
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let profiler = capture.gpu_profiler();
        let query = profiler
            .as_ref()
            .map(|profiler| profiler.begin_pass_query("Compute dispatch", &mut encoder));
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("example workload"),
                timestamp_writes: query
                    .as_ref()
                    .and_then(yarugc_engine::profiler::wgpu_profiler::GpuProfilerQuery::compute_pass_timestamp_writes),
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.binding, &[]);
            pass.dispatch_workgroups(256, 1, 1);
        }
        if let Some((profiler, query)) = profiler.as_ref().zip(query) {
            profiler.end_query(&mut encoder, query);
        }
        drop(profiler);
        capture.resolve_gpu(&mut encoder);
        self.queue.submit([encoder.finish()]);
    }
}

struct App {
    capture: Capture,
    window: Option<ProfilerWindow>,
    gpu: Option<GpuWork>,
    next_frame: Instant,
    error: Option<anyhow::Error>,
    smoke_remaining: Option<NonZeroU32>,
}

impl App {
    fn initialize(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let window = Arc::new(
            event_loop.create_window(
                Window::default_attributes()
                    .with_title("YARUGC | Native profiler")
                    .with_inner_size(winit::dpi::LogicalSize::new(1360, 720)),
            )?,
        );
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features: adapter.features() & GpuProfiler::ALL_WGPU_TIMER_FEATURES,
                ..Default::default()
            }))?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let target = WindowTarget::new(window, surface, &adapter)?;
        let mut imaging = Renderer::new(Backend::VelloHybrid)?;
        let font = peniko::FontData::new(
            peniko::Blob::new(Arc::new(include_bytes!(
                "../../masonry_testing/resources/fonts/roboto/Roboto-Regular.ttf"
            ))),
            0,
        );
        self.capture.attach_gpu(gpu)?;
        self.gpu = Some(GpuWork::new(gpu));
        self.window = Some(ProfilerWindow::new(
            target,
            gpu,
            &mut imaging,
            &font,
            self.capture.clone(),
            PanelOptions::default(),
        )?);
        Ok(())
    }

    fn frame(&mut self) -> Result<()> {
        if let Some(gpu) = &self.gpu {
            gpu.device.poll(wgpu::PollType::Poll)?;
            self.capture.collect_gpu()?;
            gpu.tick(&self.capture);
        }
        if let Some(window) = &mut self.window {
            window.redraw(yarugc_profiler::OverlayMode::Frame)?;
        }
        self.capture.finish_frame()?;
        Ok(())
    }

    fn verify_smoke(&self) -> Result<()> {
        let history = self.capture.history();
        let frame = history.live_frame().context("missing captured frame")?;
        let workers = history
            .lanes()
            .iter()
            .filter(|lane| lane.info().name.starts_with("Worker"))
            .count();
        anyhow::ensure!(
            workers == 4,
            "expected four distinct worker lanes, got {workers}"
        );
        let gpu = history
            .lanes()
            .iter()
            .find(|lane| lane.info().kind == yarugc_engine::profiler::LaneKind::Gpu)
            .context("missing GPU lane")?;
        anyhow::ensure!(
            gpu.visible(0, 0, u64::MAX)
                .any(|span| span.name() == "Profiler overlay"),
            "missing native window GPU self-profile"
        );
        #[expect(
            clippy::print_stdout,
            reason = "The native smoke executable reports actual presentation results."
        )]
        {
            println!(
                "NATIVE_PROFILER_SMOKE frame={} workers={workers} bytes={}",
                frame.id,
                history.bytes()
            );
        }
        Ok(())
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
        self.error = Some(error);
        event_loop.exit();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none()
            && let Err(error) = self.initialize(event_loop)
        {
            self.fail(event_loop, error);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Some(window) = self.window.as_mut().filter(|window| window.id() == id) {
            match window.handle_event(&event) {
                Ok(WindowAction::Continue) => {}
                Ok(WindowAction::Close) => event_loop.exit(),
                Err(error) => self.fail(event_loop, error),
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if now >= self.next_frame && self.window.is_some() {
            self.next_frame = now + FRAME;
            if let Err(error) = self.frame() {
                self.fail(event_loop, error);
                return;
            }
            if let Some(remaining) = self.smoke_remaining {
                self.smoke_remaining = NonZeroU32::new(remaining.get() - 1);
                if self.smoke_remaining.is_none() {
                    if let Err(error) = self.verify_smoke() {
                        self.fail(event_loop, error);
                    } else {
                        event_loop.exit();
                    }
                    return;
                }
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

fn cpu_work(iterations: u32) {
    let mut value = 17_u64;
    for i in 0..iterations {
        value = std::hint::black_box(value.rotate_left(11).wrapping_add(u64::from(i)));
    }
    std::hint::black_box(value);
}

fn options() -> Result<(HistoryLimits, Option<NonZeroU32>)> {
    let mut limits = HistoryLimits::default();
    let mut smoke_frames = None;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args.next().context("missing profiler option value")?;
        match flag.as_str() {
            "--history-mib" => {
                let bytes = value
                    .parse::<usize>()?
                    .checked_mul(1024 * 1024)
                    .context("history byte budget overflow")?;
                limits.bytes =
                    NonZeroUsize::new(bytes).context("history memory budget must be positive")?;
            }
            "--history-seconds" => {
                limits.duration = Duration::try_from_secs_f64(value.parse()?)?;
                anyhow::ensure!(
                    !limits.duration.is_zero(),
                    "history duration must be positive"
                );
            }
            "--smoke-frames" => {
                smoke_frames = Some(value.parse::<NonZeroU32>()?);
            }
            _ => anyhow::bail!("unknown profiler option: {flag}"),
        }
    }
    Ok((limits, smoke_frames))
}

fn main() -> Result<()> {
    let event_loop = EventLoop::new()?;
    let (limits, smoke_remaining) = options()?;
    let capture = Capture::new(limits)?;
    let running = Arc::new(AtomicBool::new(true));
    let mut workers = Vec::new();
    for index in 0..4_u32 {
        let running = running.clone();
        workers.push(
            thread::Builder::new()
                .name(format!("Worker {index}"))
                .spawn(move || {
                    while running.load(Ordering::Relaxed) {
                        {
                            puffin::profile_scope!("Simulation update");
                            {
                                puffin::profile_scope!("Integrate");
                                cpu_work(200_000 + index * 75_000);
                            }
                            {
                                puffin::profile_scope!("Spatial query");
                                cpu_work(100_000);
                            }
                        }
                        thread::sleep(Duration::from_millis(4 + u64::from(index)));
                    }
                })?,
        );
    }
    let mut app = App {
        capture,
        window: None,
        gpu: None,
        next_frame: Instant::now(),
        error: None,
        smoke_remaining,
    };
    let result = event_loop.run_app(&mut app);
    running.store(false, Ordering::Relaxed);
    for worker in workers {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("example worker panicked"))?;
    }
    result?;
    if let Some(error) = app.error {
        return Err(error);
    }
    Ok(())
}
