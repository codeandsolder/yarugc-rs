// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Read back actual GPU reconstruction results on hosts with a wgpu adapter.
#![cfg(not(target_arch = "wasm32"))]

use yarugc_engine::graphics::{
    DepthMotion, DepthMotionParams, FrameReconstruction, GraphicsSettings, GridPlane, GridRenderer,
    GridTarget, MOTION_FORMAT, Reconstruction, SceneTarget, TemporalTuning,
};
use yarugc_engine::upload::QueueUploadExt;

use yarugc_engine::{gpu_work::Recording, scene::SceneConfig};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    reconstruction: &mut FrameReconstruction<u32>,
    pixels: &[[u16; 4]],
    metadata: [f64; 4],
) -> TestResult<Vec<u16>> {
    let scene = reconstruction.scene_texture();
    queue.upload_texture(
        scene.as_image_copy(),
        bytemuck::cast_slice(pixels),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(scene.width() * 8),
            rows_per_image: Some(scene.height()),
        },
        scene.size(),
    )?;
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    if let Some(view) = reconstruction.motion() {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: metadata[0],
                        g: metadata[1],
                        b: metadata[2],
                        a: metadata[3],
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    let mut recording = Recording::new(encoder);
    let encoder = &mut recording;
    let serial = reconstruction.history().map_or(1, |serial| serial + 1);
    reconstruction.encode(device, encoder, serial)?;
    let output = reconstruction.output_texture(Some(encoder))?;
    let bytes = readback(device, queue, recording, output, 8)?;
    let (pixels, remainder) = bytes.as_chunks::<8>();
    if !remainder.is_empty() {
        return Err("incomplete RGBA16Float pixel".into());
    }
    Ok(pixels
        .iter()
        .map(|pixel| u16::from_le_bytes([pixel[0], pixel[1]]))
        .collect())
}

fn readback(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut recording: Recording,
    output: &wgpu::Texture,
    bytes_per_pixel: u32,
) -> TestResult<Vec<u8>> {
    let stride = (output.width() * bytes_per_pixel).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("reconstruction readback"),
        size: u64::from(stride) * u64::from(output.height()),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    recording.encoder().copy_texture_to_buffer(
        output.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(output.height()),
            },
        },
        output.size(),
    );
    let _ = recording.submit(queue)?;
    let slice = buffer.slice(..);
    let (send, receive) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = send.send(result);
    });
    device.poll(wgpu::PollType::wait_indefinitely())?;
    receive.recv()??;
    let data = slice.get_mapped_range()?;
    let bytes = data
        .chunks_exact(stride as usize)
        .flat_map(|row| {
            row[..(output.width() * bytes_per_pixel) as usize]
                .iter()
                .copied()
        })
        .collect();
    drop(data);
    buffer.unmap();
    Ok(bytes)
}

#[test]
fn output_bounds_respect_both_texture_extents() {
    for (mode, scale, viewport, expected) in [
        (Reconstruction::Supersample, 200, [1920, 1080], [1920, 1080]),
        (Reconstruction::Supersample, 200, [8192, 4096], [2048, 1024]),
        (
            Reconstruction::TemporalUpscale,
            50,
            [8192, 4096],
            [4096, 2048],
        ),
        (Reconstruction::Supersample, 125, [4096, 4096], [3276, 3276]),
        (Reconstruction::Native, 100, [4096, 1], [4096, 1]),
    ] {
        let graphics = GraphicsSettings {
            reconstruction: mode,
            scale_percent: scale,
            ..GraphicsSettings::default()
        };
        let output = graphics.bounded_output(viewport, 4096).unwrap();
        assert_eq!(output, expected);
        assert!(graphics.scene_extent(output, 4096).is_some());
    }
    assert!(
        GraphicsSettings::default()
            .bounded_output([100, 100], 0)
            .is_none()
    );
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn reconstruction_resolves_and_rejects_stale_history() -> TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    let tuning = TemporalTuning {
        history_weight: 1.0,
        ..Default::default()
    };
    let create = |mode, scale, size| {
        FrameReconstruction::new(
            &device,
            size,
            GraphicsSettings {
                reconstruction: mode,
                scale_percent: scale,
                ..Default::default()
            },
            tuning,
        )
    };
    let red = [0x3c00, 0, 0, 0x3c00];
    let black = [0, 0, 0, 0x3c00];
    let mut native = create(Reconstruction::Native, 100, [2, 1])?;
    assert_eq!(
        frame(&device, &queue, &mut native, &[red, black], [0.0; 4])?,
        [0x3c00, 0]
    );
    let mut ssaa = create(Reconstruction::Supersample, 150, [2, 1])?;
    let pixels = frame(
        &device,
        &queue,
        &mut ssaa,
        &[red, black, black, red, black, black],
        [0.0; 4],
    )?;
    assert!(pixels[0].abs_diff(0x3955) <= 1);
    assert_eq!(pixels[1], 0);
    let mut taa = create(Reconstruction::TemporalAa, 100, [3, 3])?;
    let mut current = [red; 9];
    assert_eq!(
        frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 1.0, 1.0])?,
        [0x3c00; 9]
    );
    current[4] = black;
    assert_eq!(
        frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 1.0, 1.0])?[4],
        0x3c00
    );
    assert!(frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 9.0, 1.0])?[4] < 0x3c00);
    taa.invalidate_history();
    assert!(frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 1.0, 1.0])?[4] < 0x3c00);
    let mut upscale = create(Reconstruction::TemporalUpscale, 59, [3, 3])?;
    assert_eq!(upscale.scene_extent(), [2, 2]);
    assert_eq!(
        frame(
            &device,
            &queue,
            &mut upscale,
            &[red; 4],
            [0.0, 0.0, 1.0, 1.0]
        )?,
        [0x3c00; 9]
    );
    Ok(())
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn discarded_temporal_recording_preserves_submitted_frame() -> TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    let create = || {
        FrameReconstruction::new(
            &device,
            [3, 3],
            GraphicsSettings {
                reconstruction: Reconstruction::TemporalAa,
                ..Default::default()
            },
            TemporalTuning {
                history_weight: 1.,
                ..Default::default()
            },
        )
    };
    let mut temporal = create()?;
    let mut control = create()?;
    let first_jitter = temporal.jitter_pixels();
    let red = [0x3c00, 0, 0, 0x3c00];
    let mut current = [red; 9];
    frame(&device, &queue, &mut temporal, &current, [0., 0., 1., 1.])?;
    frame(&device, &queue, &mut control, &current, [0., 0., 1., 1.])?;
    assert_eq!(temporal.history(), Some(1));
    let submitted_jitter = temporal.jitter_pixels();
    assert_ne!(submitted_jitter, first_jitter);
    let submitted_index = temporal.output_index(None)?;
    let mut abandoned =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    temporal.encode(&device, &mut abandoned, 99)?;
    assert_eq!(
        temporal.history(),
        None,
        "Pending output cannot seed another recording"
    );
    assert!(temporal.output_index(None).is_err());
    assert_ne!(temporal.output_index(Some(&abandoned))?, submitted_index);
    assert!(temporal.encode(&device, &mut abandoned, 100).is_err());
    drop(abandoned);
    assert_eq!(
        temporal.history(),
        Some(1),
        "Abandoned metadata cannot replace the submitted camera"
    );
    assert_eq!(temporal.output_index(None)?, submitted_index);
    assert_eq!(temporal.jitter_pixels(), submitted_jitter);
    current[4] = [0, 0, 0, 0x3c00];
    let recovered = frame(&device, &queue, &mut temporal, &current, [0., 0., 1., 1.])?;
    let baseline = frame(&device, &queue, &mut control, &current, [0., 0., 1., 1.])?;
    assert_eq!(
        recovered, baseline,
        "Discard is indistinguishable from not recording the frame"
    );
    assert_eq!(temporal.history(), Some(2));
    assert_eq!(temporal.jitter_pixels(), control.jitter_pixels());
    let mut invalidated =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    temporal.encode(&device, &mut invalidated, 3)?;
    temporal.invalidate_history();
    let _ = invalidated.submit(&queue)?;
    assert_eq!(
        temporal.history(),
        None,
        "Explicit invalidation must survive pending submission"
    );
    assert_eq!(temporal.jitter_pixels(), first_jitter);

    Ok(())
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn depth_reprojection_excludes_reactive_pixels() -> TestResult {
    verify_depth_reprojection(
        wgpu::TextureFormat::Depth24PlusStencil8,
        wgpu::Features::empty(),
        1.,
        [
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.],
        ],
        1.,
    )
}

#[test]
#[ignore = "requires a wgpu adapter supporting floating-point depth-stencil"]
fn reverse_z_reprojection_excludes_reactive_pixels() -> TestResult {
    // Inverse infinite reverse-Z projection with unit focal length and near=1.
    // Stored depth 0.5 represents view depth 2, not an affine depth coordinate.
    verify_depth_reprojection(
        wgpu::TextureFormat::Depth32FloatStencil8,
        wgpu::Features::DEPTH32FLOAT_STENCIL8,
        0.,
        [
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 0., 1.],
            [0., 0., -1., 0.],
        ],
        2.,
    )
}

fn verify_depth_reprojection(
    format: wgpu::TextureFormat,
    required_features: wgpu::Features,
    clear_depth: f32,
    inverse: [[f32; 4]; 4],
    expected_depth: f32,
) -> TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features,
        ..Default::default()
    }))?;
    let extent = wgpu::Extent3d {
        width: 2,
        height: 1,
        depth_or_array_layers: 1,
    };
    let texture = |format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    };
    let depth = texture(
        format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let view = depth.create_view(&wgpu::TextureViewDescriptor::default());
    let aspect = |aspect| {
        depth.create_view(&wgpu::TextureViewDescriptor {
            aspect,
            ..Default::default()
        })
    };
    let motion = DepthMotion::new(
        &device,
        &aspect(wgpu::TextureAspect::DepthOnly),
        &aspect(wgpu::TextureAspect::StencilOnly),
    );
    let outputs = [0, 1, 2].map(|_| {
        texture(
            MOTION_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        )
    });
    let identity = [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [0., 0., 0., 1.],
    ];
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    for ((mark, translation), output) in [(0, 0.25), (1, 0.5), (2, 0.75)].into_iter().zip(&outputs)
    {
        let mut previous = identity;
        previous[3][0] = translation;
        drop(
            recording
                .encoder()
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0.5),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(mark),
                            store: wgpu::StoreOp::Store,
                        }),
                    }),
                    ..Default::default()
                }),
        );
        motion.encode(
            &device,
            &mut recording,
            &output.create_view(&wgpu::TextureViewDescriptor::default()),
            DepthMotionParams {
                current_inverse: inverse,
                previous_from_current: previous,
                jitter_ndc: [0.; 2],
                clear_depth,
                history_valid: 1.,
            },
        )?;
    }
    let _ = recording.submit(&queue)?;
    verify_motion_outputs(&device, &queue, &outputs, expected_depth)
}

fn verify_motion_outputs(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    outputs: &[wgpu::Texture; 3],
    expected_depth: f32,
) -> TestResult {
    for ((mark, translation), output) in [(0, 0.25), (1, 0.5), (2, 0.75)].into_iter().zip(outputs) {
        let recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let bytes = readback(device, queue, recording, output, 16)?;
        let (words, remainder) = bytes.as_chunks::<4>();
        if !remainder.is_empty() {
            return Err("incomplete reprojection word".into());
        }
        let result: Vec<f32> = words.iter().copied().map(f32::from_le_bytes).collect();
        // Only bit zero controls reactivity. The other stencil bits remain available to the host.
        let expected = if mark == 1 {
            [0.; 4]
        } else {
            [translation * 0.5, 0., expected_depth, expected_depth]
        };
        assert_eq!(
            &result[..4],
            &expected,
            "reprojection for stencil mark {mark}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn paired_scene_targets_validate_and_resolve() -> TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    let config = SceneConfig {
        color: wgpu::TextureFormat::Rgba8Unorm,
        depth: wgpu::TextureFormat::Depth32Float,
        samples: 1,
        clear_color: wgpu::Color::RED,
        clear_depth: 1.0,
        retain_depth: false,
        postprocess_color: false,
    };
    let output = [4, 2];
    let graphics = GraphicsSettings {
        reconstruction: Reconstruction::Supersample,
        scale_percent: 150,
        ..Default::default()
    };
    assert!(
        SceneTarget::<()>::new(
            &device,
            output,
            graphics,
            SceneConfig {
                samples: 4,
                ..config
            },
            TemporalTuning::default(),
        )
        .is_err()
    );
    assert!(
        SceneTarget::<()>::new(
            &device,
            output,
            graphics,
            SceneConfig {
                color: wgpu::TextureFormat::Depth32Float,
                ..config
            },
            TemporalTuning::default(),
        )
        .is_err()
    );
    let mut scene =
        SceneTarget::<()>::new(&device, output, graphics, config, TemporalTuning::default())?;
    assert_eq!(scene.reconstruction().scene_extent(), [6, 3]);
    assert_eq!(scene.reconstruction().output_extent(), output);
    assert_eq!(
        scene.reconstruction().scene_texture().format(),
        config.color
    );
    assert!(scene.reconstruction().motion().is_none());
    assert!(scene.attachments().readable_depth().is_none());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    drop(scene.begin_with_motion(&mut encoder, None)?);
    let mut recording = Recording::new(encoder);
    let encoder = &mut recording;
    scene.encode(&device, encoder, ())?;
    let resolved = scene.reconstruction().output_texture(Some(encoder))?;
    let bytes = readback(&device, &queue, recording, resolved, 4)?;
    assert_eq!(bytes, [255, 0, 0, 255].repeat(8));

    let mut temporal = SceneTarget::<()>::new(
        &device,
        output,
        GraphicsSettings {
            reconstruction: Reconstruction::TemporalAa,
            ..Default::default()
        },
        SceneConfig {
            retain_depth: true,
            postprocess_color: false,
            ..config
        },
        TemporalTuning::default(),
    )?;
    assert!(temporal.reconstruction().motion().is_some());
    assert!(temporal.attachments().readable_depth().is_some());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    drop(temporal.begin_with_motion(&mut encoder, None)?);
    let mut recording = Recording::new(encoder);
    let encoder = &mut recording;
    temporal.encode(&device, encoder, ())?;
    let resolved = temporal.reconstruction().output_texture(Some(encoder))?;
    let bytes = readback(&device, &queue, recording, resolved, 4)?;
    assert_eq!(bytes, [255, 0, 0, 255].repeat(8));
    temporal.invalidate_history();
    Ok(())
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn host_postprocess_reads_original_color_and_depth_samples() -> TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    for samples in [1, 4] {
        let config = SceneConfig {
            color: wgpu::TextureFormat::Rgba8Unorm,
            depth: wgpu::TextureFormat::Depth32Float,
            samples,
            clear_color: wgpu::Color::RED,
            clear_depth: 0.25,
            retain_depth: true,
            postprocess_color: true,
        };
        let mut scene = SceneTarget::<()>::new(
            &device,
            [4, 2],
            GraphicsSettings {
                samples,
                ..Default::default()
            },
            config,
            TemporalTuning::default(),
        )?;
        let source = scene
            .attachments()
            .postprocess_color()
            .ok_or("missing retained color")?;
        let depth = scene
            .attachments()
            .readable_depth()
            .ok_or("missing retained depth")?;
        let pipeline = retained_samples_pipeline(&device, samples, config.color);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("original samples"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
            ],
        });
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        drop(scene.begin(recording.encoder(), None));
        {
            let mut pass = recording
                .encoder()
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("host postprocess"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: scene.reconstruction().scene_color(),
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        scene.encode(&device, &mut recording, ())?;
        let output = scene.reconstruction().output_texture(Some(&recording))?;
        let bytes = readback(&device, &queue, recording, output, 4)?;
        assert!(
            bytes.as_chunks::<4>().0.iter().all(|pixel| pixel[0] == 255
                && pixel[1].abs_diff(128) <= 1
                && pixel[2] == 0
                && pixel[3] == 255),
            "postprocess lost retained samples for {samples}x: {bytes:?}"
        );
    }
    Ok(())
}

fn retained_samples_pipeline(
    device: &wgpu::Device,
    samples: u32,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let declarations = if samples == 1 {
        "@group(0) @binding(0) var color: texture_2d<f32>; @group(0) @binding(1) var depth: texture_depth_2d;"
    } else {
        "@group(0) @binding(0) var color: texture_multisampled_2d<f32>; @group(0) @binding(1) var depth: texture_depth_multisampled_2d;"
    };
    let fragment = if samples == 1 {
        "return vec4f(textureLoad(color, p, 0).r, textureLoad(depth, p, 0) * 2.0, 0.0, 1.0);"
    } else {
        "var sum = vec2f(0.0); for (var i = 0u; i < textureNumSamples(color); i++) { sum += vec2f(textureLoad(color, p, i).r, textureLoad(depth, p, i)); } return vec4f(sum / f32(textureNumSamples(color)) * vec2f(1.0, 2.0), 0.0, 1.0);"
    };
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("retained samples fixture"),
            source: wgpu::ShaderSource::Wgsl(format!("{declarations} @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {{ return vec4f(vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0, 0.0, 1.0); }} @fragment fn fs(@builtin(position) pos: vec4f) -> @location(0) vec4f {{ let p = vec2i(pos.xy); {fragment} }}").into()),
        });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("read retained scene samples"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn reference_grid_resolves_lines_and_respects_scene_depth() -> TestResult {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    let config = SceneConfig {
        color: wgpu::TextureFormat::Rgba8Unorm,
        depth: wgpu::TextureFormat::Depth32Float,
        samples: 1,
        clear_color: wgpu::Color::BLACK,
        clear_depth: 0.0,
        retain_depth: false,
        postprocess_color: false,
    };
    let transform = |depth: f32, flip: f32| {
        [
            [flip, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, depth, 1.0],
        ]
    };
    let back = GridPlane {
        plane_to_scene: transform(0.3, 1.0),
        half_extent: [1.0; 2],
        minor_step: 0.25,
        major_step: 1.0,
        base_color: [0.05, 0.05, 0.05, 1.0],
        minor_color: [0.0, 1.0, 0.0, 1.0],
        major_color: [1.0, 0.0, 0.0, 1.0],
    };
    let front = GridPlane {
        plane_to_scene: transform(0.6, 1.0),
        half_extent: [0.5; 2],
        base_color: [0.0, 0.0, 0.8, 1.0],
        minor_color: [0.0; 4],
        major_color: [0.0; 4],
        ..back
    };
    let reversed = GridPlane {
        plane_to_scene: transform(0.9, -1.0),
        base_color: [1.0; 4],
        ..back
    };
    const EXTENT: usize = 129;
    for samples in [1, 4] {
        let config = SceneConfig { samples, ..config };
        let mut scene = SceneTarget::<()>::new(
            &device,
            [u32::try_from(EXTENT)?; 2],
            GraphicsSettings {
                samples,
                ..Default::default()
            },
            config,
            TemporalTuning::default(),
        )?;
        let target = GridTarget {
            color: config.color,
            depth: config.depth,
            samples,
            compare: wgpu::CompareFunction::Greater,
        };
        let renderers = std::array::from_fn::<_, 3, _>(|_| GridRenderer::new(&device, target));
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        for (renderer, plane) in renderers.iter().zip([front, back, reversed]) {
            renderer.prepare(&device, &mut recording, transform(0.0, 1.0), plane)?;
        }
        {
            let mut pass = scene.begin(recording.encoder(), None);
            // Draw the rear plane AFTER the front. Depth, not painter order,
            // must keep the central foreground visible. Cull the third plane.
            for renderer in &renderers {
                renderer.draw(&mut pass);
            }
        }
        scene.encode(&device, &mut recording, ())?;
        let output = scene.reconstruction().output_texture(Some(&recording))?;
        let pixels = readback(&device, &queue, recording, output, 4)?;
        let at = |x: usize, y: usize| &pixels[(y * EXTENT + x) * 4..][..4];
        let center = at(64, 64);
        assert!(
            center[2] >= 200 && center[0] <= 2 && center[1] <= 2,
            "front plane: {center:?}"
        );
        let major = at(64, 8);
        assert!(major[0] > 170 && major[1] < 60, "major line: {major:?}");
        let minor = at(16, 8);
        assert!(minor[1] > 100 && minor[0] < 60, "minor line: {minor:?}");
        let background = at(8, 8);
        assert!(
            background[..3]
                .iter()
                .all(|value| (10..=16).contains(value)),
            "base: {background:?}"
        );
    }
    Ok(())
}
