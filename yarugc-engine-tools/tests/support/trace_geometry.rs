// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! A pixel oracle for direct interval vertex pulling, including u64 wrap.

use super::{Result, device};
use std::{num::NonZeroUsize, time::Duration};
use yarugc_engine::{
    buffer::{LeasePlacement, WriteRing},
    gpu_work::GpuContext,
    readback::PendingMap,
    trace::{
        FrameBoundary, Interval, RecorderConfig, TraceChunk, TraceGeometry, TraceHistory,
        TraceLaneRows, TraceScopeStyle, TraceViewport,
    },
};

const EXTENT: [u32; 2] = [256, 64];
const ORIGIN: u64 = (1 << 50) + u32::MAX as u64 - 100;

fn config(placement: LeasePlacement) -> RecorderConfig {
    RecorderConfig {
        records_per_slot: NonZeroUsize::new(4).unwrap_or(NonZeroUsize::MIN),
        slots_per_lane: NonZeroUsize::new(4).unwrap_or(NonZeroUsize::MIN),
        max_lanes: NonZeroUsize::MIN,
        placement,
    }
}

fn history(
    gpu: GpuContext<'_>,
    placement: LeasePlacement,
    encoder: &mut wgpu::CommandEncoder,
) -> Result<(TraceHistory, WriteRing)> {
    let config = config(placement);
    let mut ring = WriteRing::new(
        gpu.device,
        "pixel test interval source",
        placement,
        wgpu::BufferUsages::STORAGE,
        4 * size_of::<Interval>(),
        config.slots_per_lane,
    )?;
    let records = [
        Interval {
            start_ns: ORIGIN + 100,
            end_ns: ORIGIN + 400,
            scope_id: 0,
            depth: 0,
        },
        Interval {
            start_ns: ORIGIN - 100,
            end_ns: ORIGIN + 50,
            scope_id: 1,
            depth: 1,
        },
        Interval {
            start_ns: ORIGIN + 500,
            end_ns: ORIGIN + 800,
            scope_id: 2,
            depth: 0,
        },
        Interval {
            start_ns: ORIGIN + 1200,
            end_ns: ORIGIN + 1500,
            scope_id: 0,
            depth: 1,
        },
    ];
    let mut lease = ring.try_acquire()?.ok_or("missing mapped slot")?;
    assert!(
        lease.append(bytemuck::cast_slice(&records)),
        "fixed trace payload fits"
    );
    let mut chunks = vec![TraceChunk {
        epoch: 0,
        lane: 0,
        max_depth: 1,
        bounds: [ORIGIN - 100, ORIGIN + 1500],
        records: 4,
        lease: lease.publish().ok_or("missing published trace")?,
    }];
    let mut history = TraceHistory::new(
        gpu.device,
        config,
        NonZeroUsize::new(2).unwrap_or(NonZeroUsize::MIN),
        Duration::from_secs(10),
    )?;
    history.ingest(
        gpu.device,
        encoder,
        FrameBoundary {
            epoch: 0,
            cpu: [ORIGIN, ORIGIN + 2000],
            omitted: 0,
        },
        &mut chunks,
    )?;
    Ok((history, ring))
}

fn render(
    gpu: GpuContext<'_>,
    geometry: &TraceGeometry,
    encoder: &mut wgpu::CommandEncoder,
) -> wgpu::Buffer {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("direct trace pixel target"),
        size: wgpu::Extent3d {
            width: EXTENT[0],
            height: EXTENT[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        geometry.draw(&mut pass);
    }
    let output = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("trace pixel diagnostic"),
        size: u64::from(EXTENT[0] * EXTENT[1] * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &output,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(EXTENT[0] * 4),
                rows_per_image: Some(EXTENT[1]),
            },
        },
        texture.size(),
    );
    output
}

fn pixels(
    gpu: GpuContext<'_>,
    encoder: wgpu::CommandEncoder,
    output: &wgpu::Buffer,
    history: &mut TraceHistory,
) -> Result<Vec<u8>> {
    gpu.queue.submit([encoder.finish()]);
    history.retire_after_submit();
    Ok(PendingMap::begin(output, 0..output.size())?.wait(gpu.device, <[u8]>::to_vec)?)
}

fn pixel(bytes: &[u8], x: usize, y: usize) -> &[u8] {
    let offset = (y * EXTENT[0] as usize + x) * 4;
    &bytes[offset..offset + 4]
}

fn exercise(gpu: GpuContext<'_>, placement: LeasePlacement) -> Result<()> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let (mut history, _ring) = history(gpu, placement, &mut encoder)?;
    let mut geometry = TraceGeometry::new(gpu.device, wgpu::TextureFormat::Rgba8Unorm);
    let view = TraceViewport {
        origin_ns: ORIGIN,
        duration_ns: 1000,
        extent: EXTENT,
        left: 32,
        row_height: 16,
    };
    let rows = [TraceLaneRows {
        lane: 0,
        first_depth: 0,
        count: 2,
        top: 0,
    }];
    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let black = [0, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    let mut styles = [
        TraceScopeStyle {
            color: u32::from_le_bytes(red),
            visible: 1,
        },
        TraceScopeStyle {
            color: u32::from_le_bytes(green),
            visible: 1,
        },
        TraceScopeStyle {
            color: u32::from_le_bytes(blue),
            visible: 0,
        },
    ];
    geometry.prepare(gpu, &history, view, &rows, &styles)?;
    let output = render(gpu, &geometry, &mut encoder);
    let bytes = pixels(gpu, encoder, &output, &mut history)?;
    assert_eq!(
        pixel(&bytes, 80, 8),
        red,
        "timestamp subtraction across low-word wrap"
    );
    assert_eq!(pixel(&bytes, 36, 24), green, "left-clipped nested interval");
    assert_eq!(
        pixel(&bytes, 16, 8),
        black,
        "lane label area not overwritten"
    );
    assert_eq!(pixel(&bytes, 170, 8), black, "GPU scope filter");
    assert_eq!(pixel(&bytes, 90, 24), black, "no incorrect nested geometry");
    assert_eq!(pixel(&bytes, 80, 16), black, "row separation");
    styles[2].visible = 1;
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    geometry.prepare(
        gpu,
        &history,
        TraceViewport {
            origin_ns: ORIGIN + 200,
            ..view
        },
        &rows,
        &styles,
    )?;
    let output = render(gpu, &geometry, &mut encoder);
    let bytes = pixels(gpu, encoder, &output, &mut history)?;
    assert_eq!(pixel(&bytes, 50, 8), red, "pan only changes view uniforms");
    assert_eq!(
        pixel(&bytes, 125, 8),
        blue,
        "updated scope metadata without rewriting records"
    );
    assert_eq!(
        pixel(&bytes, 36, 24),
        black,
        "old interval clipped after pan"
    );
    history.clear_after_submit();
    gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn direct_trace_geometry_pixels() -> Result<()> {
    let (adapter, device, queue) = device()?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    exercise(gpu, LeasePlacement::Staging)?;
    if LeasePlacement::for_device(&adapter, &device) == LeasePlacement::Shared {
        exercise(gpu, LeasePlacement::Shared)?;
    }
    Ok(())
}
