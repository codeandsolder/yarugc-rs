// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Real browser regression for retained host ownership.

#![expect(
    clippy::future_not_send,
    reason = "The canvas and frame callbacks belong to the browser event loop"
)]

use super::*;
use crate::browser::error;
use std::cell::RefCell;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::{
    JsFuture,
    js_sys::{Date, Promise},
};
use wasm_bindgen_test::wasm_bindgen_test;
use web_sys::{KeyboardEvent, KeyboardEventInit, PointerEvent, PointerEventInit, Window};

const STREAM: [f32; 18] = [
    -0.85, 0., -0.55, 0., 1., 0., -0.15, 0., -0.55, 0., 1., 0., -0.5, 0., 0.55, 0., 1., 0.,
];

struct Canvas(HtmlCanvasElement);
impl Drop for Canvas {
    fn drop(&mut self) {
        self.0.remove();
    }
}

fn window() -> Result<Window, JsValue> {
    web_sys::window().ok_or_else(|| error("no browser window"))
}

async fn frame() -> Result<(), JsValue> {
    let win = window()?;
    let promise = Promise::new(&mut |resolve, reject| {
        let callback = Closure::once_into_js(move |_: f64| {
            let _ = resolve.call0(&JsValue::UNDEFINED);
        });
        if let Err(cause) = win.request_animation_frame(callback.unchecked_ref()) {
            let _ = reject.call1(&JsValue::UNDEFINED, &cause);
        }
    });
    JsFuture::from(promise).await?;
    Ok(())
}

async fn until(description: &str, predicate: impl Fn() -> bool) -> Result<(), JsValue> {
    let deadline = Date::now() + 15_000.;
    loop {
        if predicate() {
            return Ok(());
        }
        if Date::now() > deadline {
            return Err(error(format!("timeout: {description}")));
        }
        frame().await?;
    }
}

fn pointer(
    canvas: &HtmlCanvasElement,
    kind: &str,
    x: i32,
    y: i32,
    buttons: u16,
) -> Result<(), JsValue> {
    let init = PointerEventInit::new();
    init.set_pointer_id(1);
    init.set_pointer_type("mouse");
    init.set_is_primary(true);
    init.set_client_x(x);
    init.set_client_y(y);
    init.set_button(if kind == "pointermove" { -1 } else { 0 });
    init.set_buttons(buttons);
    init.set_bubbles(true);
    canvas.dispatch_event(&PointerEvent::new_with_event_init_dict(kind, &init)?.into())?;
    Ok(())
}

fn key(
    canvas: &HtmlCanvasElement,
    code: &str,
    repeat: bool,
    composing: bool,
) -> Result<bool, JsValue> {
    let init = KeyboardEventInit::new();
    init.set_code(code);
    init.set_key(if code == "Escape" { "Escape" } else { "w" });
    init.set_repeat(repeat);
    init.set_is_composing(composing);
    init.set_bubbles(true);
    init.set_cancelable(true);
    canvas
        .dispatch_event(&KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init)?.into())
}

struct Fixture {
    host: Rc<InspectionHost>,
    canvas: Canvas,
    events: Rc<RefCell<Vec<CanvasEvent>>>,
}

impl Fixture {
    fn new() -> Result<Self, JsValue> {
        let doc = window()?.document().ok_or_else(|| error("no document"))?;
        let canvas: HtmlCanvasElement = doc.create_element("canvas")?.dyn_into()?;
        let canvas = Canvas(canvas);
        canvas.0.set_attribute(
            "style",
            "position:absolute;left:0;top:0;width:256px;height:256px;touch-action:none",
        )?;
        doc.body()
            .ok_or_else(|| error("no body"))?
            .append_child(&canvas.0)?;
        let events = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&events);
        // Upload from inside Ready: this must not borrow a state that the
        // host still holds during callback delivery.
        let holder = Rc::new(RefCell::new(std::rc::Weak::<InspectionHost>::new()));
        let callback_host = Rc::clone(&holder);
        let host = Rc::new(InspectionHost::attach(
            canvas.0.clone(),
            1,
            None,
            move |event| {
                if matches!(event, CanvasEvent::Ready)
                    && let Some(host) = callback_host.borrow().upgrade()
                    && let Err(cause) = host.set_mesh(0, &STREAM, &[31], 64)
                {
                    observed.borrow_mut().push(CanvasEvent::DrawError(
                        error(format!("ready upload: {cause:?}"))
                            .as_string()
                            .unwrap_or_default(),
                    ));
                }
                observed.borrow_mut().push(event);
            },
        )?);
        *holder.borrow_mut() = Rc::downgrade(&host);
        host.set_camera(&[0., 0., 1., 0., 0.])?;
        Ok(Self {
            host,
            canvas,
            events,
        })
    }

    fn has(&self, predicate: impl Fn(&CanvasEvent) -> bool) -> bool {
        self.events.borrow().iter().any(predicate)
    }

    fn assert_healthy(&self) {
        let events = self.events.borrow();
        assert!(
            !events.iter().any(|event| matches!(
                event,
                CanvasEvent::Unavailable(_) | CanvasEvent::DrawError(_)
            )),
            "unexpected browser failure: {events:?}"
        );
    }
}

async fn qualify_input(fixture: &Fixture) -> Result<(), JsValue> {
    let canvas = &fixture.canvas.0;
    let host = &fixture.host;
    let before = host.camera_state();
    pointer(canvas, "pointerdown", 64, 153, 1)?;
    pointer(canvas, "pointermove", 65, 154, 1)?;
    pointer(canvas, "pointerup", 64, 153, 0)?;
    until("actual GPU pixel selection", || {
        fixture.has(
            |event| matches!(event, CanvasEvent::Pick(hit) if hit.slot == 0 && hit.group == 31),
        )
    })
    .await?;
    assert_eq!(
        host.camera_state()
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        before
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        "small pointer movement must remain a click"
    );
    assert!(
        fixture.has(|event| matches!(event, CanvasEvent::Dragging(true))),
        "pointer capture began"
    );
    assert!(
        fixture.has(|event| matches!(event, CanvasEvent::Dragging(false))),
        "pointer capture ended"
    );
    host.set_settings_open(true)?;
    assert!(host.settings_open(), "modal retained");
    frame().await?;
    let _ = key(canvas, "KeyW", false, false)?;
    assert!(
        !fixture.has(|event| matches!(event, CanvasEvent::Action(action) if action=="wire")),
        "modal leaked an action"
    );
    let _ = key(canvas, "Escape", true, false)?;
    let _ = key(canvas, "Escape", false, true)?;
    assert!(
        host.settings_open(),
        "repeat/composing Escape dismissed modal"
    );
    assert!(
        !key(canvas, "Escape", false, false)?,
        "modal Escape was not consumed"
    );
    assert!(!host.settings_open(), "ordinary Escape must close settings");
    assert!(
        !key(canvas, "KeyW", false, false)?,
        "configured action was not consumed"
    );
    assert!(
        fixture.has(|event| matches!(event, CanvasEvent::Action(action) if action=="wire")),
        "closed modal must route application action"
    );
    fixture.assert_healthy();
    Ok(())
}

async fn qualify_nonretiring_updates(fixture: &Fixture) -> Result<(), JsValue> {
    let host = &fixture.host;
    let canvas = &fixture.canvas.0;
    frame().await?;
    fixture.events.borrow_mut().clear();
    pointer(canvas, "pointerdown", 64, 153, 1)?;
    assert!(fixture.has(|event| matches!(event, CanvasEvent::Dragging(true))));
    assert!(
        host.set_mesh(0, &STREAM, &[], 64).is_err(),
        "invalid mesh rejected"
    );
    host.select(0, &[31])?;
    host.set_wireframe(true)?;
    host.set_wireframe(false)?;
    assert!(
        !fixture.has(|event| matches!(event, CanvasEvent::Dragging(false))),
        "visual changes and rejected mesh updates keep held contact"
    );
    pointer(canvas, "pointerup", 64, 153, 0)?;
    assert!(
        fixture.has(|event| matches!(event, CanvasEvent::Dragging(false))),
        "ordinary release finishes the original contact"
    );
    frame().await?;
    Ok(())
}

async fn qualify_contact_retirement(fixture: &Fixture) -> Result<(), JsValue> {
    let host = &fixture.host;
    let canvas = &fixture.canvas.0;
    // The preceding modal dismissal invalidates the displayed scene.
    // Let the host publish its next frame before initiating a scene gesture.
    frame().await?;
    for reason in ["blur", "modal", "mesh", "camera", "resize"] {
        fixture.events.borrow_mut().clear();
        pointer(canvas, "pointerdown", 64, 153, 1)?;
        until("contact starts a navigation gesture", || {
            fixture.has(|event| matches!(event, CanvasEvent::Dragging(true)))
        })
        .await?;
        match reason {
            "blur" => {
                let _ = window()?.dispatch_event(&web_sys::Event::new("blur")?)?;
            }
            "modal" => {
                host.set_settings_open(true)?;
                host.set_settings_open(false)?;
            }
            "mesh" => host.set_mesh(0, &STREAM, &[31], 64)?,
            "camera" => host.fit()?,
            _ => {
                canvas.set_attribute(
                    "style",
                    "position:absolute;left:0;top:0;width:288px;height:288px;touch-action:none",
                )?;
            }
        }
        until("retirement ends the gesture", || {
            fixture.has(|event| matches!(event, CanvasEvent::Dragging(false)))
        })
        .await?;
        frame().await?;
        let camera = host
            .camera_state()
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>();
        fixture.events.borrow_mut().clear();
        pointer(canvas, "pointermove", 180, 190, 1)?;
        pointer(canvas, "pointerup", 180, 190, 0)?;
        frame().await?;
        assert_eq!(
            host.camera_state()
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>(),
            camera,
            "{reason}: stale contact cannot move the camera"
        );
        assert!(
            !fixture
                .has(|event| matches!(event, CanvasEvent::Dragging(true) | CanvasEvent::Pick(_))),
            "{reason}: stale contact cannot start a gesture or pick"
        );
        // Verify a fresh contact is accepted rather than leaving the stream
        // permanently disabled after retirement.
        pointer(canvas, "pointerdown", 64, 153, 1)?;
        until("fresh contact accepted", || {
            fixture.has(|event| matches!(event, CanvasEvent::Dragging(true)))
        })
        .await?;
        let _ = window()?.dispatch_event(&web_sys::Event::new("blur")?)?;
        frame().await?;
    }
    fixture.assert_healthy();
    Ok(())
}

async fn qualify_projection_and_loss(fixture: &Fixture) -> Result<(), JsValue> {
    let host = &fixture.host;
    let before = host
        .projected_extent()
        .ok_or_else(|| error("initial projection unavailable"))?;
    fixture.events.borrow_mut().clear();
    host.zoom(2.)?;
    host.zoom(1.5)?;
    host.invalidate()?;
    until("coalesced projection", || fixture.has(|event| matches!(event, CanvasEvent::Projection(Some(value)) if before.mul_add(-3., *value).abs()<0.01))).await?;
    assert_eq!(
        fixture
            .events
            .borrow()
            .iter()
            .filter(|event| matches!(event, CanvasEvent::Projection(_)))
            .count(),
        1,
        "one animation frame publishes only the latest projection"
    );
    fixture.canvas.0.set_attribute(
        "style",
        "position:absolute;left:0;top:0;width:320px;height:320px;touch-action:none",
    )?;
    let resized = host
        .projected_extent()
        .ok_or_else(|| error("resized projection unavailable"))?;
    until("ResizeObserver schedules actual drawable resize", || fixture.has(|event| matches!(event, CanvasEvent::Projection(Some(value)) if (*value-resized).abs()<0.01))).await?;
    fixture.assert_healthy();
    host.set_settings_open(true)?;
    host.runtime.gpu_mut(|viewport, _| {
        viewport.destroy_device_for_test();
        Ok(())
    })?;
    until("device loss without an externally requested redraw", || {
        host.failure().is_some()
    })
    .await?;
    assert!(
        !host.gpu_ready() && !host.settings_open(),
        "terminal failure retires GPU and closes modal"
    );
    let failure = host
        .failure()
        .ok_or_else(|| error("missing terminal diagnostic"))?;
    assert!(
        failure.starts_with("WebGPU device lost"),
        "actual device loss: {failure}"
    );
    assert!(
        fixture
            .has(|event| matches!(event, CanvasEvent::Unavailable(message) if message==&failure)),
        "first terminal diagnostic delivered"
    );
    assert_eq!(
        host.set_mesh(0, &STREAM, &[31], 64)
            .err()
            .and_then(|cause| cause.as_string()),
        Some(failure),
        "known failed GPU rejected later uploads"
    );
    let before = host
        .projected_extent()
        .ok_or_else(|| error("CPU-only projection unavailable"))?;
    host.zoom(1.5)?;
    until("CPU projection after actual GPU loss", || fixture.has(|event| matches!(event, CanvasEvent::Projection(Some(value)) if before.mul_add(-1.5, *value).abs()<0.01))).await?;
    Ok(())
}

#[wasm_bindgen_test]
async fn managed_canvas_owns_frames_input_loss_and_cleanup() -> Result<(), JsValue> {
    let fixture = Fixture::new()?;
    until("GPU ready and initial settings published", || {
        fixture.host.gpu_ready() && fixture.has(|event| matches!(event, CanvasEvent::Settings(_)))
    })
    .await?;
    qualify_input(&fixture).await?;
    qualify_nonretiring_updates(&fixture).await?;
    qualify_contact_retirement(&fixture).await?;
    qualify_projection_and_loss(&fixture).await?;
    let Fixture {
        host,
        canvas,
        events,
    } = fixture;
    drop(host);
    let count = events.borrow().len();
    pointer(&canvas.0, "pointerdown", 64, 153, 1)?;
    pointer(&canvas.0, "pointerup", 64, 153, 0)?;
    canvas
        .0
        .set_attribute("style", "width:128px;height:128px")?;
    frame().await?;
    frame().await?;
    assert_eq!(
        events.borrow().len(),
        count,
        "dropping the owner removes listeners and queued frames"
    );
    Ok(())
}

#[wasm_bindgen_test]
async fn visual_capture_is_a_rendered_png_and_archives_local_context() -> Result<(), JsValue> {
    let fixture = Fixture::new()?;
    // The host initializes asynchronously; there must be no partial capture.
    assert!(
        fixture.host.capture_frame().is_err(),
        "capture before GPU setup"
    );
    until("ready for capture", || fixture.host.gpu_ready()).await?;
    frame().await?;
    let snapshot = fixture.host.capture_frame()?;
    let blob: web_sys::Blob = JsFuture::from(snapshot).await?.dyn_into()?;
    let bytes =
        wasm_bindgen_futures::js_sys::Uint8Array::new(&JsFuture::from(blob.array_buffer()).await?)
            .to_vec();
    let bitmap: web_sys::ImageBitmap =
        JsFuture::from(window()?.create_image_bitmap_with_blob(&blob)?)
            .await?
            .dyn_into()?;
    assert_eq!(bitmap.width(), fixture.canvas.0.width());
    assert_eq!(bitmap.height(), fixture.canvas.0.height());

    let doc = window()?.document().ok_or_else(|| error("no document"))?;
    let copy: HtmlCanvasElement = doc.create_element("canvas")?.dyn_into()?;
    copy.set_width(bitmap.width());
    copy.set_height(bitmap.height());
    let ctx: web_sys::CanvasRenderingContext2d = copy
        .get_context("2d")?
        .ok_or_else(|| error("no 2D context"))?
        .dyn_into()?;
    ctx.draw_image_with_image_bitmap(&bitmap, 0.0, 0.0)?;
    let pixels = ctx
        .get_image_data(
            0.0,
            0.0,
            f64::from(bitmap.width()),
            f64::from(bitmap.height()),
        )?
        .data()
        .0;
    let (pixels, remainder) = pixels.as_chunks::<4>();
    assert!(remainder.is_empty(), "whole RGBA pixels");
    let first = pixels.first().ok_or_else(|| error("empty decoded PNG"))?;
    assert!(
        pixels.iter().any(|pixel| pixel != first),
        "captured a blank canvas"
    );
    assert!(
        pixels.iter().all(|pixel| pixel[3] == 255),
        "opaque presentation retained"
    );
    assert!(
        first[0] < first[1] && first[1] < first[2],
        "expected blue-ordered clear color"
    );
    bitmap.close();

    let archive = InspectionHost::visual_report_archive(
        "Fixture 1",
        "visual test",
        "selected triangle",
        r#"{"triangle":31}"#,
        &bytes,
    )?;
    assert!(
        archive.windows(bytes.len()).any(|data| data == bytes),
        "PNG preserved"
    );
    assert!(
        archive
            .windows(b"selected triangle".len())
            .any(|data| data == b"selected triangle"),
        "comment preserved"
    );
    assert!(InspectionHost::visual_report_archive("Fixture 1", "", "", "{}", &[]).is_err());
    assert!(
        fixture.host.settings_snapshot().is_some(),
        "captured settings"
    );
    fixture.assert_healthy();
    Ok(())
}
