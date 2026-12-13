// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Run the host GPU contract inside a real WebGPU browser.

#[cfg(target_arch = "wasm32")]
#[path = "support/host_contract.rs"]
mod host_contract;

#[cfg(target_arch = "wasm32")]
#[path = "support/animation_contract.rs"]
mod animation_contract;

#[cfg(target_arch = "wasm32")]
#[path = "support/input_contract.rs"]
mod input_contract;

#[cfg(target_arch = "wasm32")]
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};
#[cfg(target_arch = "wasm32")]
wasm_bindgen_test_configure!(run_in_browser);

/// Run real browser GPU and retained-widget tests from Rust. The test runner
/// supplies only its generated wasm-bindgen transport and `WebDriver` lifecycle.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test]
#[expect(
    clippy::future_not_send,
    reason = "WebGPU and DOM futures run on the browser event loop"
)]
async fn shared_browser_gpu_contract() -> Result<(), wasm_bindgen::JsValue> {
    use wasm_bindgen::JsCast;
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or("missing browser document")?;
    let body = document.body().ok_or("missing browser body")?;
    #[cfg(feature = "web-input")]
    {
        let input = document
            .create_element("canvas")?
            .dyn_into::<web_sys::HtmlCanvasElement>()?;
        input.set_width(300);
        input.set_height(200);
        input.set_attribute(
            "style",
            "position:absolute;left:10.25px;top:20.5px;width:200px;height:100px",
        )?;
        body.append_child(&input)?;
        exercise_dom_input(&input, &dom_events()?)?;
        exercise_shared_tap_series(&input)?;
        exercise_capture_lifecycle(&input)?;
        input.remove();
    }
    let canvas = document
        .create_element("canvas")?
        .dyn_into::<web_sys::HtmlCanvasElement>()?;
    canvas.set_width(64);
    canvas.set_height(16);
    body.append_child(&canvas)?;
    let result = run_contract(canvas.clone()).await;
    canvas.remove();
    result.map_err(|error| wasm_bindgen::JsValue::from_str(&error.to_string()))
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn dom_events() -> Result<web_sys::js_sys::Array, wasm_bindgen::JsValue> {
    use web_sys::{
        KeyboardEvent, KeyboardEventInit, PointerEvent, PointerEventInit, WheelEvent,
        WheelEventInit,
    };
    let events = web_sys::js_sys::Array::new();
    let pointer = |kind,
                   id,
                   device,
                   button,
                   buttons,
                   x,
                   pressure|
     -> Result<PointerEvent, wasm_bindgen::JsValue> {
        let init = PointerEventInit::new();
        init.set_client_x(x);
        init.set_client_y(41);
        init.set_button(button);
        init.set_buttons(buttons);
        init.set_is_primary(true);
        init.set_pointer_id(id);
        init.set_pointer_type(device);
        if device == "pen" {
            init.set_width(3);
            init.set_height(5);
            init.set_pressure(pressure);
            init.set_shift_key(true);
        }
        PointerEvent::new_with_event_init_dict(kind, &init)
    };
    for (kind, id, device, button, buttons, x, pressure) in [
        ("pointerdown", 8, "pen", 0, 1, 30, 0.75),
        ("pointerdown", 9, "touch", 0, 1, 30, 0.0),
        ("pointercancel", 9, "touch", 0, 0, 30, 0.0),
        ("pointermove", 8, "pen", -1, 1, 30, 0.75),
        ("pointerup", 8, "pen", 0, 0, 30, 0.0),
        ("pointerdown", 1, "mouse", 0, 1, 30, 0.0),
        ("pointermove", 1, "mouse", 2, 3, 30, 0.0),
        ("pointermove", 1, "mouse", 2, 1, 30, 0.0),
        ("pointerup", 1, "mouse", 0, 0, 30, 0.0),
        ("pointerdown", 1, "mouse", 0, 1, 30, 0.0),
    ] {
        events.push(pointer(kind, id, device, button, buttons, x, pressure)?.as_ref());
    }
    for mode in [0, 1, 2] {
        let init = WheelEventInit::new();
        init.set_client_x(30);
        init.set_client_y(41);
        init.set_button(0);
        init.set_buttons(1);
        init.set_delta_x(3.0);
        init.set_delta_y(-4.0);
        init.set_delta_mode(mode);
        events.push(WheelEvent::new_with_event_init_dict("wheel", &init)?.as_ref());
    }
    let init = KeyboardEventInit::new();
    init.set_code("ShiftRight");
    init.set_key("Shift");
    init.set_location(2);
    init.set_shift_key(true);
    init.set_repeat(true);
    init.set_is_composing(true);
    let keyboard = KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init)?;
    events.push(keyboard.as_ref());
    for (kind, buttons, x) in [
        ("pointerup", 0, 80),
        ("pointerdown", 1, 30),
        ("pointerup", 0, 30),
        ("pointerdown", 1, 30),
    ] {
        events.push(pointer(kind, 1, "mouse", 0, buttons, x, 0.0)?.as_ref());
    }
    Ok(events)
}

/// Verify real browser event conversion using DOM events created by the test
/// page and a canvas whose CSS size differs from its physical framebuffer.
///
/// # Errors
/// An event is missing or does not translate to the expected event kind.
/// # Panics
/// A browser event violates the shared input contract.
#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_dom_input(
    canvas: &web_sys::HtmlCanvasElement,
    events: &web_sys::js_sys::Array,
) -> Result<(), wasm_bindgen::JsValue> {
    use web_sys::wasm_bindgen::JsCast;
    use yarugc::ui::core::PointerEvent;
    use yarugc::web_input::BrowserInput;

    let mut input = BrowserInput::default();
    let mut pointer = |index| {
        let event = events.get(index).dyn_into::<web_sys::PointerEvent>()?;
        input
            .pointer(canvas, &event)
            .ok_or_else(|| wasm_bindgen::JsValue::from_str("missing translated pointer event"))
    };
    exercise_contacts(&mut pointer)?;
    let mouse = exercise_chords(&mut pointer)?;
    exercise_wheel_and_key(canvas, events, mouse)?;

    // Releasing a drag away from its press must not extend a click series.
    assert!(
        matches!(pointer(14)?, PointerEvent::Up(_)),
        "drag release must translate as an up event"
    );
    let PointerEvent::Down(after_drag) = pointer(15)? else {
        return Err(wasm_bindgen::JsValue::from_str("click after drag"));
    };
    assert_eq!(
        after_drag.state.count, 1,
        "drag release resets click series"
    );
    // A hidden canvas still owes the captured contact a cancellation.
    canvas.set_width(0);
    let PointerEvent::Cancel(hidden_release) = pointer(16)? else {
        return Err(wasm_bindgen::JsValue::from_str("hidden canvas release"));
    };
    assert_eq!(
        hidden_release, after_drag.pointer,
        "hidden canvas cancels the original contact"
    );
    canvas.set_width(300);
    let PointerEvent::Down(after_cancel) = pointer(17)? else {
        return Err(wasm_bindgen::JsValue::from_str("click after cancellation"));
    };
    assert_eq!(after_cancel.state.count, 1, "cancel resets click series");
    Ok(())
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_shared_tap_series(
    canvas: &web_sys::HtmlCanvasElement,
) -> Result<(), wasm_bindgen::JsValue> {
    use web_sys::{PointerEvent as DomPointerEvent, PointerEventInit};
    use yarugc::ui::core::PointerEvent;
    use yarugc::web_input::BrowserInput;

    let mut input = BrowserInput::default();
    let mut event = |kind: &str, id: i32, primary: bool, x: i32| {
        let init = PointerEventInit::new();
        init.set_client_x(x);
        init.set_client_y(41);
        init.set_pointer_id(id);
        init.set_pointer_type("touch");
        init.set_is_primary(primary);
        init.set_detail(99);
        init.set_button(if kind == "pointermove" { -1 } else { 0 });
        init.set_buttons(u16::from(matches!(kind, "pointerdown" | "pointermove")));
        let raw = DomPointerEvent::new_with_event_init_dict(kind, &init)?;
        input
            .pointer(canvas, &raw)
            .ok_or_else(|| wasm_bindgen::JsValue::from_str("missing translated tap"))
    };
    for (kind, id, primary, x, expected) in [
        ("pointerdown", 11, true, 30, Some(1)),
        ("pointerup", 11, true, 30, Some(1)),
        ("pointerleave", 11, true, 30, None),
        ("pointerdown", 12, true, 30, Some(2)),
        ("pointermove", 12, true, 80, Some(2)),
        ("pointermove", 12, true, 30, Some(2)),
        ("pointerup", 12, true, 30, Some(2)),
        ("pointerdown", 13, true, 30, Some(1)),
        ("pointerdown", 14, false, 30, Some(1)),
        ("pointerup", 13, true, 30, Some(1)),
        ("pointerup", 14, false, 30, Some(1)),
        ("pointerdown", 15, true, 30, Some(1)),
    ] {
        let actual = match event(kind, id, primary, x)? {
            PointerEvent::Down(edge) | PointerEvent::Up(edge) => Some(edge.state.count),
            PointerEvent::Move(update) => Some(update.current.count),
            PointerEvent::Leave(_) => None,
            _ => return Err(wasm_bindgen::JsValue::from_str("unexpected tap event")),
        };
        assert_eq!(actual, expected, "{kind} contact {id}");
    }
    Ok(())
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_capture_lifecycle(
    canvas: &web_sys::HtmlCanvasElement,
) -> Result<(), wasm_bindgen::JsValue> {
    use web_sys::{PointerEvent as DomPointerEvent, PointerEventInit};
    use yarugc::ui::core::PointerEvent;
    use yarugc::web_input::CapturedBrowserInput;

    let raw = |kind: &str, id: i32, device: &str, button: i16, buttons: u16| {
        let init = PointerEventInit::new();
        init.set_client_x(30);
        init.set_client_y(41);
        init.set_pointer_id(id);
        init.set_pointer_type(device);
        init.set_is_primary(true);
        init.set_button(button);
        init.set_buttons(buttons);
        DomPointerEvent::new_with_event_init_dict(kind, &init)
    };
    let mut input = CapturedBrowserInput::for_canvas(canvas.clone());
    let mut send = |kind, id, device, button, buttons| {
        Ok::<_, wasm_bindgen::JsValue>(input.pointer(&raw(kind, id, device, button, buttons)?))
    };
    let Some(PointerEvent::Down(first)) = send("pointerdown", 31, "touch", 0, 1)? else {
        return Err("first touch down".into());
    };
    assert!(
        matches!(
            send("pointerup", 31, "touch", 0, 0)?,
            Some(PointerEvent::Up(_))
        ),
        "active contact releases normally"
    );
    assert!(
        send("lostpointercapture", 31, "touch", -1, 0)?.is_none(),
        "implicit release must not erase completed tap"
    );
    assert!(
        send("pointercancel", 31, "touch", -1, 0)?.is_none(),
        "duplicate cancellation ignored"
    );
    assert!(
        send("pointerup", 31, "touch", 0, 0)?.is_none(),
        "duplicate release ignored"
    );
    let Some(PointerEvent::Down(second)) = send("pointerdown", 32, "touch", 0, 1)? else {
        return Err("second touch down".into());
    };
    assert_eq!(
        second.state.count, 2,
        "tap series survives normal capture loss"
    );
    assert_ne!(
        second.pointer, first.pointer,
        "sequential touch IDs stay distinct"
    );
    let Some(PointerEvent::Cancel(cancel)) = send("lostpointercapture", 32, "", -1, 0)? else {
        return Err("active capture lost".into());
    };
    assert_eq!(
        cancel, second.pointer,
        "cancel retains original device identity even without pointer type"
    );
    assert!(
        send("pointermove", 32, "touch", 0, 1)?.is_none(),
        "orphan chord cannot start a new gesture"
    );
    assert!(
        send("pointerup", 32, "touch", 0, 0)?.is_none(),
        "late release after actual cancellation is ignored"
    );
    let Some(PointerEvent::Down(third)) = send("pointerdown", 33, "touch", 0, 1)? else {
        return Err("fresh touch down".into());
    };
    assert_eq!(
        third.state.count, 1,
        "actual cancellation breaks tap series"
    );
    assert_eq!(
        input.retire_contacts(),
        vec![third.pointer],
        "retirement releases the sole active contact with its original identity"
    );
    assert!(
        input.retire_contacts().is_empty(),
        "repeated retirement is idempotent"
    );
    assert!(
        input
            .pointer(&raw("pointerup", 33, "touch", 0, 0)?)
            .is_none(),
        "host reset retires the logical contact"
    );
    assert!(
        input
            .pointer(&raw("lostpointercapture", 33, "touch", -1, 0)?)
            .is_none(),
        "physical capture loss after host reset is redundant"
    );
    Ok(())
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_contacts(
    pointer: &mut impl FnMut(u32) -> Result<yarugc::ui::core::PointerEvent, wasm_bindgen::JsValue>,
) -> Result<(), wasm_bindgen::JsValue> {
    use yarugc::ui::core::{
        PointerButton, PointerEvent, PointerId, PointerType, keyboard::Modifiers,
    };
    use yarugc::ui::dpi::{PhysicalPosition, PhysicalSize};
    let PointerEvent::Down(pen) = pointer(0)? else {
        return Err(wasm_bindgen::JsValue::from_str("pen down"));
    };
    assert_eq!(
        pen.pointer.pointer_type,
        PointerType::Pen,
        "pen retains device kind"
    );
    assert_ne!(
        pen.pointer.pointer_id,
        Some(PointerId::PRIMARY),
        "pen does not impersonate mouse"
    );
    assert_eq!(
        pen.state.position,
        PhysicalPosition::new(29.625, 41.0),
        "pen position maps CSS pixels to framebuffer"
    );
    assert_eq!(
        pen.state.contact_geometry,
        PhysicalSize::new(4.5, 10.0),
        "contact size uses independent framebuffer scales"
    );
    assert_eq!(
        pen.button,
        Some(PointerButton::Primary),
        "pen tip maps to primary button"
    );
    assert!(
        pen.state.buttons.contains(PointerButton::Primary),
        "pen tip remains held"
    );
    assert_eq!(
        pen.state.pressure.to_bits(),
        0.75_f32.to_bits(),
        "pen pressure survives conversion"
    );
    assert!(
        pen.state.modifiers.contains(Modifiers::SHIFT),
        "shift modifier survives conversion"
    );
    assert_eq!(pen.state.count, 1, "first pen contact starts click series");
    let PointerEvent::Down(touch) = pointer(1)? else {
        return Err(wasm_bindgen::JsValue::from_str("touch down"));
    };
    assert_eq!(
        touch.pointer.pointer_type,
        PointerType::Touch,
        "touch retains device kind"
    );
    assert_ne!(
        touch.pointer.pointer_id, pen.pointer.pointer_id,
        "simultaneous pen and touch retain separate identities"
    );
    let PointerEvent::Cancel(cancelled) = pointer(2)? else {
        return Err(wasm_bindgen::JsValue::from_str("touch cancel"));
    };
    assert_eq!(
        cancelled, touch.pointer,
        "cancellation targets the touch contact"
    );
    let PointerEvent::Move(moved) = pointer(3)? else {
        return Err(wasm_bindgen::JsValue::from_str("pen move"));
    };
    assert_eq!(
        moved.pointer, pen.pointer,
        "pen move retains contact identity"
    );
    assert_eq!(moved.current.count, 1, "pen move retains click count");
    let PointerEvent::Up(released) = pointer(4)? else {
        return Err(wasm_bindgen::JsValue::from_str("pen up"));
    };
    assert_eq!(
        released.pointer, pen.pointer,
        "pen release retains contact identity"
    );
    assert!(
        released.state.buttons.is_empty(),
        "pen release clears held buttons"
    );
    Ok(())
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_chords(
    pointer: &mut impl FnMut(u32) -> Result<yarugc::ui::core::PointerEvent, wasm_bindgen::JsValue>,
) -> Result<yarugc::ui::core::PointerInfo, wasm_bindgen::JsValue> {
    use yarugc::ui::core::{PointerButton, PointerEvent, PointerId};
    let PointerEvent::Down(mouse) = pointer(5)? else {
        return Err(wasm_bindgen::JsValue::from_str("mouse down"));
    };
    assert_eq!(
        mouse.pointer.pointer_id,
        Some(PointerId::PRIMARY),
        "mouse uses primary identity"
    );
    let PointerEvent::Down(chord) = pointer(6)? else {
        return Err(wasm_bindgen::JsValue::from_str("secondary chord down"));
    };
    assert_eq!(
        chord.pointer, mouse.pointer,
        "mouse chord retains contact identity"
    );
    assert_eq!(
        chord.button,
        Some(PointerButton::Secondary),
        "chord reports secondary button"
    );
    assert!(
        chord.state.buttons.contains(PointerButton::Primary),
        "chord retains primary hold"
    );
    assert!(
        chord.state.buttons.contains(PointerButton::Secondary),
        "chord includes secondary hold"
    );
    let PointerEvent::Up(chord) = pointer(7)? else {
        return Err(wasm_bindgen::JsValue::from_str("secondary chord up"));
    };
    assert_eq!(
        chord.button,
        Some(PointerButton::Secondary),
        "release reports secondary button"
    );
    assert!(
        chord.state.buttons.contains(PointerButton::Primary),
        "secondary release preserves primary hold"
    );
    assert!(
        !chord.state.buttons.contains(PointerButton::Secondary),
        "secondary release clears secondary hold"
    );
    assert!(
        matches!(pointer(8)?, PointerEvent::Up(_)),
        "primary release ends chord"
    );
    let PointerEvent::Down(second_click) = pointer(9)? else {
        return Err(wasm_bindgen::JsValue::from_str("second click"));
    };
    assert_eq!(
        second_click.state.count, 2,
        "second mouse click advances count"
    );

    Ok(mouse.pointer)
}

#[cfg(all(target_arch = "wasm32", feature = "web-input"))]
fn exercise_wheel_and_key(
    canvas: &web_sys::HtmlCanvasElement,
    events: &web_sys::js_sys::Array,
    mouse: yarugc::ui::core::PointerInfo,
) -> Result<(), wasm_bindgen::JsValue> {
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
        let event = events.get(index).dyn_into::<web_sys::WheelEvent>()?;
        let Some(PointerEvent::Scroll(scroll)) = BrowserInput::wheel(canvas, &event) else {
            return Err(wasm_bindgen::JsValue::from_str(
                "wheel event did not translate",
            ));
        };
        assert_eq!(
            scroll.delta, expected,
            "wheel preserves pixel, line or page units"
        );
        assert_eq!(scroll.pointer, mouse, "wheel uses mouse identity");
        assert_eq!(
            scroll.state.position,
            PhysicalPosition::new(29.625, 41.0),
            "wheel maps position to framebuffer"
        );
    }
    let key = events.get(13).dyn_into::<web_sys::KeyboardEvent>()?;
    let key = web_input::keyboard(&key)
        .ok_or_else(|| wasm_bindgen::JsValue::from_str("missing translated key"))?;
    assert_eq!(
        key.code,
        Code::ShiftRight,
        "right shift retains physical code"
    );
    assert_eq!(key.state, KeyState::Down, "key down retains state");
    assert_eq!(
        key.location,
        Location::Right,
        "right shift retains location"
    );
    assert!(
        key.modifiers.contains(Modifiers::SHIFT),
        "key retains shift modifier"
    );
    assert!(
        key.repeat && key.is_composing,
        "repeat and composition survive conversion"
    );
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn open_browser_device(
    adapter: &wgpu::Adapter,
) -> host_contract::LocalFuture<'_, (wgpu::Device, wgpu::Queue)> {
    Box::pin(async move {
        use yarugc::upload::device::{Capability, DeviceRequest, ENCODER_TIMESTAMPS, LimitPolicy};
        let optional = wgpu::Features::TEXTURE_COMPRESSION_BC;
        let limits = adapter.limits();
        let layers = limits.max_texture_array_layers;
        let (device, queue) = DeviceRequest {
            optional_features: optional,
            optional_capabilities: vec![
                Capability::new(ENCODER_TIMESTAMPS),
                Capability::new(wgpu::Features::empty()).with_minimum_limits(wgpu::Limits {
                    max_texture_array_layers: layers,
                    ..wgpu::Limits::default()
                }),
            ],
            limit_policy: LimitPolicy::BufferCapacity,
            ..Default::default()
        }
        .open(adapter)
        .await?;
        assert_eq!(
            device.features() & optional,
            adapter.features() & optional,
            "WebGPU enables independently supported optional features"
        );
        assert_eq!(
            device.features() & ENCODER_TIMESTAMPS,
            if adapter.features().contains(ENCODER_TIMESTAMPS) {
                ENCODER_TIMESTAMPS
            } else {
                wgpu::Features::empty()
            },
            "WebGPU cannot enable only part of an optional feature group"
        );
        assert_eq!(
            device.limits().max_buffer_size,
            adapter.limits().max_buffer_size,
            "WebGPU uses the same buffer capacity policy as the native host"
        );
        assert_eq!(
            device.limits().max_storage_buffer_binding_size,
            adapter.limits().max_storage_buffer_binding_size,
            "WebGPU uses the same storage binding policy"
        );
        assert_eq!(
            device.limits().max_texture_array_layers,
            layers,
            "a limit-bearing optional capability is negotiated on a real WebGPU device"
        );
        Ok((device, queue))
    })
}

#[cfg(target_arch = "wasm32")]
fn run_contract(canvas: web_sys::HtmlCanvasElement) -> host_contract::LocalFuture<'static> {
    Box::pin(async move {
        use yarugc::upload::device_health::{DeviceHealth, UncapturedErrors};
        console_error_panic_hook::set_once();
        input_contract::exercise_input();
        animation_contract::exercise_animation();
        let instance = wgpu::Instance::default();
        let extent = [canvas.width(), canvas.height()];
        let surface = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))?;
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
        let (device, queue) = open_browser_device(&adapter).await?;
        let health = DeviceHealth::observe(&device, UncapturedErrors::Terminal, |_| {});
        let check = |stage| {
            health
                .check()
                .map_err(|failure| format!("{stage}: {failure}"))
        };
        host_contract::exercise(&adapter, &device, &queue).await?;
        check("retained widget contract")?;
        host_contract::exercise_sparse_composition(&device, &queue).await?;
        check("sparse composition")?;
        host_contract::exercise_texture_blit(&device, &queue).await?;
        check("texture blit")?;
        #[cfg(feature = "readouts")]
        {
            host_contract::exercise_readouts(&adapter, &device, &queue).await?;
            check("readouts")?;
            host_contract::exercise_text_runs(&device, &queue).await?;
            check("text runs")?;
        }
        present_window(
            &instance,
            CanvasGpu {
                adapter: &adapter,
                device: &device,
                queue: &queue,
                health: &health,
            },
            surface,
            canvas,
            extent,
        )
        .await
        .map_err(|failure| format!("canvas presentation: {failure}").into())
    })
}

#[cfg(target_arch = "wasm32")]
fn present_window<'a>(
    instance: &'a wgpu::Instance,
    gpu: CanvasGpu<'a>,
    surface: wgpu::Surface<'static>,
    canvas: web_sys::HtmlCanvasElement,
    extent: [u32; 2],
) -> host_contract::LocalFuture<'a> {
    Box::pin(async move {
        use yarugc::{
            AlphaMode, Compositor, Layer, Refresh,
            upload::swapchain::{Acquisition, Swapchain},
        };
        use yarugc_imaging::texture_render::{Backend, Renderer, select_surface_alpha};
        let CanvasGpu {
            adapter,
            device,
            queue,
            health,
        } = gpu;
        let mut config = surface
            .get_default_config(adapter, extent[0], extent[1])
            .ok_or("canvas configuration unavailable")?;
        let (mode, alpha) = select_surface_alpha(
            &surface.get_capabilities(adapter).alpha_modes,
            Backend::Vello.output_alpha(),
            AlphaMode::Straight,
        );
        assert_eq!(
            (mode, alpha),
            (
                wgpu::CompositeAlphaMode::PreMultiplied,
                AlphaMode::Premultiplied
            ),
            "WebGPU exposes premultiplied canvas compositing"
        );
        config.alpha_mode = mode;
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
        let mut swapchain = Swapchain::new(surface, config, adapter, device, health);
        resize_and_replace(&mut swapchain, instance, &canvas, extent)?;
        let frame = match swapchain.acquire()? {
            Acquisition::Ready(frame) => frame,
            other => return Err(format!("restored canvas acquisition failed: {other:?}").into()),
        };
        assert_eq!(
            [frame.texture().width(), frame.texture().height()],
            extent,
            "restoring the canvas extent allocates a new correctly sized frame"
        );
        let view = frame.view();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        host_contract::draw_over_host_scene(&mut encoder, &view, &compositor, &composition)?;
        let _ = yarugc::upload::submit_commands(queue, [encoder.finish()])?;
        frame.present(queue)?;
        let (sender, receiver) = futures_channel::oneshot::channel();
        queue.on_submitted_work_done(move || {
            let _ = sender.send(());
        });
        receiver.await?;
        present_flat_window(
            &mut swapchain,
            &mut window,
            &mut renderer,
            &compositor,
            (adapter, device, queue),
            extent,
        )
        .await?;
        health.check()?;
        Ok(())
    })
}

#[cfg(target_arch = "wasm32")]
fn resize_and_replace(
    swapchain: &mut yarugc::upload::swapchain::Swapchain<'static>,
    instance: &wgpu::Instance,
    canvas: &web_sys::HtmlCanvasElement,
    extent: [u32; 2],
) -> host_contract::TestResult {
    use yarugc::upload::swapchain::Acquisition;
    swapchain.recover_lost(|| {
        Err(std::io::Error::other("healthy canvas must not recreate its surface").into())
    })?;

    assert!(
        swapchain.set_present_modes(&[wgpu::PresentMode::Immediate, wgpu::PresentMode::AutoVsync]),
        "browser must select a synchronized fallback from an ordered preference"
    );
    assert_eq!(
        swapchain.config().present_mode,
        wgpu::PresentMode::AutoVsync,
        "WebGPU does not advertise Immediate presentation"
    );
    assert!(
        !swapchain.set_present_modes(&[wgpu::PresentMode::Immediate]),
        "an incompatible explicit request leaves the previous preference intact"
    );
    swapchain.resize([0, extent[1]]);
    assert!(
        matches!(swapchain.acquire()?, Acquisition::Hidden),
        "zero drawable extent must not configure or acquire the canvas"
    );
    canvas.set_width(extent[0] + 1);
    swapchain.resize([canvas.width(), canvas.height()]);
    let resized = match swapchain.acquire()? {
        Acquisition::Ready(frame) => frame,
        other => return Err(format!("resized canvas acquisition failed: {other:?}").into()),
    };
    assert_eq!(
        resized.texture().width(),
        canvas.width(),
        "the first acquired frame uses the actual resized canvas"
    );
    // Abandon an acquired frame, then reconfigure the same surface.
    drop(resized);
    canvas.set_width(extent[0]);
    swapchain.resize(extent);
    // Recreate a compatible canvas surface on the same device without
    // rebuilding the retained widget renderer or compositor.
    let replacement = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))?;
    swapchain.replace_surface(replacement)?;
    assert_eq!(
        swapchain.config().present_mode,
        wgpu::PresentMode::AutoVsync,
        "replacement uses the retained browser-compatible fallback"
    );
    Ok(())
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
struct CanvasGpu<'a> {
    adapter: &'a wgpu::Adapter,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    health: &'a yarugc::upload::device_health::DeviceHealth,
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test]
#[expect(
    clippy::future_not_send,
    reason = "The canvas and WebGPU device are browser-local."
)]
async fn acquired_frame_rejects_destroyed_device() -> Result<(), wasm_bindgen::JsValue> {
    use wasm_bindgen::JsCast;
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or("missing browser document")?;
    let canvas = document
        .create_element("canvas")?
        .dyn_into::<web_sys::HtmlCanvasElement>()?;
    canvas.set_width(64);
    canvas.set_height(16);
    document
        .body()
        .ok_or("missing browser body")?
        .append_child(&canvas)?;
    let result = verify_failed_swapchain(canvas.clone()).await;
    canvas.remove();
    result.map_err(|error| wasm_bindgen::JsValue::from_str(&error.to_string()))
}

#[cfg(target_arch = "wasm32")]
fn verify_failed_swapchain(
    canvas: web_sys::HtmlCanvasElement,
) -> host_contract::LocalFuture<'static> {
    Box::pin(async move {
        use yarugc::upload::{
            device_health::{DeviceFailure, DeviceHealth, UncapturedErrors},
            swapchain::{Acquisition, Swapchain},
        };
        let instance = wgpu::Instance::default();
        let extent = [canvas.width(), canvas.height()];
        let surface = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await?;
        assert_eq!(
            adapter.get_info().backend,
            wgpu::Backend::BrowserWebGpu,
            "actual browser GPU required"
        );
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await?;
        let (lost_tx, lost_rx) = futures_channel::oneshot::channel();
        let health = DeviceHealth::observe(&device, UncapturedErrors::Terminal, move |failure| {
            let _ = lost_tx.send(failure.clone());
        });
        let mut config = surface
            .get_default_config(&adapter, extent[0], extent[1])
            .ok_or("canvas configuration unavailable")?;
        config.present_mode = wgpu::PresentMode::Immediate;
        let mut swapchain = Swapchain::new(surface, config, &adapter, &device, &health);
        assert!(
            matches!(swapchain.acquire()?, Acquisition::Lost { retry: true }),
            "an unsupported canvas configuration is a recoverable surface loss"
        );
        health.check()?;
        assert!(
            swapchain.set_present_modes(&[wgpu::PresentMode::AutoVsync]),
            "the caller can negotiate a supported replacement policy"
        );
        swapchain
            .recover_lost(|| Ok(instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas))?))?;
        let frame = match swapchain
            .acquire()
            .map_err(|failure| format!("initial loss-probe acquisition: {failure}"))?
        {
            Acquisition::Ready(frame) => frame,
            other => return Err(format!("device loss probe acquisition failed: {other:?}").into()),
        };
        device.destroy();
        let first = lost_rx.await?;
        assert!(
            matches!(
                first,
                DeviceFailure::Lost {
                    reason: wgpu::DeviceLostReason::Destroyed,
                    ..
                }
            ),
            "the first failure must be explicit device destruction: {first:?}"
        );
        assert_eq!(
            frame.present(&queue),
            Err(first.clone()),
            "a previously acquired lease must reject presentation on a failed device"
        );
        assert_eq!(
            swapchain.acquire().err().as_ref(),
            Some(&first),
            "the failed incarnation cannot acquire another frame"
        );
        assert_eq!(
            swapchain.configure(),
            Err(first.clone()),
            "the failed incarnation cannot reconfigure"
        );
        assert_eq!(
            health.failure(),
            Some(&first),
            "the first diagnostic stays authoritative"
        );
        Ok(())
    })
}

#[cfg(target_arch = "wasm32")]
fn present_flat_window<'a>(
    swapchain: &'a mut yarugc::upload::swapchain::Swapchain<'static>,
    window: &'a mut yarugc::CachedWindow,
    renderer: &'a mut yarugc_imaging::texture_render::Renderer,
    compositor: &'a yarugc::Compositor,
    gpu: (&'a wgpu::Adapter, &'a wgpu::Device, &'a wgpu::Queue),
    extent: [u32; 2],
) -> host_contract::LocalFuture<'a> {
    Box::pin(async move {
        use yarugc::{AlphaMode, Refresh, upload::swapchain::Acquisition};
        use yarugc_imaging::texture_render::TextureBlitter;
        use yarugc_ui_core::{core::WindowEvent, dpi::PhysicalSize};
        let (adapter, device, queue) = gpu;

        // Use the identical retained paint -> alpha conversion -> swapchain
        // path as Winit, including transparent pixels on a premultiplied canvas.
        window
            .root()
            .handle_window_event(WindowEvent::Resize(PhysicalSize::new(extent[0], extent[1])));
        assert!(
            matches!(
                window.refresh(compositor, renderer, adapter, device, queue)?,
                Refresh::Painted {
                    reallocated: true,
                    ..
                }
            ),
            "the flat window must be repainted at the full canvas extent"
        );
        let source = window.surface().ok_or("flat canvas source unavailable")?;
        let blitter = TextureBlitter::new(
            device,
            swapchain.config().format,
            source.view(),
            source.alpha_mode(),
            AlphaMode::Premultiplied,
        );
        let frame = match swapchain.acquire()? {
            Acquisition::Ready(frame) => frame,
            other => return Err(format!("flat canvas acquisition failed: {other:?}").into()),
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        blitter.copy(&mut encoder, &frame.view());
        let _ = yarugc::upload::submit_commands(queue, [encoder.finish()])?;
        frame.present(queue)?;
        let (sender, receiver) = futures_channel::oneshot::channel();
        queue.on_submitted_work_done(move || {
            let _ = sender.send(());
        });
        receiver.await?;
        Ok(())
    })
}

/// A real browser buffer initialization and device-loss contract.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test]
#[expect(
    clippy::future_not_send,
    reason = "WebGPU futures stay on the browser event loop"
)]
async fn mapped_uploads_across_browser_device_loss() -> Result<(), wasm_bindgen::JsValue> {
    use wasm_bindgen::JsValue;
    use yarugc::upload::{
        self, DeviceUploadExt,
        device_health::{DeviceHealth, UncapturedErrors},
    };
    let error = |cause: &dyn std::fmt::Display| JsValue::from_str(&cause.to_string());
    let instance = wgpu::Instance::default();
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions::default())
        .await
        .map_err(|cause| error(&cause))?;
    assert_eq!(
        adapter.get_info().backend,
        wgpu::Backend::BrowserWebGpu,
        "actual browser GPU required"
    );
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
        .map_err(|cause| error(&cause))?;
    let (lost, notification) = futures_channel::oneshot::channel();
    let health = DeviceHealth::observe(&device, UncapturedErrors::Terminal, move |failure| {
        let _ = lost.send(failure.clone());
    });
    let descriptor = wgpu::util::BufferInitDescriptor {
        label: Some("browser contiguous upload"),
        contents: &[1, 2, 3, 4, 5],
        usage: wgpu::BufferUsages::COPY_SRC,
    };
    assert!(
        device
            .init_buffer(&wgpu::util::BufferInitDescriptor {
                usage: wgpu::BufferUsages::BLAS_INPUT,
                ..descriptor
            })
            .is_err(),
        "native-only buffer usage must be rejected before entering WebGPU"
    );
    let contiguous = device
        .init_buffer(&descriptor)
        .map_err(|cause| error(&cause))?;
    let chunks = upload::init_from_chunks(
        &device,
        "browser chunked upload",
        descriptor.usage,
        [&descriptor.contents[..2], &descriptor.contents[2..]].into_iter(),
    )
    .map_err(|cause| error(&cause))?;
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("browser upload readback"),
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_buffer_to_buffer(&contiguous, 0, &output, 0, 8);
    encoder.copy_buffer_to_buffer(&chunks, 0, &output, 8, 8);
    let _ = upload::submit_commands(&queue, [encoder.finish()]).map_err(|cause| error(&cause))?;
    let (tx, rx) = futures_channel::oneshot::channel();
    output
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    rx.await
        .map_err(|cause| error(&cause))?
        .map_err(|cause| error(&cause))?;
    let bytes = output
        .get_mapped_range(..)
        .map_err(|cause| error(&cause))?
        .to_vec();
    output.unmap();
    assert_eq!(
        bytes,
        [1, 2, 3, 4, 5, 0, 0, 0].repeat(2),
        "both browser initialization modes preserve padding and order"
    );

    // WebGPU may still return valid-looking objects before reporting loss.
    // These calls must be fallible rather than abort the WASM runtime.
    device.destroy();
    let _contiguous = device.init_buffer(&descriptor);
    let _chunks = upload::init_from_chunks(
        &device,
        "lost browser chunked upload",
        descriptor.usage,
        [&descriptor.contents[..2], &descriptor.contents[2..]].into_iter(),
    );
    let first = notification.await.map_err(|cause| error(&cause))?;
    assert_eq!(
        health.check(),
        Err(first),
        "host rejects new work with original failure"
    );
    Ok(())
}
