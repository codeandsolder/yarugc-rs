// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! End-to-end pixel contract for GPU-generated labels and the shared atlas.

#![recursion_limit = "256"]

use anyhow::{Context, Result};
use std::{
    num::{NonZeroU32, NonZeroUsize},
    sync::Arc,
    time::Duration,
};
use yarugc::{
    GpuTextBatch, ReadoutRenderer, ReadoutStyle, TextRunBatch,
    imaging::texture_render::{Backend, Renderer},
};
use yarugc_engine::{
    gpu_work::GpuContext,
    readback::PendingMap,
    trace::{
        FrameBoundary, Interval, RecorderConfig, TraceChunk, TraceGeometry, TraceGlyphRange,
        TraceHistory, TraceLabelOutput, TraceLabels, TraceLaneRows, TraceScene, TraceScopeStyle,
        TraceViewport,
    },
    upload::{LeasePlacement, WriteRing},
};

const EXTENT: [u32; 2] = [256, 64];
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const TEXT: &str = "GPU scope A B";
const COLOR: [u8; 4] = [235, 248, 255, 255];

fn device() -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let (device, queue) = pollster::block_on(
        yarugc_engine::device::DeviceRequest {
            optional_capabilities: vec![LeasePlacement::CAPABILITY],
            ..Default::default()
        }
        .open(&adapter),
    )?;
    Ok((adapter, device, queue))
}

fn fixture(gpu: GpuContext<'_>, placement: LeasePlacement) -> Result<(TraceHistory, WriteRing)> {
    let slots = NonZeroUsize::new(4).context("fixture slots")?;
    let config = RecorderConfig {
        records_per_slot: NonZeroUsize::new(2).context("fixture capacity")?,
        slots_per_lane: slots,
        max_lanes: NonZeroUsize::MIN,
        placement,
    };
    let mut ring = WriteRing::new(
        gpu.device,
        "label fixture",
        placement,
        wgpu::BufferUsages::STORAGE,
        2 * size_of::<Interval>(),
        slots,
    )?;
    let published = {
        let mut lease = ring.try_acquire()?.context("fixture lease")?;
        // The first event is visible; the second uses a filtered scope.
        for (scope_id, depth) in [(0, 0), (1, 1)] {
            anyhow::ensure!(
                lease.push(&Interval {
                    start_ns: 100,
                    end_ns: 900,
                    scope_id,
                    depth
                }),
                "fixture overflow"
            );
        }
        lease.publish().context("fixture publication")?
    };
    let mut chunks = vec![TraceChunk {
        epoch: 0,
        lane: 0,
        max_depth: 1,
        bounds: [100, 900],
        records: 2,
        lease: published,
    }];
    let mut history = TraceHistory::new(
        gpu.device,
        config,
        NonZeroUsize::new(2).context("retention")?,
        Duration::from_secs(10),
    )?;
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    history.ingest(
        gpu.device,
        &mut encoder,
        FrameBoundary {
            epoch: 0,
            cpu: [0, 1000],
            omitted: 0,
        },
        &mut chunks,
    )?;
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    history.retire_after_submit();
    Ok((history, ring))
}

fn render(
    gpu: GpuContext<'_>,
    mut encoder: wgpu::CommandEncoder,
    draw: impl FnOnce(&mut wgpu::RenderPass<'_>),
) -> Result<Vec<u8>> {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("atlas label contract"),
        size: wgpu::Extent3d {
            width: EXTENT[0],
            height: EXTENT[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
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
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        draw(&mut pass);
    }
    let output = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("label diagnostic pixels"),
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
    let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
    Ok(PendingMap::begin(&output, 0..output.size())?.wait(gpu.device, <[u8]>::to_vec)?)
}

fn reference(gpu: GpuContext<'_>, runs: &mut TextRunBatch, label: &str) -> Result<Vec<u8>> {
    runs.begin(EXTENT);
    // Exact oracle: x=ceil(32+224*0.1+3)=58, right=32+224*0.9-2.
    runs.text([58.0, 1.0, 231.6, 31.0], label, COLOR)?;
    runs.prepare()?;
    let encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    render(gpu, encoder, |pass| runs.draw(pass))
}

struct Labels {
    geometry: TraceGeometry,
    batch: GpuTextBatch,
    ranges: Vec<TraceGlyphRange>,
    ids: Vec<u32>,
}

impl Labels {
    fn new(gpu: GpuContext<'_>, readouts: &ReadoutRenderer, capacity: u32) -> Result<Self> {
        let batch = readouts
            .generated_text(FORMAT, NonZeroU32::new(capacity).context("label capacity")?)?;
        let mut ids = Vec::new();
        batch.append_glyph_ids(TEXT, &mut ids);
        let range = TraceGlyphRange {
            offset: 0,
            count: u32::try_from(ids.len())?,
        };
        Ok(Self {
            geometry: TraceGeometry::new(gpu.device, FORMAT),
            batch,
            ranges: vec![range; 2],
            ids,
        })
    }

    fn pixels(
        &mut self,
        gpu: GpuContext<'_>,
        history: &TraceHistory,
        visible: bool,
    ) -> Result<Vec<u8>> {
        let view = TraceViewport {
            origin_ns: 0,
            duration_ns: 1000,
            extent: EXTENT,
            left: 32,
            row_height: 32,
        };
        let rows = [TraceLaneRows {
            lane: 0,
            first_depth: 0,
            count: 2,
            top: 0,
        }];
        let styles = [
            TraceScopeStyle {
                color: u32::MAX,
                visible: u32::from(visible),
            },
            TraceScopeStyle {
                color: u32::MAX,
                visible: 0,
            },
        ];
        self.geometry.prepare(
            gpu,
            TraceScene {
                history,
                view,
                rows: &rows,
                styles: &styles,
                gpu: None,
            },
        )?;
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let target = self.batch.begin(&mut encoder, EXTENT)?;
        self.geometry.encode(
            gpu,
            &mut encoder,
            Some(TraceLabels {
                ranges: &self.ranges,
                ids: &self.ids,
                output: TraceLabelOutput {
                    cells: target.cells,
                    arguments: target.arguments,
                    capacity: target.capacity,
                    cell_size: target.cell_size,
                    color: u32::from_le_bytes(COLOR),
                },
            }),
        )?;
        render(gpu, encoder, |pass| self.batch.draw(pass))
    }
}

fn exercise(
    gpu: GpuContext<'_>,
    placement: LeasePlacement,
    readouts: &ReadoutRenderer,
) -> Result<()> {
    let (mut history, _ring) = fixture(gpu, placement)?;
    let mut runs = readouts.text_runs(FORMAT)?;
    let expected = reference(gpu, &mut runs, TEXT)?;
    assert!(
        expected.iter().any(|&byte| byte != 0),
        "reference glyphs are visible"
    );
    let mut generated = Labels::new(gpu, readouts, 128)?;
    assert_eq!(
        generated.pixels(gpu, &history, true)?,
        expected,
        "generated glyphs exactly match the existing atlas path"
    );
    let empty = generated.pixels(gpu, &history, false)?;
    assert!(
        empty.iter().all(|&byte| byte == 0),
        "GPU filter clears the indirect draw count"
    );
    assert_eq!(
        generated.pixels(gpu, &history, true)?,
        expected,
        "repeated publication does not expose stale cells"
    );
    let mut small = Labels::new(gpu, readouts, 2)?;
    assert_eq!(
        small.pixels(gpu, &history, true)?,
        empty,
        "bounded output rejects a run that does not fit"
    );
    history.clear_after_submit();
    gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn gpu_generated_labels_match_shared_atlas() -> Result<()> {
    let (adapter, device, queue) = device()?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let mut imaging = Renderer::new(Backend::VelloHybrid)?;
    let font = peniko::FontData::new(
        peniko::Blob::new(Arc::new(include_bytes!(
            "../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf"
        ))),
        0,
    );
    let readouts = ReadoutRenderer::new(
        &mut imaging,
        &device,
        &queue,
        &font,
        ReadoutStyle {
            font_size: 14.0,
            advance: Some(12.0),
            hint: true,
            normalized_coords: &[],
        },
        ' '..='~',
    )?;
    exercise(gpu, LeasePlacement::Staging, &readouts)?;
    if LeasePlacement::for_device(&adapter, &device) == LeasePlacement::Shared {
        exercise(gpu, LeasePlacement::Shared, &readouts)?;
    }
    Ok(())
}
