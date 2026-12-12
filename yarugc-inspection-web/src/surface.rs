// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Browser-specific surface recreation; ordinary acquisition is shared.

use wasm_bindgen::JsValue;
use yarugc::upload::{
    device_health::{DeviceFailure, DeviceHealth},
    swapchain::{Acquisition, Swapchain},
};

use crate::browser::{error, gpu_error};

/// Canvas and instance needed to replace a lost surface without losing meshes.
#[derive(Debug)]
pub(crate) struct BrowserSurface {
    instance: wgpu::Instance,
    canvas: web_sys::HtmlCanvasElement,
    swapchain: Swapchain<'static>,
}

impl BrowserSurface {
    pub(crate) fn new(
        instance: wgpu::Instance,
        canvas: web_sys::HtmlCanvasElement,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        device: &wgpu::Device,
        health: &DeviceHealth,
    ) -> Self {
        Self {
            instance,
            canvas,
            swapchain: Swapchain::new(surface, config, device, health),
        }
    }

    pub(crate) const fn resize(&mut self, extent: [u32; 2]) {
        self.swapchain.resize(extent);
    }

    pub(crate) fn acquire(&mut self, adapter: &wgpu::Adapter) -> Result<Acquisition<'_>, JsValue> {
        self.swapchain
            .recover_lost(adapter, || {
                Ok(self
                    .instance
                    .create_surface(wgpu::SurfaceTarget::Canvas(self.canvas.clone()))?)
            })
            .map_err(|failure| {
                if let Some(device_failure) = failure.downcast_ref::<DeviceFailure>() {
                    gpu_error(device_failure)
                } else {
                    error(failure)
                }
            })?;
        self.swapchain
            .acquire()
            .map_err(|failure| gpu_error(&failure))
    }
}
