// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Browser-specific surface recreation; ordinary acquisition is shared.

use wasm_bindgen::JsValue;
use yarugc::upload::{
    device_health::DeviceFailure,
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
    pub(crate) const fn new(
        instance: wgpu::Instance,
        canvas: web_sys::HtmlCanvasElement,
        swapchain: Swapchain<'static>,
    ) -> Self {
        Self {
            instance,
            canvas,
            swapchain,
        }
    }

    pub(crate) const fn resize(&mut self, extent: [u32; 2]) {
        self.swapchain.resize(extent);
    }

    pub(crate) fn acquire(&mut self) -> Result<Acquisition<'_>, JsValue> {
        self.swapchain
            .recover_lost(|| {
                Ok(self
                    .instance
                    .create_surface(wgpu::SurfaceTarget::Canvas(self.canvas.clone()))?)
            })
            .map_err(|failure| {
                failure
                    .downcast_ref::<DeviceFailure>()
                    .map_or_else(|| error(&failure), gpu_error)
            })?;
        self.swapchain
            .acquire()
            .map_err(|failure| gpu_error(&failure))
    }
}
