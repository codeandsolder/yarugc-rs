// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use num_traits::ToPrimitive;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use peniko::FontData;
use winit::{
    event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{Window, WindowId},
};
use yarugc::imaging::texture_render::Renderer;
use yarugc::upload::{
    device_health::DeviceHealth,
    swapchain::{Acquisition, Swapchain},
};
use yarugc_engine::{gpu_work::GpuContext, trace::TraceCapture, trace_scope_guard};

use crate::{OverlayMode, PanelOptions, ProfilerPanel};

/// Surface and window created by the application's event loop.
#[derive(Debug)]
pub struct WindowTarget {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    config: wgpu::SurfaceConfiguration,
}

impl WindowTarget {
    /// Select a compatible swapchain configuration.
    ///
    /// # Errors
    /// The adapter cannot present to the supplied surface.
    pub fn new(
        window: Arc<Window>,
        surface: wgpu::Surface<'static>,
        instance: &wgpu::Instance,
        adapter: &wgpu::Adapter,
    ) -> Result<Self> {
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(adapter, size.width.max(1), size.height.max(1))
            .context("profiler surface is incompatible with the application adapter")?;
        // A secondary diagnostic surface should not add another FIFO/vsync
        // barrier to the application's render loop. Prefer tear-free mailbox.
        config.present_mode = if surface
            .get_capabilities(adapter)
            .present_modes
            .contains(&wgpu::PresentMode::Mailbox)
        {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::AutoNoVsync
        };
        Ok(Self {
            window,
            surface,
            instance: instance.clone(),
            adapter: adapter.clone(),
            config,
        })
    }
}

/// Event handling result; the host retains responsibility for window lifetime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowAction {
    /// Keep processing events.
    Continue,
    /// Remove the profiler window from the host's window registry.
    Close,
}

// A diagnostic window needs at most one frame per monitor refresh, even
// when the application is uncapped. Input-driven inspection can still
// redraw immediately. Preserve the cadence phase under normal frame jitter.
#[derive(Debug)]
struct FrameCadence {
    interval: Duration,
    next: Option<Instant>,
}

impl FrameCadence {
    const fn new(interval: Duration) -> Self {
        Self {
            interval,
            next: None,
        }
    }

    fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    fn defer(&mut self, now: Instant) {
        self.next = Some(now + self.interval);
    }

    fn presented(&mut self, now: Instant, mode: OverlayMode) {
        let phase = self.next.filter(|next| {
            mode == OverlayMode::Frame && now >= *next && now.duration_since(*next) < self.interval
        });
        self.next = Some(phase.unwrap_or(now) + self.interval);
    }
}

fn display_interval(window: &Window) -> Duration {
    const DEFAULT_REFRESH_MILLIHERTZ: u32 = 60_000;
    let rate = window
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .filter(|&rate| rate != 0)
        .unwrap_or(DEFAULT_REFRESH_MILLIHERTZ);
    Duration::from_nanos(1_000_000_000_000 / u64::from(rate))
}

/// Native secondary window sharing the application's GPU device and queue.
/// The host controls the event loop and redraw cadence.
#[derive(Debug)]
pub struct ProfilerWindow {
    window: Arc<Window>,
    swapchain: Swapchain<'static>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    health: DeviceHealth,
    queue: wgpu::Queue,
    panel: ProfilerPanel,
    cursor: Option<[u32; 2]>,
    drag: Option<([u32; 2], bool)>,
    modifiers: ModifiersState,
    occluded: bool,
    cadence: FrameCadence,
    displayed: Option<(u64, bool)>,
}

impl ProfilerWindow {
    /// Construct a native window using the host's shared font renderer and
    /// device-incarnation health. The host owns the sole failure observer.
    ///
    /// # Errors
    /// Reports incompatible font atlas or GPU resources.
    pub fn new(
        target: WindowTarget,
        gpu: GpuContext<'_>,
        health: &DeviceHealth,
        imaging: &mut Renderer,
        font: &FontData,
        capture: TraceCapture,
        mut options: PanelOptions,
    ) -> Result<Self> {
        health.check()?;
        let size = target.window.inner_size();
        options.extent = [size.width, size.height];
        let panel = ProfilerPanel::new(gpu, imaging, font, target.config.format, capture, options)?;
        health.check()?;
        let cadence = FrameCadence::new(display_interval(&target.window));
        Ok(Self {
            window: target.window,
            swapchain: Swapchain::new(target.surface, target.config, gpu.device),
            instance: target.instance,
            adapter: target.adapter,
            device: gpu.device.clone(),
            health: health.clone(),
            queue: gpu.queue.clone(),
            panel,
            cursor: None,
            drag: None,
            modifiers: ModifiersState::empty(),
            occluded: false,
            cadence,
            displayed: None,
        })
    }

    /// The window ID used for event routing.
    #[must_use = "Use the id result."]
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Native window handle.
    #[must_use = "Use the window result."]
    pub fn window(&self) -> &Window {
        &self.window
    }

    /// Access the reusable profiler panel.
    #[must_use = "Use the panel result."]
    pub const fn panel(&self) -> &ProfilerPanel {
        &self.panel
    }

    /// Mutate panel state for host-specific extensions.
    pub const fn panel_mut(&mut self) -> &mut ProfilerPanel {
        &mut self.panel
    }

    /// Schedule a redraw when the window is visible.
    pub fn request_redraw(&self) {
        if self.health.failure().is_none()
            && !self.occluded
            && !self.panel.view().extent.contains(&0)
        {
            self.window.request_redraw();
        }
    }

    /// Request an inspection redraw only if a completed snapshot or recording
    /// state has changed since the last presentation. Hosts call this when
    /// idle, rather than submitting a second overlay on every game frame.
    /// If rate-limited, returns the next deadline for the host's event loop.
    #[must_use = "Wake the host at the returned inspection deadline."]
    pub fn request_refresh(&self, now: Instant) -> Option<Instant> {
        if self.health.failure().is_some() || self.occluded || self.panel.view().extent.contains(&0)
        {
            return None;
        }
        let upload = self.panel.upload_deadline();
        if !self.swapchain.is_lost()
            && !self.swapchain.needs_reconfigure()
            && !self.panel.inspection_pending()
        {
            if let Some(deadline) = upload {
                if deadline > now {
                    return Some(deadline);
                }
            } else if self.displayed == Some(self.snapshot()) {
                return None;
            }
        }
        if let Some(deadline) = self.cadence.next.filter(|&deadline| deadline > now) {
            return Some(deadline);
        }
        self.request_redraw();
        None
    }

    fn snapshot(&self) -> (u64, bool) {
        (
            self.panel.capture().revision(),
            self.panel.capture().recording(),
        )
    }

    fn refresh_cadence(&mut self) {
        let interval = display_interval(&self.window);
        if self.cadence.interval != interval {
            self.cadence = FrameCadence::new(interval);
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.panel.resize([width, height]);
        if self
            .cursor
            .is_some_and(|point| !self.panel.view().contains(point))
        {
            self.clear_pointer();
        }
        self.swapchain.resize([width, height]);
    }

    /// Process one event routed to this window by the application.
    ///
    /// # Errors
    /// Reports GPU errors during a redraw.
    pub fn handle_event(&mut self, event: &WindowEvent) -> Result<WindowAction> {
        if matches!(event, WindowEvent::CloseRequested) {
            return Ok(WindowAction::Close);
        }
        self.health.check()?;
        match event {
            WindowEvent::RedrawRequested => {
                self.redraw(OverlayMode::Inspection)?;
                return Ok(WindowAction::Continue);
            }
            WindowEvent::Resized(size) => self.resize(size.width, size.height),
            WindowEvent::Moved(_) => self.refresh_cadence(),
            WindowEvent::ScaleFactorChanged { .. } => {
                self.refresh_cadence();
                let size = self.window.inner_size();
                self.resize(size.width, size.height);
            }
            WindowEvent::Occluded(value) => self.occluded = *value,
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer_moved([position.x, position.y]);
            }
            WindowEvent::CursorLeft { .. } | WindowEvent::Focused(false) => {
                self.clear_pointer();
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if *state == ElementState::Pressed {
                    self.drag = self.cursor.map(|point| (point, false));
                } else if let Some((_, false)) = self.drag.take()
                    && let Some(point) = self.cursor
                {
                    self.panel.click(point);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(*y),
                    MouseScrollDelta::PixelDelta(point) => point.y,
                };
                if dy.is_finite() && dy != 0.0 {
                    let x = self
                        .cursor
                        .map_or_else(|| self.panel.view().extent[0] / 2, |p| p[0]);
                    if self.panel.uploads_open()
                        || self.modifiers.shift_key()
                        || x < self.panel.view().label_width
                    {
                        self.panel.scroll_rows(if dy > 0.0 { -3 } else { 3 });
                    } else {
                        self.panel.zoom(x, dy > 0.0);
                    }
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.handle_key(event)?;
            }
            _ => return Ok(WindowAction::Continue),
        }
        self.request_redraw();
        Ok(WindowAction::Continue)
    }

    fn clear_pointer(&mut self) {
        self.cursor = None;
        self.drag = None;
        self.panel.hover(None);
    }

    fn pointer_moved(&mut self, position: [f64; 2]) {
        let Some(point) = viewport_pixel(position, self.panel.view().extent) else {
            self.clear_pointer();
            return;
        };
        if let Some((last, moved)) = &mut self.drag
            && (*moved || last[0].abs_diff(point[0]) >= 3)
        {
            self.panel.pan(i64::from(point[0]) - i64::from(last[0]));
            *last = point;
            *moved = true;
        }
        self.cursor = Some(point);
        self.panel.hover(self.cursor);
    }

    fn handle_key(&mut self, event: &KeyEvent) -> Result<()> {
        if self.panel.editing_budget() {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => self.panel.finish_budget(false),
                Key::Named(NamedKey::Enter) => self.panel.finish_budget(true),
                Key::Named(NamedKey::Backspace) => self.panel.budget_backspace(false),
                Key::Character(c)
                    if self.modifiers.control_key() && c.eq_ignore_ascii_case("a") =>
                {
                    self.panel.budget_backspace(true);
                }
                _ => {
                    if let Some(text) = &event.text {
                        self.panel.budget_input(text);
                    }
                }
            }
        } else if self.panel.editing_filter() {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => self.panel.finish_filter(true),
                Key::Named(NamedKey::Enter) => self.panel.finish_filter(false),
                Key::Named(NamedKey::Backspace) => self.panel.filter_backspace(),
                _ => {
                    if let Some(text) = &event.text {
                        self.panel.filter_input(text);
                    }
                }
            }
        } else {
            match &event.logical_key {
                Key::Named(NamedKey::Space) if !event.repeat => {
                    self.panel.toggle_recording()?;
                }
                Key::Named(NamedKey::Home) => self.panel.reset_view(),
                Key::Named(NamedKey::ArrowUp) => self.panel.scroll_rows(-1),
                Key::Named(NamedKey::ArrowDown) => self.panel.scroll_rows(1),
                Key::Named(NamedKey::ArrowLeft) => self.panel.pan(80),
                Key::Named(NamedKey::ArrowRight) => self.panel.pan(-80),
                Key::Character(c) if c.eq_ignore_ascii_case("u") && !event.repeat => {
                    self.panel.toggle_uploads();
                }
                Key::Character(c) if c.eq_ignore_ascii_case("f") => {
                    self.panel.follow_live();
                }
                Key::Character(c) if c.eq_ignore_ascii_case("h") => {
                    self.panel.fit_history();
                }
                Key::Character(c) if c.as_str() == "/" => self.panel.begin_filter(),
                Key::Character(c) if c.eq_ignore_ascii_case("b") => {
                    self.panel.begin_budget();
                }
                Key::Character(c) if c.as_str() == "[" => {
                    self.panel.adjust_budget(true, false)?;
                }
                Key::Character(c) if c.as_str() == "]" => {
                    self.panel.adjust_budget(true, true)?;
                }
                Key::Character(c) if c.as_str() == "," => {
                    self.panel.adjust_budget(false, false)?;
                }
                Key::Character(c) if c.as_str() == "." => {
                    self.panel.adjust_budget(false, true)?;
                }
                Key::Named(NamedKey::PageUp) => self.panel.step_frame(false),
                Key::Named(NamedKey::PageDown) => self.panel.step_frame(true),
                _ => {}
            }
        }
        Ok(())
    }

    /// Finish one host frame, drawing the previous completed history when due.
    ///
    /// When the overlay presents, append capture publication to its existing
    /// command encoder. If presentation is skipped, publish the trace alone.
    /// The caller must not finish the same host frame again.
    ///
    /// # Errors
    /// Reports capture, resource preparation or surface failures.
    pub fn finish_host_frame(&mut self) -> Result<()> {
        if !self.redraw(OverlayMode::Frame)? {
            self.health.check()?;
            let finished = self.panel.capture().finish_frame();
            self.health.check()?;
            finished?;
        }
        Ok(())
    }

    fn redraw(&mut self, mode: OverlayMode) -> Result<bool> {
        self.health.check()?;
        if self.occluded || self.panel.view().extent.contains(&0) {
            return Ok(false);
        }
        let now = Instant::now();
        let snapshot = self.snapshot();
        let unchanged = self.panel.upload_deadline().map_or_else(
            || self.displayed == Some(snapshot),
            |deadline| deadline > now,
        );
        if mode == OverlayMode::Frame
            && (!self.cadence.due(now)
                || (!self.swapchain.is_lost()
                    && !self.swapchain.needs_reconfigure()
                    && unchanged
                    && !self.panel.inspection_pending()))
        {
            return Ok(false);
        }
        let timing = if mode == OverlayMode::Frame {
            trace_scope_guard!("Profiler window encode")
        } else {
            None
        };
        self.swapchain.recover_lost(&self.adapter, || {
            Ok(self.instance.create_surface(Arc::clone(&self.window))?)
        })?;
        self.health.check()?;
        let acquisition = self.swapchain.acquire();
        self.health.check()?;
        let frame = match acquisition {
            Acquisition::Ready(frame) => frame,
            Acquisition::Timeout | Acquisition::Hidden | Acquisition::Outdated { .. } => {
                self.cadence.defer(Instant::now());
                return Ok(false);
            }
            Acquisition::Lost { retry: true } => {
                self.window.request_redraw();
                return Ok(false);
            }
            Acquisition::Lost { retry: false } => {
                anyhow::bail!("replacement profiler surface was lost before presentation")
            }
            Acquisition::Validation => anyhow::bail!("profiler swapchain failed validation"),
        };
        let gpu = GpuContext {
            device: &self.device,
            queue: &self.queue,
        };
        let view = frame.view();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("profiler frame"),
            });
        self.panel.encode(
            gpu,
            &mut encoder,
            &view,
            wgpu::LoadOp::Clear(wgpu::Color {
                r: 0.025,
                g: 0.033,
                b: 0.05,
                a: 1.0,
            }),
            mode,
        )?;
        drop(timing);
        self.health.check()?;
        let submitted: Result<()> = if mode == OverlayMode::Frame {
            self.panel
                .capture()
                .submit_frame(yarugc_engine::gpu_work::Recording::new(encoder))
                .map(|_| ())
        } else {
            yarugc_engine::upload::submit_commands(&self.queue, [encoder.finish()])
                .map(|_| ())
                .map_err(Into::into)
        };
        self.health.check()?;
        submitted?;
        self.panel.after_submit()?;
        self.health.check()?;
        self.window.pre_present_notify();
        frame.present(&self.queue);
        self.health.check()?;
        self.displayed = Some(snapshot);
        self.cadence.presented(now, mode);
        Ok(true)
    }
}

fn viewport_pixel(position: [f64; 2], extent: [u32; 2]) -> Option<[u32; 2]> {
    let coordinate = |value: f64, limit: u32| {
        if !(0.0..f64::from(limit)).contains(&value) {
            return None;
        }
        value.to_u32()
    };
    Some([
        coordinate(position[0], extent[0])?,
        coordinate(position[1], extent[1])?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    mod native_gpu {
        use super::*;
        use winit::{
            application::ApplicationHandler,
            event_loop::{ActiveEventLoop, EventLoop},
            platform::x11::EventLoopBuilderExtX11,
        };
        use yarugc::imaging::texture_render::Backend;
        use yarugc::upload::device_health::{DeviceFailure, UncapturedErrors};
        use yarugc_engine::{
            device::{AdapterSelection, NativeInstance},
            trace::CaptureOptions,
        };

        #[derive(Default)]
        struct Probe {
            result: Option<Result<()>>,
        }

        impl ApplicationHandler for Probe {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.result = Some(exercise(event_loop));
                event_loop.exit();
            }

            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }

        fn exercise(event_loop: &ActiveEventLoop) -> Result<()> {
            let window = Arc::new(
                event_loop.create_window(
                    Window::default_attributes()
                        .with_inner_size(winit::dpi::PhysicalSize::new(640, 480)),
                )?,
            );
            let instance = NativeInstance::new(wgpu::Backends::VULKAN);
            let surface = instance.instance().create_surface(window.clone())?;
            let adapter = pollster::block_on(instance.select(
                AdapterSelection::Power(wgpu::PowerPreference::default()),
                Some(&surface),
                wgpu::Features::empty(),
            ))?;
            let mut required_limits = wgpu::Limits::default();
            TraceCapture::configure_limits(&adapter, &mut required_limits);
            let (device, queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    required_features: TraceCapture::optional_features(&adapter),
                    required_limits,
                    ..Default::default()
                }))?;
            let health = DeviceHealth::observe(&device, UncapturedErrors::Terminal, |_| {});
            let gpu = GpuContext {
                device: &device,
                queue: &queue,
            };
            let capture = TraceCapture::new(gpu, &adapter, CaptureOptions::default())?;
            let target = WindowTarget::new(window, surface, instance.instance(), &adapter)?;
            let mut imaging = Renderer::new(Backend::VelloHybrid)?;
            let font = FontData::new(
                peniko::Blob::new(Arc::new(include_bytes!(
                    "../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf"
                ))),
                0,
            );
            let mut profiler = ProfilerWindow::new(
                target,
                gpu,
                &health,
                &mut imaging,
                &font,
                capture.clone(),
                PanelOptions::default(),
            )?;
            profiler.finish_host_frame()?;
            assert!(
                profiler.displayed.is_some(),
                "healthy native frame is presented"
            );
            let revision = capture.revision();
            // Report a real uncaptured validation error without destroying the
            // device. The device would still accept valid work, so rejection
            // must come from the shared terminal policy, not WGPU itself.
            let _invalid = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("intentional terminal validation"),
                size: 4,
                usage: wgpu::BufferUsages::empty(),
                mapped_at_creation: false,
            });
            device.poll(wgpu::PollType::wait_indefinitely())?;
            let failure = health.failure().context("missing terminal error")?;
            for occluded in [false, true] {
                profiler.occluded = occluded;
                let rejected = profiler
                    .finish_host_frame()
                    .err()
                    .context("failed device accepted a host frame")?;
                assert_eq!(
                    rejected.downcast_ref::<DeviceFailure>(),
                    Some(failure),
                    "both visible and trace-only frames must reject the first diagnostic"
                );
                assert!(
                    profiler.request_refresh(Instant::now()).is_none(),
                    "failed device does not schedule another refresh"
                );
            }
            assert_eq!(
                capture.revision(),
                revision,
                "failure cannot publish another capture epoch"
            );
            let rejected = profiler
                .handle_event(&WindowEvent::RedrawRequested)
                .err()
                .context("failed device accepted inspection redraw")?;
            assert_eq!(
                rejected.downcast_ref::<DeviceFailure>(),
                Some(failure),
                "inspection redraw returns the original failure"
            );
            assert_eq!(
                profiler.handle_event(&WindowEvent::CloseRequested)?,
                WindowAction::Close,
                "terminal failure never prevents closing the window"
            );
            Ok(())
        }

        #[test]
        #[ignore = "requires X11 and a Vulkan adapter"]
        fn failed_profiler_device_rejects_visible_and_trace_only_frames() -> Result<()> {
            let event_loop = EventLoop::builder()
                .with_x11()
                .with_any_thread(true)
                .build()?;
            let mut probe = Probe::default();
            event_loop.run_app(&mut probe)?;
            probe.result.context("profiler probe did not run")?
        }
    }

    #[test]
    fn pointer_coordinates_are_never_clamped_into_the_viewport() {
        let extent = [128, 64];
        assert_eq!(viewport_pixel([0.0, 0.0], extent), Some([0, 0]));
        assert_eq!(viewport_pixel([127.999, 63.999], extent), Some([127, 63]));
        for point in [
            [-0.01, 0.0],
            [128.0, 0.0],
            [0.0, 64.0],
            [f64::NAN, 1.0],
            [1.0, f64::INFINITY],
        ] {
            assert_eq!(viewport_pixel(point, extent), None);
        }
        assert_eq!(viewport_pixel([0.0; 2], [0, 64]), None);
        let edge = f64::from(u32::MAX);
        assert_eq!(
            viewport_pixel([edge.next_down(), 0.0], [u32::MAX, 1]),
            Some([u32::MAX - 1, 0])
        );
        assert_eq!(viewport_pixel([edge, 0.0], [u32::MAX, 1]), None);
    }

    #[test]
    fn frame_cadence_preserves_phase_and_inspection_resets_it() {
        let start = Instant::now();
        let interval = Duration::from_millis(10);
        let mut cadence = FrameCadence::new(interval);
        assert!(cadence.due(start));
        cadence.presented(start, OverlayMode::Frame);
        assert!(!cadence.due(start + Duration::from_millis(9)));
        cadence.presented(start + Duration::from_millis(11), OverlayMode::Frame);
        assert!(cadence.due(start + Duration::from_millis(20)));
        cadence.presented(start + Duration::from_millis(20), OverlayMode::Frame);
        cadence.presented(start + Duration::from_millis(21), OverlayMode::Inspection);
        assert!(!cadence.due(start + Duration::from_millis(30)));
        assert!(cadence.due(start + Duration::from_millis(31)));
        cadence.presented(start + Duration::from_millis(100), OverlayMode::Frame);
        assert!(!cadence.due(start + Duration::from_millis(109)));
        assert!(cadence.due(start + Duration::from_millis(110)));
        cadence.defer(start + Duration::from_millis(112));
        assert!(!cadence.due(start + Duration::from_millis(121)));
        assert!(cadence.due(start + Duration::from_millis(122)));
    }
}
