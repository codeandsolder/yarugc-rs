// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Real WebGPU tests for the public browser viewport boundary.

#![expect(
    clippy::future_not_send,
    reason = "WebGPU JavaScript promises and canvas state are confined to the browser event loop"
)]

use super::{InspectionControls, InspectionViewport, create_viewport};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{
    JsFuture,
    js_sys::{Array, Promise},
};
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};
use web_sys::{
    HtmlCanvasElement, KeyboardEvent, KeyboardEventInit, PointerEvent, PointerEventInit,
    WheelEvent, WheelEventInit,
};
use yarugc::upload::QueueUploadExt;

wasm_bindgen_test_configure!(run_in_browser);

const STREAM: [f32; 36] = [
    -0.85, 0.0, -0.55, 0.0, 1.0, 0.0, -0.15, 0.0, -0.55, 0.0, 1.0, 0.0, -0.5, 0.0, 0.55, 0.0, 1.0,
    0.0, 0.15, 0.0, -0.55, 0.0, 1.0, 0.0, 0.85, 0.0, -0.55, 0.0, 1.0, 0.0, 0.5, 0.0, 0.55, 0.0,
    1.0, 0.0,
];
const CAMERA: [f32; 5] = [0.0, 0.0, 1.0, 0.0, 0.0];
const IDS: [u32; 2] = [31, 32];

struct Browser {
    viewport: InspectionViewport,
    controls: InspectionControls,
    canvas: HtmlCanvasElement,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.canvas.remove();
    }
}

impl Browser {
    async fn new(panels: u32, settings: Option<String>) -> Result<Self, JsValue> {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or("no document")?;
        let canvas = document
            .create_element("canvas")?
            .dyn_into::<HtmlCanvasElement>()?;
        canvas.set_width(256);
        canvas.set_height(256);
        // Keep physical and CSS coordinates identical, independent of the
        // generated test runner's status/output elements.
        canvas.set_attribute("style", "position:absolute;left:0;top:0")?;
        document.body().ok_or("no body")?.append_child(&canvas)?;
        let controls = InspectionControls::new(canvas.clone(), panels)?;
        let viewport = create_viewport(canvas.clone(), panels, settings).await?;
        assert_eq!(
            viewport.adapter.get_info().backend,
            wgpu::Backend::BrowserWebGpu,
            "must use actual browser WebGPU"
        );
        Ok(Self {
            viewport,
            controls,
            canvas,
        })
    }

    fn render(&mut self, active: i32, camera: &[f32]) -> Result<bool, JsValue> {
        self.controls.set_view(active)?;
        self.controls.set_camera(camera)?;
        self.controls.set_wireframe(false);
        self.present()
    }

    fn present(&mut self) -> Result<bool, JsValue> {
        self.viewport.render(
            &mut self.controls,
            self.canvas.width(),
            self.canvas.height(),
            1.0,
        )
    }

    fn point(
        &mut self,
        kind: &str,
        x: i32,
        y: i32,
        button: i16,
        buttons: u16,
    ) -> Result<Option<Promise>, JsValue> {
        let init = PointerEventInit::new();
        init.set_pointer_id(1);
        init.set_pointer_type("mouse");
        init.set_is_primary(true);
        init.set_client_x(x);
        init.set_client_y(y);
        init.set_button(button);
        init.set_buttons(buttons);
        let event = PointerEvent::new_with_event_init_dict(kind, &init)?;
        self.viewport.pointer(&mut self.controls, &event)
    }

    async fn hit(
        &mut self,
        x: f64,
        y: f64,
        slot: u32,
        group: u32,
        message: &str,
    ) -> Result<(), JsValue> {
        expect_hit(self.viewport.pick(x, y)?, slot, group, message).await
    }

    fn key(
        &mut self,
        code: &str,
        repeat: bool,
        composing: bool,
    ) -> Result<Option<String>, JsValue> {
        let init = KeyboardEventInit::new();
        init.set_code(code);
        init.set_key(if code == "Escape" { "Escape" } else { "w" });
        init.set_repeat(repeat);
        init.set_is_composing(composing);
        Ok(self.viewport.keyboard(
            &mut self.controls,
            &KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init)?,
        ))
    }
}

async fn expect_hit(promise: Promise, slot: u32, group: u32, message: &str) -> Result<(), JsValue> {
    let hit = JsFuture::from(promise).await?;
    assert!(Array::is_array(&hit), "{message}: {hit:?}");
    let hit = Array::from(&hit);
    assert_eq!(hit.length(), 2, "{message}: pair");
    assert_eq!(hit.get(0), JsValue::from(slot), "{message}: panel");
    assert_eq!(hit.get(1), JsValue::from(group), "{message}: group");
    Ok(())
}

async fn expect_missing(promise: Promise, message: &str) -> Result<(), JsValue> {
    let result = JsFuture::from(promise).await?;
    assert!(result.is_undefined(), "{message}: {result:?}");
    Ok(())
}

fn same_camera(actual: &[f32], expected: &[f32], message: &str) {
    assert_eq!(
        actual.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
        expected.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
        "{message}"
    );
}

async fn navigation_and_identity(browser: &mut Browser) -> Result<(), JsValue> {
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &STREAM, &IDS, 64)?;
    expect_missing(
        browser.viewport.pick(64.0, 153.0)?,
        "unpresented mesh cannot be picked",
    )
    .await?;
    let _ = browser.render(0, &CAMERA)?;
    let mut cpu = InspectionControls::new(browser.canvas.clone(), 3)?;
    cpu.set_camera(&[0.0, 0.0, 2.0, 0.0, 0.0])?;
    assert!(
        (cpu.projected_extent(1200, 600)
            .ok_or("comparison projection")?
            - 400.0)
            .abs()
            < 0.001,
        "comparison projection"
    );
    cpu.set_view(2)?;
    assert!(
        (cpu.projected_extent(1200, 600).ok_or("single projection")? - 600.0).abs() < 0.001,
        "single panel projection"
    );
    let original = browser.controls.camera_state();
    let _ = browser.point("pointerdown", 64, 153, 0, 1)?;
    assert!(
        browser.controls.dragging(),
        "pointer did not capture camera"
    );
    let _ = browser.point("pointermove", 65, 154, -1, 1)?;
    let click = browser
        .point("pointerup", 64, 153, 0, 0)?
        .ok_or("missing click pick")?;
    expect_hit(click, 0, 31, "click did not pick displayed triangle").await?;
    same_camera(
        &browser.controls.camera_state(),
        &original,
        "click moved camera",
    );
    let _ = browser.point("pointerdown", 64, 153, 0, 1)?;
    let _ = browser.point("pointermove", 90, 153, -1, 1)?;
    let _ = browser.point("pointermove", 64, 153, -1, 1)?;
    assert!(
        browser.point("pointerup", 64, 153, 0, 0)?.is_none() && !browser.controls.dragging(),
        "orbit returning to origin became a click"
    );
    let _ = browser.render(0, &CAMERA)?;
    for (x, y, group) in [(64.0, 153.0, 31), (192.0, 153.0, 32), (128.0, 128.0, 0)] {
        browser
            .hit(x, y, 0, group, "displayed triangle/miss identity")
            .await?;
    }
    for x in [256.0, -0.01] {
        expect_missing(browser.viewport.pick(x, 128.0)?, "outside canvas").await?;
    }
    Ok(())
}

async fn supersession_and_depth(browser: &mut Browser) -> Result<(), JsValue> {
    let first = browser.viewport.pick(64.0, 153.0)?;
    let latest = browser.viewport.pick(192.0, 153.0)?;
    let _ = browser.render(0, &CAMERA)?;
    expect_missing(first, "superseded GPU pick escaped").await?;
    expect_hit(latest, 0, 32, "latest GPU pick lost").await?;
    let pending = browser.viewport.pick(64.0, 153.0)?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &STREAM, &IDS, 64)?;
    expect_missing(pending, "replaced mesh pick escaped").await?;
    let _ = browser.render(0, &CAMERA)?;
    let pending = browser.viewport.pick(64.0, 153.0)?;
    browser.viewport.select(0, &[32])?;
    expect_missing(pending, "manual selection did not supersede pick").await?;
    let pending = browser.viewport.pick(64.0, 153.0)?;
    let _ = browser.render(0, &[0.0, 0.0, 1.0, 0.1, 0.0])?;
    expect_missing(pending, "changed camera did not supersede pick").await?;
    let _ = browser.render(0, &CAMERA)?;
    let mut layered = Vec::new();
    for y in [3.0, -1.0, 1.0, -3.0] {
        let mut triangle = STREAM[..18].to_vec();
        for vertex in triangle.as_chunks_mut::<6>().0 {
            vertex[1] = y;
        }
        layered.extend(triangle);
    }
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &layered, &[33, 34, 35, 36], 64)?;
    let _ = browser.render(0, &CAMERA)?;
    browser
        .hit(64.0, 153.0, 0, 35, "depth and clip range")
        .await?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &layered, &[36, 35, 34, 33], 64)?;
    let _ = browser.render(0, &CAMERA)?;
    browser
        .hit(
            64.0,
            153.0,
            0,
            34,
            "frontmost ID independent of group numbering",
        )
        .await?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &STREAM, &IDS, 64)?;
    let _ = browser.render(0, &CAMERA)?;
    let _ = browser.point("pointerdown", 64, 153, 0, 1)?;
    assert!(
        browser.controls.dragging(),
        "original mesh did not capture contact"
    );
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &STREAM, &[32, 31], 64)?;
    let _ = browser.present()?;
    assert!(
        !browser.controls.dragging(),
        "replacement frame did not cancel captured contact"
    );
    assert!(
        browser.point("pointerup", 64, 153, 0, 0)?.is_none(),
        "held contact survived model replacement"
    );
    browser.viewport.select(0, &[32])?;
    browser.controls.set_view(0)?;
    browser.controls.set_camera(&CAMERA)?;
    browser.controls.set_wireframe(true);
    let _ = browser.present()?;
    browser
        .hit(
            64.0,
            153.0,
            0,
            32,
            "replacement group identity in wireframe",
        )
        .await
}

fn wheel(browser: &mut Browser, x: i32, y: i32, delta: f64) -> Result<(), JsValue> {
    let init = WheelEventInit::new();
    init.set_client_x(x);
    init.set_client_y(y);
    init.set_delta_y(delta);
    browser.viewport.wheel(
        &mut browser.controls,
        &WheelEvent::new_with_event_init_dict("wheel", &init)?,
    );
    Ok(())
}

async fn zoom_during_mesh_replacement(browser: &mut Browser) -> Result<(), JsValue> {
    let _ = browser.render(0, &CAMERA)?;
    let pending = browser.viewport.pick(64.0, 153.0)?;
    let _ = browser.point("pointerdown", 64, 153, 0, 1)?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &STREAM, &IDS, 64)?;
    assert!(
        !browser.controls.dragging(),
        "mesh upload retires capture before another frame or input event"
    );
    wheel(browser, 64, 153, -120.)?;
    let first = browser.controls.camera_state();
    assert!(
        first[2] > CAMERA[2],
        "wheel during mesh replacement was dropped"
    );
    assert!(!browser.controls.dragging());
    assert!(browser.point("pointerup", 64, 153, 0, 0)?.is_none());
    expect_missing(pending, "zoom leaked superseded pick").await?;
    expect_missing(
        browser.viewport.pick(64.0, 153.0)?,
        "unpresented mesh became pickable",
    )
    .await?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &STREAM, &[32, 31], 64)?;
    wheel(browser, 64, 153, -120.)?;
    let second = browser.controls.camera_state();
    assert!(
        second[2] > first[2],
        "repeated mesh replacement dropped a wheel event"
    );
    wheel(browser, -1, 153, -120.)?;
    same_camera(
        &browser.controls.camera_state(),
        &second,
        "outside displayed viewport zoomed",
    );
    browser
        .viewport
        .set_settings_open(&mut browser.controls, true);
    wheel(browser, 64, 153, -120.)?;
    same_camera(
        &browser.controls.camera_state(),
        &second,
        "unpresented modal leaked zoom",
    );
    browser
        .viewport
        .set_settings_open(&mut browser.controls, false);
    wheel(browser, 64, 153, -120.)?;
    same_camera(
        &browser.controls.camera_state(),
        &second,
        "unpresented modal dismissal leaked zoom",
    );
    let _ = browser.render(0, &CAMERA)?;
    browser
        .hit(64.0, 153.0, 0, 32, "replacement frame restores picking")
        .await
}

async fn comparison_panels(browser: &mut Browser) -> Result<(), JsValue> {
    browser.canvas.set_width(257);
    browser
        .viewport
        .set_mesh(&mut browser.controls, 1, &STREAM, &IDS, 64)?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 2, &STREAM, &[33, 34], 64)?;
    let _ = browser.render(-1, &CAMERA)?;
    for (x, y, slot, group) in [
        (106.0, 136.0, 1, 31),
        (235.0, 136.0, 2, 34),
        (84.99, 128.0, 0, 0),
        (85.0, 128.0, 1, 0),
    ] {
        browser
            .hit(x, y, slot, group, "odd-width comparison layout")
            .await?;
    }
    expect_missing(
        browser.viewport.pick(257.0, 128.0)?,
        "odd-width right edge outside",
    )
    .await?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 1, &[], &[], 0)?;
    let _ = browser.render(-1, &CAMERA)?;
    let empty = browser.viewport.pick(106.0, 136.0)?;
    let current = browser.viewport.pick(235.0, 136.0)?;
    expect_missing(empty, "superseded empty panel pick escaped").await?;
    expect_hit(current, 2, 34, "empty panel supersession lost latest pick").await?;
    browser.hit(106.0, 136.0, 1, 0, "empty panel miss").await?;
    let _ = browser.render(2, &CAMERA)?;
    browser
        .hit(
            64.0,
            153.0,
            2,
            33,
            "active panel index retained in full viewport",
        )
        .await
}

async fn modal_routing(browser: &mut Browser) -> Result<(), JsValue> {
    let pending = browser.viewport.pick(64.0, 153.0)?;
    browser
        .viewport
        .set_settings_open(&mut browser.controls, true);
    let _ = browser.render(2, &CAMERA)?;
    expect_missing(pending, "opening settings did not cancel pending pick").await?;
    expect_missing(
        browser.viewport.pick(64.0, 153.0)?,
        "settings modal allowed a scene pick",
    )
    .await?;
    let before = browser.controls.camera_state();
    let _ = browser.point("pointerdown", 1, 1, 0, 1)?;
    let _ = browser.point("pointermove", 40, 40, -1, 1)?;
    let _ = browser.point("pointerup", 40, 40, 0, 0)?;
    let init = WheelEventInit::new();
    init.set_client_x(1);
    init.set_client_y(1);
    init.set_delta_y(-100.0);
    browser.viewport.wheel(
        &mut browser.controls,
        &WheelEvent::new_with_event_init_dict("wheel", &init)?,
    );
    same_camera(
        &browser.controls.camera_state(),
        &before,
        "modal leaked camera navigation",
    );
    assert!(
        browser.key("KeyW", false, false)?.is_none(),
        "modal leaked a shortcut"
    );
    let _ = browser.key("Escape", true, false)?;
    let _ = browser.key("Escape", false, true)?;
    assert!(
        browser.viewport.settings_open(),
        "repeat or composition dismissed modal"
    );
    let _ = browser.key("Escape", false, false)?;
    assert!(
        !browser.viewport.settings_open(),
        "ordinary Escape failed to dismiss modal"
    );
    assert_eq!(
        browser.key("KeyW", false, false)?.as_deref(),
        Some("wire"),
        "closed modal intercepted shortcut"
    );
    let _ = browser.point("pointerdown", 64, 153, 0, 1)?;
    assert!(
        browser.point("pointerup", 64, 153, 0, 0)?.is_none(),
        "modal dismissal clicked through stale geometry"
    );
    let _ = browser.render(2, &CAMERA)?;
    browser
        .hit(
            64.0,
            153.0,
            2,
            33,
            "closing settings restored scene picking",
        )
        .await
}

async fn orientation_and_empty_frame(browser: &mut Browser) -> Result<(), JsValue> {
    let pending = browser.viewport.pick(64.0, 153.0)?;
    browser.viewport.set_orientation(
        &mut browser.controls,
        &[-1.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 1.0],
    )?;
    expect_missing(pending, "orientation change leaked stale pick").await?;
    let _ = browser.render(2, &CAMERA)?;
    browser
        .hit(
            192.0,
            153.0,
            2,
            33,
            "shared model orientation rotates selected triangle",
        )
        .await?;
    browser.controls.fit();
    browser.controls.set_camera(&CAMERA)?;
    let _ = browser.present()?;
    browser
        .hit(
            192.0,
            153.0,
            2,
            33,
            "fitting camera preserves model orientation",
        )
        .await?;
    browser.viewport.set_orientation(
        &mut browser.controls,
        &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    )?;
    let _ = browser.render(2, &CAMERA)?;
    let pending = browser.viewport.pick(64.0, 153.0)?;
    let _ = browser.viewport.render(&mut browser.controls, 0, 0, 1.0)?;
    expect_missing(pending, "empty frame did not supersede pick").await
}

fn settings(browser: &mut Browser) -> Result<serde_json::Value, JsValue> {
    let json = browser
        .viewport
        .take_settings_update()?
        .ok_or("missing settings snapshot")?;
    serde_json::from_str(&json).map_err(super::error)
}

async fn temporal_picking(browser: &mut Browser) -> Result<(), JsValue> {
    let mut saved = settings(browser)?;
    saved["graphics"]["reconstruction"] = serde_json::json!("TemporalAa");
    saved["graphics"]["samples"] = serde_json::json!(1);
    saved["graphics"]["scale_percent"] = serde_json::json!(100);
    let mut temporal = Browser::new(1, Some(saved.to_string())).await?;
    temporal.controls.set_camera(&CAMERA)?;
    assert_eq!(
        settings(&mut temporal)?["graphics"]["reconstruction"],
        "TemporalAa",
        "temporal mode unavailable on regression adapter"
    );
    temporal
        .viewport
        .set_mesh(&mut temporal.controls, 0, &STREAM, &IDS, 64)?;
    assert!(temporal.present()?, "temporal history did not settle");
    let pending = temporal.viewport.pick(64.0, 153.0)?;
    let _ = temporal.present()?;
    expect_hit(
        pending,
        0,
        31,
        "temporal jitter invalidated unchanged geometry pick",
    )
    .await?;
    temporal
        .hit(
            192.0,
            153.0,
            0,
            32,
            "temporal color pipeline broke ID picking",
        )
        .await
}

#[wasm_bindgen_test]
async fn inspection_picking_and_navigation() -> Result<(), JsValue> {
    let mut browser = Browser::new(3, None).await?;
    navigation_and_identity(&mut browser).await?;
    supersession_and_depth(&mut browser).await?;
    zoom_during_mesh_replacement(&mut browser).await?;
    comparison_panels(&mut browser).await?;
    modal_routing(&mut browser).await?;
    orientation_and_empty_frame(&mut browser).await?;
    temporal_picking(&mut browser).await
}

async fn destroy_device(browser: &Browser) -> Result<(), JsValue> {
    let lost = browser
        .viewport
        .device
        .as_webgpu()
        .ok_or("not a WebGPU device")?
        .lost();
    browser.viewport.device.destroy();
    // Await the actual device.lost promise, not an arbitrary sleep.
    JsFuture::from(lost).await?;
    Ok(())
}

fn reject_gpu<T>(result: Result<T, JsValue>, message: &JsValue) {
    assert_eq!(
        result.err().as_ref(),
        Some(message),
        "GPU work did not reject with original terminal diagnostic"
    );
}

#[wasm_bindgen_test]
async fn outstanding_pick_reports_first_terminal_device_failure() -> Result<(), JsValue> {
    let mut browser = Browser::new(1, None).await?;
    browser
        .viewport
        .set_mesh(&mut browser.controls, 0, &STREAM, &IDS, 64)?;
    let _ = browser.render(0, &CAMERA)?;
    let pending = browser
        .viewport
        .request_pick(64.0, 153.0)?
        .ok_or("displayed pick")?;
    destroy_device(&browser).await?;
    let diagnostic = browser
        .viewport
        .health
        .failure()
        .ok_or("missing loss diagnostic")?;
    let expected = crate::browser::gpu_error(diagnostic);
    reject_gpu(pending.read().await, &expected);
    Ok(())
}

async fn fault_case(loss: bool) -> Result<(), JsValue> {
    let mut browser = Browser::new(1, None).await?;
    // The test module can use the actual private WGPU device: no production
    // test hooks or monkeypatch of GPUAdapter.prototype is required.
    if loss {
        destroy_device(&browser).await?;
        assert!(
            browser.viewport.health.check().is_err(),
            "loss callback must have recorded the failure before late subscription"
        );
    }
    let notification = browser.viewport.wait_for_gpu_failure()?;
    assert!(
        browser.viewport.wait_for_gpu_failure().is_err(),
        "GPU observer accepted second subscriber"
    );
    if !loss {
        let buffer = browser
            .viewport
            .device
            .create_buffer(&wgpu::BufferDescriptor {
                label: Some("invalid write regression"),
                size: 4,
                usage: wgpu::BufferUsages::VERTEX,
                mapped_at_creation: false,
            });
        // WebGPU validation rejects writeBuffer without COPY_DST.
        browser
            .viewport
            .queue
            .upload_buffer(&buffer, 0, &[1, 0, 0, 0]);
        buffer.destroy();
    }
    let message = JsFuture::from(notification).await?;
    let diagnostic = message.as_string().ok_or("GPU diagnostic is not text")?;
    assert!(
        diagnostic.starts_with(if loss {
            "WebGPU device lost"
        } else {
            "Uncaptured WebGPU error"
        }),
        "unexpected GPU diagnostic: {diagnostic}"
    );
    reject_gpu(browser.present(), &message);
    reject_gpu(browser.viewport.pick(64.0, 153.0), &message);
    reject_gpu(
        browser
            .viewport
            .set_mesh(&mut browser.controls, 0, &[], &[], 0),
        &message,
    );
    if !loss {
        destroy_device(&browser).await?;
    }
    reject_gpu(browser.present(), &message);
    Ok(())
}

#[wasm_bindgen_test]
async fn terminal_device_failures_are_reported_without_redraw() -> Result<(), JsValue> {
    fault_case(false).await?;
    fault_case(true).await
}

// Exercise the renderer synchronously after a real WebGPU destruction, before
// the browser can deliver the device-loss promise. Testing only the host's
// health check misses this interval.
#[wasm_bindgen_test]
async fn rendering_across_device_loss_does_not_panic() -> Result<(), JsValue> {
    use imaging::{Painter, record::Scene};
    use imaging_vello_hybrid::{Error, VelloHybridRenderer};
    use kurbo::Rect;
    use peniko::Color;

    let mut browser = Browser::new(1, None).await?;
    let notification = browser.viewport.wait_for_gpu_failure()?;
    let device = &browser.viewport.device;
    let mut renderer = VelloHybridRenderer::new(device.clone(), browser.viewport.queue.clone());
    let mut source = Scene::new();
    Painter::new(&mut source).fill_rect(Rect::new(1., 1., 31., 31.), Color::BLACK);
    let scene = renderer
        .encode_scene(&source, 32, 32)
        .map_err(super::error)?;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pre-notification device-loss target"),
        size: wgpu::Extent3d {
            width: 32,
            height: 32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    renderer
        .render_to_texture_view(&scene, &view, 32, 32)
        .map_err(super::error)?;
    device.destroy();
    // WebGPU may still return valid-looking objects before delivering the
    // loss notification. Either synchronous success or a reported mapping
    // error is legal here; panicking is not. A mapping error is terminal.
    let first = renderer.render_to_texture_view(&scene, &view, 32, 32);
    let message = JsFuture::from(notification).await?;
    if let Err(first) = first {
        assert!(
            matches!(first, Error::Render(_)),
            "unexpected rendering error: {first:?}"
        );
        let second = renderer
            .render_to_texture_view(&scene, &view, 32, 32)
            .err()
            .ok_or("retired renderer accepted another frame")?;
        assert_eq!(
            first.to_string(),
            second.to_string(),
            "renderer retained its first error"
        );
    }
    assert!(
        message
            .as_string()
            .is_some_and(|text| text.starts_with("WebGPU device lost")),
        "device destruction did not publish its terminal diagnostic"
    );
    reject_gpu(browser.present(), &message);
    Ok(())
}
