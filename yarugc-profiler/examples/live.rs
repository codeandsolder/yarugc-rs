// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Live native profiler using real CPU work and asynchronous GPU timestamps.

use std::{
    num::NonZeroUsize,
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
use yarugc_engine::{gpu_work::GpuContext, timing::TimestampRing};
use yarugc_profiler::{
    PanelOptions, ProfilerWindow, WindowAction, WindowTarget,
    profiler::{Capture, GpuClock, LaneInfo, LaneKind, Producer, TraceLayer},
};

const FRAME: Duration = Duration::from_millis(33);
const PURPLE: u32 = u32::from_le_bytes([144, 99, 202, 255]);

struct GpuWork {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    binding: wgpu::BindGroup,
    ring: Option<TimestampRing<()>>,
    clock: Option<GpuClock>,
    lane: Producer,
}

impl GpuWork {
    fn new(gpu: GpuContext<'_>, capture: &Capture) -> Result<Self> {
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
            compilation_options: Default::default(),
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
        let ring = if device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            Some(TimestampRing::new(
                device,
                queue,
                8,
                1,
                "profiler example timestamps",
            )?)
        } else {
            None
        };
        let lane = capture.lane(LaneInfo {
            name: if ring.is_some() {
                "Compute queue".into()
            } else {
                "Timestamps unavailable".into()
            },
            kind: LaneKind::Gpu,
            clock: capture.new_clock(),
        });
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            pipeline,
            binding,
            ring,
            clock: None,
            lane,
        })
    }

    fn tick(&mut self, recording: bool) -> Result<()> {
        self.device.poll(wgpu::PollType::Poll)?;
        if let Some(ring) = &mut self.ring {
            let period_ns = ring.period_ns();
            let wrapped = ring.wrapped();
            ring.collect(|sample| {
                for ticks in sample.ticks {
                    let clock = *self.clock.get_or_insert(GpuClock {
                        tick_origin: ticks[0],
                        ns_origin: 1 << 50,
                        period_ns,
                    });
                    if !clock.record(&self.lane, ticks, "Compute dispatch", 0, PURPLE) {
                        self.lane.report_dropped(1);
                    }
                }
            })?;
            self.lane
                .report_dropped(ring.wrapped().saturating_sub(wrapped));
        }
        let mut token = if recording {
            self.ring.as_mut().and_then(|ring| ring.reserve(()))
        } else {
            None
        };
        if recording && self.ring.is_some() && token.is_none() {
            self.lane.report_dropped(1);
        }
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let timestamp_writes = self.ring.as_ref().zip(token.as_ref()).map(|(ring, token)| {
                wgpu::ComputePassTimestampWrites {
                    query_set: ring.query_set(),
                    beginning_of_pass_write_index: Some(token.query_base()),
                    end_of_pass_write_index: Some(token.query_base() + 1),
                }
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("example workload"),
                timestamp_writes,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.binding, &[]);
            pass.dispatch_workgroups(256, 1, 1);
        }
        if let Some((ring, token)) = self.ring.as_ref().zip(token.as_mut()) {
            ring.resolve(&mut encoder, token)?;
        }
        self.queue.submit([encoder.finish()]);
        if let Some((ring, token)) = self.ring.as_mut().zip(token) {
            ring.submitted(token)?;
        }
        Ok(())
    }
}

struct App {
    capture: Capture,
    window: Option<ProfilerWindow>,
    gpu: Option<GpuWork>,
    next_frame: Instant,
    error: Option<anyhow::Error>,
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
                required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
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
        self.gpu = Some(GpuWork::new(gpu, &self.capture)?);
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

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
        self.error = Some(error);
        event_loop.exit();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            if let Err(error) = self.initialize(event_loop) {
                self.fail(event_loop, error);
            }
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
        if now >= self.next_frame {
            self.next_frame = now + FRAME;
            if let Some(gpu) = &mut self.gpu {
                let recording = self.capture.recording();
                profiling::scope!("Host frame / submit");
                if let Err(error) = gpu.tick(recording) {
                    self.fail(event_loop, error);
                    return;
                }
                profiling::finish_frame!();
            }
            if let Some(window) = &self.window {
                window.request_redraw();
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

fn main() -> Result<()> {
    let event_loop = EventLoop::new()?;
    let capture = Capture::new(NonZeroUsize::new(8192).context("capture capacity")?);
    use tracing_subscriber::prelude::*;
    tracing_subscriber::registry()
        .with(TraceLayer::new(capture.clone()))
        .try_init()?;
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
                            profiling::scope!("Simulation update");
                            {
                                profiling::scope!("Integrate");
                                cpu_work(200_000 + index * 75_000);
                            }
                            {
                                profiling::scope!("Spatial query");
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
