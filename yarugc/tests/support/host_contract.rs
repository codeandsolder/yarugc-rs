// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared native and browser GPU contract.

use std::sync::Arc;
use yarugc_upload::QueueUploadExt;

use peniko::Color;
use yarugc::{
    AlphaMode, CachedWindow, Composition, CompositionCache, Compositor, Layer, Refresh, Surface,
};
use yarugc_imaging::texture_render::{Backend, Renderer};
use yarugc_ui_core::app::{
    PassTracing, RenderDiagnostics, RenderRootOptions, TracePass, WindowSizePolicy,
};
use yarugc_ui_core::core::{DefaultProperties, NewWidget, WindowEvent};
use yarugc_ui_core::dpi::PhysicalSize;
use yarugc_ui_core::properties::{Background, Dimensions};
use yarugc_widgets::widgets::SizedBox;

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// Native pollster and the browser both drive these contracts on their calling
// thread. Retained widgets use Rc, and WebGPU handles cannot leave the browser
// thread. The explicit local future type makes that boundary part of the API.
pub(super) type LocalFuture<'a, T = ()> =
    std::pin::Pin<Box<dyn Future<Output = TestResult<T>> + 'a>>;

pub(super) const EXTENT: [u32; 2] = [64, 16];

struct PendingReadback {
    buffer: wgpu::Buffer,
    completion: futures_channel::oneshot::Receiver<Result<(), wgpu::BufferAsyncError>>,
}

fn begin_read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    target: &wgpu::Texture,
    encode: impl FnOnce(&mut wgpu::CommandEncoder) -> TestResult,
) -> TestResult<PendingReadback> {
    let extent = [target.width(), target.height()];
    assert_eq!(extent[0] * 4 % 256, 0, "readback rows must be aligned");
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("host readback"),
        size: u64::from(extent[0]) * u64::from(extent[1]) * 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encode(&mut encoder)?;
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(extent[0] * 4),
                rows_per_image: Some(extent[1]),
            },
        },
        target.size(),
    );
    let _ = yarugc::upload::submit_commands(queue, [encoder.finish()])?;
    let (tx, rx) = futures_channel::oneshot::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    Ok(PendingReadback {
        buffer,
        completion: rx,
    })
}

fn finish_read(buffer: &wgpu::Buffer) -> TestResult<Vec<u8>> {
    let bytes = buffer.slice(..).get_mapped_range()?.to_vec();
    buffer.unmap();
    Ok(bytes)
}

fn read_texture<'a>(
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    target: &'a wgpu::Texture,
    encode: impl FnOnce(&mut wgpu::CommandEncoder) -> TestResult + 'a,
) -> LocalFuture<'a, Vec<u8>> {
    Box::pin(async move {
        let PendingReadback { buffer, completion } =
            begin_read_texture(device, queue, target, encode)?;
        // Native WGPU requires a polling driver; browser callbacks progress
        // through its event loop while this future is suspended.
        #[cfg(not(target_arch = "wasm32"))]
        device.poll(wgpu::PollType::wait_indefinitely())?;
        completion.await??;
        finish_read(&buffer)
    })
}

fn read_composition<'a>(
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    compositor: &'a Compositor,
    composition: &'a Composition,
    target: &'a Surface,
) -> LocalFuture<'a, Vec<u8>> {
    read_texture(device, queue, target.texture(), |encoder| {
        draw_over_host_scene(encoder, target.view(), compositor, composition)
    })
}

/// The real alpha-conversion pipeline used for native window presentation
/// must behave identically on native WGPU and browser WebGPU.
pub(super) fn exercise_texture_blit<'a>(
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
) -> LocalFuture<'a> {
    Box::pin(async move {
        use AlphaMode::{Premultiplied, Straight};
        use yarugc_imaging::texture_render::TextureBlitter;
        let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
        let extent = [64, 1];
        let straight = [200, 100, 50, 128, 180, 90, 45, 0];
        let premultiplied = [100, 50, 25, 128, 0, 0, 0, 0];
        let unpremultiplied = [199, 100, 50, 128, 0, 0, 0, 0];
        for (src, dst, input, expected) in [
            (Straight, Straight, straight, straight),
            (Straight, Premultiplied, straight, premultiplied),
            (Premultiplied, Premultiplied, premultiplied, premultiplied),
            (Premultiplied, Straight, premultiplied, unpremultiplied),
        ] {
            let target = compositor
                .create_surface(extent, dst)
                .ok_or("blit target")?;
            let first = compositor
                .create_surface(extent, src)
                .ok_or("blit source")?;
            let replacement = compositor
                .create_surface(extent, src)
                .ok_or("replacement blit source")?;
            let mut blitter = TextureBlitter::new(
                device,
                wgpu::TextureFormat::Rgba8Unorm,
                first.view(),
                src,
                dst,
            );
            for (index, source) in [&first, &replacement].into_iter().enumerate() {
                let mut pixels = input;
                let mut expected = expected;
                if index == 1 {
                    pixels.rotate_left(4);
                    expected.rotate_left(4);
                    blitter.set_source(source.view());
                }
                queue.upload_texture(
                    source.texture().as_image_copy(),
                    &pixels.repeat(32),
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(extent[0] * 4),
                        rows_per_image: Some(1),
                    },
                    source.texture().size(),
                )?;
                let actual = read_texture(device, queue, target.texture(), |encoder| {
                    blitter.copy(encoder, target.view());
                    Ok(())
                })
                .await?;
                assert_eq!(actual.len(), 256, "complete physical row read back");
                assert!(
                    actual
                        .iter()
                        .zip(expected.into_iter().cycle())
                        .all(|(a, b)| a.abs_diff(b) <= 1),
                    "{src:?} -> {dst:?}, allocation {index}: {actual:?} != repeated {expected:?}"
                );
            }
        }
        Ok(())
    })
}

pub(super) fn draw_over_host_scene(
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    compositor: &Compositor,
    composition: &Composition,
) -> TestResult {
    // A real host would already have drawn its scene. Clear in an independent
    // pass and load it in the compositor pass to test the actual integration.
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLUE),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    compositor.encode_overlay(encoder, target, composition, None)?;
    Ok(())
}

fn coverage_pixels(
    alpha: AlphaMode,
    extent: [u32; 2],
    bounds: &[yarugc_ui_core::kurbo::Rect],
) -> TestResult<Vec<u8>> {
    let mut pixels = Vec::new();
    for y in 0..extent[1] {
        for x in 0..extent[0] {
            let covered = bounds
                .iter()
                .any(|r| r.contains((f64::from(x) + 0.5, f64::from(y) + 0.5)));
            let pixel = if covered {
                let opacity = u8::try_from(80 + (x + y) % 128)?;
                if alpha == AlphaMode::Straight {
                    [255, 0, 120, opacity]
                } else {
                    [opacity, 0, opacity / 2, opacity]
                }
            } else if alpha == AlphaMode::Straight {
                // Transparent straight RGB is intentionally nonzero.
                [0, 255, 0, 0]
            } else {
                [0; 4]
            };
            pixels.extend(pixel);
        }
    }
    Ok(pixels)
}

pub(super) fn exercise_sparse_composition<'a>(
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
) -> LocalFuture<'a> {
    use yarugc::Placement;
    use yarugc_ui_core::kurbo::{Affine, Rect};
    Box::pin(async move {
        let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
        let extent = [128, 64];
        let texture_extent = [64, 32];
        let target = compositor
            .create_surface(extent, AlphaMode::Premultiplied)
            .ok_or("coverage test target")?;
        let bounds = [
            Rect::new(4.0, 3.0, 15.0, 12.0),
            Rect::new(11.0, 8.0, 23.0, 17.0),
            Rect::new(51.0, 25.0, 64.0, 32.0),
        ];
        for alpha in [AlphaMode::Straight, AlphaMode::Premultiplied] {
            let full = compositor
                .create_surface(texture_extent, alpha)
                .ok_or("full coverage")?;
            let sparse = compositor
                .create_surface_with_content_bounds(texture_extent, alpha, bounds)
                .ok_or("sparse coverage")?;
            let pixels = coverage_pixels(alpha, texture_extent, &bounds)?;
            for surface in [&full, &sparse] {
                queue.upload_texture(
                    surface.texture().as_image_copy(),
                    &pixels,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(texture_extent[0] * 4),
                        rows_per_image: Some(texture_extent[1]),
                    },
                    surface.texture().size(),
                )?;
            }
            for transform in [
                Affine::new([64.0, 0.0, 0.0, 32.0, 10.25, 5.75]),
                Affine::new([90.0, 9.0, 16.0, 37.0, 8.25, 4.5]),
                Affine::translate((85.25, 4.75))
                    * Affine::rotate(0.35)
                    * Affine::scale_non_uniform(-80.0, 50.0),
                Affine::new([35.0, 0.0, 0.0, 19.0, -5.0, -4.0]),
            ] {
                let placement =
                    Placement::from_transform(transform).clipped(Rect::new(4.0, 2.0, 119.0, 60.0));
                let prepare = |surface| {
                    compositor.prepare(
                        extent,
                        &[Layer {
                            surface,
                            placement: placement.clone(),
                        }],
                    )
                };
                let expected =
                    read_composition(device, queue, &compositor, &prepare(&full)?, &target).await?;
                let actual =
                    read_composition(device, queue, &compositor, &prepare(&sparse)?, &target)
                        .await?;
                if !expected.as_chunks::<4>().0.iter().any(|p| p[0] > 0) {
                    return Err(format!(
                        "coverage fixture has no nontransparent content for {alpha:?} {transform:?}"
                    )
                    .into());
                }
                if let Some((index, (a, b))) = actual
                    .iter()
                    .zip(&expected)
                    .enumerate()
                    .find(|(_, (a, b))| a.abs_diff(**b) > 2)
                {
                    return Err(format!("coverage changed pixel {} channel {} ({a} vs {b}) for {alpha:?} {transform:?}", index / 4, index % 4).into());
                }
            }
        }
        Ok(())
    })
}

fn assert_pixel(bytes: &[u8], x: u32, y: u32, expected: [u8; 4]) {
    let offset = ((y * EXTENT[0] + x) * 4) as usize;
    let actual = &bytes[offset..offset + 4];
    assert!(
        actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2),
        "pixel ({x}, {y}): {actual:?} != {expected:?}"
    );
}

fn write_dynamic(queue: &wgpu::Queue, surface: &Surface, color: [u8; 4]) -> std::io::Result<()> {
    queue.upload_texture(
        surface.texture().as_image_copy(),
        &color.repeat(4),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8),
            rows_per_image: Some(2),
        },
        surface.texture().size(),
    )
}

// A real leaf widget marks its paint as an external host surface. Using the
// core Widget contract avoids pulling the native test harness into WebGPU.
struct ExternalLayerWidget;

impl yarugc_ui_core::core::Widget for ExternalLayerWidget {
    type Action = yarugc_ui_core::core::NoAction;

    fn register_children(&mut self, _: &mut yarugc_ui_core::core::RegisterCtx<'_>) {}

    fn measure(
        &mut self,
        _: &mut yarugc_ui_core::core::MeasureCtx<'_>,
        _: &yarugc_ui_core::core::PropertiesRef<'_>,
        _: yarugc_ui_core::kurbo::Axis,
        _: yarugc_ui_core::layout::LenReq,
        _: Option<yarugc_ui_core::layout::Length>,
    ) -> yarugc_ui_core::layout::Length {
        yarugc_ui_core::layout::Length::px(2.0)
    }

    fn layout(
        &mut self,
        _: &mut yarugc_ui_core::core::LayoutCtx<'_>,
        _: &yarugc_ui_core::core::PropertiesRef<'_>,
        _: yarugc_ui_core::kurbo::Size,
    ) {
    }

    fn paint(
        &mut self,
        ctx: &mut yarugc_ui_core::core::PaintCtx<'_>,
        _: &yarugc_ui_core::core::PropertiesRef<'_>,
        _: &mut yarugc_ui_core::imaging::Painter<'_>,
    ) {
        ctx.set_paint_layer_mode(yarugc_ui_core::core::PaintLayerMode::External);
    }

    fn accessibility_role(&self) -> yarugc_ui_core::accesskit::Role {
        yarugc_ui_core::accesskit::Role::GenericContainer
    }

    fn children_ids(&self) -> yarugc_ui_core::core::ChildrenIds {
        yarugc_ui_core::core::ChildrenIds::new()
    }
}

pub(super) fn new_test_window() -> CachedWindow {
    CachedWindow::new(
        NewWidget::new(SizedBox::empty())
            .with_props(Dimensions::STRETCH)
            .with_props(Background::Color(Color::from_rgba8(255, 0, 0, 128))),
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            diagnostics: RenderDiagnostics::default(),
            font_context: yarugc_ui_core::app::empty_font_context(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(4, 4),
            scale_factor: 1.0,
        },
        |_| {},
    )
}

fn verify_retained_target_contract(
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    renderer: &mut Renderer,
) -> TestResult {
    use yarugc_imaging::texture_render::{Error, RetainedTarget};
    use yarugc_ui_core::{
        app::{PreparedFrame, VisualLayerPlan},
        kurbo::Affine,
    };
    let limit = device.limits().max_texture_dimension_2d;
    for extent in [[0, 1], [1, 0], [limit + 1, 1], [1, limit + 1]] {
        assert!(
            compositor
                .create_surface(extent, AlphaMode::Premultiplied)
                .is_none(),
            "invalid retained target extent {extent:?} must be rejected before allocation"
        );
    }
    let target = RetainedTarget::new(device, EXTENT, AlphaMode::Premultiplied)
        .ok_or("test target extent must be supported")?;
    let plan = VisualLayerPlan { layers: vec![] };
    let frame = PreparedFrame::new(EXTENT, Color::TRANSPARENT, Affine::IDENTITY, &plan)?;
    assert!(
        matches!(
            renderer.render_to_texture(&target, adapter, queue, frame),
            Err(Error::TargetAlpha { .. })
        ),
        "a Vello target must declare straight alpha"
    );
    let target = RetainedTarget::new(device, EXTENT, AlphaMode::Straight)
        .ok_or("test target extent must be supported")?;
    let frame = PreparedFrame::new([1, 1], Color::TRANSPARENT, Affine::IDENTITY, &plan)?;
    assert!(
        matches!(
            renderer.render_to_texture(&target, adapter, queue, frame),
            Err(Error::TargetExtent { .. })
        ),
        "a frame must match its backing extent"
    );
    let frame = PreparedFrame::new(EXTENT, Color::TRANSPARENT, Affine::IDENTITY, &plan)?;
    renderer.render_to_texture(&target, adapter, queue, frame)?;
    Ok(())
}

fn verify_composition_cache<'a>(gpu: &'a HostGpu<'_>, target: &'a Surface) -> LocalFuture<'a> {
    Box::pin(async move {
        let compositor = gpu.compositor;
        let red = compositor
            .create_surface([2, 2], AlphaMode::Premultiplied)
            .ok_or("red surface")?;
        let green = compositor
            .create_surface([2, 2], AlphaMode::Premultiplied)
            .ok_or("green surface")?;
        write_dynamic(gpu.queue, &red, [255, 0, 0, 255])?;
        write_dynamic(gpu.queue, &green, [0, 255, 0, 255])?;
        let mut cache = CompositionCache::default();
        for (layers, expected) in [
            (
                [Layer::at(&red, [4.0, 4.0]), Layer::at(&green, [4.0, 4.0])],
                [0, 255, 0, 255],
            ),
            (
                [Layer::at(&green, [4.0, 4.0]), Layer::at(&red, [4.0, 4.0])],
                [255, 0, 0, 255],
            ),
            (
                [Layer::at(&green, [4.0, 4.0]), Layer::at(&red, [6.0, 4.0])],
                [0, 255, 0, 255],
            ),
        ] {
            let composition = cache
                .prepare(compositor, EXTENT, &layers)?
                .ok_or("visible composition")?;
            let pixels =
                read_composition(gpu.device, gpu.queue, compositor, composition, target).await?;
            assert_pixel(&pixels, 4, 4, expected);
        }
        let layers = [Layer::at(&red, [4.0, 4.0])];
        let _ = cache
            .prepare(compositor, EXTENT, &layers)?
            .ok_or("visible composition")?;
        write_dynamic(gpu.queue, &red, [255, 255, 0, 255])?;
        let composition = cache
            .prepare(compositor, EXTENT, &layers)?
            .ok_or("updated composition")?;
        let pixels =
            read_composition(gpu.device, gpu.queue, compositor, composition, target).await?;
        assert_pixel(&pixels, 4, 4, [255, 255, 0, 255]);
        // A replacement of the same size and placement must not sample the old texture.
        let layers = [Layer::at(&green, [4.0, 4.0])];
        let composition = cache
            .prepare(compositor, EXTENT, &layers)?
            .ok_or("replacement composition")?;
        let pixels =
            read_composition(gpu.device, gpu.queue, compositor, composition, target).await?;
        assert_pixel(&pixels, 4, 4, [0, 255, 0, 255]);
        let clipped = [Layer {
            surface: &green,
            placement: layers[0]
                .placement
                .clone()
                .clipped(yarugc_ui_core::kurbo::Rect::new(5.0, 4.0, 6.0, 6.0)),
        }];
        let composition = cache
            .prepare(compositor, EXTENT, &clipped)?
            .ok_or("clipped composition")?;
        let pixels =
            read_composition(gpu.device, gpu.queue, compositor, composition, target).await?;
        assert_pixel(&pixels, 4, 4, [0, 0, 255, 255]);
        assert_pixel(&pixels, 5, 4, [0, 255, 0, 255]);
        let smaller_extent = [EXTENT[0], EXTENT[1] / 2];
        let smaller = compositor
            .create_surface(smaller_extent, AlphaMode::Premultiplied)
            .ok_or("smaller target")?;
        let composition = cache
            .prepare(compositor, smaller_extent, &clipped)?
            .ok_or("resized composition")?;
        let pixels =
            read_composition(gpu.device, gpu.queue, compositor, composition, &smaller).await?;
        assert_pixel(&pixels, 5, 4, [0, 255, 0, 255]);
        assert!(
            cache.prepare(compositor, EXTENT, &[])?.is_none(),
            "hiding all layers cannot retain stale visible geometry"
        );
        assert!(
            cache
                .prepare(compositor, [0, EXTENT[1]], &layers)?
                .is_none(),
            "empty targets cannot produce an overlay"
        );
        let composition = cache
            .prepare(compositor, EXTENT, &layers)?
            .ok_or("restored composition")?;
        let pixels =
            read_composition(gpu.device, gpu.queue, compositor, composition, target).await?;
        assert_pixel(&pixels, 4, 4, [0, 255, 0, 255]);
        Ok(())
    })
}

pub(super) fn exercise<'a>(
    adapter: &'a wgpu::Adapter,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
) -> LocalFuture<'a> {
    Box::pin(async move {
        let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
        let mut renderer = Renderer::new(Backend::Vello)?;
        verify_retained_target_contract(adapter, device, queue, &compositor, &mut renderer)?;
        let mut window = new_test_window();
        let gpu = HostGpu {
            adapter,
            device,
            queue,
            compositor: &compositor,
        };
        let refresh = |w: &mut CachedWindow, r: &mut Renderer| gpu.refresh(w, r);
        assert!(
            matches!(
                refresh(&mut window, &mut renderer)?,
                Refresh::Painted {
                    reallocated: true,
                    ..
                }
            ),
            "initial paint allocates the retained surface"
        );
        assert!(
            matches!(refresh(&mut window, &mut renderer)?, Refresh::Unchanged),
            "idle window stays unchanged after first paint"
        );

        let dynamic = compositor
            .create_surface([2, 2], AlphaMode::Premultiplied)
            .ok_or("test surface extent must be supported")?;
        let target = compositor
            .create_surface(EXTENT, AlphaMode::Premultiplied)
            .ok_or("test surface extent must be supported")?;
        write_dynamic(queue, &dynamic, [0, 128, 0, 128])?;
        let prepare = |w: &CachedWindow, x: f64| prepare_dynamic(&compositor, w, &dynamic, x);
        let composition = prepare(&window, 4.0)?;
        let pixels = read_composition(device, queue, &compositor, &composition, &target).await?;
        assert_pixel(&pixels, 0, 0, [0, 0, 255, 255]);
        assert_pixel(&pixels, 4, 4, [128, 0, 127, 255]);
        assert_pixel(&pixels, 5, 5, [64, 128, 63, 255]);

        // Changing only dynamic data preserves the static texture AND the
        // prepared composition, so the root never performs another paint.
        write_dynamic(queue, &dynamic, [128, 128, 0, 128])?;
        assert!(
            matches!(refresh(&mut window, &mut renderer)?, Refresh::Unchanged),
            "updating dynamic data does not repaint the window"
        );
        let pixels = read_composition(device, queue, &compositor, &composition, &target).await?;
        assert_pixel(&pixels, 5, 5, [192, 128, 63, 255]);

        // Moving the window requires only a placement update, with viewport clipping.
        let moved = prepare(&window, -1.0)?;
        assert!(
            matches!(refresh(&mut window, &mut renderer)?, Refresh::Unchanged),
            "moving a layer does not repaint the window"
        );
        let pixels = read_composition(device, queue, &compositor, &moved, &target).await?;
        assert_pixel(&pixels, 0, 4, [128, 0, 127, 255]);
        assert_pixel(&pixels, 0, 5, [192, 128, 63, 255]);
        assert_pixel(&pixels, 3, 5, [0, 0, 255, 255]);

        verify_composition_cache(&gpu, &target).await?;
        verify_accessibility_retry(&gpu, &mut window, &mut renderer)?;
        verify_backend_change(&gpu, &mut window, &mut renderer, &dynamic, &target).await?;
        verify_resize_and_diagnostics(&gpu, &mut window, &mut renderer)
    })
}

struct HostGpu<'a> {
    adapter: &'a wgpu::Adapter,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    compositor: &'a Compositor,
}
impl HostGpu<'_> {
    fn refresh(
        &self,
        window: &mut CachedWindow,
        renderer: &mut Renderer,
    ) -> Result<Refresh, yarugc::RefreshError> {
        window.refresh(
            self.compositor,
            renderer,
            self.adapter,
            self.device,
            self.queue,
        )
    }
}

fn prepare_dynamic(
    compositor: &Compositor,
    window: &CachedWindow,
    dynamic: &Surface,
    x: f64,
) -> TestResult<Composition> {
    Ok(compositor.prepare(
        EXTENT,
        &[
            Layer::at(
                window
                    .surface()
                    .ok_or("window must have a painted surface")?,
                [x, 4.0],
            ),
            Layer::at(dynamic, [x + 1.0, 5.0]),
        ],
    )?)
}
fn verify_accessibility_retry(
    gpu: &HostGpu<'_>,
    window: &mut CachedWindow,
    renderer: &mut Renderer,
) -> TestResult {
    // Failed visual refreshes must not consume the incremental accessibility
    // update: retry after removing an unsupported external layer.
    let base_id = window
        .root()
        .get_layer_root(0)
        .ok_or("base layer must exist")?
        .id();
    let external = NewWidget::new(ExternalLayerWidget);
    let external_id = external.id();
    window.root().add_layer(
        external,
        yarugc_widgets::core::LayerPlacement::Absolute(yarugc_widgets::kurbo::Point::ZERO),
    );
    window
        .root()
        .handle_window_event(WindowEvent::EnableAccessTree);
    assert!(
        matches!(
            gpu.refresh(window, renderer),
            Err(yarugc::RefreshError::ExternalLayer(error)) if error.widget_id == external_id
        ),
        "unsupported external layer must return a typed error"
    );
    window.root().remove_layer(external_id);
    let Refresh::Painted {
        accessibility: Some(update),
        ..
    } = gpu.refresh(window, renderer)?
    else {
        return Err("the successful retry must deliver accessibility".into());
    };
    assert!(
        update.nodes.iter().any(|(id, _)| *id == base_id),
        "retry must include the original base widget"
    );
    assert!(
        matches!(gpu.refresh(window, renderer)?, Refresh::Unchanged),
        "accessibility retry settles back to idle"
    );
    Ok(())
}
fn verify_backend_change<'a>(
    gpu: &'a HostGpu<'_>,
    window: &'a mut CachedWindow,
    renderer: &'a mut Renderer,
    dynamic: &'a Surface,
    target: &'a Surface,
) -> LocalFuture<'a> {
    Box::pin(async move {
        // Changing rasterizer must repaint even though the widget tree is idle.
        // Hybrid emits premultiplied alpha, unlike compute Vello. The compositor
        // must use the new encoding rather than multiply RGB a second time.
        let mut hybrid = Renderer::new(Backend::VelloHybrid)?;
        for (renderer, encoding) in [
            (&mut hybrid, AlphaMode::Premultiplied),
            (renderer, AlphaMode::Straight),
        ] {
            assert!(
                matches!(
                    gpu.refresh(window, renderer)?,
                    Refresh::Painted {
                        reallocated: true,
                        ..
                    }
                ),
                "changing alpha encoding reallocates and repaints the retained surface"
            );
            assert_eq!(
                window
                    .surface()
                    .ok_or("window must have a painted surface")?
                    .alpha_mode(),
                encoding,
                "surface encoding must match renderer output"
            );
            let composition = prepare_dynamic(gpu.compositor, window, dynamic, 4.0)?;
            let pixels =
                read_composition(gpu.device, gpu.queue, gpu.compositor, &composition, target)
                    .await?;
            assert_pixel(&pixels, 4, 4, [128, 0, 127, 255]);
            assert_pixel(&pixels, 5, 5, [192, 128, 63, 255]);
            assert!(
                matches!(gpu.refresh(window, renderer)?, Refresh::Unchanged),
                "new backend becomes idle after successful paint"
            );
        }

        Ok(())
    })
}
fn verify_resize_and_diagnostics(
    gpu: &HostGpu<'_>,
    window: &mut CachedWindow,
    renderer: &mut Renderer,
) -> TestResult {
    // Resize invalidates the static texture; the next idle frame does not.
    window
        .root()
        .handle_window_event(WindowEvent::Resize(PhysicalSize::new(8, 8)));
    assert!(
        matches!(
            gpu.refresh(window, renderer)?,
            Refresh::Painted {
                reallocated: true,
                ..
            }
        ),
        "resizing reallocates the retained surface"
    );
    assert_eq!(
        window
            .surface()
            .ok_or("window must have a painted surface")?
            .size(),
        [8, 8],
        "resized surface has the requested physical extent"
    );
    assert!(
        matches!(gpu.refresh(window, renderer)?, Refresh::Unchanged),
        "resized window becomes idle after paint"
    );

    let trace_passes = PassTracing::default()
        .with(TracePass::Paint)
        .with(TracePass::Layout);
    assert!(
        trace_passes.enabled(TracePass::Paint),
        "selected paint tracing is enabled"
    );
    assert!(
        !trace_passes.enabled(TracePass::Access),
        "unselected traversal is disabled"
    );
    window.root().set_diagnostics(RenderDiagnostics {
        debug_paint: false,
        trace_passes,
    });
    assert!(
        matches!(gpu.refresh(window, renderer)?, Refresh::Unchanged),
        "tracing alone does not invalidate pixels"
    );
    let mut other = new_test_window();
    assert_eq!(
        other.root().diagnostics(),
        RenderDiagnostics::default(),
        "diagnostic settings are independent per root"
    );
    window.root().set_debug_paint(true);
    assert!(
        matches!(
            gpu.refresh(window, renderer)?,
            Refresh::Painted {
                reallocated: false,
                ..
            }
        ),
        "debug paint invalidates the existing texture without reallocating"
    );
    assert!(
        !other.root().diagnostics().debug_paint,
        "another root retains its own diagnostic policy"
    );
    window.root().set_debug_paint(false);
    assert!(
        matches!(
            gpu.refresh(window, renderer)?,
            Refresh::Painted {
                reallocated: false,
                ..
            }
        ),
        "disabling debug paint removes diagnostic geometry"
    );
    Ok(())
}

#[cfg(feature = "readouts")]
fn render_runs<'a>(
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    compositor: &'a Compositor,
    runs: &'a mut yarugc::TextRunBatch,
    surface: &'a Surface,
    target: &'a Surface,
) -> LocalFuture<'a, Vec<u8>> {
    Box::pin(async move {
        {
            runs.prepare()?;
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: surface.view(),
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                runs.draw(&mut pass);
            }
            let _ = yarugc::upload::submit_commands(queue, [encoder.finish()])?;
        }
        let composition = compositor.prepare(target.size(), &[Layer::at(surface, [0.0, 0.0])])?;
        read_composition(device, queue, compositor, &composition, target).await
    })
}

#[cfg(feature = "readouts")]
pub(super) fn exercise_text_runs<'a>(
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
) -> LocalFuture<'a> {
    Box::pin(async move {
        use yarugc::{ReadoutRenderer, ReadoutStyle};

        const EXTENT: [u32; 2] = [256, 96];
        const FONT: &[u8] =
            include_bytes!("../../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf");
        let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
        let mut renderer = Renderer::new(Backend::VelloHybrid)?;
        let font = peniko::FontData::new(peniko::Blob::new(Arc::new(FONT)), 0);
        let readouts = ReadoutRenderer::new(
            &mut renderer,
            device,
            queue,
            &font,
            ReadoutStyle {
                font_size: 14.0,
                advance: Some(12.0),
                hint: true,
                normalized_coords: &[],
            },
            ' '..='~',
        )?;
        let mut runs = readouts.text_runs(wgpu::TextureFormat::Rgba8Unorm)?;
        let [cell, _] = runs.cell_size();
        let surface = compositor
            .create_surface(EXTENT, AlphaMode::Premultiplied)
            .ok_or("test surface extent must be supported")?;
        let target = compositor
            .create_surface(EXTENT, AlphaMode::Premultiplied)
            .ok_or("test surface extent must be supported")?;
        let first = [8.0, 0.0, 256.0, 32.0];
        let second = [8.0, 32.0, 256.0, 64.0];
        let third = [8.0, 64.0, 256.0, 96.0];
        let white = [255; 4];
        // Cached and transient runs share the same atlas and GPU cell positioning.
        runs.begin(EXTENT);
        runs.text(first, "Scope 123", white)?;
        runs.text(second, "XY?", white)?;
        runs.text(third, "A B", white)?;
        let expected =
            render_runs(device, queue, &compositor, &mut runs, &surface, &target).await?;
        assert!(
            expected.as_chunks::<4>().0.iter().any(|p| p[0] > 0),
            "actual glyphs must be painted"
        );
        runs.begin(EXTENT);
        runs.cached_text(first, "Scope 123", white)?;
        runs.text(second, "XYµ", white)?;
        runs.cached_text(third, "A B", white)?;
        assert_eq!(
            expected,
            render_runs(device, queue, &compositor, &mut runs, &surface, &target).await?,
            "resident and transient IDs, including fallback and spaces, must render identically"
        );

        // Add a new cached string after transient text was submitted. Resident
        // growth moves the transient suffix; old cached offsets stay stable.
        runs.begin(EXTENT);
        runs.text(second, "XY?", white)?;
        runs.cached_text(first, "Scope 123", white)?;
        runs.cached_text(third, "A B with more cached glyphs", white)?;
        let changed = render_runs(device, queue, &compositor, &mut runs, &surface, &target).await?;
        runs.begin(EXTENT);
        runs.text(first, "Scope 123", white)?;
        runs.text(second, "XY?", white)?;
        runs.text(third, "A B with more cached glyphs", white)?;
        assert_eq!(
            changed,
            render_runs(device, queue, &compositor, &mut runs, &surface, &target).await?,
            "resident growth must preserve both old cache entries and transient content"
        );

        // Compare shader clipping against the exact manually shortened run.
        runs.begin(EXTENT);
        runs.cached_text([8.0, 0.0, cell.mul_add(2.5, 8.0), 32.0], "ABCDE", white)?;
        runs.text([-cell, 32.0, 256.0, 64.0], "XBC", white)?;
        runs.cached_text([8.0, 64.0, 256.0, 65.0], "invisible", white)?;
        let clipped = render_runs(device, queue, &compositor, &mut runs, &surface, &target).await?;
        runs.begin(EXTENT);
        runs.text(first, "AB", white)?;
        runs.text([0.0, 32.0, 256.0, 64.0], "BC", white)?;
        assert_eq!(
            clipped,
            render_runs(device, queue, &compositor, &mut runs, &surface, &target).await?,
            "GPU clipping must suppress partial cells and preserve the original character index"
        );
        runs.begin(EXTENT);
        let empty = render_runs(device, queue, &compositor, &mut runs, &surface, &target).await?;
        assert!(
            empty
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0, 0, 255, 255]),
            "empty batch must not draw stale cells"
        );
        Ok(())
    })
}

#[cfg(feature = "readouts")]
pub(super) fn exercise_readouts<'a>(
    adapter: &'a wgpu::Adapter,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    #[cfg(not(target_arch = "wasm32"))] timestamps_available: bool,
) -> LocalFuture<'a> {
    Box::pin(async move {
        let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
        let gpu = HostGpu {
            adapter,
            device,
            queue,
            compositor: &compositor,
        };
        let mut renderer = Renderer::new(Backend::VelloHybrid)?;
        let mut grid = ReadoutGrid::new(&gpu, &mut renderer)?;
        let glyphs = verify_atlas_reuse(&gpu, &mut renderer)?;
        let mut batch = initialize_batch(&gpu, &glyphs, &grid.slots)?;
        let target = compositor
            .create_surface(READOUT_EXTENT, AlphaMode::Premultiplied)
            .ok_or("test surface extent must be supported")?;
        let composition = compositor.prepare(
            READOUT_EXTENT,
            &[
                Layer::at(
                    grid.window
                        .surface()
                        .ok_or("grid must have a painted surface")?,
                    [0.0, 0.0],
                ),
                Layer::at(batch.surface(), [0.0, 0.0]),
            ],
        )?;
        let scene = ReadoutScene {
            gpu: &gpu,
            composition,
            target: &target,
        };
        verify_readout_updates(&scene, &mut grid, &mut renderer, &mut batch).await?;
        verify_sparse_reconstruction(&scene, &mut batch).await?;
        verify_overlap(&gpu, &glyphs, &grid.slots, &target).await?;
        #[cfg(not(target_arch = "wasm32"))]
        benchmark_updates(
            &scene,
            &mut grid.window,
            &mut renderer,
            &mut batch,
            timestamps_available,
        )?;
        verify_grid_resize(&gpu, &mut grid, &mut renderer)
    })
}
#[cfg(feature = "readouts")]
const READOUT_EXTENT: [u32; 2] = [2048, 512];
#[cfg(feature = "readouts")]
const READOUT_COUNT: usize = 256;
#[cfg(feature = "readouts")]
const READOUT_COLUMNS: u16 = 16;
#[cfg(feature = "readouts")]
const READOUT_ROWS: u16 = 16;
#[cfg(feature = "readouts")]
const READOUT_FONT: &[u8] =
    include_bytes!("../../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf");
#[cfg(feature = "readouts")]
struct ReadoutGrid {
    window: CachedWindow,
    ids: Vec<yarugc_ui_core::core::WidgetId>,
    slots: Vec<yarugc::ReadoutSlot>,
}
#[cfg(feature = "readouts")]
impl ReadoutGrid {
    fn new(gpu: &HostGpu<'_>, renderer: &mut Renderer) -> TestResult<Self> {
        use yarugc::ReadoutSlot;
        use yarugc_widgets::widgets::{Grid, GridParams};
        let mut grid =
            Grid::with_dimensions(usize::from(READOUT_COLUMNS), usize::from(READOUT_ROWS));
        let mut ids = Vec::with_capacity(READOUT_COUNT);
        for row in 0..READOUT_ROWS {
            for col in 0..READOUT_COLUMNS {
                let widget = NewWidget::new(SizedBox::empty())
                    .with_props(Dimensions::STRETCH)
                    .with_props(Background::Color(if (row + col) % 2 == 0 {
                        Color::from_rgb8(16, 24, 32)
                    } else {
                        Color::from_rgb8(24, 32, 40)
                    }));
                ids.push(widget.id());
                grid = grid.with(widget, GridParams::pos(col, row));
            }
        }
        let mut window = CachedWindow::new(
            NewWidget::new(grid).with_props(Dimensions::STRETCH),
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                diagnostics: RenderDiagnostics::default(),
                font_context: yarugc_ui_core::app::empty_font_context(),
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(READOUT_EXTENT[0], READOUT_EXTENT[1]),
                scale_factor: 1.0,
            },
            |_| {},
        );
        assert!(
            matches!(gpu.refresh(&mut window, renderer)?, Refresh::Painted { .. }),
            "readout grid is initially painted"
        );
        let slots: Vec<_> = ids
            .iter()
            .map(|&id| {
                Ok(ReadoutSlot {
                    geometry: window
                        .slot(id)
                        .ok_or("each grid cell must have visible layout")?,
                    cells: 10,
                    color: [1.0, 1.0, 1.0, 1.0],
                })
            })
            .collect::<TestResult<_>>()?;

        Ok(Self { window, ids, slots })
    }
}
#[cfg(feature = "readouts")]
fn verify_atlas_reuse(
    gpu: &HostGpu<'_>,
    renderer: &mut Renderer,
) -> TestResult<yarugc::ReadoutRenderer> {
    use yarugc::{ReadoutRenderer, ReadoutStyle};
    use yarugc_widgets::parley::{FontFamily, FontFamilyName, StyleProperty};
    use yarugc_widgets::widgets::Label;
    let font = peniko::FontData::new(peniko::Blob::new(Arc::new(READOUT_FONT)), 0);
    // Register the exact same Blob, then let Parley shape an ordinary label.
    // A single leading glyph at integral x with vertical hinting has phase 0.
    let mut label = CachedWindow::new(
        NewWidget::new(
            Label::new("0")
                .with_style(FontFamily::Single(FontFamilyName::named("Roboto")))
                .with_style(StyleProperty::FontSize(14.0))
                .with_hint(true),
        ),
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            diagnostics: RenderDiagnostics::default(),
            font_context: yarugc_ui_core::app::empty_font_context(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(64, 32),
            scale_factor: 1.0,
        },
        |_| {},
    );
    assert!(
        !label.root().register_fonts(font.data.clone()).is_empty(),
        "host registers the bundled Roboto face"
    );
    assert!(
        matches!(gpu.refresh(&mut label, renderer)?, Refresh::Painted { .. }),
        "ordinary label rasterizes before prewarming"
    );
    let ordinary = renderer
        .glyph_atlas_stats()
        .ok_or("hybrid renderer must expose atlas statistics")?;
    assert_eq!(ordinary.entries, 1, "one ordinary glyph occupies the atlas");
    let glyphs = ReadoutRenderer::new(
        renderer,
        gpu.device,
        gpu.queue,
        &font,
        ReadoutStyle {
            font_size: 14.0,
            advance: None,
            hint: true,
            normalized_coords: &[],
        },
        "0123456789.+-− kMµ°m/s".chars(),
    )?;
    let preflight = renderer
        .glyph_atlas_stats()
        .ok_or("hybrid renderer must expose atlas statistics")?;
    assert!(preflight.entries > 0, "prewarm populates glyph entries");
    assert!(
        preflight.hits > ordinary.hits,
        "prewarm must reuse the ordinary label glyph"
    );
    assert_eq!(
        glyphs.cell_size()[0],
        glyphs.cell_size()[0].ceil(),
        "default cell advance is integral"
    );
    let second = ReadoutRenderer::new(
        renderer,
        gpu.device,
        gpu.queue,
        &font,
        ReadoutStyle {
            font_size: 14.0,
            advance: Some(12.5),
            hint: true,
            normalized_coords: &[],
        },
        "0123".chars(),
    )?;
    assert_eq!(
        second.cell_size()[0],
        12.5,
        "explicit fractional advance is preserved"
    );
    let reused = renderer
        .glyph_atlas_stats()
        .ok_or("hybrid renderer must expose atlas statistics")?;
    assert_eq!(
        reused.entries, preflight.entries,
        "second subset reuses resident glyphs"
    );
    assert!(
        reused.hits >= preflight.hits + 4,
        "all four prewarmed glyphs are atlas hits"
    );
    drop(second);
    Ok(glyphs)
}
#[cfg(feature = "readouts")]
impl HostGpu<'_> {
    fn draw_batch(&self, batch: &mut yarugc::ReadoutBatch) -> TestResult<bool> {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let rendered = batch.render(&mut encoder);
        if rendered {
            let _ = yarugc::upload::submit_commands(self.queue, [encoder.finish()])?;
        }
        Ok(rendered)
    }
}
#[cfg(feature = "readouts")]
fn initialize_batch(
    gpu: &HostGpu<'_>,
    glyphs: &yarugc::ReadoutRenderer,
    slots: &[yarugc::ReadoutSlot],
) -> TestResult<yarugc::ReadoutBatch> {
    use yarugc::ReadoutError;
    let mut batch = glyphs.prepare(gpu.compositor, READOUT_EXTENT, slots)?;
    assert_eq!(
        batch.cell_count(),
        READOUT_COUNT * 10,
        "all fixed-width slots retain their cells"
    );
    assert!(
        batch.set_text(0, "−1.0 µm")?,
        "first telemetry value changes glyphs"
    );
    assert!(
        !batch.set_text(0, "−1.0 µm")?,
        "identical telemetry value does not change glyphs"
    );
    for i in 0..READOUT_COUNT {
        assert!(
            batch.set_text(i, "999 m")?,
            "slot {i} receives its initial value"
        );
    }
    assert_eq!(
        batch.set_text(0, "not in atlas"),
        Err(ReadoutError::TextTooLong),
        "oversized input returns a typed error"
    );
    assert_eq!(
        batch.set_text(0, "X"),
        Err(ReadoutError::UnknownCharacter('X')),
        "unavailable glyph returns a typed error"
    );
    assert!(
        !batch.set_text(0, "999 m")?,
        "errors cannot mutate previous text"
    );
    let mut discarded = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    assert!(
        batch.render(&mut discarded),
        "discarded encoder initially has work"
    );
    drop(discarded);
    batch.invalidate_surface();
    assert!(
        gpu.draw_batch(&mut batch)?,
        "explicit invalidation recovers discarded encoder"
    );
    assert!(
        !gpu.draw_batch(&mut batch)?,
        "unchanged dynamic layer must not encode work"
    );

    Ok(batch)
}
#[cfg(feature = "readouts")]
struct ReadoutScene<'a> {
    gpu: &'a HostGpu<'a>,
    composition: Composition,
    target: &'a Surface,
}
#[cfg(feature = "readouts")]
impl ReadoutScene<'_> {
    fn read(&self) -> LocalFuture<'_, Vec<u8>> {
        read_composition(
            self.gpu.device,
            self.gpu.queue,
            self.gpu.compositor,
            &self.composition,
            self.target,
        )
    }
}
#[cfg(feature = "readouts")]
fn verify_readout_updates<'a>(
    scene: &'a ReadoutScene<'_>,
    grid: &'a mut ReadoutGrid,
    renderer: &'a mut Renderer,
    batch: &'a mut yarugc::ReadoutBatch,
) -> LocalFuture<'a> {
    Box::pin(async move {
        let before = scene.read().await?;

        for i in 0..READOUT_COUNT {
            assert!(
                batch.set_text(i, "1.00 km")?,
                "slot {i} changes to new magnitude and units"
            );
        }
        assert!(
            scene.gpu.draw_batch(batch)?,
            "updated dynamic layer encodes a draw"
        );
        assert!(
            matches!(
                scene.gpu.refresh(&mut grid.window, renderer)?,
                Refresh::Unchanged
            ),
            "dynamic updates never repaint static grid"
        );
        let after = scene.read().await?;
        let width = usize::try_from(READOUT_EXTENT[0])?;
        let cell_width = width / usize::from(READOUT_COLUMNS);
        let cell_height = usize::try_from(READOUT_EXTENT[1])? / usize::from(READOUT_ROWS);
        for (i, (&id, slot)) in grid.ids.iter().zip(&grid.slots).enumerate() {
            assert_eq!(
                grid.window
                    .slot(id)
                    .ok_or("grid cell must retain visible geometry")?,
                slot.geometry,
                "slot {i} must retain layout"
            );
            let x = (i % usize::from(READOUT_COLUMNS)) * cell_width;
            let y = (i / usize::from(READOUT_COLUMNS)) * cell_height;
            let changed = (y..y + cell_height).any(|row| {
                let start = (row * width + x) * 4;
                let end = start + cell_width * 4;
                before[start..end] != after[start..end]
            });
            assert!(
                changed,
                "readout {i} must actually change its rendered pixels"
            );
        }

        Ok(())
    })
}
#[cfg(feature = "readouts")]
fn verify_sparse_reconstruction<'a>(
    scene: &'a ReadoutScene<'_>,
    batch: &'a mut yarugc::ReadoutBatch,
) -> LocalFuture<'a> {
    Box::pin(async move {
        // A changed slot should reconstruct only its actual tiles, and produce
        // exactly the same image as reconstructing the entire layer.
        assert!(
            batch.set_text(0, "0")?,
            "sparse update changes the first slot"
        );
        assert!(scene.gpu.draw_batch(batch)?, "sparse update encodes work");
        let sparse_stats = batch
            .last_raster_stats()
            .ok_or("raster statistics must exist after rendering")?;
        assert!(
            !sparse_stats.full,
            "single-slot update uses sparse reconstruction"
        );
        assert!(
            sparse_stats.pixels < u64::from(READOUT_EXTENT[0]) * u64::from(READOUT_EXTENT[1]),
            "sparse reconstruction covers fewer pixels than the surface"
        );
        let sparse_pixels = scene.read().await?;
        batch.invalidate_surface();
        assert!(
            scene.gpu.draw_batch(batch)?,
            "explicit invalidation encodes full reconstruction"
        );
        let full_stats = batch
            .last_raster_stats()
            .ok_or("raster statistics must exist after rendering")?;
        assert!(full_stats.full, "invalidated layer reconstructs fully");
        assert!(
            sparse_stats.vertices < full_stats.vertices,
            "sparse reconstruction emits fewer vertices"
        );
        assert_eq!(
            sparse_pixels,
            scene.read().await?,
            "sparse and full reconstruction produce identical pixels"
        );
        assert!(batch.set_text(0, "1.00 km")?, "restore first readout value");
        assert!(
            scene.gpu.draw_batch(batch)?,
            "restored readout encodes work"
        );

        Ok(())
    })
}
#[cfg(feature = "readouts")]
fn verify_overlap<'a>(
    gpu: &'a HostGpu<'_>,
    glyphs: &'a yarugc::ReadoutRenderer,
    slots: &'a [yarugc::ReadoutSlot],
    target: &'a Surface,
) -> LocalFuture<'a> {
    Box::pin(async move {
        use yarugc::ReadoutSlot;
        // The test below uses a second slot at the same transformed geometry.
        // Reconstructing a changed lower readout must retain the translucent
        // unchanged readout drawn over it, in the same painter order.
        let mut overlap_slots = slots.to_vec();
        overlap_slots.insert(
            1,
            ReadoutSlot {
                geometry: slots[0].geometry.clone(),
                cells: 10,
                color: [0.2, 0.8, 0.3, 0.5],
            },
        );
        let mut overlap = glyphs.prepare(gpu.compositor, READOUT_EXTENT, &overlap_slots)?;
        assert!(
            overlap.set_text(0, "999 m")?,
            "initialize lower overlapping slot"
        );
        assert!(
            overlap.set_text(1, "999 m")?,
            "initialize upper overlapping slot"
        );
        assert!(
            overlap.set_text(READOUT_COUNT, "1.00 km")?,
            "initialize final slot"
        );
        assert!(
            gpu.draw_batch(&mut overlap)?,
            "initial overlapping batch encodes work"
        );
        let overlap_composition = gpu
            .compositor
            .prepare(READOUT_EXTENT, &[Layer::at(overlap.surface(), [0., 0.])])?;
        assert!(
            overlap.set_text(0, "1")?,
            "change lower readout independently"
        );
        assert!(
            gpu.draw_batch(&mut overlap)?,
            "overlapping damage encodes work"
        );
        assert!(
            !overlap
                .last_raster_stats()
                .ok_or("raster statistics must exist after rendering")?
                .full,
            "overlap update remains sparse"
        );
        let partial = read_composition(
            gpu.device,
            gpu.queue,
            gpu.compositor,
            &overlap_composition,
            target,
        )
        .await?;
        overlap.invalidate_surface();
        assert!(
            gpu.draw_batch(&mut overlap)?,
            "invalidated overlapping layer encodes work"
        );
        assert_eq!(
            partial,
            read_composition(
                gpu.device,
                gpu.queue,
                gpu.compositor,
                &overlap_composition,
                target
            )
            .await?,
            "sparse overlap reconstruction matches full painter order"
        );

        Ok(())
    })
}
#[cfg(all(not(target_arch = "wasm32"), feature = "readouts"))]
fn benchmark_updates(
    scene: &ReadoutScene<'_>,
    window: &mut CachedWindow,
    renderer: &mut Renderer,
    batch: &mut yarugc::ReadoutBatch,
    timestamps_available: bool,
) -> TestResult {
    // Exercise the CPU-only update path without measuring text formatting,
    // layout, GPU execution, or texture allocation. This is not a frame benchmark.
    for count in [1, 8, 64, READOUT_COUNT] {
        const ITERATIONS: u32 = 1000;
        let start = std::time::Instant::now();
        for frame in 0..ITERATIONS {
            let text = if frame % 2 == 0 { "999 m" } else { "1.00 km" };
            for slot in 0..count {
                std::hint::black_box(batch.set_text(slot, text)?);
            }
        }
        eprintln!(
            "readout update: {count} slots, {:?} mean per iteration",
            start.elapsed() / ITERATIONS
        );
    }
    assert!(
        scene.gpu.draw_batch(batch)?,
        "changed benchmark values require rendering"
    );
    assert!(
        matches!(scene.gpu.refresh(window, renderer)?, Refresh::Unchanged),
        "benchmark must not repaint the static grid"
    );

    if timestamps_available {
        measure_readout_gpu(
            scene.gpu.device,
            scene.gpu.queue,
            scene.gpu.compositor,
            &scene.composition,
            scene.target,
            batch,
            READOUT_COUNT,
        )?;
    }
    Ok(())
}
#[cfg(feature = "readouts")]
fn verify_grid_resize(
    gpu: &HostGpu<'_>,
    grid: &mut ReadoutGrid,
    renderer: &mut Renderer,
) -> TestResult {
    // Resizing resolves new geometry; telemetry itself never changes it.
    grid.window
        .root()
        .handle_window_event(WindowEvent::Resize(PhysicalSize::new(
            1024,
            READOUT_EXTENT[1],
        )));
    assert!(
        matches!(
            gpu.refresh(&mut grid.window, renderer)?,
            Refresh::Painted {
                reallocated: true,
                ..
            }
        ),
        "resized grid reallocates its surface"
    );
    assert_ne!(
        grid.window
            .slot(grid.ids[0])
            .ok_or("resized cell must have visible geometry")?,
        grid.slots[0].geometry,
        "grid resize recomputes slot geometry"
    );
    assert!(
        matches!(gpu.refresh(&mut grid.window, renderer)?, Refresh::Unchanged),
        "resized grid settles to idle"
    );
    Ok(())
}

#[cfg(all(not(target_arch = "wasm32"), feature = "readouts"))]
// Isolate GPU raster/composition using timestamps. Queue staging uploads happen
// before the first encoder timestamp, and formatting is outside these intervals.
fn measure_readout_gpu(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    composition: &Composition,
    target: &Surface,
    batch: &mut yarugc::ReadoutBatch,
    count: usize,
) -> TestResult {
    const SAMPLES: u32 = 64;
    const QUERY_COUNT: u32 = SAMPLES * 3;
    const BYTES: u64 = QUERY_COUNT as u64 * 8;
    let query_set = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("readout timings"),
        ty: wgpu::QueryType::Timestamp,
        count: QUERY_COUNT,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readout timestamp resolve"),
        size: BYTES,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let read = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readout timestamp readback"),
        size: BYTES,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    for changed in [1, count] {
        for frame in 0..SAMPLES {
            let text = if frame % 2 == 0 { "999 m" } else { "1.00 km" };
            for i in 0..changed {
                assert!(
                    batch.set_text(i, text)?,
                    "slot {i} must change at frame {frame}"
                );
            }
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            let base = frame * 3;
            encoder.write_timestamp(&query_set, base);
            assert!(
                batch.render(&mut encoder),
                "changed readout must encode a raster pass"
            );
            encoder.write_timestamp(&query_set, base + 1);
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("readout host composition"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target.view(),
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                compositor.draw(&mut pass, composition)?;
            }
            encoder.write_timestamp(&query_set, base + 2);
            let _ = yarugc::upload::submit_commands(queue, [encoder.finish()])?;
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.resolve_query_set(&query_set, 0..QUERY_COUNT, &resolve, 0);
        encoder.copy_buffer_to_buffer(&resolve, 0, &read, 0, Some(BYTES));
        let _ = yarugc::upload::submit_commands(queue, [encoder.finish()])?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        read.slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        device.poll(wgpu::PollType::wait_indefinitely())?;
        rx.recv()??;
        {
            let bytes = read.slice(..).get_mapped_range()?;
            let (raster, compose) = decode_readout_timings(
                &bytes,
                SAMPLES as usize,
                f64::from(queue.get_timestamp_period()),
            )?;
            let mid = raster.len() / 2;
            let p95 = raster.len() * 95 / 100;
            eprintln!(
                "GPU ({changed} changed, {count} visible): raster median {:.1} µs p95 {:.1} µs; compose median {:.1} µs p95 {:.1} µs",
                raster[mid], raster[p95], compose[mid], compose[p95]
            );
        }
        read.unmap();
    }
    Ok(())
}

#[cfg(all(not(target_arch = "wasm32"), feature = "readouts"))]
fn decode_readout_timings(
    bytes: &[u8],
    samples: usize,
    period: f64,
) -> TestResult<(Vec<f64>, Vec<f64>)> {
    let (words, tail) = bytes.as_chunks::<8>();
    let (triples, remainder) = words.as_chunks::<3>();
    assert!(
        tail.is_empty() && remainder.is_empty(),
        "timestamp readback must contain complete triples"
    );
    assert_eq!(triples.len(), samples, "one timestamp triple per sample");
    let mut raster = Vec::with_capacity(triples.len());
    let mut compose = Vec::with_capacity(triples.len());
    for triple in triples {
        let [start, middle, end] = triple.map(u64::from_ne_bytes);
        raster.push(timestamp_micros(start, middle, period)?);
        compose.push(timestamp_micros(middle, end, period)?);
    }
    raster.sort_by(f64::total_cmp);
    compose.sort_by(f64::total_cmp);
    Ok((raster, compose))
}

#[cfg(all(not(target_arch = "wasm32"), feature = "readouts"))]
fn timestamp_micros(start: u64, end: u64, period: f64) -> TestResult<f64> {
    let delta = end.checked_sub(start).ok_or("GPU timestamp reversed")?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "Convert full-width GPU ticks to a floating-point duration for reporting"
    )]
    let micros = delta as f64 * period / 1000.0;
    Ok(micros)
}
