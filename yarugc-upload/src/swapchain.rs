// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared native and WebGPU swapchain ownership and recovery.
//!
//! The platform selects the configuration and owns the event loop, device and
//! surface recreation. Acquisition owns deferred reconfiguration and lends a
//! frame until it is presented or discarded.

use wgpu::{
    Adapter, CompositeAlphaMode, CurrentSurfaceTexture, Device, PresentMode, Queue, Surface,
    SurfaceCapabilities, SurfaceConfiguration,
};

use crate::device_health::{DeviceFailure, DeviceHealth};

/// A configured or temporarily unavailable presentation surface.
///
/// Configuration is deferred until acquisition unless the host explicitly
/// configures it. An acquired frame exclusively borrows the swapchain, so the
/// host cannot resize, replace or reconfigure it while that frame is alive.
#[derive(Debug)]
pub struct Swapchain<'window> {
    surface: Surface<'window>,
    adapter: Adapter,
    device: Device,
    health: DeviceHealth,
    config: SurfaceConfiguration,
    preferred_modes: Vec<PresentMode>,
    state: Recovery,
}

#[derive(Debug)]
struct Recovery {
    dirty: bool,
    lost: bool,
    outdated: bool,
    replacement: SurfaceRecovery,
}

impl Recovery {
    const fn new() -> Self {
        Self {
            dirty: true,
            lost: false,
            outdated: false,
            replacement: SurfaceRecovery::new(),
        }
    }

    fn observe<'a>(
        &'a mut self,
        status: CurrentSurfaceTexture,
        health: &'a DeviceHealth,
    ) -> Acquisition<'a> {
        match status {
            CurrentSurfaceTexture::Success(texture) => {
                self.outdated = false;
                Acquisition::Ready(SurfaceFrame {
                    texture,
                    health,
                    replacement: &mut self.replacement,
                })
            }
            CurrentSurfaceTexture::Suboptimal(texture) => {
                self.dirty = true;
                self.outdated = false;
                Acquisition::Ready(SurfaceFrame {
                    texture,
                    health,
                    replacement: &mut self.replacement,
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
                Acquisition::Lost {
                    retry: !self.replacement.exhausted(),
                }
            }
            CurrentSurfaceTexture::Validation => Acquisition::Validation,
        }
    }

    const fn replaced(&mut self) {
        self.dirty = true;
        self.lost = false;
        self.outdated = false;
    }

    fn recover(
        &mut self,
        drawable: bool,
        replace: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        if !self.lost || !drawable {
            return Ok(());
        }
        anyhow::ensure!(
            self.replacement.begin(),
            "replacement surface was lost before presentation"
        );
        replace()?;
        self.replaced();
        Ok(())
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
    Lost {
        /// The first loss permits a replacement; a second loss before a
        /// successful presentation is terminal for this recovery episode.
        retry: bool,
    },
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
    health: &'a DeviceHealth,
    replacement: &'a mut SurfaceRecovery,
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
    ///
    /// The recovery allowance is renewed only after a presentation with no
    /// observed terminal device failure.
    ///
    /// # Errors
    /// The device incarnation has failed before or during presentation.
    pub fn present(self, queue: &Queue) -> Result<(), DeviceFailure> {
        self.health.check()?;
        queue.present(self.texture);
        self.health.check()?;
        self.replacement.reset();
        Ok(())
    }
}

/// One replacement attempt per recovery episode.
///
/// Hosts that discard the
/// whole swapchain (e.g. native device/window registries) retain this allowance
/// outside it. A same-device swapchain retains it across surface replacement.
#[derive(Debug, Default)]
pub struct SurfaceRecovery {
    attempted: bool,
}

impl SurfaceRecovery {
    const fn new() -> Self {
        Self { attempted: false }
    }

    /// Claim the single replacement attempt. Claim before creating the
    /// surface: a failed platform allocation must not start a retry loop.
    #[must_use = "Only recreate the surface when a new attempt is granted."]
    pub const fn begin(&mut self) -> bool {
        !std::mem::replace(&mut self.attempted, true)
    }

    /// Whether another replacement would exceed the current allowance.
    #[must_use = "Avoid automatic retries after the allowance is exhausted."]
    pub const fn exhausted(&self) -> bool {
        self.attempted
    }

    /// Begin a new recovery episode after successful presentation, or an
    /// explicit host lifecycle transition that makes another attempt useful.
    pub const fn reset(&mut self) {
        self.attempted = false;
    }
}

impl<'window> Swapchain<'window> {
    /// Adopt a surface and a compatible host-selected configuration.
    ///
    /// Pass the health observer already installed for this device incarnation.
    /// The adapter, device and health remain fixed for the swapchain's lifetime.
    /// The surface will be configured before its first acquisition.
    #[must_use = "Retain the swapchain for acquisition and configuration."]
    pub fn new(
        surface: Surface<'window>,
        config: SurfaceConfiguration,
        adapter: &Adapter,
        device: &Device,
        health: &DeviceHealth,
    ) -> Self {
        Self {
            surface,
            adapter: adapter.clone(),
            device: device.clone(),
            health: health.clone(),
            preferred_modes: vec![config.present_mode],
            config,
            state: Recovery::new(),
        }
    }

    /// Query the currently owned surface without escaping its frame lease.
    #[must_use = "Use current capabilities to select the presentation configuration."]
    pub fn capabilities(&self) -> SurfaceCapabilities {
        self.surface.get_capabilities(&self.adapter)
    }

    /// During macOS interactive resizing, align Metal presentation with
    /// CoreAnimation transactions. Configuration remains swapchain-owned.
    #[cfg(target_os = "macos")]
    pub fn set_metal_transaction_presentation(&mut self, enabled: bool) {
        #[expect(
            unsafe_code,
            reason = "Borrow the Metal HAL surface for the existing transaction flag, under its layer lock."
        )]
        // SAFETY: The HAL surface is borrowed from the owned WGPU surface;
        // the layer lock protects the backend-specific flag.
        unsafe {
            if let Some(surface) = self.surface.as_hal::<wgpu::hal::api::Metal>() {
                let guard = surface.render_layer().lock();
                guard.setPresentsWithTransaction(enabled);
            }
        }
        self.request_reconfigure();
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

    /// Select and retain an ordered presentation preference for this surface
    /// and compatible replacements. A rejected request leaves both the
    /// effective configuration and its previous preference unchanged.
    #[must_use = "Check that the requested presentation policy is supported."]
    pub fn set_present_modes(&mut self, preferred: &[PresentMode]) -> bool {
        let supported = self.capabilities().present_modes;
        let Some(mode) = select_present_mode(&supported, preferred) else {
            return false;
        };
        self.preferred_modes.clear();
        self.preferred_modes.extend_from_slice(preferred);
        self.apply_present_mode(mode);
        true
    }

    fn apply_present_mode(&mut self, mode: PresentMode) {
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
    /// If current capabilities cannot satisfy the retained configuration, latch
    /// surface loss instead of sending unsupported configuration to WGPU.
    ///
    /// # Errors
    /// The device incarnation has failed before or during configuration.
    pub fn configure(&mut self) -> Result<(), DeviceFailure> {
        self.health.check()?;
        if self.needs_reconfigure() && self.config.width != 0 && self.config.height != 0 {
            let caps = self.capabilities();
            self.health.check()?;
            let Some(candidate) =
                replacement_configuration(&self.config, &self.preferred_modes, &caps)
            else {
                // A changed display/adapter compatibility is a surface loss,
                // not a terminal failure of the GPU device.
                self.state.lost = true;
                return Ok(());
            };
            self.apply_present_mode(candidate.present_mode);
            self.surface.configure(&self.device, &self.config);
            self.health.check()?;
            self.state.dirty = false;
        }
        Ok(())
    }

    /// Replace a surface, retaining compatible renderer configuration and device.
    /// Presentation is reselected from the retained preference list, without
    /// changing format, alpha, color space, usage or dimensions.
    ///
    /// # Errors
    /// The replacement is incompatible; the original surface and its state
    /// are retained. The host may negotiate a different configuration and
    /// recreate its rendering resources.
    pub fn replace_surface(&mut self, surface: Surface<'window>) -> anyhow::Result<()> {
        self.health.check()?;
        let installed = install_surface(
            &mut self.surface,
            surface,
            &mut self.config,
            &self.preferred_modes,
            &self.adapter,
        );
        self.health.check()?;
        installed?;
        self.state.replaced();
        Ok(())
    }

    /// Recreate a lost surface on the same device, retaining renderer resources.
    ///
    /// The factory runs only for a lost drawable surface, at most once until
    /// a frame is presented. A failed factory or incompatible replacement
    /// consumes the allowance; subsequent calls return without invoking it.
    /// # Errors
    /// The replacement allowance is exhausted or surface creation/configuration
    /// is incompatible. The original lost surface remains latched.
    pub fn recover_lost(
        &mut self,
        create: impl FnOnce() -> anyhow::Result<Surface<'window>>,
    ) -> anyhow::Result<()> {
        self.health.check()?;
        let drawable = self.config.width != 0 && self.config.height != 0;
        let recovered = self.state.recover(drawable, || {
            install_surface(
                &mut self.surface,
                create()?,
                &mut self.config,
                &self.preferred_modes,
                &self.adapter,
            )
        });
        self.health.check()?;
        recovered
    }

    /// Acquire a frame, configuring pending changes first.
    ///
    /// Surface loss is sticky until replacement. Suboptimal acquisition
    /// defers reconfiguration until the next frame lease has ended.
    ///
    /// # Errors
    /// The device incarnation has failed before or during acquisition.
    pub fn acquire(&mut self) -> Result<Acquisition<'_>, DeviceFailure> {
        self.health.check()?;
        if self.config.width == 0 || self.config.height == 0 {
            return Ok(Acquisition::Hidden);
        }
        self.configure()?;
        if self.state.lost {
            return Ok(Acquisition::Lost {
                retry: !self.state.replacement.exhausted(),
            });
        }
        let status = self.surface.get_current_texture();
        self.health.check()?;
        Ok(self.state.observe(status, &self.health))
    }
}

fn install_surface<'window>(
    current: &mut Surface<'window>,
    replacement: Surface<'window>,
    config: &mut SurfaceConfiguration,
    preferred_modes: &[PresentMode],
    adapter: &Adapter,
) -> anyhow::Result<()> {
    let candidate = replacement_configuration(
        config,
        preferred_modes,
        &replacement.get_capabilities(adapter),
    ).ok_or_else(|| anyhow::anyhow!("replacement surface does not support the existing configuration and presentation preferences"))?;
    *current = replacement;
    *config = candidate;
    Ok(())
}

/// Choose the first compatible mode without weakening the caller's policy.
/// Automatic modes keep their WGPU fallback semantics.
#[must_use = "Use an advertised or supported automatic presentation mode."]
pub fn select_present_mode(
    supported: &[PresentMode],
    preferred: &[PresentMode],
) -> Option<PresentMode> {
    preferred
        .iter()
        .copied()
        .find(|mode| supports_present_mode(supported, *mode))
}

fn replacement_configuration(
    config: &SurfaceConfiguration,
    preferred_modes: &[PresentMode],
    caps: &SurfaceCapabilities,
) -> Option<SurfaceConfiguration> {
    let mut candidate = config.clone();
    candidate.present_mode = select_present_mode(&caps.present_modes, preferred_modes)?;
    configuration_supported(&candidate, caps).then_some(candidate)
}

/// Check explicit and automatic WGPU presentation modes against the same
/// capabilities used during initial selection and surface replacement.
#[must_use = "Reject presentation modes without an available backend mode."]
pub fn supports_present_mode(supported: &[PresentMode], requested: PresentMode) -> bool {
    supported.contains(&requested)
        || match requested {
            PresentMode::AutoVsync => [PresentMode::FifoRelaxed, PresentMode::Fifo]
                .iter()
                .any(|mode| supported.contains(mode)),
            PresentMode::AutoNoVsync => [
                PresentMode::Immediate,
                PresentMode::Mailbox,
                PresentMode::Fifo,
            ]
            .iter()
            .any(|mode| supported.contains(mode)),
            _ => false,
        }
}

// The previous configuration was already validated by WGPU on this device.
// Test the capabilities that can change with the surface, including the
// automatic modes which are not themselves advertised by backends.
fn configuration_supported(config: &SurfaceConfiguration, caps: &SurfaceCapabilities) -> bool {
    let format = config.color_space.to_color_spaces().map_or_else(
        || caps.formats.contains(&config.format),
        |space| caps.color_spaces(config.format).contains(space),
    );
    let alpha = caps.alpha_modes.contains(&config.alpha_mode)
        || (config.alpha_mode == CompositeAlphaMode::Auto
            && caps.alpha_modes.iter().any(|mode| {
                matches!(
                    mode,
                    CompositeAlphaMode::Opaque | CompositeAlphaMode::Inherit
                )
            }));
    let present = supports_present_mode(&caps.present_modes, config.present_mode);
    format && alpha && present && caps.usages.contains(config.usage)
}

#[cfg(test)]
mod tests {
    use super::{Acquisition, DeviceHealth, Recovery, configuration_supported};
    use wgpu::CurrentSurfaceTexture;

    #[test]
    fn automatic_modes_require_an_available_fallback() {
        use super::supports_present_mode;
        use wgpu::PresentMode;
        for mode in [PresentMode::AutoVsync, PresentMode::AutoNoVsync] {
            assert!(
                !supports_present_mode(&[], mode),
                "no compatible surface cannot present"
            );
            assert!(
                supports_present_mode(&[PresentMode::Fifo], mode),
                "FIFO satisfies both automatic modes"
            );
        }
        assert!(
            supports_present_mode(&[PresentMode::Mailbox], PresentMode::AutoNoVsync),
            "mailbox is a valid automatic fallback"
        );
        assert!(
            !supports_present_mode(&[PresentMode::Mailbox], PresentMode::AutoVsync),
            "mailbox alone does not satisfy automatic vsync"
        );
        assert!(
            !supports_present_mode(&[PresentMode::Fifo], PresentMode::Immediate),
            "explicit unsupported mode is not silently selected"
        );
    }

    #[test]
    fn replacement_accepts_automatic_modes_and_checks_explicit_requirements() {
        use wgpu::{
            CompositeAlphaMode, PresentMode, SurfaceCapabilities, SurfaceColorSpace,
            SurfaceColorSpaces, SurfaceFormatCapabilities, TextureFormat, TextureUsages,
        };
        let format = TextureFormat::Bgra8Unorm;
        let mut caps = SurfaceCapabilities {
            formats: vec![format],
            format_capabilities: vec![SurfaceFormatCapabilities {
                format,
                color_spaces: SurfaceColorSpaces::SRGB,
            }],
            present_modes: vec![PresentMode::Fifo],
            alpha_modes: vec![CompositeAlphaMode::Opaque],
            usages: TextureUsages::RENDER_ATTACHMENT,
        };
        let mut config = wgpu::SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: SurfaceColorSpace::Auto,
            width: 64,
            height: 32,
            present_mode: PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Auto,
            view_formats: Vec::new(),
        };
        assert!(
            configuration_supported(&config, &caps),
            "the ordinary automatic defaults remain compatible with a replacement"
        );
        // A replacement may expose different presentation capabilities, without
        // requiring a different renderer format or compositing representation.
        caps.present_modes.push(PresentMode::Mailbox);
        let preference = [PresentMode::Mailbox, PresentMode::AutoNoVsync];
        let mailbox = super::replacement_configuration(&config, &preference, &caps)
            .expect("mailbox is compatible with the original display");
        assert_eq!(
            mailbox.present_mode,
            PresentMode::Mailbox,
            "prefer mailbox when supported"
        );
        caps.present_modes
            .retain(|mode| *mode != PresentMode::Mailbox);
        let fallback = super::replacement_configuration(&mailbox, &preference, &caps)
            .expect("FIFO-only replacement supports the retained automatic fallback");
        assert_eq!(
            fallback.present_mode,
            PresentMode::AutoNoVsync,
            "lost mailbox must not force renderer recreation"
        );
        assert_eq!(
            fallback.format, mailbox.format,
            "renderer format remains unchanged"
        );
        assert_eq!(
            fallback.alpha_mode, mailbox.alpha_mode,
            "alpha contract remains unchanged"
        );
        caps.present_modes.push(PresentMode::Mailbox);
        assert_eq!(
            super::replacement_configuration(&fallback, &preference, &caps)
                .map(|config| config.present_mode),
            Some(PresentMode::Mailbox),
            "restoring compatible capabilities reselects the preferred mode"
        );
        caps.present_modes
            .retain(|mode| *mode != PresentMode::Mailbox);
        assert!(
            super::replacement_configuration(&mailbox, &[PresentMode::Mailbox], &caps).is_none(),
            "a strict presentation request must not be silently weakened"
        );
        config.present_mode = PresentMode::Immediate;
        assert!(
            !configuration_supported(&config, &caps),
            "an explicitly required unavailable presentation mode is rejected"
        );
        config.present_mode = PresentMode::Fifo;
        config.alpha_mode = CompositeAlphaMode::PreMultiplied;
        assert!(
            !configuration_supported(&config, &caps),
            "an explicit unsupported alpha representation is rejected"
        );
        config.alpha_mode = CompositeAlphaMode::Opaque;
        config.color_space = SurfaceColorSpace::DisplayP3;
        assert!(
            !configuration_supported(&config, &caps),
            "an explicitly requested unsupported color space is rejected"
        );
        config.color_space = SurfaceColorSpace::Srgb;
        assert!(
            configuration_supported(&config, &caps),
            "explicit compatible settings survive surface replacement"
        );
    }

    #[test]
    fn outdated_retries_are_bounded_until_geometry_changes() {
        let health = DeviceHealth::new();
        let mut recovery = Recovery::new();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Outdated, &health),
                Acquisition::Outdated { retry: true }
            ),
            "the first outdated result requests a retry"
        );
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Outdated, &health),
                Acquisition::Outdated { retry: false }
            ),
            "repeated outdated acquisition must not create an immediate retry loop"
        );
        recovery.configuration_changed();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Outdated, &health),
                Acquisition::Outdated { retry: true }
            ),
            "a genuine configuration change permits another recovery attempt"
        );
    }

    #[test]
    fn replacement_is_bounded_until_a_new_recovery_episode() -> anyhow::Result<()> {
        let health = DeviceHealth::new();
        let mut recovery = Recovery::new();
        let mut creations = 0;
        let mut create = || {
            creations += 1;
            Ok(())
        };
        recovery.recover(true, &mut create)?;
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Lost, &health),
                Acquisition::Lost { retry: true }
            ),
            "initial loss requests a replacement"
        );
        recovery.recover(false, &mut create)?;
        assert!(recovery.lost, "hidden loss stays latched");
        recovery.recover(true, &mut create)?;
        assert!(!recovery.lost, "successful replacement clears the loss");
        assert!(recovery.dirty, "replacement needs configuration");
        recovery.configuration_changed();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Lost, &health),
                Acquisition::Lost { retry: false }
            ),
            "loss after replacement must stop automatic retries"
        );
        assert!(
            recovery.recover(true, &mut create).is_err(),
            "resize does not replenish the replacement allowance"
        );
        recovery.replacement.reset();
        recovery.recover(true, create)?;
        assert_eq!(
            creations, 2,
            "only drawable lost surfaces within a new episode invoke the factory"
        );
        Ok(())
    }

    #[test]
    fn failed_platform_replacement_is_not_retried() {
        let health = DeviceHealth::new();
        let mut recovery = Recovery::new();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Lost, &health),
                Acquisition::Lost { retry: true }
            ),
            "the initial loss requests a replacement"
        );
        let mut calls = 0;
        let mut create = || {
            calls += 1;
            anyhow::bail!("platform failed")
        };
        assert!(
            recovery.recover(true, &mut create).is_err(),
            "initial platform failure is reported"
        );
        assert!(recovery.lost, "failed replacement does not clear loss");
        assert!(
            recovery.recover(true, &mut create).is_err(),
            "second recovery is rejected"
        );
        assert_eq!(calls, 1, "failed platform allocation consumes the attempt");
    }

    #[test]
    fn only_surface_loss_requires_replacement() {
        let health = DeviceHealth::new();
        let mut recovery = Recovery::new();
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Timeout, &health),
                Acquisition::Timeout
            ),
            "timeouts remain retryable without recreation"
        );
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Occluded, &health),
                Acquisition::Hidden
            ),
            "occluded windows wait for visibility"
        );
        assert!(
            matches!(
                recovery.observe(CurrentSurfaceTexture::Validation, &health),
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
                recovery.observe(CurrentSurfaceTexture::Lost, &health),
                Acquisition::Lost { retry: true }
            ),
            "a lost surface is explicitly reported"
        );
        assert!(
            recovery.lost,
            "loss stays latched until surface replacement"
        );
    }
}
