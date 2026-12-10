// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Run the host GPU contract inside a real WebGPU browser.

#[cfg(target_arch = "wasm32")]
#[path = "support/host_contract.rs"]
mod host_contract;

#[cfg(target_arch = "wasm32")]
#[path = "support/input_contract.rs"]
mod input_contract;

/// Run the shared GPU pixel and retained-widget regressions.
///
/// The returned promise rejects if GPU setup, rendering or readback fails.
/// Contract assertion failures trap the test.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn exercise_gpu(canvas: web_sys::HtmlCanvasElement) -> wasm_bindgen_futures::js_sys::Promise {
    wasm_bindgen_futures::future_to_promise(async move {
        run_contract(canvas)
            .await
            .map(|()| wasm_bindgen::JsValue::UNDEFINED)
            .map_err(|error| wasm_bindgen::JsValue::from_str(&error.to_string()))
    })
}

/// Verify real browser event conversion using DOM events created by the test
/// page and a canvas whose CSS size differs from its physical framebuffer.
#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn exercise_dom_input(canvas: web_sys::HtmlCanvasElement, events: web_sys::js_sys::Array) {
    use web_sys::wasm_bindgen::JsCast;
    use yarugc::ui::core::PointerEvent;
    use yarugc::web_input::BrowserInput;

    let mut input = BrowserInput::default();
    let mut pointer = |index| {
        let event = events
            .get(index)
            .dyn_into::<web_sys::PointerEvent>()
            .expect("test pointer event");
        input
            .pointer(&canvas, &event)
            .expect("translated pointer event")
    };
    exercise_contacts(&mut pointer);
    let mouse = exercise_chords(&mut pointer);
    exercise_wheel_and_key(&canvas, &events, mouse);

    // Releasing a drag away from its press must not extend a click series.
    assert!(matches!(pointer(14), PointerEvent::Up(_)));
    let PointerEvent::Down(after_drag) = pointer(15) else {
        panic!("click after drag");
    };
    assert_eq!(after_drag.state.count, 1);
    // A hidden canvas still owes the captured contact a cancellation.
    canvas.set_width(0);
    let PointerEvent::Cancel(hidden_release) = pointer(16) else {
        panic!("hidden canvas release");
    };
    assert_eq!(hidden_release, after_drag.pointer);
    canvas.set_width(300);
    let PointerEvent::Down(after_cancel) = pointer(17) else {
        panic!("click after cancellation");
    };
    assert_eq!(after_cancel.state.count, 1);
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_contacts(pointer: &mut impl FnMut(u32) -> yarugc::ui::core::PointerEvent) {
    use yarugc::ui::core::{
        PointerButton, PointerEvent, PointerId, PointerType, keyboard::Modifiers,
    };
    use yarugc::ui::dpi::{PhysicalPosition, PhysicalSize};
    let PointerEvent::Down(pen) = pointer(0) else {
        panic!("pen down")
    };
    assert_eq!(pen.pointer.pointer_type, PointerType::Pen);
    assert_ne!(pen.pointer.pointer_id, Some(PointerId::PRIMARY));
    assert_eq!(pen.state.position, PhysicalPosition::new(29.625, 41.0));
    assert_eq!(pen.state.contact_geometry, PhysicalSize::new(4.5, 10.0));
    assert_eq!(pen.button, Some(PointerButton::Primary));
    assert!(pen.state.buttons.contains(PointerButton::Primary));
    assert_eq!(pen.state.pressure.to_bits(), 0.75_f32.to_bits());
    assert!(pen.state.modifiers.contains(Modifiers::SHIFT));
    assert_eq!(pen.state.count, 1);
    let PointerEvent::Down(touch) = pointer(1) else {
        panic!("touch down")
    };
    assert_eq!(touch.pointer.pointer_type, PointerType::Touch);
    assert_ne!(touch.pointer.pointer_id, pen.pointer.pointer_id);
    let PointerEvent::Cancel(cancelled) = pointer(2) else {
        panic!("touch cancel")
    };
    assert_eq!(cancelled, touch.pointer);
    let PointerEvent::Move(moved) = pointer(3) else {
        panic!("pen move")
    };
    assert_eq!(moved.pointer, pen.pointer);
    assert_eq!(moved.current.count, 1);
    let PointerEvent::Up(released) = pointer(4) else {
        panic!("pen up")
    };
    assert_eq!(released.pointer, pen.pointer);
    assert!(released.state.buttons.is_empty());
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_chords(
    pointer: &mut impl FnMut(u32) -> yarugc::ui::core::PointerEvent,
) -> yarugc::ui::core::PointerInfo {
    use yarugc::ui::core::{PointerButton, PointerEvent, PointerId};
    let PointerEvent::Down(mouse) = pointer(5) else {
        panic!("mouse down")
    };
    assert_eq!(mouse.pointer.pointer_id, Some(PointerId::PRIMARY));
    let PointerEvent::Down(chord) = pointer(6) else {
        panic!("secondary chord down")
    };
    assert_eq!(chord.pointer, mouse.pointer);
    assert_eq!(chord.button, Some(PointerButton::Secondary));
    assert!(chord.state.buttons.contains(PointerButton::Primary));
    assert!(chord.state.buttons.contains(PointerButton::Secondary));
    let PointerEvent::Up(chord) = pointer(7) else {
        panic!("secondary chord up")
    };
    assert_eq!(chord.button, Some(PointerButton::Secondary));
    assert!(chord.state.buttons.contains(PointerButton::Primary));
    assert!(!chord.state.buttons.contains(PointerButton::Secondary));
    assert!(matches!(pointer(8), PointerEvent::Up(_)));
    let PointerEvent::Down(second_click) = pointer(9) else {
        panic!("second click")
    };
    assert_eq!(second_click.state.count, 2);

    mouse.pointer
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_wheel_and_key(
    canvas: &web_sys::HtmlCanvasElement,
    events: &web_sys::js_sys::Array,
    mouse: yarugc::ui::core::PointerInfo,
) {
    use web_sys::wasm_bindgen::JsCast;
    use yarugc::ui::core::{
        PointerEvent, ScrollDelta,
        keyboard::{Code, KeyState, Location, Modifiers},
    };
    use yarugc::ui::dpi::PhysicalPosition;
    use yarugc::web_input::{self, BrowserInput};
    for (index, expected) in [
        (
            10,
            ScrollDelta::PixelDelta(PhysicalPosition::new(-4.5, 8.0)),
        ),
        (11, ScrollDelta::LineDelta(-3.0, 4.0)),
        (12, ScrollDelta::PageDelta(-3.0, 4.0)),
    ] {
        let event = events
            .get(index)
            .dyn_into::<web_sys::WheelEvent>()
            .expect("test wheel");
        let Some(PointerEvent::Scroll(scroll)) = BrowserInput::wheel(canvas, &event) else {
            panic!("wheel event did not translate");
        };
        assert_eq!(scroll.delta, expected);
        assert_eq!(scroll.pointer, mouse);
        assert_eq!(scroll.state.position, PhysicalPosition::new(29.625, 41.0));
    }
    let key = events
        .get(13)
        .dyn_into::<web_sys::KeyboardEvent>()
        .expect("test key");
    let key = web_input::keyboard(&key).expect("translated key");
    assert_eq!(key.code, Code::ShiftRight);
    assert_eq!(key.state, KeyState::Down);
    assert_eq!(key.location, Location::Right);
    assert!(key.modifiers.contains(Modifiers::SHIFT));
    assert!(key.repeat && key.is_composing);
}

#[cfg(target_arch = "wasm32")]
fn run_contract(canvas: web_sys::HtmlCanvasElement) -> host_contract::LocalFuture<'static> {
    Box::pin(async move {
        console_error_panic_hook::set_once();
        input_contract::exercise_input();
        let instance = wgpu::Instance::default();
        let extent = [canvas.width(), canvas.height()];
        let surface = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await?;
        assert_eq!(
            adapter.get_info().backend,
            wgpu::Backend::BrowserWebGpu,
            "browser regression must use WebGPU"
        );
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await?;
        host_contract::exercise(&adapter, &device, &queue).await?;
        host_contract::exercise_sparse_composition(&device, &queue).await?;
        #[cfg(feature = "readouts")]
        {
            host_contract::exercise_readouts(&adapter, &device, &queue).await?;
            host_contract::exercise_text_runs(&device, &queue).await?;
        }
        present_window(&adapter, &device, &queue, &surface, extent).await
    })
}

#[cfg(target_arch = "wasm32")]
fn present_window<'a>(
    adapter: &'a wgpu::Adapter,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    surface: &'a wgpu::Surface<'_>,
    extent: [u32; 2],
) -> host_contract::LocalFuture<'a> {
    Box::pin(async move {
        use yarugc::{Compositor, Layer, Refresh};
        use yarugc_imaging::texture_render::{Backend, Renderer};
        let config = surface
            .get_default_config(adapter, extent[0], extent[1])
            .ok_or("canvas configuration unavailable")?;
        surface.configure(device, &config);
        let compositor = Compositor::new(device, config.format);
        let mut renderer = Renderer::new(Backend::Vello)?;
        let mut window = host_contract::new_test_window();
        assert!(
            matches!(
                window.refresh(&compositor, &mut renderer, adapter, device, queue)?,
                Refresh::Painted { .. }
            ),
            "browser canvas host must paint the retained widget"
        );
        let composition = compositor.prepare(
            extent,
            &[Layer::at(
                window
                    .surface()
                    .ok_or("retained browser window has no surface")?,
                [4.0, 4.0],
            )],
        )?;
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            other => return Err(format!("browser canvas acquisition failed: {other:?}").into()),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        host_contract::draw_over_host_scene(&mut encoder, &view, &compositor, &composition)?;
        let _ = yarugc::upload::submit_commands(queue, [encoder.finish()])?;
        queue.present(frame);
        let (sender, receiver) = futures_channel::oneshot::channel();
        queue.on_submitted_work_done(move || {
            let _ = sender.send(());
        });
        receiver.await?;
        Ok(())
    })
}

fn main() {}
