// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! A pixel oracle for direct interval vertex pulling, including u64 wrap.

use super::{Result, device_with_features, device_with_trace_arrays, gpu_trace};
use std::{
    num::{NonZeroU32, NonZeroUsize},
    time::Duration,
};
use yarugc_engine::{
    gpu_work::GpuContext,
    readback::PendingMap,
    trace::{
        FrameBoundary, GpuTraceRing, Interval, RecorderConfig, TraceChunk, TraceGeometry,
        TraceGpuView, TraceHistory, TraceHit, TraceLaneRows, TracePick, TraceScene,
        TraceScopeStyle, TraceViewport,
    },
    upload::{LeasePlacement, WriteRing},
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
    let lease = {
        let mut write = ring.try_acquire()?.ok_or("missing mapped slot")?;
        assert!(
            write.append(bytemuck::cast_slice(&records)),
            "fixed trace payload fits"
        );
        write.publish().ok_or("missing published trace")?
    };
    let mut chunks = vec![TraceChunk {
        epoch: 0,
        lane: 0,
        max_depth: 1,
        bounds: [ORIGIN - 100, ORIGIN + 1500],
        records: 4,
        lease,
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
    geometry: &mut TraceGeometry,
    encoder: &mut wgpu::CommandEncoder,
) -> Result<wgpu::Buffer> {
    render_extent(gpu, geometry, encoder, EXTENT)
}

fn render_extent(
    gpu: GpuContext<'_>,
    geometry: &mut TraceGeometry,
    encoder: &mut wgpu::CommandEncoder,
    extent: [u32; 2],
) -> Result<wgpu::Buffer> {
    geometry.encode(gpu, encoder, None)?;
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("direct trace pixel target"),
        size: wgpu::Extent3d {
            width: extent[0],
            height: extent[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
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
        size: u64::from(extent[0] * extent[1] * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &output,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(extent[0] * 4),
                rows_per_image: Some(extent[1]),
            },
        },
        texture.size(),
    );
    Ok(output)
}

fn pixels(
    gpu: GpuContext<'_>,
    encoder: wgpu::CommandEncoder,
    output: &wgpu::Buffer,
    history: &mut TraceHistory,
) -> Result<Vec<u8>> {
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    history.retire_after_submit();
    Ok(PendingMap::begin(output, 0..output.size())?.wait(gpu.device, <[u8]>::to_vec)?)
}

fn pixel(bytes: &[u8], x: usize, y: usize) -> &[u8] {
    pixel_at(bytes, EXTENT[0], x, y)
}

fn pixel_at(bytes: &[u8], width: u32, x: usize, y: usize) -> &[u8] {
    let offset = (y * width as usize + x) * 4;
    &bytes[offset..offset + 4]
}

fn pick(
    gpu: GpuContext<'_>,
    geometry: &mut TraceGeometry,
    point: [u32; 2],
) -> Result<Option<TraceHit>> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let result = geometry.encode_pick(gpu, &mut encoder, point)?;
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    let mut pending = result.begin()?;
    // Only the diagnostic waits; the native view uses nonblocking probes.
    gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
    match pending.try_take()? {
        TracePick::Ready(hit) => Ok(hit),
        TracePick::Pending => Err("unfinished targeted inspection".into()),
    }
}

fn check_cpu_hits(gpu: GpuContext<'_>, geometry: &mut TraceGeometry) -> Result<()> {
    let hit = pick(gpu, geometry, [80, 8])?.ok_or("missing CPU interval")?;
    assert_eq!(
        hit.timestamps,
        [ORIGIN + 100, ORIGIN + 400],
        "exact original timestamps"
    );
    assert_eq!(
        (hit.scope_id, hit.depth, hit.epoch, hit.lane, hit.clock),
        (0, 0, 0, 0, 0),
        "CPU identity"
    );
    let nested = pick(gpu, geometry, [36, 24])?.ok_or("missing clipped CPU interval")?;
    assert_eq!(
        nested.timestamps,
        [ORIGIN - 100, ORIGIN + 50],
        "inspection preserves unclipped interval"
    );
    assert_eq!(nested.depth, 1, "nested depth");
    for point in [[16, 8], [170, 8], [90, 24], [80, 16]] {
        assert!(
            pick(gpu, geometry, point)?.is_none(),
            "filtered or empty pixel"
        );
    }
    Ok(())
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
    geometry.prepare(
        gpu,
        TraceScene {
            history: &history,
            view,
            rows: &rows,
            styles: &styles,
            gpu: None,
        },
    )?;
    let output = render(gpu, &mut geometry, &mut encoder)?;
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
    check_cpu_hits(gpu, &mut geometry)?;
    styles[2].visible = 1;
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    geometry.prepare(
        gpu,
        TraceScene {
            history: &history,
            view: TraceViewport {
                origin_ns: ORIGIN + 200,
                ..view
            },
            rows: &rows,
            styles: &styles,
            gpu: None,
        },
    )?;
    let output = render(gpu, &mut geometry, &mut encoder)?;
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

/// A small physical viewport forces reduction while many exact original
/// records overlap across two retained blocks and two nesting rows.
fn dense_records(epoch: u32, count: u32) -> Vec<Interval> {
    (0..count)
        .map(|index| {
            let start = ((index * 7 + epoch * 3) % 8) * 100;
            let width = if index % 7 == 0 { 350 } else { 40 };
            Interval {
                start_ns: ORIGIN + u64::from(start),
                end_ns: ORIGIN + u64::from(start + width),
                scope_id: (index + epoch) % 3,
                depth: (index / 3) % 2,
            }
        })
        .collect()
}

fn dense_history(
    gpu: GpuContext<'_>,
    placement: LeasePlacement,
    encoder: &mut wgpu::CommandEncoder,
    frames: u32,
    per_frame: u32,
) -> Result<(TraceHistory, WriteRing, Vec<Interval>)> {
    let config = RecorderConfig {
        records_per_slot: NonZeroUsize::new(per_frame as usize + 1).ok_or("slot capacity")?,
        slots_per_lane: NonZeroUsize::new(frames as usize + 2).ok_or("ring capacity")?,
        ..config(placement)
    };
    let mut ring = WriteRing::new(
        gpu.device,
        "dense pixel test source",
        placement,
        wgpu::BufferUsages::STORAGE,
        config.records_per_slot.get() * size_of::<Interval>(),
        config.slots_per_lane,
    )?;
    let mut history = TraceHistory::new(
        gpu.device,
        config,
        NonZeroUsize::new(frames as usize).ok_or("frame capacity")?,
        Duration::from_secs(10),
    )?;
    let mut expected = Vec::new();
    for epoch in 0..frames {
        let count = if epoch.is_multiple_of(2) {
            per_frame - 1
        } else {
            per_frame + 1
        };
        let records = dense_records(epoch, count);
        let lease = {
            let mut write = ring.try_acquire()?.ok_or("missing dense mapped slot")?;
            assert!(
                write.append(bytemuck::cast_slice(&records)),
                "dense payload fits"
            );
            write.publish().ok_or("missing dense published trace")?
        };
        let mut chunks = vec![TraceChunk {
            epoch: u64::from(epoch),
            lane: 0,
            max_depth: 1,
            bounds: [ORIGIN, ORIGIN + 1050],
            records: u32::try_from(records.len())?,
            lease,
        }];
        history.ingest(
            gpu.device,
            encoder,
            FrameBoundary {
                epoch: u64::from(epoch),
                cpu: [
                    ORIGIN + u64::from(epoch) * 1000,
                    ORIGIN + u64::from(epoch + 1) * 1000,
                ],
                omitted: 0,
            },
            &mut chunks,
        )?;
        expected.extend(records);
    }
    Ok((history, ring, expected))
}

fn dense_pixels(gpu: GpuContext<'_>, placement: LeasePlacement) -> Result<()> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let (mut history, _ring, records) = dense_history(gpu, placement, &mut encoder, 2, 256)?;
    let mut geometry = TraceGeometry::new(gpu.device, wgpu::TextureFormat::Rgba8Unorm);
    let view = TraceViewport {
        origin_ns: ORIGIN,
        duration_ns: 800,
        extent: EXTENT,
        left: 248,
        row_height: 16,
    };
    let rows = [TraceLaneRows {
        lane: 0,
        first_depth: 0,
        count: 2,
        top: 0,
    }];
    let styles = [
        TraceScopeStyle {
            color: 0xff00_00ff,
            visible: 1,
        },
        TraceScopeStyle {
            color: 0xff00_ff00,
            visible: 1,
        },
        TraceScopeStyle {
            color: 0xffff_0000,
            visible: 0,
        },
    ];
    geometry.prepare(
        gpu,
        TraceScene {
            history: &history,
            view,
            rows: &rows,
            styles: &styles,
            gpu: None,
        },
    )?;
    let output = render(gpu, &mut geometry, &mut encoder)?;
    assert_eq!(
        geometry.candidate_count(),
        512,
        "all original records retained"
    );
    assert_eq!(
        geometry.instance_count(),
        16,
        "only screen-resolution bars submitted"
    );
    let array_enabled = gpu
        .device
        .limits()
        .max_binding_array_elements_per_shader_stage
        >= 64;
    let expected_dispatches = if placement == LeasePlacement::Staging || array_enabled {
        1
    } else {
        2
    };
    assert_eq!(
        geometry.dispatch_count(),
        expected_dispatches,
        "batch both original blocks without copying their records"
    );
    let bytes = pixels(gpu, encoder, &output, &mut history)?;
    verify_dense_pixels(gpu, &mut geometry, &bytes, &records, &styles)?;
    verify_dense_transitions(
        gpu,
        &mut geometry,
        &mut history,
        view,
        &rows,
        &styles,
        &records,
    )?;

    history.clear_after_submit();
    gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}

fn verify_dense_transitions(
    gpu: GpuContext<'_>,
    geometry: &mut TraceGeometry,
    history: &mut TraceHistory,
    view: TraceViewport,
    rows: &[TraceLaneRows],
    styles: &[TraceScopeStyle],
    records: &[Interval],
) -> Result<()> {
    // A zoomed viewport naturally switches back to exact rectangle drawing.
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    geometry.prepare(
        gpu,
        TraceScene {
            history,
            view: TraceViewport { left: 32, ..view },
            rows,
            styles,
            gpu: None,
        },
    )?;
    let output = render(gpu, geometry, &mut encoder)?;
    assert_eq!(
        geometry.instance_count(),
        512,
        "sparse geometry uses original ordered rectangles"
    );
    let _bytes = pixels(gpu, encoder, &output, history)?;
    let expected = records.iter().enumerate().rev().find(|(_, event)| {
        event.depth == 0
            && event.scope_id != 2
            && event.start_ns <= ORIGIN + 50
            && event.end_ns > ORIGIN + 50
    });
    let hit = pick(gpu, geometry, [46, 8])?;
    assert_eq!(
        hit.map(|hit| (hit.epoch, hit.timestamps, hit.scope_id)),
        expected.map(|(index, event)| (
            u64::from(index >= 255),
            [event.start_ns, event.end_ns],
            event.scope_id
        )),
        "sparse zoom uses its own exact current transform"
    );
    // Empty view invalidates prior dense and sparse winners.
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    geometry.prepare(
        gpu,
        TraceScene {
            history,
            view,
            rows: &[],
            styles,
            gpu: None,
        },
    )?;
    geometry.encode(gpu, &mut encoder, None)?;
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    assert!(
        pick(gpu, geometry, [250, 8])?.is_none(),
        "empty view never selects stale history"
    );

    Ok(())
}

fn verify_dense_pixels(
    gpu: GpuContext<'_>,
    geometry: &mut TraceGeometry,
    bytes: &[u8],
    records: &[Interval],
    styles: &[TraceScopeStyle],
) -> Result<()> {
    for depth in 0..2_u32 {
        for x in 0..8_u32 {
            // Generated event starts are whole pixel coordinates; the short
            // interval is expanded to one pixel, just as in rectangle().
            let timestamp = ORIGIN + u64::from(x) * 100 + 50;
            let expected = records.iter().enumerate().rev().find(|(_, event)| {
                let end = event.end_ns.max(event.start_ns + 100);
                event.depth == depth
                    && event.scope_id != 2
                    && event.start_ns <= timestamp
                    && timestamp < end
            });
            let color = expected.map_or(0xff00_0000, |(_, event)| {
                styles[event.scope_id as usize].color
            });
            assert_eq!(
                pixel(bytes, (248 + x) as usize, (8 + 16 * depth) as usize),
                color.to_le_bytes(),
                "last opaque interval wins at each pixel"
            );
            let hit = pick(gpu, geometry, [248 + x, 8 + 16 * depth])?;
            assert_eq!(
                hit.map(|hit| (hit.epoch, hit.timestamps, hit.scope_id)),
                expected.map(|(index, event)| (
                    u64::from(index >= 255),
                    [event.start_ns, event.end_ns],
                    event.scope_id
                )),
                "reduced pixels still select exact original interval"
            );
        }
    }
    assert_eq!(pixel(bytes, 247, 8), [0, 0, 0, 255], "lane label excluded");
    assert_eq!(pixel(bytes, 250, 16), [0, 0, 0, 255], "row gap preserved");
    for point in [
        [247, 8],
        [250, 16],
        [250, 31],
        [250, 32],
        [256, 8],
        [250, 64],
    ] {
        assert!(
            pick(gpu, geometry, point)?.is_none(),
            "dense query must exclude gaps and offscreen coordinates"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn direct_trace_geometry_pixels() -> Result<()> {
    for arrays in [false, true] {
        let (adapter, device, queue) = device_with_trace_arrays(wgpu::Features::empty(), arrays)?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        exercise(gpu, LeasePlacement::Staging)?;
        dense_pixels(gpu, LeasePlacement::Staging)?;
        if LeasePlacement::for_device(&adapter, &device) == LeasePlacement::Shared {
            exercise(gpu, LeasePlacement::Shared)?;
            dense_pixels(gpu, LeasePlacement::Shared)?;
        }
    }
    Ok(())
}

fn dense_combined(gpu: GpuContext<'_>, placement: LeasePlacement, wide: bool) -> Result<()> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let [frames, per_frame] = if wide { [32, 2048] } else { [2, 256] };
    let extent = if wide { [1280, 96] } else { EXTENT };
    let left = if wide { 300 } else { 248 };
    let row_height = extent[1] / 4;
    let (mut history, _ring, _) = dense_history(gpu, placement, &mut encoder, frames, per_frame)?;
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    history.retire_after_submit();
    let mut ring = GpuTraceRing::new(
        gpu,
        NonZeroU32::new(70).ok_or("GPU history")?,
        NonZeroU32::new(4).ok_or("GPU records")?,
    )?;
    for epoch in 0..70 {
        gpu_trace::capture(gpu, &mut ring, epoch, false)?;
    }
    let records = gpu_trace::readback(gpu, &ring)?;
    let first = ring.frames().next().ok_or("first GPU frame")?;
    let last = ring.frames().next_back().ok_or("last GPU frame")?;
    let start = records[first.summary_record as usize].start_tick;
    let end = records[last.summary_record as usize].end_tick;
    let rows = [TraceLaneRows {
        lane: 0,
        first_depth: 0,
        count: 2,
        top: 0,
    }];
    let view = TraceViewport {
        origin_ns: ORIGIN,
        duration_ns: 800,
        extent,
        left,
        row_height,
    };
    let scene = TraceScene {
        history: &history,
        rows: &rows,
        styles: &[],
        view,
        gpu: Some(TraceGpuView {
            ring: &ring,
            anchor_epoch: first.epoch,
            ticks: [0, i64::try_from(end - start)?.saturating_add(1)],
            frame_only: false,
            first_depth: 0,
            count: 2,
            top: row_height * 2,
        }),
    };
    let mut reference = TraceGeometry::new(gpu.device, wgpu::TextureFormat::Rgba8Unorm);
    let mut dense = TraceGeometry::new(gpu.device, wgpu::TextureFormat::Rgba8Unorm);
    reference.prepare(gpu, scene)?;
    dense.prepare(gpu, scene)?;
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let output = render_extent(gpu, &mut dense, &mut encoder, extent)?;
    assert_eq!(
        dense.instance_count(),
        (extent[0] - left) * 4,
        "combined scene must use screen-space reduction"
    );
    let bytes = pixels(gpu, encoder, &output, &mut history)?;
    for row in 0..4 {
        let y = row * row_height + row_height / 2;
        for index in 0..8 {
            let x = left + index * (extent[0] - left - 1) / 7;
            let expected = pick(gpu, &mut reference, [x, y])?;
            let actual_color = pixel_at(&bytes, extent[0], x as usize, y as usize);
            assert_eq!(
                actual_color,
                if expected.is_some() {
                    [154, 154, 154, 255]
                } else {
                    [0, 0, 0, 255]
                },
                "render oracle placement={placement:?}, point=({x},{y})"
            );
            assert_eq!(
                pick(gpu, &mut dense, [x, y])?,
                expected,
                "dense hit must equal scan at ({x},{y}), placement={placement:?}"
            );
        }
    }
    history.clear_after_submit();
    gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}

#[test]
#[ignore = "requires GPU timestamp support"]
fn dense_combined_array_and_ring_pixels() -> Result<()> {
    for arrays in [false, true] {
        let (adapter, device, queue) = device_with_trace_arrays(
            wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
            arrays,
        )?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        eprintln!(
            "TRACE_GPU_CONTRACT adapter={} placement={:?} array_limit={}",
            adapter.get_info().name,
            LeasePlacement::for_device(&adapter, &device),
            device.limits().max_binding_array_elements_per_shader_stage
        );
        dense_combined(gpu, LeasePlacement::Staging, false)?;
        dense_combined(gpu, LeasePlacement::Staging, true)?;
        if LeasePlacement::for_device(&adapter, &device) == LeasePlacement::Shared {
            dense_combined(gpu, LeasePlacement::Shared, false)?;
            dense_combined(gpu, LeasePlacement::Shared, true)?;
        }
    }
    Ok(())
}

fn combined_pixels(
    gpu: GpuContext<'_>,
    geometry: &mut TraceGeometry,
    history: &mut TraceHistory,
    source: TraceGpuView<'_>,
    styles: &[TraceScopeStyle],
) -> Result<Vec<u8>> {
    let rows = [TraceLaneRows {
        lane: 0,
        first_depth: 0,
        count: 2,
        top: 0,
    }];
    let view = TraceViewport {
        origin_ns: ORIGIN,
        duration_ns: 1000,
        extent: EXTENT,
        left: 32,
        row_height: 16,
    };
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    geometry.prepare(
        gpu,
        TraceScene {
            history,
            view,
            rows: &rows,
            styles,
            gpu: Some(source),
        },
    )?;
    let output = render(gpu, geometry, &mut encoder)?;
    pixels(gpu, encoder, &output, history)
}

#[test]
#[ignore = "requires GPU timestamp support"]
fn combined_cpu_gpu_geometry_pixels() -> Result<()> {
    let (_, device, queue) = device_with_features(
        wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
    )?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let (mut history, _ring) = history(gpu, LeasePlacement::Staging, &mut encoder)?;
    let _ = yarugc_engine::upload::submit_commands(&queue, [encoder.finish()])?;
    history.retire_after_submit();
    let mut ring = GpuTraceRing::new(
        gpu,
        NonZeroU32::new(2).unwrap_or(NonZeroU32::MIN),
        NonZeroU32::new(4).unwrap_or(NonZeroU32::MIN),
    )?;
    gpu_trace::capture(gpu, &mut ring, 0, false)?;
    gpu_trace::capture(gpu, &mut ring, 1, false)?;
    // The test alone reads the actual ticks to choose a deterministic view.
    // The production shader loads the absolute anchor from GPU storage.
    let records = gpu_trace::readback(gpu, &ring)?;
    let earlier = ring.frames().next().ok_or("missing earlier GPU frame")?;
    let latest = ring
        .frames()
        .next_back()
        .ok_or("missing latest GPU frame")?;
    let first = records[earlier.summary_record as usize];
    let last = records[latest.summary_record as usize];
    assert!(
        first.end_tick <= last.start_tick,
        "queue-ordered GPU frame timestamps"
    );
    let offset = |tick: u64| i64::try_from(i128::from(tick) - i128::from(last.start_tick));
    let live_ticks = [0, offset(last.end_tick)?.saturating_add(1)];
    let earlier_ticks = [
        offset(first.start_tick)?,
        offset(first.end_tick)?.saturating_add(1),
    ];
    let red = [255, 0, 0, 255];
    let yellow = [255, 255, 0, 255];
    let black = [0, 0, 0, 255];
    // Synthetic CPU scopes use IDs 0..2. The real GPU site IDs may
    // overlap those IDs in this test process; use an independent CPU
    // pixel witness and choose a shared metadata style for all records.
    let max_id = records
        .iter()
        .filter(|event| event.depth != u32::MAX)
        .map(|event| event.scope_id)
        .max()
        .unwrap_or(2)
        .max(2);
    let mut styles = vec![
        TraceScopeStyle {
            color: u32::from_le_bytes(yellow),
            visible: 1
        };
        max_id as usize + 1
    ];
    let mut geometry = TraceGeometry::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let source = TraceGpuView {
        ring: &ring,
        anchor_epoch: latest.epoch,
        ticks: live_ticks,
        frame_only: true,
        first_depth: 0,
        count: 2,
        top: 32,
    };
    let start = latest.first_record as usize;
    verify_combined_pixels(
        gpu,
        &mut geometry,
        &mut history,
        source,
        &styles,
        &records[start..start + latest.records as usize],
    )?;
    let bytes = combined_pixels(
        gpu,
        &mut geometry,
        &mut history,
        TraceGpuView {
            ticks: earlier_ticks,
            frame_only: false,
            ..source
        },
        &styles,
    )?;
    assert_eq!(
        pixel(&bytes, 32, 40),
        yellow,
        "negative relative device-clock offsets render earlier frames"
    );
    styles.fill(TraceScopeStyle {
        color: u32::from_le_bytes(red),
        visible: 0,
    });
    let bytes = combined_pixels(gpu, &mut geometry, &mut history, source, &styles)?;
    assert_eq!(pixel(&bytes, 80, 8), black, "CPU filter");
    assert_eq!(pixel(&bytes, 32, 40), black, "GPU filter uses same styles");
    history.clear_after_submit();
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}

fn verify_combined_pixels(
    gpu: GpuContext<'_>,
    geometry: &mut TraceGeometry,
    history: &mut TraceHistory,
    source: TraceGpuView<'_>,
    styles: &[TraceScopeStyle],
    records: &[yarugc_engine::trace::GpuInterval],
) -> Result<()> {
    let bytes = combined_pixels(gpu, geometry, history, source, styles)?;
    assert_eq!(
        pixel(&bytes, 80, 8),
        [255, 255, 0, 255],
        "CPU intervals drawn with shared metadata"
    );
    assert_eq!(
        pixel(&bytes, 32, 40),
        [255, 255, 0, 255],
        "GPU anchor loaded directly from summary"
    );
    assert_eq!(
        pixel(&bytes, 16, 40),
        [0, 0, 0, 255],
        "GPU lane label region not overwritten"
    );
    let hit = pick(gpu, geometry, [32, 40])?.ok_or("missing GPU interval")?;
    assert_eq!(
        (hit.epoch, hit.clock),
        (source.anchor_epoch, 1),
        "GPU clock identity"
    );
    assert!(
        records.iter().any(|event| {
            [event.start_tick, event.end_tick] == hit.timestamps
                && event.scope_id == hit.scope_id
                && event.depth == hit.depth
        }),
        "targeted result is an exact native query pair"
    );
    Ok(())
}
