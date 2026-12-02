// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-only geometry and label preparation from resident trace records.

pub(super) mod batch;
mod dense_pick;
mod pick;
mod pixels;
mod prepare;
pub use pick::{PendingTraceHit, RecordedTraceHit, TraceHit, TracePick};
pub use prepare::{TraceGlyphRange, TraceLabelOutput, TraceLabels};

use super::{GpuTraceRing, TraceHistory};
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

/// Independent GPU clock viewport, relative to a retained GPU frame.
#[derive(Clone, Copy, Debug)]
pub struct TraceGpuView<'a> {
    /// Resident device timestamp ring.
    pub ring: &'a GpuTraceRing,
    /// Host frame whose GPU minimum timestamp anchors this view.
    pub anchor_epoch: u64,
    /// Signed tick offsets from the GPU anchor, in increasing order.
    /// The caller uses the device timestamp period to match the CPU zoom.
    pub ticks: [i64; 2],
    /// Draw only the selected frame when frame-locked.
    pub frame_only: bool,
    /// First displayed GPU nesting depth.
    pub first_depth: u32,
    /// Number of displayed GPU nesting rows.
    pub count: u32,
    /// Pixel y coordinate of the first row.
    pub top: u32,
}

/// Complete metadata-only scene for the direct trace pass.
#[derive(Clone, Copy, Debug)]
pub struct TraceScene<'a> {
    /// CPU trace history.
    pub history: &'a TraceHistory,
    /// Physical viewport and CPU time domain.
    pub view: TraceViewport,
    /// Visible CPU lanes and depths.
    pub rows: &'a [TraceLaneRows],
    /// Scope metadata shared by CPU and GPU.
    pub styles: &'a [TraceScopeStyle],
    /// Independent GPU timestamp lane, if available.
    pub gpu: Option<TraceGpuView<'a>>,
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
    gpu_origin: [u32; 2],
    gpu_end: [u32; 2],
    gpu_scale: f32,
    gpu_anchor: u32,
    gpu_enabled: u32,
    gpu_padding: u32,
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct LaneUniform {
    top: f32,
    first_depth: u32,
    count: u32,
    clock: u32,
}

const _: () = assert!(size_of::<ViewUniform>() == 80, "trace viewport layout");
const _: () = assert!(size_of::<LaneUniform>() == 16, "trace lane layout");

const fn words(value: u64) -> [u32; 2] {
    let bytes = value.to_le_bytes();
    [
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
    ]
}

const fn uniform_binding<T>(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer,
            offset: 0,
            size: NonZeroU64::new(size_of::<T>() as u64),
        }),
    }
}

const fn buffer_entry(
    binding: u32,
    ty: wgpu::BufferBindingType,
    dynamic: bool,
    size: u64,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: dynamic,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    }
}

#[derive(Clone, Copy, Debug)]
struct DrawLocation {
    epoch: u64,
    lane: u32,
    cpu_bounds: Option<[u64; 2]>,
}

#[derive(Debug)]
struct Draw {
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
    records: Range<u32>,
    lane_offset: u32,
    location: DrawLocation,
}

/// Prepare and draw retained trace records on the host GPU.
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
    prepared: Option<prepare::Prepared>,
    pixel_grid: pixels::Grid,
    ready: bool,
    picker: Option<pick::Picker>,
    extent: [f32; 2],
    left: f32,
    row_height: f32,
    cpu_view: Option<TraceViewport>,
}

impl TraceGeometry {
    /// Create an interval pipeline for the host's render target.
    #[must_use = "Retain the geometry renderer across frames"]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let uniform = wgpu::BufferBindingType::Uniform;
        let storage = wgpu::BufferBindingType::Storage { read_only: true };
        let stages = wgpu::ShaderStages::COMPUTE;
        let global_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace geometry view and styles"),
            entries: &[
                buffer_entry(0, uniform, false, size_of::<ViewUniform>() as u64, stages),
                buffer_entry(1, uniform, true, size_of::<LaneUniform>() as u64, stages),
                buffer_entry(
                    2,
                    storage,
                    false,
                    size_of::<TraceScopeStyle>() as u64,
                    stages,
                ),
            ],
        });
        let interval_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace geometry interval storage"),
            entries: &[buffer_entry(
                0,
                storage,
                false,
                size_of::<super::Interval>() as u64,
                stages,
            )],
        });
        let viewport = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("trace geometry viewport"),
            contents: bytemuck::bytes_of(&<ViewUniform as bytemuck::Zeroable>::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let pipeline = Self::pipeline(device, format);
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
            prepared: None,
            pixel_grid: pixels::Grid::default(),
            ready: false,
            picker: None,
            extent: [0.0; 2],
            left: 0.0,
            row_height: 0.0,
            cpu_view: None,
        }
    }

    fn pipeline(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("direct trace geometry"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("geometry.wgsl"),
                    "\n",
                    include_str!("interval_single.wgsl")
                )
                .into(),
            ),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("direct trace geometry layout"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("direct trace geometry"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: prepare::RECT_BYTES,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Uint32],
                })],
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
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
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
        self.prepared = None;
        self.ready = false;
        self.picker = None;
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
    pub fn prepare(&mut self, gpu: GpuContext<'_>, scene: TraceScene<'_>) -> Result<()> {
        self.draws.clear();
        self.ready = false;
        self.pixel_grid = pixels::Grid::default();
        self.cpu_view = None;
        let TraceScene {
            history,
            view,
            rows,
            styles,
            gpu: device_view,
        } = scene;
        self.extent = view.extent.map(|v| v as f32);
        self.left = view.left as f32;
        self.row_height = view.row_height as f32;
        let end = view.origin_ns.saturating_add(view.duration_ns);
        if view.extent.contains(&0)
            || view.left >= view.extent[0]
            || view.row_height == 0
            || view.duration_ns == 0
        {
            return Ok(());
        }
        self.cpu_view = Some(view);
        let width = (view.extent[0] - view.left) as f32;
        let mut uniform = ViewUniform {
            origin: words(view.origin_ns),
            end: words(end),
            extent: view.extent.map(|v| v as f32),
            left: view.left as f32,
            row_height: view.row_height as f32,
            scale: width / (end - view.origin_ns).max(1) as f32,
            style_count: u32::try_from(styles.len())?,
            padding: [0; 2],
            gpu_origin: [0; 2],
            gpu_end: [0; 2],
            gpu_scale: 0.0,
            gpu_anchor: 0,
            gpu_enabled: 0,
            gpu_padding: 0,
        };
        let alignment = (gpu.device.limits().min_uniform_buffer_offset_alignment as usize)
            .max(size_of::<LaneUniform>());
        let count = rows
            .len()
            .checked_add(usize::from(device_view.is_some()))
            .context("trace lane count overflow")?;
        let size = alignment
            .checked_mul(count)
            .context("trace lane uniform capacity overflow")?;
        ensure!(
            u64::try_from(size)? <= gpu.device.limits().max_buffer_size,
            "trace lane uniform allocation exceeds limit"
        );
        self.lane_bytes.clear();
        self.lane_bytes.resize(size, 0);
        if end > view.origin_ns {
            self.prepare_rows(gpu.device, history, view, end, rows, alignment)?;
        }
        if let Some(device_view) = device_view {
            self.prepare_gpu_row(
                gpu.device,
                view,
                device_view,
                rows.len() * alignment,
                &mut uniform,
            )?;
        }
        if self.draws.is_empty() {
            return Ok(());
        }
        gpu.queue
            .write_buffer(&self.viewport, 0, bytemuck::bytes_of(&uniform));
        self.upload_directory(gpu, styles)?;
        self.pixel_grid = pixels::Grid::plan(
            view,
            rows,
            device_view,
            styles,
            self.candidate_count(),
            &gpu.device.limits(),
        );
        Ok(())
    }

    fn compute_pipeline(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        intervals: &wgpu::BindGroupLayout,
        label: &'static str,
        source: &'static str,
        entry: &'static str,
    ) -> wgpu::ComputePipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &[Some(&self.global_layout), Some(intervals), Some(layout)],
            immediate_size: 0,
        });
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(label),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        })
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical lane coordinates use the shader's f32 pixel transform."
    )]
    fn row_contains(&self, offset: u32, y: f32) -> bool {
        let offset = offset as usize;
        let row: LaneUniform = bytemuck::pod_read_unaligned(
            &self.lane_bytes[offset..offset + size_of::<LaneUniform>()],
        );
        y >= row.top && y < (row.count as f32).mul_add(self.row_height, row.top)
    }

    fn set_row(&mut self, offset: usize, row: LaneUniform) -> Result<u32> {
        self.lane_bytes[offset..offset + size_of::<LaneUniform>()]
            .copy_from_slice(bytemuck::bytes_of(&row));
        Ok(u32::try_from(offset)?)
    }

    fn add_draw(
        &mut self,
        device: &wgpu::Device,
        buffer: &wgpu::Buffer,
        records: Range<u32>,
        lane_offset: u32,
        location: DrawLocation,
    ) {
        let binding = self.bindings.entry(buffer.clone()).or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("trace interval binding"),
                layout: &self.interval_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            })
        });
        self.draws.push(Draw {
            buffer: buffer.clone(),
            binding: binding.clone(),
            records,
            lane_offset,
            location,
        });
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
        alignment: usize,
    ) -> Result<()> {
        for (index, row) in rows.iter().enumerate() {
            if row.count == 0 || row.top >= view.extent[1] {
                continue;
            }
            let lane_offset = self.set_row(
                index * alignment,
                LaneUniform {
                    top: row.top as f32,
                    first_depth: row.first_depth,
                    count: row.count,
                    clock: 0,
                },
            )?;
            for block in history
                .blocks_in_time(row.lane, [view.origin_ns, end])
                .filter(|block| block.max_depth >= row.first_depth)
            {
                self.add_draw(
                    device,
                    block.buffer,
                    block.first_record
                        ..block
                            .first_record
                            .checked_add(block.records)
                            .context("trace instance range overflow")?,
                    lane_offset,
                    DrawLocation {
                        epoch: block.epoch,
                        lane: row.lane,
                        cpu_bounds: Some(block.bounds),
                    },
                );
            }
        }
        Ok(())
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Only relative tick differences and physical pixel coordinates become f32."
    )]
    fn prepare_gpu_row(
        &mut self,
        device: &wgpu::Device,
        view: TraceViewport,
        source: TraceGpuView<'_>,
        offset: usize,
        uniform: &mut ViewUniform,
    ) -> Result<()> {
        let Some(anchor) = source
            .ring
            .frame(source.anchor_epoch)
            .filter(|frame| frame.records != 0)
        else {
            return Ok(());
        };
        if source.count == 0 || source.top >= view.extent[1] || source.ticks[1] <= source.ticks[0] {
            return Ok(());
        }
        // Signed offsets let a panned view include earlier GPU frames without
        // requiring a CPU readback of any absolute device timestamp.
        uniform.gpu_origin = words(u64::from_le_bytes(source.ticks[0].to_le_bytes()));
        uniform.gpu_end = words(u64::from_le_bytes(source.ticks[1].to_le_bytes()));
        uniform.gpu_scale =
            (view.extent[0] - view.left) as f32 / source.ticks[1].abs_diff(source.ticks[0]) as f32;
        uniform.gpu_anchor = anchor.summary_record;
        uniform.gpu_enabled = 1;
        let lane_offset = self.set_row(
            offset,
            LaneUniform {
                top: source.top as f32,
                first_depth: source.first_depth,
                count: source.count,
                clock: 1,
            },
        )?;
        let mut add = |block: super::GpuTraceBlock| -> Result<()> {
            if block.records == 0 || block.max_depth < source.first_depth {
                return Ok(());
            }
            self.add_draw(
                device,
                source.ring.buffer(),
                block.first_record
                    ..block
                        .first_record
                        .checked_add(block.records)
                        .context("GPU trace instance range overflow")?,
                lane_offset,
                DrawLocation {
                    epoch: block.epoch,
                    lane: 0,
                    cpu_bounds: None,
                },
            );
            Ok(())
        };
        if source.frame_only {
            add(anchor)?;
        } else {
            for block in source.ring.frames() {
                add(block)?;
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
                        uniform_binding::<LaneUniform>(1, self.lanes.buffer()),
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

    /// Prepare all visible bar instances and optional shared-atlas glyphs.
    ///
    /// The same GPU invocation computes exact clipping once for both outputs.
    /// Sparse views retain ordered rectangles. Dense opaque, row-aligned
    /// views reduce overlapping bars to deterministic physical pixel winners.
    /// Both preserve original event identity for exact picking.
    /// Call after updating the viewport and before drawing; unchanged views
    /// retain their prepared GPU geometry. Glyph metadata remains append-only
    /// until the renderer is reset.
    ///
    /// # Errors
    /// Device limits, invalid output or buffer allocation failure.
    pub fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
        labels: Option<TraceLabels<'_>>,
    ) -> Result<()> {
        self.ready = false;
        if self.draws.is_empty() {
            self.ready = true;
            return Ok(());
        }
        let mut prepared = self
            .prepared
            .take()
            .unwrap_or_else(|| prepare::Prepared::new(gpu.device, self));
        let result = prepared.encode(gpu, self, encoder, labels);
        if result.is_err() {
            prepared.invalidate_bindings();
        }
        self.prepared = Some(prepared);
        self.ready = result.is_ok();
        result
    }

    /// Pick one exact interval from the prepared view using GPU geometry.
    /// The pointer must be in physical pixels. Submit the containing encoder
    /// before mapping the 48-byte result; ordinary rendering does not read
    /// or decode the retained interval buffers.
    ///
    /// # Errors
    /// Inspection resources exceed device limits.
    pub fn encode_pick(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
        point: [u32; 2],
    ) -> Result<RecordedTraceHit> {
        if self.ready
            && !self.draws.is_empty()
            && let Some(mut prepared) = self.prepared.take()
        {
            let result = prepared.encode_dense_pick(gpu, self, encoder, point);
            self.prepared = Some(prepared);
            if let Some(hit) = result? {
                return Ok(hit);
            }
        }
        let mut picker = self
            .picker
            .take()
            .unwrap_or_else(|| pick::Picker::new(gpu.device, self));
        let result = picker.encode(gpu, self, encoder, point);
        self.picker = Some(picker);
        result
    }

    /// Number of submitted interval candidates before GPU clipping.
    #[must_use = "Use candidate count for diagnostics"]
    pub fn candidate_count(&self) -> u32 {
        self.draws
            .iter()
            .map(|draw| draw.records.end - draw.records.start)
            .fold(0, u32::saturating_add)
    }

    /// Compute dispatch count used for current interval preparation.
    #[must_use = "Use dispatch count to measure command batching"]
    pub fn dispatch_count(&self) -> usize {
        if self.draws.is_empty() || !self.ready {
            return 0;
        }
        self.prepared
            .as_ref()
            .map_or(0, prepare::Prepared::dispatch_count)
    }

    /// Number of rectangle instances submitted after screen-space reduction.
    #[must_use = "Use the actual draw count for diagnostics"]
    pub fn instance_count(&self) -> u32 {
        if self.draws.is_empty() || !self.ready {
            return 0;
        }
        self.prepared
            .as_ref()
            .map_or(0, prepare::Prepared::instance_count)
    }

    /// Draw prepared GPU intervals into the host's existing render pass.
    ///
    /// # Panics
    /// A nonempty viewport must be encoded before drawing.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.draws.is_empty() {
            return;
        }
        assert!(self.ready, "encode prepared trace geometry before drawing");
        if let Some(prepared) = &self.prepared {
            pass.set_pipeline(&self.pipeline);
            prepared.draw(pass);
        }
    }
}
