// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Read back actual GPU reconstruction results on hosts with a wgpu adapter.
#![cfg(not(target_arch = "wasm32"))]

use yarugc::graphics::{FrameReconstruction, GraphicsSettings, Reconstruction, TemporalTuning};

fn frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    reconstruction: &mut FrameReconstruction,
    pixels: &[[u16; 4]],
    metadata: [f64; 4],
) -> Vec<u16> {
    let scene = reconstruction.scene_texture();
    queue.write_texture(
        scene.as_image_copy(),
        bytemuck::cast_slice(pixels),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(scene.width() * 8),
            rows_per_image: Some(scene.height()),
        },
        scene.size(),
    );
    let mut encoder = device.create_command_encoder(&Default::default());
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
    reconstruction.encode(queue, &mut encoder);
    let output = reconstruction.output_texture();
    let stride = (output.width() * 8).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("reconstruction readback"),
        size: u64::from(stride) * u64::from(output.height()),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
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
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (send, receive) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        send.send(result).unwrap();
    });
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    receive.recv().unwrap().unwrap();
    let data = slice.get_mapped_range().unwrap();
    data.chunks_exact(stride as usize)
        .flat_map(|row| {
            row[..output.width() as usize * 8]
                .chunks_exact(8)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
        })
        .collect()
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn reconstruction_resolves_and_rejects_stale_history() {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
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
        .unwrap()
    };
    let red = [0x3c00, 0, 0, 0x3c00];
    let black = [0, 0, 0, 0x3c00];
    let mut native = create(Reconstruction::Native, 100, [2, 1]);
    assert_eq!(
        frame(&device, &queue, &mut native, &[red, black], [0.0; 4]),
        [0x3c00, 0]
    );
    let mut ssaa = create(Reconstruction::Supersample, 150, [2, 1]);
    let pixels = frame(
        &device,
        &queue,
        &mut ssaa,
        &[red, black, black, red, black, black],
        [0.0; 4],
    );
    assert!(pixels[0].abs_diff(0x3955) <= 1);
    assert_eq!(pixels[1], 0);
    let mut taa = create(Reconstruction::TemporalAa, 100, [3, 3]);
    let mut current = [red; 9];
    assert_eq!(
        frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 1.0, 1.0]),
        [0x3c00; 9]
    );
    current[4] = black;
    assert_eq!(
        frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 1.0, 1.0])[4],
        0x3c00
    );
    assert!(frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 9.0, 1.0])[4] < 0x3c00);
    taa.invalidate_history();
    assert!(frame(&device, &queue, &mut taa, &current, [0.0, 0.0, 1.0, 1.0])[4] < 0x3c00);
    let mut upscale = create(Reconstruction::TemporalUpscale, 59, [3, 3]);
    assert_eq!(upscale.scene_extent(), [2, 2]);
    assert_eq!(
        frame(
            &device,
            &queue,
            &mut upscale,
            &[red; 4],
            [0.0, 0.0, 1.0, 1.0]
        ),
        [0x3c00; 9]
    );
}
