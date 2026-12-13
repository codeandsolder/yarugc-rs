// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use winit::platform::x11::EventLoopBuilderExtX11;
use yarugc_upload::{
    device::{Capability, ENCODER_TIMESTAMPS, LimitPolicy},
    device_health::{DeviceFailure, DeviceHealth},
};
use yarugc_widgets::{properties::ContentColor, widgets::Label};

#[derive(Default)]
struct Driver {
    starts: usize,
    created: Vec<WindowId>,
    actions: Vec<(WindowId, u32)>,
    devices: Vec<wgpu::Device>,
    health: Vec<DeviceHealth>,
    failures: Vec<DeviceFailure>,
    lost_devices: Vec<GpuDeviceId>,
}

impl AppDriver for Driver {
    fn on_action(&mut self, _: WindowId, _: &mut DriverCtx<'_>, _: WidgetId, _: ErasedAction) {}

    fn on_start(&mut self, state: &mut NativeAppState) {
        self.starts += 1;
        assert!(
            state.set_device_request(DeviceRequest {
                optional_capabilities: vec![Capability::new(ENCODER_TIMESTAMPS)],
                limit_policy: LimitPolicy::BufferCapacity,
                ..Default::default()
            }),
            "the initial window must use the shared application device request"
        );
    }

    fn on_window_created(&mut self, id: WindowId, _: &mut Window) {
        self.created.push(id);
    }

    fn on_wgpu_ready(&mut self, wgpu: &WgpuContext<'_>) {
        assert_eq!(
            wgpu.device.limits().max_buffer_size,
            wgpu.adapter.limits().max_buffer_size,
            "initial and replacement Winit devices preserve the buffer policy"
        );
        assert_eq!(
            wgpu.device.limits().max_storage_buffer_binding_size,
            wgpu.adapter.limits().max_storage_buffer_binding_size,
            "initial and replacement devices use the full binding capacity"
        );
        let supported = wgpu.adapter.features();
        let enabled = wgpu.device.features();
        assert_eq!(
            enabled & ENCODER_TIMESTAMPS,
            if supported.contains(ENCODER_TIMESTAMPS) {
                ENCODER_TIMESTAMPS
            } else {
                wgpu::Features::empty()
            },
            "both incarnations negotiate the optional timestamp group atomically"
        );
        assert_eq!(
            enabled.contains(wgpu::Features::CLEAR_TEXTURE),
            supported.contains(wgpu::Features::CLEAR_TEXTURE),
            "the retained backend adds its independent optional feature"
        );
        self.devices.push(wgpu.device.clone());
        self.health.push(wgpu.health.clone());
    }

    fn on_wgpu_lost(&mut self, id: GpuDeviceId, failure: &DeviceFailure) {
        self.lost_devices.push(id);
        self.failures.push(failure.clone());
    }

    fn on_async_action(&mut self, id: WindowId, ctx: &mut DriverCtx<'_>, action: ErasedAction) {
        assert!(
            self.created.contains(&id),
            "async action arrived before window {id:?} initialization"
        );
        let Ok(value) = action.downcast::<u32>() else {
            unreachable!("lifecycle test sends only u32 actions");
        };
        let value = *value;
        self.actions.push((id, value));
        if value == 99 {
            ctx.exit();
        }
    }
}

struct Lifecycle {
    state: NativeAppState,
    driver: Driver,
    initial: WindowId,
    ran: bool,
}

fn hidden_window() -> NewWindow {
    NewWindow::new(
        WindowAttributes::default().with_visible(false),
        Label::new("lifecycle test").prepare().erased(),
    )
}

impl Lifecycle {
    fn send_action(&mut self, event_loop: &ActiveEventLoop, id: WindowId, value: u32) {
        self.state.handle_user_event(
            event_loop,
            NativeUserEvent::AsyncAction(id, Box::new(value)),
            &mut self.driver,
        );
    }

    fn resume(&mut self, event_loop: &ActiveEventLoop) {
        self.state.handle_resumed(event_loop, &mut self.driver);
    }

    fn prepare_surface(&mut self, id: WindowId) -> GpuDeviceId {
        let Some(handle) = self.state.handle_id(id) else {
            unreachable!("test window {id:?} must have a native handle");
        };
        let window = &self.state.windows[&handle];
        let Some(surface) = NativeAppState::prepare_surface(
            &mut self.state.render_cx,
            &mut self.state.surfaces,
            window,
            window.render_root.size(),
            &mut self.driver,
        ) else {
            unreachable!("test window {id:?} must have a render surface");
        };
        surface.dev_id
    }

    fn exercise_native_swapchain(&mut self, id: WindowId, device_id: GpuDeviceId) {
        let Some(handle_id) = self.state.handle_id(id) else {
            unreachable!("native swapchain probe window");
        };
        let window = &self.state.windows[&handle_id].handle;
        let handle = &self.state.render_cx.devices[&device_id];
        let Some(surface) = self.state.surfaces.get_mut(&handle_id) else {
            unreachable!("native swapchain probe surface");
        };
        // A failed resize must leave both the old render target and the
        // presentation extent intact, so the existing surface can still draw.
        let old_extent = surface.target.extent();
        let limit = handle.device.limits().max_texture_dimension_2d;
        for [width, height] in [[0, 1], [limit + 1, 1], [1, limit + 1]] {
            assert!(
                self.state
                    .render_cx
                    .resize_surface(surface, width, height)
                    .is_err(),
                "invalid resize {width}x{height} must fail before replacing resources"
            );
            assert_eq!(
                surface.target.extent(),
                old_extent,
                "rejected resize retains the original target extent"
            );
            assert_eq!(
                [
                    surface.swapchain.config().width,
                    surface.swapchain.config().height
                ],
                old_extent,
                "rejected resize retains the original swapchain configuration"
            );
        }
        let swapchain = &mut surface.swapchain;
        let extent = [swapchain.config().width, swapchain.config().height];
        // A minimized extent must be suppressed without configuring WGPU.
        swapchain.resize([0, extent[1]]);
        assert!(
            matches!(swapchain.acquire(), Ok(Acquisition::Hidden)),
            "zero-size native swapchain must not acquire a frame"
        );
        swapchain.resize(extent);
        let Ok(Acquisition::Ready(frame)) = swapchain.acquire() else {
            unreachable!("restored visible X11 swapchain must acquire a frame");
        };
        assert_eq!(
            [frame.texture().width(), frame.texture().height()],
            extent,
            "restored native surface must have the requested extent"
        );
        // Discard the frame before explicitly reconfiguring the same surface.
        drop(frame);
        swapchain.request_reconfigure();
        let Ok(Acquisition::Ready(frame)) = swapchain.acquire() else {
            unreachable!("native swapchain must acquire after a discarded frame");
        };
        let view = frame.view();
        let mut encoder = handle
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("native swapchain regression"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLUE),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..wgpu::RenderPassDescriptor::default()
            });
        }
        assert!(
            yarugc_upload::submit_commands(&handle.queue, [encoder.finish()]).is_ok(),
            "native swapchain submission must succeed"
        );
        window.pre_present_notify();
        assert!(
            frame.present(&handle.queue).is_ok(),
            "native swapchain presents on a live device"
        );
        assert!(
            handle
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .is_ok(),
            "native swapchain presentation must complete"
        );
    }

    fn exercise_gpu_recovery(
        &mut self,
        event_loop: &ActiveEventLoop,
        first: WindowId,
        second: WindowId,
    ) {
        let old = self.prepare_surface(first);
        assert_eq!(
            self.prepare_surface(second),
            old,
            "compatible windows must share their initial GPU device"
        );
        assert_eq!(
            self.state.gpu_device_id(first),
            Some(old),
            "surface must expose its initial device identity"
        );
        assert_eq!(
            self.state.present_mode(first),
            Some(wgpu::PresentMode::AutoVsync),
            "initial surface must use the requested presentation mode"
        );
        assert_eq!(
            self.driver.devices.len(),
            1,
            "initial shared device must be announced only once"
        );
        let device = self.driver.devices[0].clone();

        self.exercise_native_swapchain(first, old);

        // Explicit destruction follows the same WGPU callback path as a lost
        // physical device. Poll to drain callbacks before delivering the event.
        device.destroy();
        let _ = self.state.render_cx.instance.instance().poll_all(true);
        assert!(
            self.state.render_cx.devices[&old].is_lost(),
            "destroying the GPU device must trigger its loss callback"
        );
        assert!(
            matches!(
                self.state.render_cx.devices[&old].health.failure(),
                Some(DeviceFailure::Lost {
                    reason: wgpu::DeviceLostReason::Destroyed,
                    ..
                })
            ),
            "the failed native incarnation retains the typed destruction reason"
        );
        let failure = self.state.render_cx.devices[&old].health.failure();
        for surface in self.state.surfaces.values_mut() {
            assert_eq!(
                surface.swapchain.acquire().err().as_ref(),
                failure,
                "every surface must reject acquisition on the failed incarnation"
            );
        }
        self.state.handle_user_event(
            event_loop,
            NativeUserEvent::GpuDeviceLost(old),
            &mut self.driver,
        );
        assert!(
            self.state.surfaces.is_empty(),
            "all surfaces on the destroyed device must be detached"
        );
        assert!(
            self.state.render_cx.devices.is_empty(),
            "lost device must leave the live registry"
        );
        assert_eq!(
            self.state.gpu_device_id(first),
            None,
            "detached surface cannot report a live device"
        );
        assert_eq!(
            self.state.present_mode(first),
            None,
            "detached surface cannot report a configured mode"
        );
        assert_eq!(
            self.driver.lost_devices,
            [old],
            "driver must receive exactly one loss notification for the old device"
        );
        assert_eq!(self.driver.failures.len(), 1, "one typed terminal failure");
        assert!(
            !self.state.set_device_request(DeviceRequest::default()),
            "device configuration must stay frozen after initial allocation"
        );

        assert_eq!(
            self.driver.health[0].failure(),
            self.driver.failures.first(),
            "a consumer retains the exact delivered failure after the host removes its device"
        );
        self.exercise_replacement_device(event_loop, first, second, old, &device);
    }

    fn exercise_replacement_device(
        &mut self,
        event_loop: &ActiveEventLoop,
        first: WindowId,
        second: WindowId,
        old: GpuDeviceId,
        device: &wgpu::Device,
    ) {
        let new = self.prepare_surface(first);
        assert_ne!(new, old, "replacement device must have a fresh identity");
        assert_eq!(
            self.prepare_surface(second),
            new,
            "both compatible surfaces must reuse the replacement device"
        );
        assert_eq!(
            self.state.gpu_device_id(first),
            Some(new),
            "recreated surface must expose replacement identity"
        );
        assert_eq!(
            self.driver.devices.len(),
            2,
            "replacement device must be announced exactly once"
        );
        assert_ne!(
            &self.driver.devices[1], device,
            "replacement must use a distinct WGPU device"
        );
        assert!(
            self.driver.health[1].check().is_ok(),
            "replacement health is independent"
        );
        assert_eq!(
            self.driver.health[0].failure(),
            self.driver.failures.first(),
            "old failure survives replacement"
        );
        // Late duplicate loss notification cannot discard replacement surfaces.
        self.state.handle_user_event(
            event_loop,
            NativeUserEvent::GpuDeviceLost(old),
            &mut self.driver,
        );
        assert_eq!(
            self.state.surfaces.len(),
            2,
            "stale loss notifications cannot detach replacement surfaces"
        );
        assert_eq!(
            self.driver.lost_devices,
            [old],
            "driver must receive exactly one loss notification for the old device"
        );
        assert_eq!(self.driver.failures.len(), 1, "one typed terminal failure");
        assert_eq!(
            self.state.render_cx.devices.len(),
            1,
            "only the replacement device may remain registered"
        );
        assert_eq!(
            self.prepare_surface(first),
            new,
            "stale loss notification must not force another replacement"
        );
        assert_eq!(
            self.driver.devices.len(),
            2,
            "replacement device must be announced exactly once"
        );
    }

    fn exercise(&mut self, event_loop: &ActiveEventLoop) {
        // A task started while constructing the initial window can finish
        // before the first native resume.
        self.send_action(event_loop, self.initial, 1);
        assert!(
            self.driver.actions.is_empty(),
            "actions before initial resume must remain queued"
        );
        self.resume(event_loop);
        assert_eq!(
            self.driver.starts, 1,
            "startup must run only once across resumes"
        );
        assert_eq!(
            self.driver.created,
            [self.initial],
            "initial window must be initialized exactly once"
        );
        assert_eq!(
            self.driver.actions,
            [(self.initial, 1)],
            "only the initial action may be delivered before the next resume"
        );

        self.resume(event_loop);
        assert_eq!(
            self.driver.starts, 1,
            "startup must run only once across resumes"
        );

        let mut properties = DefaultProperties::new();
        let _ = properties.insert::<Label, _>(ContentColor::new(Color::WHITE));
        let window = hidden_window().with_default_properties(Arc::new(properties));
        let live = window.id;
        assert!(
            self.state.create_window(event_loop, window).is_ok(),
            "live window creation must succeed"
        );
        self.state.handle_signals(event_loop, &mut self.driver);
        assert_eq!(
            self.driver.created,
            [self.initial, live],
            "new live window must be initialized without restarting app"
        );
        let Some(window) = self.state.window_mut(live) else {
            unreachable!("new live window must be registered");
        };
        assert_eq!(
            window
                .render_root()
                .get_content_root()
                .map(|root| root.get_prop::<ContentColor>().color),
            Some(Color::WHITE),
            "new window must receive its per-window properties"
        );
        window.set_default_properties(None);
        assert_eq!(
            window
                .render_root()
                .get_content_root()
                .map(|root| root.get_prop::<ContentColor>().color),
            Some(Color::BLACK),
            "removing an override must restore application defaults"
        );
        window.set_base_color(Color::WHITE);
        assert_eq!(
            window.base_color(),
            Color::WHITE,
            "runtime base-color update must take effect"
        );

        self.exercise_suspension(event_loop, live);
    }

    fn exercise_suspension(&mut self, event_loop: &ActiveEventLoop, live: WindowId) {
        self.state.handle_suspended(event_loop);
        let pending = hidden_window();
        let pending_id = pending.id;
        assert!(
            self.state.create_window(event_loop, pending).is_ok(),
            "suspended window must queue successfully"
        );
        let cancelled = hidden_window();
        let cancelled_id = cancelled.id;
        assert!(
            self.state.create_window(event_loop, cancelled).is_ok(),
            "cancellable window must queue successfully"
        );
        self.send_action(event_loop, live, 2);
        self.send_action(event_loop, pending_id, 3);
        self.send_action(event_loop, cancelled_id, 4);
        assert!(
            self.state.close_window(cancelled_id),
            "queued window must be cancellable before creation"
        );
        assert_eq!(
            self.driver.actions,
            [(self.initial, 1)],
            "only the initial action may be delivered before the next resume"
        );
        self.resume(event_loop);

        assert_eq!(
            self.driver.starts, 1,
            "startup must run only once across resumes"
        );
        assert_eq!(
            self.driver.created,
            [self.initial, live, pending_id],
            "only surviving queued window may be initialized on resume"
        );
        assert_eq!(
            self.driver.actions,
            [(self.initial, 1), (live, 2), (pending_id, 3)],
            "resume must deliver surviving queued actions in order"
        );
        assert!(
            self.state.suspended_actions.is_empty(),
            "resume must drain the suspended action queue"
        );

        self.exercise_gpu_recovery(event_loop, self.initial, live);

        self.send_action(event_loop, pending_id, 99);
        assert!(
            self.state.exit,
            "async exit action must update application state"
        );
        assert!(
            event_loop.exiting(),
            "async exit must stop the native event loop without another window event"
        );
    }
}

impl ApplicationHandler<NativeUserEvent> for Lifecycle {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.ran {
            self.ran = true;
            self.exercise(event_loop);
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: HandleId, _: WinitWindowEvent) {}
}

#[test]
#[ignore = "Requires an X11 display; CI runs explicitly with xvfb-run."]
fn native_window_lifecycle_and_gpu_recovery() {
    let event_loop = EventLoop::with_user_event()
        .with_x11()
        .with_any_thread(true)
        .build()
        .unwrap();
    let initial = NewWindow::new(
        WindowAttributes::default()
            .with_visible(true)
            .with_inner_size(PhysicalSize::new(320, 240)),
        Label::new("lifecycle and swapchain test")
            .prepare()
            .erased(),
    );
    let initial_id = initial.id;
    let mut properties = DefaultProperties::new();
    let _ = properties.insert::<Label, _>(ContentColor::new(Color::BLACK));
    let mut lifecycle = Lifecycle {
        state: NativeAppState::new(
            event_loop.create_proxy(),
            event_loop.owned_display_handle(),
            vec![initial],
            properties,
            Backend::VelloHybrid,
        )
        .unwrap(),
        driver: Driver::default(),
        initial: initial_id,
        ran: false,
    };
    assert!(
        matches!(lifecycle.state.clipboard_cx, NativeClipboard::System(_)),
        "An X11 display must select the X11 clipboard implementation"
    );
    let text = "Clipboard round trip — Unicode ✓".to_owned();
    lifecycle
        .state
        .clipboard_cx
        .set_contents(text.clone())
        .unwrap();
    assert_eq!(lifecycle.state.clipboard_cx.get_contents().unwrap(), text);
    event_loop.run_app(&mut lifecycle).unwrap();
    assert!(lifecycle.ran);
}
