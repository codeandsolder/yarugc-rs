// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Real GPU integration with host-owned rendering and readback.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;

use yarugc::{AlphaMode, CachedWindow, CompositionError, Compositor, Layer, Refresh};
use yarugc_imaging::texture_render::{Backend, Renderer};
use yarugc_ui_core::app::{RenderDiagnostics, RenderRootOptions, WindowSizePolicy};
use yarugc_ui_core::core::{DefaultProperties, NewWidget};
use yarugc_ui_core::dpi::PhysicalSize;
use yarugc_widgets::widgets::SizedBox;

#[path = "support/host_contract.rs"]
mod host_contract;
use host_contract::EXTENT;

#[path = "support/animation_contract.rs"]
mod animation_contract;

#[test]
fn shared_retained_animation() {
    animation_contract::exercise_animation();
}

#[path = "support/input_contract.rs"]
mod input_contract;

#[test]
fn shared_composited_window_input() {
    input_contract::exercise_input();
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn device_health_latches_uncaptured_validation_not_scoped_errors() -> host_contract::TestResult {
    use std::{sync::mpsc, time::Duration};
    use yarugc::upload::device_health::{DeviceFailure, DeviceHealth, ErrorKind, UncapturedErrors};

    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, _) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    let (notify, notified) = mpsc::channel();
    let health = DeviceHealth::observe(&device, UncapturedErrors::Terminal, move |failure| {
        let _ = notify.send(failure.clone());
    });
    let clone = health.clone();
    let invalid_buffer = wgpu::BufferDescriptor {
        label: Some("intentional validation error"),
        size: 4,
        usage: wgpu::BufferUsages::empty(),
        mapped_at_creation: false,
    };
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _invalid = device.create_buffer(&invalid_buffer);
    assert!(
        matches!(
            pollster::block_on(scope.pop()),
            Some(wgpu::Error::Validation { .. })
        ),
        "the explicit error scope must intercept the invalid descriptor"
    );
    assert!(health.check().is_ok(), "handled validation is not terminal");
    let _invalid = device.create_buffer(&invalid_buffer);
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let first = notified.recv_timeout(Duration::from_secs(2))?;
    assert!(
        matches!(
            first,
            DeviceFailure::Uncaptured {
                kind: ErrorKind::Validation,
                ..
            }
        ),
        "uncaptured validation must preserve its typed diagnostic"
    );
    assert_eq!(
        clone.check(),
        Err(first.clone()),
        "notification follows publication of the first diagnostic"
    );
    device.destroy();
    let _ = instance.poll_all(true);
    assert_eq!(
        health.failure(),
        Some(&first),
        "subsequent destruction cannot replace the original diagnostic"
    );
    assert!(
        notified.try_recv().is_err(),
        "only one terminal notification is emitted"
    );
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn shared_texture_blit_alpha_conversion_and_rebinding() -> host_contract::TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    pollster::block_on(host_contract::exercise_texture_blit(&device, &queue))
}

#[test]
#[ignore = "requires a working wgpu adapter; run explicitly on GPU hosts"]
fn cached_window_and_dynamic_layer_on_host_device() -> host_contract::TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    pollster::block_on(host_contract::exercise(&adapter, &device, &queue))
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn sparse_composition_matches_full_sampling_and_blending() -> host_contract::TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    pollster::block_on(host_contract::exercise_sparse_composition(&device, &queue))
}

#[cfg(feature = "readouts")]
#[test]
#[ignore = "requires a working wgpu adapter; run explicitly on GPU hosts"]
fn gpu_positioned_text_runs() -> host_contract::TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    pollster::block_on(host_contract::exercise_text_runs(&device, &queue))
}

#[cfg(feature = "readouts")]
#[test]
#[ignore = "requires a working wgpu adapter; run explicitly on GPU hosts"]
fn fixed_readouts_share_one_dynamic_layer() -> host_contract::TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let timestamp_features =
        wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
    // Software adapters exercise the same rendering assertions, but their
    // timestamp measurements are not representative GPU performance data.
    let timestamps_available = adapter.get_info().device_type != wgpu::DeviceType::Cpu
        && adapter.features().contains(timestamp_features);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: if timestamps_available {
            timestamp_features
        } else {
            wgpu::Features::empty()
        },
        ..Default::default()
    }))?;
    eprintln!("readout adapter: {:?}", adapter.get_info());
    pollster::block_on(host_contract::exercise_readouts(
        &adapter,
        &device,
        &queue,
        timestamps_available,
    ))
}

#[test]
#[ignore = "requires a working wgpu adapter; run explicitly on GPU hosts"]
fn composition_rejects_foreign_device_before_encoding() {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
    let foreign_adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    let (foreign, _) =
        pollster::block_on(foreign_adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .unwrap();
    let compositor = Compositor::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let other = Compositor::new(&foreign, wgpu::TextureFormat::Rgba8Unorm);
    let target = compositor
        .create_surface(EXTENT, AlphaMode::Premultiplied)
        .unwrap();
    let surface = other
        .create_surface([2, 2], AlphaMode::Premultiplied)
        .unwrap();
    let layer = Layer::at(&surface, [0.0, 0.0]);
    assert!(matches!(
        compositor.prepare(EXTENT, std::slice::from_ref(&layer)),
        Err(CompositionError::DifferentDevice)
    ));
    let filled = other.prepare(EXTENT, &[layer]).unwrap();
    let empty = other.prepare(EXTENT, &[]).unwrap();
    let local = compositor.prepare(EXTENT, &[]).unwrap();
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target.view(),
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLUE),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        for composition in [&filled, &empty] {
            assert_eq!(
                compositor.draw(&mut pass, composition),
                Err(CompositionError::DifferentDevice)
            );
        }
        compositor.draw(&mut pass, &local).unwrap();
    }
    assert!(yarugc::upload::submit_commands(&queue, [encoder.finish()]).is_ok());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
}

#[test]
#[ignore = "requires a working wgpu adapter; run explicitly on GPU hosts"]
fn content_window_refresh_uses_post_rewrite_extent() {
    use yarugc_ui_core::core::WidgetMut;
    use yarugc_ui_core::layout::Length;

    fn defer_resize(mut widget: WidgetMut<'_, SizedBox>, remaining: u32, side: Length) {
        if remaining == 0 {
            SizedBox::set_size(&mut widget, side, side);
        } else {
            widget.ctx.mutate_self_later::<SizedBox>(move |widget| {
                defer_resize(widget, remaining - 1, side);
            });
        }
    }

    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
    let compositor = Compositor::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let mut renderer = Renderer::new(Backend::Vello).unwrap();
    let mut window = CachedWindow::new(
        NewWidget::new(SizedBox::empty().size(Length::ZERO, Length::ZERO)),
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            diagnostics: RenderDiagnostics::default(),
            font_context: yarugc_ui_core::app::empty_font_context(),
            size_policy: WindowSizePolicy::Content,
            size: PhysicalSize::new(0, 0),
            scale_factor: 1.0,
        },
        |_| {},
    );
    let mut refresh = |w: &mut CachedWindow| {
        w.refresh(&compositor, &mut renderer, &adapter, &device, &queue)
            .unwrap()
    };
    assert!(matches!(refresh(&mut window), Refresh::Hidden));
    // Four mutate passes are run per edit; the fifth queued callback must
    // run during refresh, including when the old extent is zero.
    for side in [Length::px(4.0), Length::px(8.0), Length::ZERO] {
        window
            .root()
            .edit_base_layer(|widget| defer_resize(widget, 5, side))
            .unwrap();
        assert!(window.root().needs_rewrite_passes());
        let result = refresh(&mut window);
        if side == Length::ZERO {
            assert!(matches!(result, Refresh::Hidden));
            assert!(window.surface().is_none());
        } else {
            assert!(matches!(
                result,
                Refresh::Painted {
                    reallocated: true,
                    ..
                }
            ));
            let size = window.root().size();
            assert_eq!(window.surface().unwrap().size(), [size.width, size.height]);
            assert!(matches!(refresh(&mut window), Refresh::Unchanged));
        }
    }
}
