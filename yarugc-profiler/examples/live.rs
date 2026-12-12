// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Live native profiler using real CPU work and asynchronous GPU timestamps.

use std::{
    io::{Write, stdout},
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
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};
use yarugc::imaging::texture_render::{Backend, Renderer};
use yarugc::upload::device_health::{DeviceHealth, UncapturedErrors};
#[path = "support/adapter.rs"]
mod adapter;
mod support;
use yarugc_engine::{
    device::NativeInstance,
    gpu_work::GpuContext,
    trace::{CaptureOptions, GpuPassTimestamps, TraceCapture},
    trace_scope,
};
use yarugc_profiler::{PanelOptions, ProfilerWindow, WindowAction, WindowTarget};

const FRAME: Duration = Duration::from_millis(33);

struct GpuWork {
    device: wgpu::Device,
    health: DeviceHealth,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    binding: wgpu::BindGroup,
}

impl GpuWork {
    fn new(gpu: GpuContext<'_>, health: &DeviceHealth) -> Self {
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
            health: health.clone(),
            queue: queue.clone(),
            pipeline,
            binding,
        }
    }

    fn tick(&self, capture: &TraceCapture) -> Result<()> {
        self.health.check()?;
        trace_scope!("Host compute dispatch");
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        capture.with_gpu_frame(|frame| {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("example workload"),
                timestamp_writes: frame
                    .and_then(|frame| frame.pass_timestamps("Compute dispatch"))
                    .map(GpuPassTimestamps::compute),
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.binding, &[]);
            pass.dispatch_workgroups(256, 1, 1);
        });
        let submitted = yarugc_engine::upload::submit_commands(&self.queue, [encoder.finish()]);
        self.health.check()?;
        let _ = submitted?;
        Ok(())
    }
}

struct App {
    capture: Option<TraceCapture>,
    options: CaptureOptions,
    adapter_name: Option<String>,
    window: Option<ProfilerWindow>,
    gpu: Option<GpuWork>,
    next_frame: Instant,
    error: Option<anyhow::Error>,
    smoke_remaining: Option<NonZeroU32>,
    proxy: EventLoopProxy<()>,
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
        let instance = NativeInstance::new(wgpu::Backends::VULKAN);
        let surface = instance.instance().create_surface(window.clone())?;
        let adapter = adapter::select(
            &instance,
            self.adapter_name.as_deref(),
            Some(&surface),
            wgpu::Features::TIMESTAMP_QUERY,
        )?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features: TraceCapture::optional_features(&adapter),
                required_limits: {
                    let mut limits = wgpu::Limits::default();
                    TraceCapture::configure_limits(&adapter, &mut limits);
                    limits
                },
                ..Default::default()
            }))?;
        let proxy = self.proxy.clone();
        let health = DeviceHealth::observe(&device, UncapturedErrors::DefaultHandler, move |_| {
            let _ = proxy.send_event(());
        });
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let target = WindowTarget::new(window, surface, instance.instance(), &adapter)?;
        let mut imaging = Renderer::new(Backend::VelloHybrid)?;
        let font = peniko::FontData::new(
            peniko::Blob::new(Arc::new(include_bytes!(
                "../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf"
            ))),
            0,
        );
        self.capture = Some(TraceCapture::new(gpu, &adapter, self.options).and_then(
            |capture| {
                anyhow::ensure!(
                    capture.prepare_current_thread(),
                    "cannot prepare main trace lane"
                );
                self.gpu = Some(GpuWork::new(gpu, &health));
                self.window = Some(ProfilerWindow::new(
                    target,
                    gpu,
                    &health,
                    &mut imaging,
                    &font,
                    capture.clone(),
                    PanelOptions::default(),
                )?);
                Ok(capture)
            },
        )?);
        Ok(())
    }

    fn frame(&mut self) -> Result<()> {
        self.capture
            .as_ref()
            .context("missing capture session")
            .and_then(|capture| {
                if let Some(gpu) = &self.gpu {
                    gpu.tick(capture)?;
                }
                if let Some(window) = &mut self.window {
                    window.finish_host_frame()?;
                } else {
                    capture.finish_frame()?;
                }
                Ok(())
            })
    }

    fn verify_smoke(&self) -> Result<()> {
        self.capture
            .as_ref()
            .context("missing capture session")
            .and_then(|capture| self.verify_capture(capture))
    }

    fn verify_capture(&self, capture: &TraceCapture) -> Result<()> {
        let frame = capture
            .history()
            .frames()
            .back()
            .copied()
            .context("missing captured frame")?;
        let mut workers = 0;
        capture.visit_lanes(|lane| {
            if lane.name.starts_with("Worker") {
                workers += 1;
            }
        });
        anyhow::ensure!(
            workers == 4,
            "expected four distinct worker lanes, got {workers}"
        );
        let work = self.gpu.as_ref().context("missing GPU workload")?;
        let gpu = GpuContext {
            device: &work.device,
            queue: &work.queue,
        };
        let mut overlay = false;
        for epoch in frame.epoch.saturating_sub(2)..=frame.epoch {
            let intervals = support::gpu_intervals(gpu, capture, epoch)?;
            overlay |= support::named_interval(&intervals, "Profiler overlay").is_some();
        }
        anyhow::ensure!(overlay, "missing native window GPU self-profile");
        writeln!(
            stdout().lock(),
            "NATIVE_PROFILER_SMOKE frame={} workers={workers} bytes={}",
            frame.epoch,
            capture.stats().retained_bytes
        )?;
        Ok(())
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
        if self.error.is_none() {
            self.error = Some(
                self.gpu
                    .as_ref()
                    .and_then(|gpu| gpu.health.check().err())
                    .map_or(error, Into::into),
            );
        }
        event_loop.exit();
    }
}

impl ApplicationHandler for App {
    fn user_event(&mut self, event_loop: &ActiveEventLoop, (): ()) {
        if let Some(gpu) = &self.gpu
            && let Err(error) = gpu.health.check()
        {
            self.fail(event_loop, error.into());
        }
    }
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
        if self.error.is_some() {
            return;
        }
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

fn options() -> Result<(CaptureOptions, Option<NonZeroU32>, Option<String>)> {
    let mut limits = CaptureOptions::default();
    let mut smoke_frames = None;
    let mut adapter_name = None;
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
            "--history-frames" => {
                limits.frames = value.parse()?;
            }
            "--adapter" => adapter_name = Some(value),
            "--smoke-frames" => {
                smoke_frames = Some(value.parse::<NonZeroU32>()?);
            }
            _ => anyhow::bail!("unknown profiler option: {flag}"),
        }
    }
    Ok((limits, smoke_frames, adapter_name))
}

fn main() -> Result<()> {
    let event_loop = EventLoop::<()>::with_user_event().build()?;
    let (limits, smoke_remaining, adapter_name) = options()?;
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
                            trace_scope!("Simulation update");
                            {
                                trace_scope!("Integrate");
                                cpu_work(200_000 + index * 75_000);
                            }
                            {
                                trace_scope!("Spatial query");
                                cpu_work(100_000);
                            }
                        }
                        thread::sleep(Duration::from_millis(4 + u64::from(index)));
                    }
                })?,
        );
    }
    let mut app = App {
        capture: None,
        options: limits,
        adapter_name,
        window: None,
        gpu: None,
        next_frame: Instant::now(),
        error: None,
        smoke_remaining,
        proxy: event_loop.create_proxy(),
    };
    let result = event_loop.run_app(&mut app);
    running.store(false, Ordering::Relaxed);
    for worker in workers {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("example worker panicked"))?;
    }
    result?;
    if let Some(error) = app.error.take() {
        return Err(error);
    }
    drop(app);
    Ok(())
}
