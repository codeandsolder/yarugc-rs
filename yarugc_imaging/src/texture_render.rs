// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Host-neutral texture rendering helpers.
//!
//! This module owns backend state and retained intermediate targets for rendering Masonry paint
//! output. It does not own window surfaces or presentation.

use wgpu;

use yarugc_ui_core::app::PreparedFrame;

use crate::AlphaMode;

mod blit;
pub use blit::{TextureBlitter, select_surface_alpha};

#[cfg(any(
    feature = "imaging_vello",
    feature = "imaging_vello_hybrid",
    all(feature = "imaging_skia", not(target_arch = "wasm32"))
))]
use cache::RendererCache;

/// Execute a fullscreen triangle into a single color attachment, replacing
/// its contents. The caller owns the shader, pipeline, and resource bindings.
pub fn fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    target: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    bind: &wgpu::BindGroup,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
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
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind, &[]);
    pass.draw(0..3, 0..1);
}

/// Device-owned, single-sample RGBA8 intermediate for retained rendering.
///
/// Both compute and raster backends can paint into this texture, and hosts
/// can sample or copy the output without choosing a backend-specific format.
#[derive(Debug)]
pub struct RetainedTarget {
    device: wgpu::Device,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    alpha_mode: AlphaMode,
}

impl RetainedTarget {
    /// Allocate a target, rejecting empty extents or dimensions beyond the
    /// device's texture limit before calling WGPU.
    #[must_use = "Use the retained target or handle an unsupported extent."]
    pub fn new(device: &wgpu::Device, extent: [u32; 2], alpha_mode: AlphaMode) -> Option<Self> {
        let [width, height] = extent;
        let max = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max || height > max {
            return None;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("yarugc retained target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Some(Self {
            device: device.clone(),
            texture,
            view,
            alpha_mode,
        })
    }

    /// Whether this target belongs to the given device incarnation.
    #[must_use = "Check resource ownership before rendering."]
    pub fn belongs_to(&self, device: &wgpu::Device) -> bool {
        &self.device == device
    }

    /// Physical pixel dimensions.
    #[must_use = "Use the physical extent."]
    pub fn extent(&self) -> [u32; 2] {
        [self.texture.width(), self.texture.height()]
    }

    /// Backing texture for painting, sampling and copies.
    #[must_use = "Use the retained texture."]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// View of the backing texture.
    #[must_use = "Use the retained view."]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Alpha representation of content supplied by the producer.
    #[must_use = "Composite using the declared alpha representation."]
    pub const fn alpha_mode(&self) -> AlphaMode {
        self.alpha_mode
    }
}

/// A texture-rendering implementation. Cargo features determine availability,
/// not the backend selected by a host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    /// Vello's compute-based renderer.
    Vello,
    /// Vello's hybrid CPU/GPU renderer.
    VelloHybrid,
    /// Skia's GPU renderer.
    Skia,
}

impl Backend {
    /// Alpha representation of the backend's GPU texture output.
    #[must_use = "composite the texture using its actual alpha representation"]
    pub const fn output_alpha(self) -> AlphaMode {
        match self {
            Self::Vello => AlphaMode::Straight,
            Self::VelloHybrid | Self::Skia => AlphaMode::Premultiplied,
        }
    }

    /// Stable backend name for diagnostics.
    #[must_use = "use the selected backend name for diagnostics"]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vello => "imaging_vello",
            Self::VelloHybrid => "imaging_vello_hybrid",
            Self::Skia => "imaging_skia",
        }
    }

    /// Whether this build includes the requested implementation.
    #[must_use = "check that the requested backend is available"]
    pub const fn is_available(self) -> bool {
        match self {
            Self::Vello => cfg!(feature = "imaging_vello"),
            Self::VelloHybrid => cfg!(feature = "imaging_vello_hybrid"),
            Self::Skia => cfg!(all(feature = "imaging_skia", not(target_arch = "wasm32"))),
        }
    }
}

/// Errors that can occur while creating or rendering into a target texture.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The caller selected a backend not compiled into this build.
    #[error("texture renderer {0:?} is not available in this build")]
    Unavailable(Backend),
    /// Vello initialization failed.
    #[cfg(feature = "imaging_vello")]
    #[error("creating Vello renderer failed: {0}")]
    CreateVello(#[source] imaging_vello::Error),
    /// Skia initialization failed.
    #[cfg(all(feature = "imaging_skia", not(target_arch = "wasm32")))]
    #[error("creating Skia renderer failed: {0}")]
    CreateSkia(#[source] imaging_skia::Error),
    /// The selected renderer does not expose a shared glyph atlas.
    #[error("renderer {0:?} does not expose a shared glyph atlas")]
    NoGlyphAtlas(Backend),
    /// Preparing fixed-cell glyphs failed.
    #[cfg(feature = "imaging_vello_hybrid")]
    #[error("preparing shared glyph atlas failed: {0}")]
    PrepareGlyphs(#[from] crate::PrepareOutlineGlyphsError),
    /// Physical extent of the frame does not match its backing texture.
    #[error("frame extent {frame:?} does not match texture extent {target:?}")]
    TargetExtent {
        /// Requested frame dimensions.
        frame: [u32; 2],
        /// Actual backing texture dimensions.
        target: [u32; 2],
    },
    /// The target declares an alpha representation different from the backend output.
    #[error("renderer {backend:?} outputs {expected:?} alpha, target declares {actual:?}")]
    TargetAlpha {
        /// Selected renderer implementation.
        backend: Backend,
        /// Alpha representation emitted by that renderer.
        expected: AlphaMode,
        /// Alpha representation declared by the target.
        actual: AlphaMode,
    },
    /// The selected renderer could not paint the frame.
    #[error("rendering with {backend:?} failed: {source}")]
    Render {
        /// The selected implementation.
        backend: Backend,
        /// The underlying rendering error.
        source: imaging_wgpu::TextureRendererError,
    },
}

/// Host-selected texture renderer for Masonry paint output.
#[derive(Debug)]
pub struct Renderer(Inner);

#[derive(Debug)]
enum Inner {
    #[cfg(feature = "imaging_vello")]
    Vello(Box<cache::ViewRenderer<imaging_vello::VelloRenderer>>),
    #[cfg(feature = "imaging_vello_hybrid")]
    VelloHybrid(Box<cache::ViewRenderer<imaging_vello_hybrid::VelloHybridRenderer>>),
    #[cfg(all(feature = "imaging_skia", not(target_arch = "wasm32")))]
    Skia(
        Box<RendererCache<imaging_skia::SkiaRenderer, (wgpu::Adapter, wgpu::Device, wgpu::Queue)>>,
    ),
}

impl Renderer {
    /// Create empty state for the explicitly selected backend.
    /// # Errors
    /// Returns an error if the requested backend was not enabled at build time.
    #[cfg_attr(
        all(
            feature = "imaging_vello",
            feature = "imaging_vello_hybrid",
            feature = "imaging_skia",
            not(target_arch = "wasm32")
        ),
        expect(
            clippy::unnecessary_wraps,
            reason = "backend selection is fallible in builds that enable fewer backends"
        )
    )]
    pub fn new(backend: Backend) -> Result<Self, Error> {
        match backend {
            Backend::Vello => {
                #[cfg(feature = "imaging_vello")]
                {
                    Ok(Self(Inner::Vello(Box::new(RendererCache::new()))))
                }
                #[cfg(not(feature = "imaging_vello"))]
                {
                    Err(Error::Unavailable(backend))
                }
            }
            Backend::VelloHybrid => {
                #[cfg(feature = "imaging_vello_hybrid")]
                {
                    Ok(Self(Inner::VelloHybrid(Box::new(RendererCache::new()))))
                }
                #[cfg(not(feature = "imaging_vello_hybrid"))]
                {
                    Err(Error::Unavailable(backend))
                }
            }
            Backend::Skia => {
                #[cfg(all(feature = "imaging_skia", not(target_arch = "wasm32")))]
                {
                    Ok(Self(Inner::Skia(Box::new(RendererCache::new()))))
                }
                #[cfg(not(all(feature = "imaging_skia", not(target_arch = "wasm32"))))]
                {
                    Err(Error::Unavailable(backend))
                }
            }
        }
    }

    /// The implementation chosen by this renderer's host.
    #[must_use = "inspect the renderer selected by the host"]
    pub const fn backend(&self) -> Backend {
        match self.0 {
            #[cfg(feature = "imaging_vello")]
            Inner::Vello(_) => Backend::Vello,
            #[cfg(feature = "imaging_vello_hybrid")]
            Inner::VelloHybrid(_) => Backend::VelloHybrid,
            #[cfg(all(feature = "imaging_skia", not(target_arch = "wasm32")))]
            Inner::Skia(_) => Backend::Skia,
        }
    }

    /// Prewarm a fixed-cell monochrome glyph subset in the selected renderer's atlas.
    ///
    /// The returned lease keeps glyphs resident while an external layer uses them.
    /// # Errors
    /// Returns an error if the backend cannot expose its atlas or a glyph cannot be cached.
    #[cfg(feature = "imaging_vello_hybrid")]
    pub fn prepare_outline_glyphs(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        font: &yarugc_ui_core::peniko::FontData,
        style: crate::OutlineGlyphStyle<'_>,
        glyph_ids: &[u32],
    ) -> Result<crate::PreparedOutlineGlyphs, Error> {
        match &mut self.0 {
            Inner::VelloHybrid(renderer) => Ok(renderer
                .get_or_try_init((device.clone(), queue.clone()), |(device, queue)| {
                    Ok::<_, Error>(imaging_vello_hybrid::VelloHybridRenderer::new(
                        device.clone(),
                        queue.clone(),
                    ))
                })?
                .prepare_outline_glyphs(font, style, glyph_ids)?),
            #[cfg(feature = "imaging_vello")]
            Inner::Vello(_) => Err(Error::NoGlyphAtlas(Backend::Vello)),
            #[cfg(all(feature = "imaging_skia", not(target_arch = "wasm32")))]
            Inner::Skia(_) => Err(Error::NoGlyphAtlas(Backend::Skia)),
        }
    }

    /// Cache residency on the currently initialized device.
    #[cfg(feature = "imaging_vello_hybrid")]
    #[must_use = "Inspect the current shared glyph atlas residency and reuse."]
    pub fn glyph_atlas_stats(&self) -> Option<crate::GlyphAtlasStats> {
        match &self.0 {
            Inner::VelloHybrid(renderer) => renderer
                .get()
                .and_then(imaging_vello_hybrid::VelloHybridRenderer::glyph_atlas_stats),
            #[cfg(feature = "imaging_vello")]
            Inner::Vello(_) => None,
            #[cfg(all(feature = "imaging_skia", not(target_arch = "wasm32")))]
            Inner::Skia(_) => None,
        }
    }

    /// Render the given Masonry paint output into the provided target texture.
    /// # Errors
    /// Returns an error if the frame extent or target alpha representation does not match,
    /// or if backend initialization or rendering fails. The adapter and queue must belong
    /// to the device that owns the target.
    pub fn render_to_texture(
        &mut self,
        target: &RetainedTarget,
        adapter: &wgpu::Adapter,
        queue: &wgpu::Queue,
        frame: PreparedFrame<'_>,
    ) -> Result<(), Error> {
        #[cfg(not(any(
            feature = "imaging_vello",
            feature = "imaging_vello_hybrid",
            all(feature = "imaging_skia", not(target_arch = "wasm32"))
        )))]
        {
            let _ = (target, adapter, queue, frame);
            match self.0 {}
        }
        #[cfg(any(
            feature = "imaging_vello",
            feature = "imaging_vello_hybrid",
            all(feature = "imaging_skia", not(target_arch = "wasm32"))
        ))]
        {
            let texture_extent = target.extent();
            if frame.extent() != texture_extent {
                return Err(Error::TargetExtent {
                    frame: frame.extent(),
                    target: texture_extent,
                });
            }
            let backend = self.backend();
            let expected = backend.output_alpha();
            if target.alpha_mode() != expected {
                return Err(Error::TargetAlpha {
                    backend,
                    expected,
                    actual: target.alpha_mode(),
                });
            }
            // Only Skia needs the adapter; compute/raster Vello use the target's device.
            let _ = adapter;
            match &mut self.0 {
                #[cfg(feature = "imaging_vello")]
                Inner::Vello(renderer) => {
                    renderer.render_view(target, queue, frame, Backend::Vello, |device, queue| {
                        imaging_vello::VelloRenderer::new(device, queue).map_err(Error::CreateVello)
                    })
                }
                #[cfg(feature = "imaging_vello_hybrid")]
                Inner::VelloHybrid(renderer) => renderer.render_view(
                    target,
                    queue,
                    frame,
                    Backend::VelloHybrid,
                    |device, queue| {
                        Ok(imaging_vello_hybrid::VelloHybridRenderer::new(
                            device, queue,
                        ))
                    },
                ),
                #[cfg(all(feature = "imaging_skia", not(target_arch = "wasm32")))]
                Inner::Skia(renderer) => renderer.render(
                    (adapter.clone(), target.device.clone(), queue.clone()),
                    |(adapter, device, queue)| {
                        imaging_skia::SkiaRenderer::new(
                            adapter.clone(),
                            device.clone(),
                            queue.clone(),
                        )
                        .map_err(Error::CreateSkia)
                    },
                    Backend::Skia,
                    frame,
                    target.texture.clone(),
                ),
            }
        }
    }
}

#[cfg(any(
    feature = "imaging_vello",
    feature = "imaging_vello_hybrid",
    all(feature = "imaging_skia", not(target_arch = "wasm32"))
))]
mod cache {
    use imaging_wgpu::TextureRenderer;

    use super::{Backend, Error, PreparedFrame};

    // Store identity together with state: failed replacement retains the previous renderer.
    #[derive(Debug)]
    pub(super) struct RendererCache<R, K> {
        entry: Option<(K, R)>,
    }

    impl<R, K: Eq> RendererCache<R, K> {
        pub(super) const fn new() -> Self {
            Self { entry: None }
        }

        #[cfg(feature = "imaging_vello_hybrid")]
        pub(super) fn get(&self) -> Option<&R> {
            self.entry.as_ref().map(|(_, renderer)| renderer)
        }

        pub(super) fn get_or_try_init<E>(
            &mut self,
            key: K,
            create: impl FnOnce(&K) -> Result<R, E>,
        ) -> Result<&mut R, E> {
            match &mut self.entry {
                Some((cached, renderer)) if *cached == key => Ok(renderer),
                entry => {
                    let renderer = create(&key)?;
                    Ok(&mut entry.insert((key, renderer)).1)
                }
            }
        }
    }

    impl<R: TextureRenderer, K: Eq> RendererCache<R, K> {
        pub(super) fn render(
            &mut self,
            key: K,
            create: impl FnOnce(&K) -> Result<R, Error>,
            backend: Backend,
            mut frame: PreparedFrame<'_>,
            target: R::TextureTarget,
        ) -> Result<(), Error> {
            self.get_or_try_init(key, create)?
                .render_source_into_texture(&mut frame, target)
                .map_err(|source| Error::Render { backend, source })
        }
    }

    #[cfg(any(feature = "imaging_vello", feature = "imaging_vello_hybrid"))]
    pub(super) type ViewRenderer<R> = RendererCache<R, (wgpu::Device, wgpu::Queue)>;

    #[cfg(any(feature = "imaging_vello", feature = "imaging_vello_hybrid"))]
    impl<R: TextureRenderer<TextureTarget = imaging_wgpu::TextureViewTarget>> ViewRenderer<R> {
        pub(super) fn render_view(
            &mut self,
            target: &super::RetainedTarget,
            queue: &wgpu::Queue,
            frame: PreparedFrame<'_>,
            backend: Backend,
            create: impl FnOnce(wgpu::Device, wgpu::Queue) -> Result<R, Error>,
        ) -> Result<(), Error> {
            let [width, height] = frame.extent();
            self.render(
                (target.device.clone(), queue.clone()),
                |(device, queue)| create(device.clone(), queue.clone()),
                backend,
                frame,
                imaging_wgpu::TextureViewTarget::new(target.view(), width, height),
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::RendererCache;

        #[test]
        fn cache_reuses_equal_keys_and_preserves_old_renderer_on_failure() {
            let mut cache = RendererCache::new();
            let first_key = String::from("first device");
            let second_key = String::from("second device");
            assert_eq!(
                *cache
                    .get_or_try_init(first_key.clone(), |_| Ok::<_, &str>(17))
                    .unwrap(),
                17
            );
            // Independent wrappers containing the same identity must not recreate the renderer.
            assert_eq!(
                *cache
                    .get_or_try_init(first_key.clone(), |_| Err::<i32, _>("unexpected creation"))
                    .unwrap(),
                17
            );
            assert_eq!(
                cache.get_or_try_init(second_key.clone(), |_| Err::<i32, _>(
                    "device creation failed"
                )),
                Err("device creation failed")
            );
            assert_eq!(
                *cache
                    .get_or_try_init(first_key, |_| Err::<i32, _>("old renderer was lost"))
                    .unwrap(),
                17
            );
            assert_eq!(
                *cache
                    .get_or_try_init(second_key, |_| Ok::<_, &str>(42))
                    .unwrap(),
                42
            );
        }
    }
}

#[cfg(test)]
mod selection_tests {
    use super::{Backend, Error, Renderer};

    #[test]
    fn selecting_a_backend_never_depends_on_feature_priority() {
        for backend in [Backend::Vello, Backend::VelloHybrid, Backend::Skia] {
            match Renderer::new(backend) {
                Ok(renderer) => {
                    assert!(backend.is_available());
                    assert_eq!(renderer.backend(), backend);
                }
                Err(Error::Unavailable(unavailable)) => {
                    assert!(!backend.is_available());
                    assert_eq!(unavailable, backend);
                }
                Err(err) => panic!("unexpected renderer initialization error: {err}"),
            }
        }
    }
}
