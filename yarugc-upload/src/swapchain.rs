// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared native and WebGPU swapchain ownership and recovery.
//!
//! The platform selects the configuration and owns the event loop, device and
//! surface recreation. Acquisition owns deferred reconfiguration and lends a
//! frame until it is presented or discarded.

use std::marker::PhantomData;
use wgpu::{CurrentSurfaceTexture, Device, PresentMode, Queue, Surface, SurfaceConfiguration};

/// A configured or temporarily unavailable presentation surface.
///
/// Configuration is deferred until acquisition unless the host explicitly
/// configures it. An acquired frame exclusively borrows the swapchain, so the
/// host cannot resize, replace or reconfigure it while that frame is alive.
#[derive(Debug)]
pub struct Swapchain<'window> {
    surface: Surface<'window>,
    config: SurfaceConfiguration,
    state: Recovery,
}

#[derive(Debug)]
struct Recovery {
    dirty: bool,
    lost: bool,
    outdated: bool,
}

impl Recovery {
    const fn new() -> Self {
        Self {
            dirty: true,
            lost: false,
            outdated: false,
        }
    }

    fn observe(&mut self, status: CurrentSurfaceTexture) -> Acquisition<'_> {
        match status {
            CurrentSurfaceTexture::Success(texture) => {
                self.outdated = false;
                Acquisition::Ready(SurfaceFrame {
                    texture,
                    borrow: PhantomData,
                })
            }
            CurrentSurfaceTexture::Suboptimal(texture) => {
                self.dirty = true;
                self.outdated = false;
                Acquisition::Ready(SurfaceFrame {
                    texture,
                    borrow: PhantomData,
                })
            }
            CurrentSurfaceTexture::Timeout => Acquisition::Timeout,
            CurrentSurfaceTexture::Occluded => Acquisition::Hidden,
            CurrentSurfaceTexture::Outdated => {
                self.dirty = true;
                let retry = !std::mem::replace(&mut self.outdated, true);
                Acquisition::Outdated { retry }
            }
            CurrentSurfaceTexture::Lost => {
                self.lost = true;
                Acquisition::Lost
            }
            CurrentSurfaceTexture::Validation => Acquisition::Validation,
        }
    }

    const fn configuration_changed(&mut self) {
        self.dirty = true;
        self.outdated = false;
    }
}

/// Acquisition result, with recovery actions independent of the platform.
#[derive(Debug)]
#[must_use = "Present the acquired frame or handle the reason it is unavailable."]
pub enum Acquisition<'a> {
    /// A frame ready for encoding. Suboptimal frames also remain usable.
    Ready(SurfaceFrame<'a>),
    /// Temporary acquisition timeout; schedule another frame.
    Timeout,
    /// Zero drawable extent or platform occlusion; await visibility or resize.
    Hidden,
    /// Configuration is outdated. The next acquisition reconfigures it.
    Outdated {
        /// Only the first consecutive outdated result requests an immediate
        /// retry; subsequent attempts require an external frame request.
        retry: bool,
    },
    /// The surface must be replaced, or the entire lost device recreated.
    Lost,
    /// Acquisition failed validation; consult the device error mechanism.
    Validation,
}

/// An exclusive presentation lease.
///
/// Dropping it discards the frame; presenting consumes the lease. Neither
/// operation requires the host to maintain its own swapchain state flag.
#[derive(Debug)]
#[must_use = "Submit work and present this frame, or explicitly discard it."]
pub struct SurfaceFrame<'a> {
    texture: wgpu::SurfaceTexture,
    borrow: PhantomData<&'a mut Recovery>,
}

impl SurfaceFrame<'_> {
    /// Access the acquired texture for custom view creation or copies.
    #[must_use = "Encode work targeting this texture."]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture.texture
    }

    /// The default attachment view of the acquired texture.
    #[must_use = "Encode work targeting this view."]
    pub fn view(&self) -> wgpu::TextureView {
        self.texture()
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Present after the frame's commands have been submitted.
    pub fn present(self, queue: &Queue) {
        queue.present(self.texture);
    }
}

impl<'window> Swapchain<'window> {
    /// Adopt a surface and a compatible host-selected configuration.
    /// The surface will be configured before its first acquisition.
    #[must_use = "Retain the swapchain for acquisition and configuration."]
    pub const fn new(surface: Surface<'window>, config: SurfaceConfiguration) -> Self {
        Self {
            surface,
            config,
            state: Recovery::new(),
        }
    }

    /// Surface for platform capability queries and backend-specific integration.
    #[must_use = "Query the currently owned surface."]
    pub const fn surface(&self) -> &Surface<'window> {
        &self.surface
    }

    /// Requested configuration, including a potentially hidden zero extent.
    #[must_use = "Inspect the current swapchain configuration."]
    pub const fn config(&self) -> &SurfaceConfiguration {
        &self.config
    }

    /// Whether a non-lost surface requires configuration before acquisition.
    #[must_use = "Schedule or configure the next frame when required."]
    pub const fn needs_reconfigure(&self) -> bool {
        self.state.dirty && !self.state.lost
    }

    /// Whether this surface must be replaced before further acquisition.
    #[must_use = "Replace lost surfaces rather than configuring them again."]
    pub const fn is_lost(&self) -> bool {
        self.state.lost
    }

    /// Change the physical extent, deferring configuration until acquisition.
    /// Zero extents are legal here and never reach WGPU configuration.
    pub const fn resize(&mut self, [width, height]: [u32; 2]) {
        if self.config.width != width || self.config.height != height {
            self.config.width = width;
            self.config.height = height;
            self.state.configuration_changed();
        }
    }

    /// Change presentation mode selected from current surface capabilities.
    pub fn set_present_mode(&mut self, mode: PresentMode) {
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            self.state.configuration_changed();
        }
    }

    /// Force reconfiguration, e.g. after changing a platform presentation flag.
    pub const fn request_reconfigure(&mut self) {
        self.state.dirty = true;
    }

    /// Configure immediately when needed, without touching a hidden or lost surface.
    pub fn configure(&mut self, device: &Device) {
        if self.needs_reconfigure() && self.config.width != 0 && self.config.height != 0 {
            self.surface.configure(device, &self.config);
            self.state.dirty = false;
        }
    }

    /// Replace a lost surface, retaining the compatible configuration.
    /// The caller checks adapter support and recreates the entire swapchain
    /// instead if the format or device must change.
    pub fn replace_surface(&mut self, surface: Surface<'window>) {
        self.surface = surface;
        self.state = Recovery::new();
    }

    /// Acquire a frame, configuring pending changes first.
    ///
    /// Surface loss is sticky until replacement. Suboptimal acquisition
    /// defers reconfiguration until the next frame lease has ended.
    pub fn acquire(&mut self, device: &Device) -> Acquisition<'_> {
        if self.state.lost {
            return Acquisition::Lost;
        }
        if self.config.width == 0 || self.config.height == 0 {
            return Acquisition::Hidden;
        }
        self.configure(device);
        self.state.observe(self.surface.get_current_texture())
    }
}

#[cfg(test)]
mod tests {
    use super::{Acquisition, Recovery};
    use wgpu::CurrentSurfaceTexture;

    #[test]
    fn outdated_retries_are_bounded_until_geometry_changes() {
        let mut recovery = Recovery::new();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Outdated),
                Acquisition::Outdated { retry: true }
            ),
            "the first outdated result requests a retry"
        );
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Outdated),
                Acquisition::Outdated { retry: false }
            ),
            "repeated outdated acquisition must not create an immediate retry loop"
        );
        recovery.configuration_changed();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Outdated),
                Acquisition::Outdated { retry: true }
            ),
            "a genuine configuration change permits another recovery attempt"
        );
    }

    #[test]
    fn only_surface_loss_requires_replacement() {
        let mut recovery = Recovery::new();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Timeout),
                Acquisition::Timeout
            ),
            "timeouts remain retryable without recreation"
        );
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Occluded),
                Acquisition::Hidden
            ),
            "occluded windows wait for visibility"
        );
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Validation),
                Acquisition::Validation
            ),
            "validation is distinguishable from surface loss"
        );
        assert!(
            !recovery.lost,
            "ordinary skipped frames do not lose the surface"
        );
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Lost),
                Acquisition::Lost
            ),
            "a lost surface is explicitly reported"
        );
        assert!(
            recovery.lost,
            "loss stays latched until surface replacement"
        );
    }
}
