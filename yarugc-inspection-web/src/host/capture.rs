// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Explicit capture of the exact full-size composed frame. WebGPU surfaces
//! expose only render-attachment usage; the capture frame uses a copyable
//! texture with the very same format, then the existing pixel-grid presenter.
use futures_channel::oneshot;
use wasm_bindgen::{Clamped, JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, future_to_promise, js_sys::Promise};
use web_sys::{Blob, CanvasRenderingContext2d, Document, HtmlCanvasElement, ImageData};
use yarugc::upload::device_health::DeviceHealth;
use yarugc_engine::{
    graphics::ScenePresenter,
    readback::{PendingTextureReadback, TextureReadback},
};

use crate::browser::{error, gpu_error};

const MAX_CAPTURE_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) type CaptureOutcome = Option<Result<CapturedFrame, JsValue>>;

/// A one-shot, full-resolution render target and staging copy.
#[derive(Debug)]
pub(crate) struct CaptureTarget {
    view: wgpu::TextureView,
    readback: TextureReadback,
    presenter: ScenePresenter,
    extent: wgpu::Extent3d,
    bgra: bool,
}

impl CaptureTarget {
    pub(crate) fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        surface: &wgpu::Texture,
    ) -> Result<Self, JsValue> {
        let format = surface.format();
        let bgra = match format {
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => true,
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => false,
            _ => {
                return Err(error(
                    "Visual capture requires an eight-bit RGBA or BGRA presentation format",
                ));
            }
        };
        let extent = surface.size();
        let bytes = u64::from(extent.width)
            .checked_mul(u64::from(extent.height))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| error("Capture dimensions overflow"))?;
        if bytes == 0 || bytes > MAX_CAPTURE_BYTES {
            return Err(error("Capture exceeds the 64 MiB uncompressed image limit"));
        }
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        if !adapter
            .get_texture_format_features(format)
            .allowed_usages
            .contains(usage)
        {
            return Err(error(
                "Presentation format does not support a copyable capture texture",
            ));
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("visual issue capture frame"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format,
            usage,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let readback =
            TextureReadback::new(device, texture.as_image_copy(), extent).map_err(error)?;
        Ok(Self {
            view,
            readback,
            presenter: ScenePresenter::new(device, format),
            extent,
            bgra,
        })
    }

    pub(crate) const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// The normal host renderer already composed the scene and modal into
    /// this exact grid. Present it without interpolation, then copy its rows.
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        surface: &wgpu::TextureView,
    ) {
        let binding = self.presenter.bind(device, &self.view);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present visual issue frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: surface,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.presenter.draw(&mut pass, &binding);
        }
        self.readback.record(encoder);
    }

    pub(crate) fn begin(self, health: DeviceHealth) -> Result<CapturedFrame, JsValue> {
        Ok(CapturedFrame {
            pending: self.readback.begin().map_err(error)?,
            health,
            extent: self.extent,
            bgra: self.bgra,
        })
    }
}

/// Independently owned map from one submitted and presented frame.
#[derive(Debug)]
pub(crate) struct CapturedFrame {
    pending: PendingTextureReadback,
    health: DeviceHealth,
    extent: wgpu::Extent3d,
    bgra: bool,
}

impl CapturedFrame {
    pub(crate) fn png(self, document: Document) -> Promise {
        future_to_promise(async move {
            let bgra = self.bgra;
            let rgba = self
                .health
                .guard(self.pending.read(move |rows| {
                    let mut rgba: Vec<u8> = rows.rows().flatten().copied().collect();
                    for pixel in rgba.as_chunks_mut::<4>().0 {
                        if bgra {
                            pixel.swap(0, 2);
                        }
                        // The WebGPU host uses Auto alpha mode (opaque on web)
                        // and the default sRGB canvas color space. Retain the
                        // presentation's stored RGB bytes; no gamma conversion.
                        pixel[3] = 255;
                    }
                    Ok(rgba)
                }))
                .await
                .map_err(|failure| gpu_error(&failure))?
                .map_err(error)?;
            let canvas: HtmlCanvasElement = document.create_element("canvas")?.dyn_into()?;
            canvas.set_width(self.extent.width);
            canvas.set_height(self.extent.height);
            let context: CanvasRenderingContext2d = canvas
                .get_context("2d")?
                .ok_or_else(|| error("No 2D context for PNG encoding"))?
                .dyn_into()?;
            let data = ImageData::new_with_u8_clamped_array_and_sh(
                Clamped(&rgba),
                self.extent.width,
                self.extent.height,
            )?;
            context.put_image_data(&data, 0.0, 0.0)?;
            JsFuture::from(encode_png(&canvas)?).await
        })
    }
}

fn encode_png(canvas: &HtmlCanvasElement) -> Result<Promise, JsValue> {
    let (sender, receiver) = oneshot::channel();
    let callback = Closure::once(move |blob: Option<Blob>| {
        let _ = sender.send(blob);
    });
    // The independent 2D canvas owns its decoded bytes, so it remains
    // valid until asynchronous encoding completes.
    canvas.to_blob(callback.as_ref().unchecked_ref())?;
    Ok(future_to_promise(async move {
        let blob = receiver
            .await
            .map_err(error)?
            .ok_or_else(|| error("Browser could not encode the captured PNG"))?;
        drop(callback);
        if blob.size() == 0.0 || blob.size() > 64.0 * 1024.0 * 1024.0 {
            return Err(error("Encoded screenshot is empty or exceeds 64 MiB"));
        }
        Ok(blob.into())
    }))
}
