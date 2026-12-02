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
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub async fn exercise_gpu(canvas: web_sys::HtmlCanvasElement) {
    console_error_panic_hook::set_once();
    input_contract::exercise_input();
    let instance = wgpu::Instance::default();
    let extent = [canvas.width(), canvas.height()];
    let surface = instance
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
        .unwrap();
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        adapter.get_info().backend,
        wgpu::Backend::BrowserWebGpu,
        "browser regression must use WebGPU"
    );
    let (device, queue) = adapter.request_device(&Default::default()).await.unwrap();
    host_contract::exercise(&adapter, &device, &queue).await;
    #[cfg(feature = "readouts")]
    {
        host_contract::exercise_readouts(&adapter, &device, &queue).await;
        host_contract::exercise_text_runs(&device, &queue).await;
    }
    present_window(&adapter, &device, &queue, &surface, extent).await;
}

#[cfg(target_arch = "wasm32")]
async fn present_window(
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    surface: &wgpu::Surface<'_>,
    extent: [u32; 2],
) {
    use masonry_imaging::texture_render::{Backend, Renderer};
    use yarugc::{Compositor, Layer, Refresh};
    let config = surface
        .get_default_config(adapter, extent[0], extent[1])
        .unwrap();
    surface.configure(device, &config);
    let compositor = Compositor::new(device, config.format);
    let mut renderer = Renderer::new(Backend::Vello).unwrap();
    let mut window = host_contract::new_test_window();
    assert!(
        matches!(
            window
                .refresh(&compositor, &mut renderer, adapter, device, queue)
                .unwrap(),
            Refresh::Painted { .. }
        ),
        "browser canvas host must paint the retained widget"
    );
    let composition = compositor
        .prepare(extent, &[Layer::at(window.surface().unwrap(), [4.0, 4.0])])
        .unwrap();
    let frame = match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(frame)
        | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
        other => panic!("browser canvas acquisition failed: {other:?}"),
    };
    let view = frame.texture.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    host_contract::draw_over_host_scene(&mut encoder, &view, &compositor, &composition);
    queue.submit(Some(encoder.finish()));
    queue.present(frame);
    let (sender, receiver) = futures_channel::oneshot::channel();
    queue.on_submitted_work_done(move || sender.send(()).unwrap());
    receiver.await.unwrap();
}

fn main() {}
