// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Direct GPU vertex pulling from the retained CPU trace buffers.

use super::TraceHistory;
use crate::{buffer::ResidentBuffer, gpu_work::GpuContext};
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, num::NonZeroU64, ops::Range};
use wgpu::util::DeviceExt;

/// Time and pixel transform for direct interval rendering.
#[derive(Clone, Copy, Debug)]
pub struct TraceViewport {
    /// Earliest visible CPU timestamp.
    pub origin_ns: u64,
    /// Visible nanoseconds.
    pub duration_ns: u64,
    /// Target physical pixel extent.
    pub extent: [u32; 2],
    /// Pixel offset reserved for lane labels.
    pub left: u32,
    /// Physical row height.
    pub row_height: u32,
}

/// Contiguous visible nesting rows in one lane.
#[derive(Clone, Copy, Debug)]
pub struct TraceLaneRows {
    /// Lane identity.
    pub lane: u32,
    /// First displayed depth.
    pub first_depth: u32,
    /// Number of consecutive visible depths.
    pub count: u32,
    /// Pixel y coordinate of the first row.
    pub top: u32,
}

/// GPU-resident callsite appearance; update on registration or filter changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct TraceScopeStyle {
    /// Little-endian packed RGBA.
    pub color: u32,
    /// Nonzero for visible callsites.
    pub visible: u32,
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct ViewUniform {
    origin: [u32; 2],
    end: [u32; 2],
    extent: [f32; 2],
    left: f32,
    row_height: f32,
    scale: f32,
    style_count: u32,
    padding: [u32; 2],
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct LaneUniform {
    top: f32,
    first_depth: u32,
    count: u32,
    padding: u32,
}

const _: () = assert!(size_of::<ViewUniform>() == 48, "trace viewport layout");
const _: () = assert!(size_of::<LaneUniform>() == 16, "trace lane layout");

const fn words(value: u64) -> [u32; 2] {
    let bytes = value.to_le_bytes();
    [
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
    ]
}

const fn buffer_entry(
    binding: u32,
    ty: wgpu::BufferBindingType,
    dynamic: bool,
    size: u64,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: dynamic,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    }
}

#[derive(Debug)]
struct Draw {
    binding: wgpu::BindGroup,
    records: Range<u32>,
    lane_offset: u32,
}

/// Draw retained trace records directly in the host render pass.
///
/// The CPU visits only visible block descriptors and lane layout; it never calculates
/// a rectangle per interval. Bindings are cached for the fixed buffer rings.
#[derive(Debug)]
pub struct TraceGeometry {
    pipeline: wgpu::RenderPipeline,
    global_layout: wgpu::BindGroupLayout,
    interval_layout: wgpu::BindGroupLayout,
    viewport: wgpu::Buffer,
    lanes: ResidentBuffer,
    styles: ResidentBuffer,
    global: Option<wgpu::BindGroup>,
    bindings: HashMap<wgpu::Buffer, wgpu::BindGroup>,
    lane_bytes: Vec<u8>,
    draws: Vec<Draw>,
}

impl TraceGeometry {
    /// Create a directly rendered interval pipeline for the host's target.
    #[must_use = "Retain the geometry renderer across frames"]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let uniform = wgpu::BufferBindingType::Uniform;
        let storage = wgpu::BufferBindingType::Storage { read_only: true };
        let global_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace geometry view and styles"),
            entries: &[
                buffer_entry(0, uniform, false, size_of::<ViewUniform>() as u64),
                buffer_entry(1, uniform, true, size_of::<LaneUniform>() as u64),
                buffer_entry(2, storage, false, size_of::<TraceScopeStyle>() as u64),
            ],
        });
        let interval_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace geometry interval storage"),
            entries: &[buffer_entry(
                0,
                storage,
                false,
                size_of::<super::Interval>() as u64,
            )],
        });
        let viewport = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("trace geometry viewport"),
            contents: bytemuck::bytes_of(&<ViewUniform as bytemuck::Zeroable>::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let pipeline = Self::pipeline(device, format, &global_layout, &interval_layout);
        Self {
            pipeline,
            global_layout,
            interval_layout,
            viewport,
            lanes: ResidentBuffer::new(device, "trace lane rows", wgpu::BufferUsages::UNIFORM),
            styles: ResidentBuffer::new(device, "trace scope styles", wgpu::BufferUsages::STORAGE),
            global: None,
            bindings: HashMap::new(),
            lane_bytes: Vec::new(),
            draws: Vec::new(),
        }
    }

    fn pipeline(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        global: &wgpu::BindGroupLayout,
        intervals: &wgpu::BindGroupLayout,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("direct trace geometry"),
            source: wgpu::ShaderSource::Wgsl(include_str!("geometry.wgsl").into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("direct trace geometry layout"),
            bind_group_layouts: &[Some(global), Some(intervals)],
            immediate_size: 0,
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("direct trace geometry"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    }

    /// Drop cached bindings when replacing the underlying history/rings.
    pub fn reset(&mut self) {
        self.draws.clear();
        self.bindings.clear();
    }

    /// Prepare a viewport and its lane-level draw directory. Call after
    /// ingesting the latest chunks, before encoding the host render pass.
    ///
    /// # Errors
    /// Reports resource or viewport limits.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixels and relative timestamp scale are GPU f32 coordinates."
    )]
    pub fn prepare(
        &mut self,
        gpu: GpuContext<'_>,
        history: &TraceHistory,
        view: TraceViewport,
        rows: &[TraceLaneRows],
        styles: &[TraceScopeStyle],
    ) -> Result<()> {
        self.draws.clear();
        let end = view.origin_ns.saturating_add(view.duration_ns);
        if view.extent.contains(&0)
            || view.left >= view.extent[0]
            || view.row_height == 0
            || end <= view.origin_ns
            || rows.is_empty()
        {
            return Ok(());
        }
        let uniform = ViewUniform {
            origin: words(view.origin_ns),
            end: words(end),
            extent: view.extent.map(|v| v as f32),
            left: view.left as f32,
            row_height: view.row_height as f32,
            scale: (view.extent[0] - view.left) as f32 / (end - view.origin_ns) as f32,
            style_count: u32::try_from(styles.len())?,
            padding: [0; 2],
        };
        gpu.queue
            .write_buffer(&self.viewport, 0, bytemuck::bytes_of(&uniform));
        self.prepare_rows(gpu.device, history, view, end, rows)?;
        self.upload_directory(gpu, styles)?;
        Ok(())
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Lane coordinates are physical GPU pixels."
    )]
    fn prepare_rows(
        &mut self,
        device: &wgpu::Device,
        history: &TraceHistory,
        view: TraceViewport,
        end: u64,
        rows: &[TraceLaneRows],
    ) -> Result<()> {
        let alignment = (device.limits().min_uniform_buffer_offset_alignment as usize)
            .max(size_of::<LaneUniform>());
        let size = alignment
            .checked_mul(rows.len())
            .context("trace lane uniform capacity overflow")?;
        ensure!(
            u64::try_from(size)? <= device.limits().max_buffer_size,
            "trace lane uniform allocation exceeds limit"
        );
        self.lane_bytes.clear();
        self.lane_bytes.resize(size, 0);
        for (index, row) in rows.iter().enumerate() {
            if row.count == 0 || row.top >= view.extent[1] {
                continue;
            }
            let offset = index * alignment;
            let uniform = LaneUniform {
                top: row.top as f32,
                first_depth: row.first_depth,
                count: row.count,
                padding: 0,
            };
            self.lane_bytes[offset..offset + size_of::<LaneUniform>()]
                .copy_from_slice(bytemuck::bytes_of(&uniform));
            let lane_offset = u32::try_from(offset)?;
            for block in history.blocks_for_lane(row.lane).filter(|block| {
                block.bounds[0] < end
                    && block.bounds[1] >= view.origin_ns
                    && block.max_depth >= row.first_depth
            }) {
                let binding = self
                    .bindings
                    .entry(block.buffer.clone())
                    .or_insert_with(|| {
                        device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("trace interval binding"),
                            layout: &self.interval_layout,
                            entries: &[wgpu::BindGroupEntry {
                                binding: 0,
                                resource: block.buffer.as_entire_binding(),
                            }],
                        })
                    });
                self.draws.push(Draw {
                    binding: binding.clone(),
                    records: block.first_record
                        ..block
                            .first_record
                            .checked_add(block.records)
                            .context("trace instance range overflow")?,
                    lane_offset,
                });
            }
        }
        Ok(())
    }

    fn upload_directory(&mut self, gpu: GpuContext<'_>, styles: &[TraceScopeStyle]) -> Result<()> {
        let fallback = TraceScopeStyle {
            color: 0xff9a_9a9a,
            visible: 1,
        };
        let styles = if styles.is_empty() {
            std::slice::from_ref(&fallback)
        } else {
            styles
        };
        let style_bytes = bytemuck::cast_slice(styles);
        ensure!(
            u64::try_from(style_bytes.len())?
                <= gpu.device.limits().max_storage_buffer_binding_size,
            "trace styles exceed storage limit"
        );
        let lanes = self
            .lanes
            .update(gpu.device, gpu.queue, &self.lane_bytes, 0)?;
        let styles = self.styles.update(gpu.device, gpu.queue, style_bytes, 0)?;
        if self.global.is_none() || lanes.reallocated || styles.reallocated {
            self.global =
                Some(gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("trace geometry view and styles"),
                    layout: &self.global_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: self.viewport.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: self.lanes.buffer(),
                                offset: 0,
                                size: NonZeroU64::new(size_of::<LaneUniform>() as u64),
                            }),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: self.styles.buffer(),
                                offset: 0,
                                size:
                                    NonZeroU64::new(
                                        self.styles.buffer().size().min(
                                            gpu.device.limits().max_storage_buffer_binding_size,
                                        ),
                                    ),
                            }),
                        },
                    ],
                }));
        }
        Ok(())
    }

    /// Draw GPU-positioned intervals into the host's existing render pass.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(global) = self.global.as_ref() else {
            return;
        };
        if self.draws.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        for draw in &self.draws {
            pass.set_bind_group(0, global, &[draw.lane_offset]);
            pass.set_bind_group(1, &draw.binding, &[]);
            pass.draw(0..6, draw.records.clone());
        }
    }
}
