// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Browser-specific surface recreation; ordinary acquisition is shared.

use wasm_bindgen::JsValue;
use yarugc::upload::swapchain::{Acquisition, Swapchain};

use crate::browser::error;

/// Canvas and instance needed to replace a lost surface without losing meshes.
#[derive(Debug)]
pub(crate) struct BrowserSurface {
    instance: wgpu::Instance,
    canvas: web_sys::HtmlCanvasElement,
    swapchain: Swapchain<'static>,
    recovery_attempted: bool,
}

impl BrowserSurface {
    pub(crate) const fn new(
        instance: wgpu::Instance,
        canvas: web_sys::HtmlCanvasElement,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
    ) -> Self {
        Self {
            instance,
            canvas,
            swapchain: Swapchain::new(surface, config),
            recovery_attempted: false,
        }
    }

    pub(crate) const fn resize(&mut self, extent: [u32; 2]) {
        self.swapchain.resize(extent);
    }

    pub(crate) fn acquire(
        &mut self,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
    ) -> Result<Acquisition<'_>, JsValue> {
        if self.swapchain.is_lost() {
            if self.recovery_attempted {
                return Err(error("canvas surface remains lost after recreation"));
            }
            self.recovery_attempted = true;
            let surface = self
                .instance
                .create_surface(wgpu::SurfaceTarget::Canvas(self.canvas.clone()))
                .map_err(error)?;
            let config = self.swapchain.config();
            let capabilities = surface.get_capabilities(adapter);
            if !capabilities.formats.contains(&config.format)
                || !capabilities.alpha_modes.contains(&config.alpha_mode)
                || !capabilities.usages.contains(config.usage)
                || !(capabilities.present_modes.contains(&config.present_mode)
                    || matches!(
                        config.present_mode,
                        wgpu::PresentMode::AutoVsync | wgpu::PresentMode::AutoNoVsync
                    ))
            {
                return Err(error(
                    "replacement canvas surface is incompatible with the current renderer",
                ));
            }
            self.swapchain.replace_surface(surface);
        }
        let attempted = self.recovery_attempted;
        match self.swapchain.acquire(device) {
            Acquisition::Lost if attempted => {
                Err(error("canvas surface remains lost after recreation"))
            }
            result => Ok(result),
        }
    }

    pub(crate) const fn presented(&mut self) {
        self.recovery_attempted = false;
    }
}
