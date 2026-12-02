// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared native and browser GPU contract.

use std::sync::Arc;

use masonry::widgets::SizedBox;
use masonry_core::app::{
    PassTracing, RenderDiagnostics, RenderRootOptions, TracePass, WindowSizePolicy,
};
use masonry_core::core::{DefaultProperties, NewWidget, WindowEvent};
use masonry_core::dpi::PhysicalSize;
use masonry_core::properties::{Background, Dimensions};
use masonry_imaging::texture_render::{Backend, Renderer};
use peniko::Color;
use yarugc::{AlphaMode, CachedWindow, Composition, Compositor, Layer, Refresh, Surface};

pub(super) const EXTENT: [u32; 2] = [64, 16];

async fn read_composition(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    composition: &Composition,
    target: &Surface,
) -> Vec<u8> {
    let extent = target.size();
    assert_eq!(extent[0] * 4 % 256, 0, "readback rows must be aligned");
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("host readback"),
        size: u64::from(extent[0] * extent[1] * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    draw_over_host_scene(&mut encoder, target.view(), compositor, composition);
    encoder.copy_texture_to_buffer(
        target.texture().as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(extent[0] * 4),
                rows_per_image: Some(extent[1]),
            },
        },
        target.texture().size(),
    );
    queue.submit(Some(encoder.finish()));
    let (tx, rx) = futures_channel::oneshot::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            tx.send(result).unwrap();
        });
    #[cfg(not(target_arch = "wasm32"))]
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    rx.await.unwrap().unwrap();
    let bytes = buffer.slice(..).get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    bytes
}

pub(super) fn draw_over_host_scene(
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    compositor: &Compositor,
    composition: &Composition,
) {
    // A real host would already have drawn its scene. Clear in an independent
    // pass and load it in the compositor pass to test the actual integration.
    for load in [wgpu::LoadOp::Clear(wgpu::Color::BLUE), wgpu::LoadOp::Load] {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        if load == wgpu::LoadOp::Load {
            compositor.draw(&mut pass, composition).unwrap();
        }
    }
}

fn assert_pixel(bytes: &[u8], x: u32, y: u32, expected: [u8; 4]) {
    let offset = usize::try_from((y * EXTENT[0] + x) * 4).unwrap();
    let actual = &bytes[offset..offset + 4];
    assert!(
        actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2),
        "pixel ({x}, {y}): {actual:?} != {expected:?}"
    );
}

fn write_dynamic(queue: &wgpu::Queue, surface: &Surface, color: [u8; 4]) {
    queue.write_texture(
        surface.texture().as_image_copy(),
        &color.repeat(4),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8),
            rows_per_image: Some(2),
        },
        surface.texture().size(),
    );
}

// A real leaf widget marks its paint as an external host surface. Using the
// core Widget contract avoids pulling the native test harness into WebGPU.
struct ExternalLayerWidget;

impl masonry_core::core::Widget for ExternalLayerWidget {
    type Action = masonry_core::core::NoAction;

    fn register_children(&mut self, _: &mut masonry_core::core::RegisterCtx<'_>) {}

    fn measure(
        &mut self,
        _: &mut masonry_core::core::MeasureCtx<'_>,
        _: &masonry_core::core::PropertiesRef<'_>,
        _: masonry_core::kurbo::Axis,
        _: masonry_core::layout::LenReq,
        _: Option<masonry_core::layout::Length>,
    ) -> masonry_core::layout::Length {
        masonry_core::layout::Length::px(2.0)
    }

    fn layout(
        &mut self,
        _: &mut masonry_core::core::LayoutCtx<'_>,
        _: &masonry_core::core::PropertiesRef<'_>,
        _: masonry_core::kurbo::Size,
    ) {
    }

    fn paint(
        &mut self,
        ctx: &mut masonry_core::core::PaintCtx<'_>,
        _: &masonry_core::core::PropertiesRef<'_>,
        _: &mut masonry_core::imaging::Painter<'_>,
    ) {
        ctx.set_paint_layer_mode(masonry_core::core::PaintLayerMode::External);
    }

    fn accessibility_role(&self) -> masonry_core::accesskit::Role {
        masonry_core::accesskit::Role::GenericContainer
    }

    fn children_ids(&self) -> masonry_core::core::ChildrenIds {
        Default::default()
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
            font_context: masonry_core::app::empty_font_context(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(4, 4),
            scale_factor: 1.0,
        },
        |_| {},
    )
}

pub(super) async fn exercise(adapter: &wgpu::Adapter, device: &wgpu::Device, queue: &wgpu::Queue) {
    let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
    let mut renderer = Renderer::new(Backend::Vello).unwrap();
    let mut window = new_test_window();
    let refresh = |w: &mut CachedWindow, r: &mut Renderer| {
        w.refresh(&compositor, r, adapter, device, queue).unwrap()
    };
    assert!(
        matches!(
            refresh(&mut window, &mut renderer),
            Refresh::Painted {
                reallocated: true,
                ..
            }
        ),
        "initial paint allocates the retained surface"
    );
    assert!(
        matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
        "idle window stays unchanged after first paint"
    );

    let dynamic = compositor
        .create_surface([2, 2], AlphaMode::Premultiplied)
        .unwrap();
    let target = compositor
        .create_surface(EXTENT, AlphaMode::Premultiplied)
        .unwrap();
    write_dynamic(queue, &dynamic, [0, 128, 0, 128]);
    let prepare = |w: &CachedWindow, x: f64| {
        compositor
            .prepare(
                EXTENT,
                &[
                    Layer::at(w.surface().unwrap(), [x, 4.0]),
                    Layer::at(&dynamic, [x + 1.0, 5.0]),
                ],
            )
            .unwrap()
    };
    let composition = prepare(&window, 4.0);
    let pixels = read_composition(device, queue, &compositor, &composition, &target).await;
    assert_pixel(&pixels, 0, 0, [0, 0, 255, 255]);
    assert_pixel(&pixels, 4, 4, [128, 0, 127, 255]);
    assert_pixel(&pixels, 5, 5, [64, 128, 63, 255]);

    // Changing only dynamic data preserves the static texture AND the
    // prepared composition, so the root never performs another paint.
    write_dynamic(queue, &dynamic, [128, 128, 0, 128]);
    assert!(
        matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
        "updating dynamic data does not repaint the window"
    );
    let pixels = read_composition(device, queue, &compositor, &composition, &target).await;
    assert_pixel(&pixels, 5, 5, [192, 128, 63, 255]);

    // Moving the window requires only a placement update, with viewport clipping.
    let moved = prepare(&window, -1.0);
    assert!(
        matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
        "moving a layer does not repaint the window"
    );
    let pixels = read_composition(device, queue, &compositor, &moved, &target).await;
    assert_pixel(&pixels, 0, 4, [128, 0, 127, 255]);
    assert_pixel(&pixels, 0, 5, [192, 128, 63, 255]);
    assert_pixel(&pixels, 3, 5, [0, 0, 255, 255]);

    {
        // Failed visual refreshes must not consume the incremental accessibility
        // update: retry after removing an unsupported external layer.
        let base_id = window.root().get_layer_root(0).unwrap().id();
        let external = NewWidget::new(ExternalLayerWidget);
        let external_id = external.id();
        window.root().add_layer(
            external,
            masonry::core::LayerPlacement::Absolute(masonry::kurbo::Point::ZERO),
        );
        window
            .root()
            .handle_window_event(WindowEvent::EnableAccessTree);
        assert!(
            matches!(
                window.refresh(&compositor, &mut renderer, adapter, device, queue),
                Err(yarugc::RefreshError::ExternalLayer(error)) if error.widget_id == external_id
            ),
            "unsupported external layer must return a typed error"
        );
        window.root().remove_layer(external_id);
        let Refresh::Painted {
            accessibility: Some(update),
            ..
        } = refresh(&mut window, &mut renderer)
        else {
            panic!("the successful retry must deliver accessibility");
        };
        assert!(
            update.nodes.iter().any(|(id, _)| *id == base_id),
            "retry must include the original base widget"
        );
        assert!(
            matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
            "accessibility retry settles back to idle"
        );
    }

    // Changing rasterizer must repaint even though the widget tree is idle.
    // Hybrid emits premultiplied alpha, unlike compute Vello. The compositor
    // must use the new encoding rather than multiply RGB a second time.
    let mut hybrid = Renderer::new(Backend::VelloHybrid).unwrap();
    for (renderer, encoding) in [
        (&mut hybrid, AlphaMode::Premultiplied),
        (&mut renderer, AlphaMode::Straight),
    ] {
        assert!(
            matches!(
                refresh(&mut window, renderer),
                Refresh::Painted {
                    reallocated: true,
                    ..
                }
            ),
            "changing alpha encoding reallocates and repaints the retained surface"
        );
        assert_eq!(
            window.surface().unwrap().alpha_mode(),
            encoding,
            "surface encoding must match renderer output"
        );
        let composition = prepare(&window, 4.0);
        let pixels = read_composition(device, queue, &compositor, &composition, &target).await;
        assert_pixel(&pixels, 4, 4, [128, 0, 127, 255]);
        assert_pixel(&pixels, 5, 5, [192, 128, 63, 255]);
        assert!(
            matches!(refresh(&mut window, renderer), Refresh::Unchanged),
            "new backend becomes idle after successful paint"
        );
    }

    // Resize invalidates the static texture; the next idle frame does not.
    window
        .root()
        .handle_window_event(WindowEvent::Resize(PhysicalSize::new(8, 8)));
    assert!(
        matches!(
            refresh(&mut window, &mut renderer),
            Refresh::Painted {
                reallocated: true,
                ..
            }
        ),
        "resizing reallocates the retained surface"
    );
    assert_eq!(
        window.surface().unwrap().size(),
        [8, 8],
        "resized surface has the requested physical extent"
    );
    assert!(
        matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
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
        matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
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
            refresh(&mut window, &mut renderer),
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
            refresh(&mut window, &mut renderer),
            Refresh::Painted {
                reallocated: false,
                ..
            }
        ),
        "disabling debug paint removes diagnostic geometry"
    );
}

#[cfg(feature = "readouts")]
async fn render_runs(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    runs: &mut yarugc::TextRunBatch,
    surface: &Surface,
    target: &Surface,
) -> Vec<u8> {
    runs.prepare().unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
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
    queue.submit([encoder.finish()]);
    let composition = compositor
        .prepare(target.size(), &[Layer::at(surface, [0.0, 0.0])])
        .unwrap();
    read_composition(device, queue, compositor, &composition, target).await
}

#[cfg(feature = "readouts")]
pub(super) async fn exercise_text_runs(device: &wgpu::Device, queue: &wgpu::Queue) {
    use yarugc::{ReadoutRenderer, ReadoutStyle};

    const EXTENT: [u32; 2] = [256, 96];
    const FONT: &[u8] =
        include_bytes!("../../../masonry_testing/resources/fonts/roboto/Roboto-Regular.ttf");
    let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
    let mut renderer = Renderer::new(Backend::VelloHybrid).unwrap();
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
    )
    .unwrap();
    let mut runs = readouts.text_runs(wgpu::TextureFormat::Rgba8Unorm).unwrap();
    let [cell, _] = runs.cell_size();
    let surface = compositor
        .create_surface(EXTENT, AlphaMode::Premultiplied)
        .unwrap();
    let target = compositor
        .create_surface(EXTENT, AlphaMode::Premultiplied)
        .unwrap();
    let first = [8.0, 0.0, 256.0, 32.0];
    let second = [8.0, 32.0, 256.0, 64.0];
    let third = [8.0, 64.0, 256.0, 96.0];
    let white = [255; 4];
    // Cached and transient runs share the same atlas and GPU cell positioning.
    runs.begin(EXTENT);
    runs.text(first, "Scope 123", white).unwrap();
    runs.text(second, "XY?", white).unwrap();
    runs.text(third, "A B", white).unwrap();
    let expected = render_runs(device, queue, &compositor, &mut runs, &surface, &target).await;
    assert!(
        expected.as_chunks::<4>().0.iter().any(|p| p[0] > 0),
        "actual glyphs must be painted"
    );
    runs.begin(EXTENT);
    runs.cached_text(first, "Scope 123", white).unwrap();
    runs.text(second, "XYµ", white).unwrap();
    runs.cached_text(third, "A B", white).unwrap();
    assert_eq!(
        expected,
        render_runs(device, queue, &compositor, &mut runs, &surface, &target).await,
        "resident and transient IDs, including fallback and spaces, must render identically"
    );

    // Add a new cached string after transient text was submitted. Resident
    // growth moves the transient suffix; old cached offsets stay stable.
    runs.begin(EXTENT);
    runs.text(second, "XY?", white).unwrap();
    runs.cached_text(first, "Scope 123", white).unwrap();
    runs.cached_text(third, "A B with more cached glyphs", white)
        .unwrap();
    let changed = render_runs(device, queue, &compositor, &mut runs, &surface, &target).await;
    runs.begin(EXTENT);
    runs.text(first, "Scope 123", white).unwrap();
    runs.text(second, "XY?", white).unwrap();
    runs.text(third, "A B with more cached glyphs", white)
        .unwrap();
    assert_eq!(
        changed,
        render_runs(device, queue, &compositor, &mut runs, &surface, &target).await,
        "resident growth must preserve both old cache entries and transient content"
    );

    // Compare shader clipping against the exact manually shortened run.
    runs.begin(EXTENT);
    runs.cached_text([8.0, 0.0, 8.0 + 2.5 * cell, 32.0], "ABCDE", white)
        .unwrap();
    runs.text([-cell, 32.0, 256.0, 64.0], "XBC", white).unwrap();
    runs.cached_text([8.0, 64.0, 256.0, 65.0], "invisible", white)
        .unwrap();
    let clipped = render_runs(device, queue, &compositor, &mut runs, &surface, &target).await;
    runs.begin(EXTENT);
    runs.text(first, "AB", white).unwrap();
    runs.text([0.0, 32.0, 256.0, 64.0], "BC", white).unwrap();
    assert_eq!(
        clipped,
        render_runs(device, queue, &compositor, &mut runs, &surface, &target).await,
        "GPU clipping must suppress partial cells and preserve the original character index"
    );
    runs.begin(EXTENT);
    let empty = render_runs(device, queue, &compositor, &mut runs, &surface, &target).await;
    assert!(
        empty
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 255, 255]),
        "empty batch must not draw stale cells"
    );
}

#[cfg(feature = "readouts")]
pub(super) async fn exercise_readouts(
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    #[cfg(not(target_arch = "wasm32"))] timestamps_available: bool,
) {
    use masonry::parley::{FontFamily, FontFamilyName, StyleProperty};
    use masonry::widgets::{Grid, GridParams, Label};
    use yarugc::{ReadoutError, ReadoutRenderer, ReadoutSlot, ReadoutStyle};

    const EXTENT: [u32; 2] = [2048, 512];
    const COUNT: usize = 256;
    const COLUMNS: u16 = 16;
    const ROWS: u16 = 16;
    const FONT: &[u8] =
        include_bytes!("../../../masonry_testing/resources/fonts/roboto/Roboto-Regular.ttf");

    let compositor = Compositor::new(device, wgpu::TextureFormat::Rgba8Unorm);
    let mut renderer = Renderer::new(Backend::VelloHybrid).unwrap();
    let mut grid = Grid::with_dimensions(usize::from(COLUMNS), usize::from(ROWS));
    let mut ids = Vec::with_capacity(COUNT);
    for row in 0..ROWS {
        for col in 0..COLUMNS {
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
            font_context: masonry_core::app::empty_font_context(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(EXTENT[0], EXTENT[1]),
            scale_factor: 1.0,
        },
        |_| {},
    );
    let refresh = |w: &mut CachedWindow, r: &mut Renderer| {
        w.refresh(&compositor, r, adapter, device, queue).unwrap()
    };
    assert!(
        matches!(refresh(&mut window, &mut renderer), Refresh::Painted { .. }),
        "readout grid is initially painted"
    );
    let slots: Vec<_> = ids
        .iter()
        .map(|&id| ReadoutSlot {
            geometry: window.slot(id).expect("each grid cell has visible layout"),
            cells: 10,
            color: [1.0, 1.0, 1.0, 1.0],
        })
        .collect();

    let font = peniko::FontData::new(peniko::Blob::new(Arc::new(FONT)), 0);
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
            font_context: masonry_core::app::empty_font_context(),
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
        matches!(refresh(&mut label, &mut renderer), Refresh::Painted { .. }),
        "ordinary label rasterizes before prewarming"
    );
    let ordinary = renderer.glyph_atlas_stats().unwrap();
    assert_eq!(ordinary.entries, 1, "one ordinary glyph occupies the atlas");
    let glyphs = ReadoutRenderer::new(
        &mut renderer,
        device,
        queue,
        &font,
        ReadoutStyle {
            font_size: 14.0,
            advance: None,
            hint: true,
            normalized_coords: &[],
        },
        "0123456789.+-− kMµ°m/s".chars(),
    )
    .unwrap();
    let preflight = renderer.glyph_atlas_stats().unwrap();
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
        &mut renderer,
        device,
        queue,
        &font,
        ReadoutStyle {
            font_size: 14.0,
            advance: Some(12.5),
            hint: true,
            normalized_coords: &[],
        },
        "0123".chars(),
    )
    .unwrap();
    assert_eq!(
        second.cell_size()[0],
        12.5,
        "explicit fractional advance is preserved"
    );
    let reused = renderer.glyph_atlas_stats().unwrap();
    assert_eq!(
        reused.entries, preflight.entries,
        "second subset reuses resident glyphs"
    );
    assert!(
        reused.hits >= preflight.hits + 4,
        "all four prewarmed glyphs are atlas hits"
    );
    drop(second);
    let mut batch = glyphs.prepare(&compositor, EXTENT, &slots).unwrap();
    assert_eq!(
        batch.cell_count(),
        COUNT * 10,
        "all fixed-width slots retain their cells"
    );
    assert!(
        batch.set_text(0, "−1.0 µm").unwrap(),
        "first telemetry value changes glyphs"
    );
    assert!(
        !batch.set_text(0, "−1.0 µm").unwrap(),
        "identical telemetry value does not change glyphs"
    );
    for i in 0..COUNT {
        assert!(
            batch.set_text(i, "999 m").unwrap(),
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
        !batch.set_text(0, "999 m").unwrap(),
        "errors cannot mutate previous text"
    );
    let draw_batch = |batch: &mut yarugc::ReadoutBatch| {
        let mut encoder = device.create_command_encoder(&Default::default());
        let rendered = batch.render(&mut encoder);
        if rendered {
            queue.submit(Some(encoder.finish()));
        }
        rendered
    };
    let mut discarded = device.create_command_encoder(&Default::default());
    assert!(
        batch.render(&mut discarded),
        "discarded encoder initially has work"
    );
    drop(discarded);
    batch.invalidate_surface();
    assert!(
        draw_batch(&mut batch),
        "explicit invalidation recovers discarded encoder"
    );
    assert!(
        !draw_batch(&mut batch),
        "unchanged dynamic layer must not encode work"
    );

    let target = compositor
        .create_surface(EXTENT, AlphaMode::Premultiplied)
        .unwrap();
    let composition = compositor
        .prepare(
            EXTENT,
            &[
                Layer::at(window.surface().unwrap(), [0.0, 0.0]),
                Layer::at(batch.surface(), [0.0, 0.0]),
            ],
        )
        .unwrap();
    let before = read_composition(device, queue, &compositor, &composition, &target).await;

    for i in 0..COUNT {
        assert!(
            batch.set_text(i, "1.00 km").unwrap(),
            "slot {i} changes to new magnitude and units"
        );
    }
    assert!(
        draw_batch(&mut batch),
        "updated dynamic layer encodes a draw"
    );
    assert!(
        matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
        "dynamic updates never repaint static grid"
    );
    let after = read_composition(device, queue, &compositor, &composition, &target).await;
    let width = usize::try_from(EXTENT[0]).unwrap();
    let cell_width = width / usize::from(COLUMNS);
    let cell_height = usize::try_from(EXTENT[1]).unwrap() / usize::from(ROWS);
    for (i, (&id, slot)) in ids.iter().zip(&slots).enumerate() {
        assert_eq!(
            window.slot(id).unwrap(),
            slot.geometry,
            "slot {i} must retain layout"
        );
        let x = (i % usize::from(COLUMNS)) * cell_width;
        let y = (i / usize::from(COLUMNS)) * cell_height;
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

    // A changed slot should reconstruct only its actual tiles, and produce
    // exactly the same image as reconstructing the entire layer.
    assert!(
        batch.set_text(0, "0").unwrap(),
        "sparse update changes the first slot"
    );
    assert!(draw_batch(&mut batch), "sparse update encodes work");
    let sparse_stats = batch.last_raster_stats().unwrap();
    assert!(
        !sparse_stats.full,
        "single-slot update uses sparse reconstruction"
    );
    assert!(
        sparse_stats.pixels < u64::from(EXTENT[0]) * u64::from(EXTENT[1]),
        "sparse reconstruction covers fewer pixels than the surface"
    );
    let sparse_pixels = read_composition(device, queue, &compositor, &composition, &target).await;
    batch.invalidate_surface();
    assert!(
        draw_batch(&mut batch),
        "explicit invalidation encodes full reconstruction"
    );
    let full_stats = batch.last_raster_stats().unwrap();
    assert!(full_stats.full, "invalidated layer reconstructs fully");
    assert!(
        sparse_stats.vertices < full_stats.vertices,
        "sparse reconstruction emits fewer vertices"
    );
    assert_eq!(
        sparse_pixels,
        read_composition(device, queue, &compositor, &composition, &target).await,
        "sparse and full reconstruction produce identical pixels"
    );
    assert!(
        batch.set_text(0, "1.00 km").unwrap(),
        "restore first readout value"
    );
    assert!(draw_batch(&mut batch), "restored readout encodes work");

    // The test below uses a second slot at the same transformed geometry.
    // Reconstructing a changed lower readout must retain the translucent
    // unchanged readout drawn over it, in the same painter order.
    let mut overlap_slots = slots.clone();
    overlap_slots.insert(
        1,
        ReadoutSlot {
            geometry: slots[0].geometry.clone(),
            cells: 10,
            color: [0.2, 0.8, 0.3, 0.5],
        },
    );
    let mut overlap = glyphs.prepare(&compositor, EXTENT, &overlap_slots).unwrap();
    assert!(
        overlap.set_text(0, "999 m").unwrap(),
        "initialize lower overlapping slot"
    );
    assert!(
        overlap.set_text(1, "999 m").unwrap(),
        "initialize upper overlapping slot"
    );
    assert!(
        overlap.set_text(COUNT, "1.00 km").unwrap(),
        "initialize final slot"
    );
    assert!(
        draw_batch(&mut overlap),
        "initial overlapping batch encodes work"
    );
    let overlap_composition = compositor
        .prepare(EXTENT, &[Layer::at(overlap.surface(), [0., 0.])])
        .unwrap();
    assert!(
        overlap.set_text(0, "1").unwrap(),
        "change lower readout independently"
    );
    assert!(draw_batch(&mut overlap), "overlapping damage encodes work");
    assert!(
        !overlap.last_raster_stats().unwrap().full,
        "overlap update remains sparse"
    );
    let partial = read_composition(device, queue, &compositor, &overlap_composition, &target).await;
    overlap.invalidate_surface();
    assert!(
        draw_batch(&mut overlap),
        "invalidated overlapping layer encodes work"
    );
    assert_eq!(
        partial,
        read_composition(device, queue, &compositor, &overlap_composition, &target).await,
        "sparse overlap reconstruction matches full painter order"
    );

    #[cfg(not(target_arch = "wasm32"))]
    {
        // Exercise the CPU-only update path without measuring text formatting,
        // layout, GPU execution, or texture allocation. This is not a frame benchmark.
        for count in [1, 8, 64, COUNT] {
            const ITERATIONS: u32 = 1000;
            let start = std::time::Instant::now();
            for frame in 0..ITERATIONS {
                let text = if frame % 2 == 0 { "999 m" } else { "1.00 km" };
                for slot in 0..count {
                    std::hint::black_box(batch.set_text(slot, text).unwrap());
                }
            }
            eprintln!(
                "readout update: {count} slots, {:?} mean per iteration",
                start.elapsed() / ITERATIONS
            );
        }
        assert!(
            draw_batch(&mut batch),
            "changed benchmark values require rendering"
        );
        assert!(
            matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
            "benchmark must not repaint the static grid"
        );

        if timestamps_available {
            measure_readout_gpu(
                device,
                queue,
                &compositor,
                &composition,
                &target,
                &mut batch,
                COUNT,
            );
        }
    }

    // Resizing resolves new geometry; telemetry itself never changes it.
    window
        .root()
        .handle_window_event(WindowEvent::Resize(PhysicalSize::new(1024, EXTENT[1])));
    assert!(
        matches!(
            refresh(&mut window, &mut renderer),
            Refresh::Painted {
                reallocated: true,
                ..
            }
        ),
        "resized grid reallocates its surface"
    );
    assert_ne!(
        window.slot(ids[0]).unwrap(),
        slots[0].geometry,
        "grid resize recomputes slot geometry"
    );
    assert!(
        matches!(refresh(&mut window, &mut renderer), Refresh::Unchanged),
        "resized grid settles to idle"
    );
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
) {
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
                    batch.set_text(i, text).unwrap(),
                    "slot {i} must change at frame {frame}"
                );
            }
            let mut encoder = device.create_command_encoder(&Default::default());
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
                compositor.draw(&mut pass, composition).unwrap();
            }
            encoder.write_timestamp(&query_set, base + 2);
            queue.submit(Some(encoder.finish()));
        }
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.resolve_query_set(&query_set, 0..QUERY_COUNT, &resolve, 0);
        encoder.copy_buffer_to_buffer(&resolve, 0, &read, 0, Some(BYTES));
        queue.submit(Some(encoder.finish()));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        read.slice(..)
            .map_async(wgpu::MapMode::Read, move |result| tx.send(result).unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        rx.recv().unwrap().unwrap();
        {
            let bytes = read.slice(..).get_mapped_range().unwrap();
            let stamps: &[u64] = bytemuck::cast_slice(&bytes);
            let period = f64::from(queue.get_timestamp_period());
            let mut raster: Vec<_> = stamps
                .chunks_exact(3)
                .map(|s| (s[1] - s[0]) as f64 * period / 1000.0)
                .collect();
            let mut compose: Vec<_> = stamps
                .chunks_exact(3)
                .map(|s| (s[2] - s[1]) as f64 * period / 1000.0)
                .collect();
            raster.sort_by(f64::total_cmp);
            compose.sort_by(f64::total_cmp);
            let mid = raster.len() / 2;
            let p95 = raster.len() * 95 / 100;
            eprintln!(
                "GPU ({changed} changed, {count} visible): raster median {:.1} µs p95 {:.1} µs; compose median {:.1} µs p95 {:.1} µs",
                raster[mid], raster[p95], compose[mid], compose[p95]
            );
        }
        read.unmap();
    }
}
