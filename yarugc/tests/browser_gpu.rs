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
