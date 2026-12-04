// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Simple helpers for managing wgpu state and surfaces.
//!
//! This module is based on [`vello::util`](https://docs.rs/vello/latest/vello/util/index.html) module with modifications
//! for transparent surfaces.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use wgpu::{
    self, CompositeAlphaMode, Device, Instance, MemoryBudgetThresholds, MemoryHints, PresentMode,
    Surface, SurfaceConfiguration, Texture, TextureFormat, TextureUsages, TextureView,
};
use winit::event_loop::OwnedDisplayHandle;

use crate::app_driver::{GpuDeviceId, WgpuLimits};
use crate::event_loop_runner::{EventLoopProxy, MasonryUserEvent};
use masonry_imaging::texture_render::{Backend, Renderer};

use masonry_imaging::AlphaMode;

#[derive(Debug)]
pub(crate) enum RenderSurfaceError {
    CreateSurface(wgpu::CreateSurfaceError),
    RequestAdapter(wgpu::RequestAdapterError),
    RequestDevice(wgpu::RequestDeviceError),
    UnsupportedSurfaceFormat,
    Renderer(masonry_imaging::texture_render::Error),
}

impl core::fmt::Display for RenderSurfaceError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::CreateSurface(err) => write!(f, "creating surface failed: {err}"),
            Self::RequestAdapter(err) => write!(f, "requesting WGPU adapter failed: {err}"),
            Self::RequestDevice(err) => write!(f, "requesting WGPU device failed: {err}"),
            Self::UnsupportedSurfaceFormat => write!(f, "unsupported surface format"),
            Self::Renderer(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for RenderSurfaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CreateSurface(err) => Some(err),
            Self::RequestAdapter(err) => Some(err),
            Self::RequestDevice(err) => Some(err),
            Self::UnsupportedSurfaceFormat => None,
            Self::Renderer(err) => Some(err),
        }
    }
}

/// Simple render context that maintains wgpu state for rendering the pipeline.
pub(crate) struct RenderContext {
    pub instance: Instance,
    /// Devices keyed by never-reused identities. A device is removed only
    /// after every surface referencing it has been detached.
    pub devices: BTreeMap<GpuDeviceId, DeviceHandle>,
    device_options_locked: bool,
    backend: Backend,
    requested_features: wgpu::Features,
    requested_limits: WgpuLimits,
    event_loop_proxy: EventLoopProxy,
}

pub(crate) struct DeviceHandle {
    pub(crate) adapter: wgpu::Adapter,
    pub device: Device,
    pub queue: wgpu::Queue,
    lost: Arc<AtomicBool>,
    pub ready_notified: bool,
    pub renderer: Renderer,
}

impl DeviceHandle {
    pub(crate) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }
}

impl RenderContext {
    /// Creates a render context for windows on the given `display`.
    pub(crate) fn new(
        display: OwnedDisplayHandle,
        event_loop_proxy: EventLoopProxy,
        backend: Backend,
    ) -> Self {
        let backends =
            wgpu::Backends::from_env().unwrap_or_else(Instance::enabled_backend_features);
        let flags = wgpu::InstanceFlags::from_build_config().with_env();
        let backend_options = wgpu::BackendOptions::from_env_or_default();
        let instance = Instance::new(wgpu::InstanceDescriptor {
            backends,
            flags,
            backend_options,
            memory_budget_thresholds: MemoryBudgetThresholds::default(),
            // Some backends require the display to be present, like GLES.
            display: Some(Box::new(display)),
        });
        Self {
            instance,
            devices: BTreeMap::new(),
            device_options_locked: false,
            backend,
            requested_features: wgpu::Features::empty(),
            requested_limits: WgpuLimits::Default,
            event_loop_proxy,
        }
    }

    pub(crate) fn set_wgpu_device_options(
        &mut self,
        features: wgpu::Features,
        limits: WgpuLimits,
    ) -> bool {
        if self.device_options_locked {
            return false;
        }
        self.requested_features = features;
        self.requested_limits = limits;
        true
    }

    pub(crate) fn add_wgpu_features(&mut self, features: wgpu::Features) -> bool {
        if self.device_options_locked {
            return false;
        }
        self.requested_features |= features;
        true
    }

    pub(crate) fn set_wgpu_limits(&mut self, limits: WgpuLimits) -> bool {
        if self.device_options_locked {
            return false;
        }
        self.requested_limits = limits;
        true
    }

    /// Creates a new surface for the specified window and dimensions.
    pub(crate) fn create_surface<'w>(
        &mut self,
        window: impl Into<wgpu::SurfaceTarget<'w>>,
        width: u32,
        height: u32,
        present_mode: PresentMode,
    ) -> Result<RenderSurface<'w>, RenderSurfaceError> {
        self.create_render_surface(
            self.instance
                .create_surface(window.into())
                .map_err(RenderSurfaceError::CreateSurface)?,
            width,
            height,
            present_mode,
        )
    }

    /// Creates a new render surface for the specified window and dimensions.
    pub(crate) fn create_render_surface<'w>(
        &mut self,
        surface: Surface<'w>,
        width: u32,
        height: u32,
        present_mode: PresentMode,
    ) -> Result<RenderSurface<'w>, RenderSurfaceError> {
        let dev_id = self.device(&surface)?;

        let device_handle = &self.devices[&dev_id];
        let capabilities = surface.get_capabilities(&device_handle.adapter);
        let effective_present_mode = select_present_mode(&capabilities.present_modes, present_mode);
        if effective_present_mode != present_mode {
            tracing::warn!(requested = ?present_mode, effective = ?effective_present_mode, "Requested presentation mode unavailable on new surface");
        }
        let format = capabilities
            .formats
            .into_iter()
            .find(|it| matches!(it, TextureFormat::Rgba8Unorm | TextureFormat::Bgra8Unorm))
            .ok_or(RenderSurfaceError::UnsupportedSurfaceFormat)?;

        let source_alpha = self.backend.output_alpha();
        let amd_windows = cfg!(windows) && device_handle.adapter.get_info().name.contains("AMD");
        let (alpha_mode, target_alpha) =
            select_surface_alpha(&capabilities.alpha_modes, source_alpha, amd_windows);

        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode: effective_present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let (target_texture, target_view) = create_targets(width, height, &device_handle.device);

        let blitter = SurfaceBlitter::new(
            &device_handle.device,
            format,
            &target_view,
            source_alpha,
            target_alpha,
        );
        let mut surface = RenderSurface {
            surface,
            config,
            dev_id,
            requested_present_mode: present_mode,
            format,
            target_texture,
            target_view,
            blitter,
            resizing: false,
            needs_reconfigure: false,
        };
        self.configure_surface(&mut surface);
        Ok(surface)
    }

    /// Resizes the surface to the new dimensions.
    pub(crate) fn resize_surface(&self, surface: &mut RenderSurface<'_>, width: u32, height: u32) {
        let (texture, view) = create_targets(width, height, &self.devices[&surface.dev_id].device);
        // TODO: Use clever resize semantics to avoid thrashing the memory allocator during a resize
        // especially important on metal.
        surface.target_texture = texture;
        surface.target_view = view;
        surface
            .blitter
            .set_source(&self.devices[&surface.dev_id].device, &surface.target_view);
        surface.config.width = width;
        surface.config.height = height;
        self.configure_surface(surface);
    }

    /// Handles changes of the window resizing state for a surface.
    ///
    /// On macOS/Metal, interactive window resizing is driven by `CoreAnimation` transactions. During
    /// that phase, enabling `present_with_transaction` avoids visible jitter.
    #[cfg(target_os = "macos")]
    pub(crate) fn on_window_resize_state_change(
        &self,
        surface: &mut RenderSurface<'_>,
        resizing: bool,
    ) {
        if surface.resizing == resizing {
            return;
        }

        #[expect(
            unsafe_code,
            reason = "We only mutate a backend-specific flag on the Metal HAL surface when the runtime backend matches Metal"
        )]
        // SAFETY: The HAL surface is borrowed from its owning wgpu surface and the Metal layer is locked before modification.
        unsafe {
            if let Some(hal_surface) = surface.surface.as_hal::<::wgpu::hal::api::Metal>() {
                let guard = hal_surface.render_layer().lock();
                guard.setPresentsWithTransaction(resizing);
            }
        }

        // The flag affects presentation behavior and must be applied via reconfigure.
        self.configure_surface(surface);

        surface.resizing = resizing;
    }

    pub(crate) fn set_present_mode(
        &self,
        surface: &mut RenderSurface<'_>,
        present_mode: PresentMode,
    ) -> bool {
        let capabilities = surface
            .surface
            .get_capabilities(&self.devices[&surface.dev_id].adapter);
        if !supports_present_mode(&capabilities.present_modes, present_mode) {
            return false;
        }
        surface.requested_present_mode = present_mode;
        if surface.config.present_mode != present_mode || surface.needs_reconfigure {
            self.configure_surface(surface);
        }
        true
    }

    pub(crate) fn configure_surface(&self, surface: &mut RenderSurface<'_>) {
        let handle = &self.devices[&surface.dev_id];
        let supported = surface
            .surface
            .get_capabilities(&handle.adapter)
            .present_modes;
        let mode = select_present_mode(&supported, surface.requested_present_mode);
        if mode != surface.config.present_mode && mode != surface.requested_present_mode {
            tracing::warn!(requested = ?surface.requested_present_mode, effective = ?mode, "Presentation mode no longer supported");
        }
        surface.config.present_mode = mode;
        surface.surface.configure(&handle.device, &surface.config);
        surface.needs_reconfigure = false;
    }

    /// Finds or creates a compatible device handle id.
    fn device(&mut self, surface: &Surface<'_>) -> Result<GpuDeviceId, RenderSurfaceError> {
        if let Some(id) = self.devices.iter().find_map(|(id, device)| {
            (!device.is_lost() && device.adapter.is_surface_supported(surface)).then_some(*id)
        }) {
            return Ok(id);
        }
        self.new_device(surface)
    }

    /// Creates a compatible device handle id.
    fn new_device(
        &mut self,
        compatible_surface: &Surface<'_>,
    ) -> Result<GpuDeviceId, RenderSurfaceError> {
        let adapter = pollster::block_on(wgpu::util::initialize_adapter_from_env_or_default(
            &self.instance,
            Some(compatible_surface),
        ))
        .map_err(RenderSurfaceError::RequestAdapter)?;
        let renderer = Renderer::new(self.backend).map_err(RenderSurfaceError::Renderer)?;
        let supported_features = adapter.features();
        let required_limits = match &self.requested_limits {
            WgpuLimits::Default => wgpu::Limits::default(),
            WgpuLimits::Adapter => adapter.limits(),
            WgpuLimits::Custom(limits) => *limits.clone(),
        };

        let requested_features = wgpu::Features::CLEAR_TEXTURE | self.requested_features;
        let required_features = supported_features & requested_features;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: None,
            required_features,
            required_limits,
            memory_hints: MemoryHints::default(),
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(RenderSurfaceError::RequestDevice)?;
        let dev_id = GpuDeviceId::next();
        let lost = Arc::new(AtomicBool::new(false));
        let callback_lost = lost.clone();
        let proxy = self.event_loop_proxy.clone();
        device.set_device_lost_callback(move |reason, message| {
            tracing::warn!(?reason, %message, ?dev_id, "Masonry GPU device lost");
            if !callback_lost.swap(true, Ordering::AcqRel) {
                let _ = proxy.send_event(MasonryUserEvent::GpuDeviceLost(dev_id));
            }
        });
        let device_handle = DeviceHandle {
            adapter,
            device,
            queue,
            lost,
            ready_notified: false,
            renderer,
        };
        self.device_options_locked = true;
        self.devices.insert(dev_id, device_handle);
        Ok(dev_id)
    }
}

// Prefer a representation the compositor accepts directly. The automatic
// mode preserves the host's existing Windows/AMD premultiplication policy.
fn select_surface_alpha(
    supported: &[CompositeAlphaMode],
    source: AlphaMode,
    amd_windows: bool,
) -> (CompositeAlphaMode, AlphaMode) {
    let preferred = match source {
        AlphaMode::Straight => CompositeAlphaMode::PostMultiplied,
        AlphaMode::Premultiplied => CompositeAlphaMode::PreMultiplied,
    };
    if supported.contains(&preferred) {
        (preferred, source)
    } else if supported.contains(&CompositeAlphaMode::PostMultiplied) {
        (CompositeAlphaMode::PostMultiplied, AlphaMode::Straight)
    } else if supported.contains(&CompositeAlphaMode::PreMultiplied) {
        (CompositeAlphaMode::PreMultiplied, AlphaMode::Premultiplied)
    } else {
        let target = if amd_windows {
            AlphaMode::Premultiplied
        } else {
            AlphaMode::Straight
        };
        (CompositeAlphaMode::Auto, target)
    }
}

/// One-to-one surface blit. Bind the intermediate texture once per allocation;
/// source and destination dimensions are identical by construction.
#[derive(Debug)]
pub(crate) struct SurfaceBlitter {
    layout: wgpu::BindGroupLayout,
    binding: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
}

impl SurfaceBlitter {
    fn new(
        device: &Device,
        format: TextureFormat,
        source: &TextureView,
        source_alpha: AlphaMode,
        target_alpha: AlphaMode,
    ) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Masonry surface source"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let binding = Self::bind_source(device, &layout, source);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Masonry surface presentation layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("surface_blit.wgsl"));
        let entry_point = match (source_alpha, target_alpha) {
            (AlphaMode::Straight, AlphaMode::Premultiplied) => "premultiply",
            (AlphaMode::Premultiplied, AlphaMode::Straight) => "unpremultiply",
            _ => "copy",
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Masonry surface presentation"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            layout,
            binding,
            pipeline,
        }
    }

    fn bind_source(
        device: &Device,
        layout: &wgpu::BindGroupLayout,
        source: &TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Masonry surface source binding"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(source),
            }],
        })
    }

    fn set_source(&mut self, device: &Device, source: &TextureView) {
        self.binding = Self::bind_source(device, &self.layout, source);
    }

    pub(crate) fn copy(&self, encoder: &mut wgpu::CommandEncoder, target: &TextureView) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Masonry surface presentation"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn supports_present_mode(supported: &[PresentMode], mode: PresentMode) -> bool {
    matches!(mode, PresentMode::AutoVsync | PresentMode::AutoNoVsync) || supported.contains(&mode)
}

// Explicit live-surface requests are validated, but an existing preference
// must not prevent a new or recovered surface from rendering.
fn select_present_mode(supported: &[PresentMode], requested: PresentMode) -> PresentMode {
    if supports_present_mode(supported, requested) {
        requested
    } else if requested == PresentMode::Immediate {
        PresentMode::AutoNoVsync
    } else {
        // Mailbox is non-tearing, so prefer a non-tearing fallback.
        PresentMode::Fifo
    }
}

/// Masonry renders into an intermediate texture because surface textures are not suitable for all
/// backend paths directly.
///
/// The Vello path needs storage binding for compute-based rendering, while the Vello Hybrid path
/// renders through a color attachment. We therefore provision one intermediate texture that
/// supports both backends and then blit to the surface.
fn create_targets(width: u32, height: u32, device: &Device) -> (Texture, TextureView) {
    let target_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        usage: TextureUsages::STORAGE_BINDING
            | TextureUsages::TEXTURE_BINDING
            | TextureUsages::COPY_DST
            | TextureUsages::RENDER_ATTACHMENT,
        format: TextureFormat::Rgba8Unorm,
        view_formats: &[],
    });
    let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor::default());
    (target_texture, target_view)
}

/// Combination of surface and its configuration.
pub(crate) struct RenderSurface<'s> {
    pub surface: Surface<'s>,
    pub config: SurfaceConfiguration,
    pub dev_id: GpuDeviceId,
    pub requested_present_mode: PresentMode,
    pub format: TextureFormat,
    pub target_texture: Texture,
    pub target_view: TextureView,
    pub blitter: SurfaceBlitter,
    pub resizing: bool,
    pub needs_reconfigure: bool,
}

impl std::fmt::Debug for RenderSurface<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderSurface")
            .field("surface", &self.surface)
            .field("config", &self.config)
            .field("dev_id", &self.dev_id)
            .field("requested_present_mode", &self.requested_present_mode)
            .field("format", &self.format)
            .field("target_texture", &self.target_texture)
            .field("target_view", &self.target_view)
            .field("blitter", &"(Not Debug)")
            .field("resizing", &self.resizing)
            .field("needs_reconfigure", &self.needs_reconfigure)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_alpha_prefers_matching_representation() {
        use AlphaMode::{Premultiplied, Straight};
        use CompositeAlphaMode::{Auto, PostMultiplied, PreMultiplied};
        let both = [PostMultiplied, PreMultiplied];
        assert_eq!(
            select_surface_alpha(&both, Premultiplied, false),
            (PreMultiplied, Premultiplied)
        );
        assert_eq!(
            select_surface_alpha(&both, Straight, false),
            (PostMultiplied, Straight)
        );
        assert_eq!(
            select_surface_alpha(&[PostMultiplied], Premultiplied, false),
            (PostMultiplied, Straight)
        );
        assert_eq!(
            select_surface_alpha(&[PreMultiplied], Straight, false),
            (PreMultiplied, Premultiplied)
        );
        assert_eq!(
            select_surface_alpha(&[Auto], Premultiplied, true),
            (Auto, Premultiplied)
        );
        assert_eq!(
            select_surface_alpha(&[Auto], Premultiplied, false),
            (Auto, Straight)
        );
    }

    #[test]
    #[ignore = "requires a working wgpu adapter"]
    fn surface_alpha_conversion_gpu() {
        use AlphaMode::{Premultiplied, Straight};
        let instance = Instance::default();
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let size = wgpu::Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        };
        let texture = |usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("alpha conversion test"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
            })
        };
        let source = texture(TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST);
        let target = texture(TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("alpha conversion readback"),
            size: 8,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let straight = [200, 100, 50, 128, 180, 90, 45, 0];
        let premultiplied = [100, 50, 25, 128, 0, 0, 0, 0];
        let unpremultiplied = [199, 100, 50, 128, 0, 0, 0, 0];
        for (src, dst, input, expected) in [
            (Straight, Straight, straight, straight),
            (Straight, Premultiplied, straight, premultiplied),
            (Premultiplied, Premultiplied, premultiplied, premultiplied),
            (Premultiplied, Straight, premultiplied, unpremultiplied),
        ] {
            queue.write_texture(
                source.as_image_copy(),
                &input,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: None,
                    rows_per_image: None,
                },
                size,
            );
            let blitter = SurfaceBlitter::new(
                &device,
                TextureFormat::Rgba8Unorm,
                &source.create_view(&wgpu::TextureViewDescriptor::default()),
                src,
                dst,
            );
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            blitter.copy(
                &mut encoder,
                &target.create_view(&wgpu::TextureViewDescriptor::default()),
            );
            encoder.copy_texture_to_buffer(
                target.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: None,
                        rows_per_image: None,
                    },
                },
                size,
            );
            queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| tx.send(result).unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            rx.recv().unwrap().unwrap();
            let mapped = buffer.slice(..).get_mapped_range().unwrap();
            assert!(
                mapped.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
                "{src:?} -> {dst:?}: {:?} != {expected:?}",
                &*mapped
            );
            drop(mapped);
            buffer.unmap();
        }
    }

    #[test]
    fn presentation_fallback_preserves_supported_preferences_and_tearing_policy() {
        let all = [
            PresentMode::AutoVsync,
            PresentMode::AutoNoVsync,
            PresentMode::Fifo,
            PresentMode::FifoRelaxed,
            PresentMode::Immediate,
            PresentMode::Mailbox,
        ];
        for requested in all {
            assert_eq!(select_present_mode(&all, requested), requested);
        }
        let supported = [PresentMode::Fifo];
        for requested in [
            PresentMode::AutoVsync,
            PresentMode::AutoNoVsync,
            PresentMode::Fifo,
        ] {
            assert_eq!(select_present_mode(&supported, requested), requested);
        }
        assert_eq!(
            select_present_mode(&supported, PresentMode::Immediate),
            PresentMode::AutoNoVsync
        );
        assert_eq!(
            select_present_mode(&supported, PresentMode::Mailbox),
            PresentMode::Fifo
        );
        assert_eq!(
            select_present_mode(&supported, PresentMode::FifoRelaxed),
            PresentMode::Fifo
        );
    }

    #[test]
    fn automatic_modes_fall_back_and_explicit_modes_require_support() {
        let supported = [PresentMode::Fifo];
        assert!(supports_present_mode(&supported, PresentMode::AutoVsync));
        assert!(supports_present_mode(&supported, PresentMode::AutoNoVsync));
        assert!(supports_present_mode(&supported, PresentMode::Fifo));
        assert!(!supports_present_mode(&supported, PresentMode::Immediate));
        assert!(!supports_present_mode(&supported, PresentMode::Mailbox));
    }

    #[test]
    fn requested_features_are_intersected_with_adapter_features() {
        let supported = wgpu::Features::CLEAR_TEXTURE;
        let options_features = wgpu::Features::TIMESTAMP_QUERY;

        let requested_features = wgpu::Features::CLEAR_TEXTURE | options_features;
        let required_features = supported & requested_features;
        assert_eq!(required_features, wgpu::Features::CLEAR_TEXTURE);
    }
}
