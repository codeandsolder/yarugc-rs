// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use super::{Clock, DisplayRange, FrameSummary, GpuFrame, History, Span};
use crate::buffer::{BufferUpdate, ResidentBuffer};
use std::collections::BTreeSet;

/// Visible origin and optional frame clipping for one time domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockView {
    /// Start timestamp in nanoseconds.
    pub origin: u64,
    /// Optional clipping to the selected host frame.
    pub clip: Option<[u64; 2]>,
}

/// Two independent clock domains currently supported by the native capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockViews {
    /// CPU clock, when present.
    pub cpu: Option<ClockView>,
    /// Independent GPU clock, when available.
    pub gpu: Option<ClockView>,
}

impl ClockViews {
    /// Retrieve the viewport for this time domain.
    #[must_use = "Use the requested clock viewport."]
    pub const fn get(&self, clock: Clock) -> Option<ClockView> {
        match clock {
            Clock::Cpu => self.cpu,
            Clock::Gpu => self.gpu,
        }
    }

    /// Mutate each present domain without allocating.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut ClockView> {
        self.cpu.iter_mut().chain(self.gpu.iter_mut())
    }
}

/// Independently positioned clock domains sharing a horizontal time scale.
/// CPU and uncalibrated GPU clocks must use separate origins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineView {
    /// Clock origins and optional per-domain clipping.
    pub clocks: ClockViews,
    /// Host frame selected in the overview strip.
    pub frame: Option<u64>,
    /// Visible duration in nanoseconds (zero renders no events).
    pub duration: u64,
    /// Physical output dimensions.
    pub extent: [u32; 2],
    /// Width reserved for the host's lane labels.
    pub label_width: u32,
    /// Physical row height.
    pub row_height: u32,
    /// Physical height of the timeline ruler and control header.
    pub header_height: u32,
    /// First visible flattened row.
    pub first_row: usize,
    /// Collapsed lane indices; show only the first depth.
    pub collapsed: BTreeSet<usize>,
    /// Case-sensitive event name substring filter.
    pub filter: String,
    /// Highlight a selected retained event.
    pub selected: Option<(usize, Span)>,
}

/// One visible nesting row, shared by rendering, labels and hit testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimelineRow {
    /// Index into history lanes.
    pub lane: usize,
    /// Nesting depth within the lane.
    pub depth: u16,
    /// Physical row start.
    pub y: u32,
}

impl TimelineView {
    /// Number of flattened nesting rows, before vertical clipping.
    #[must_use = "Use the row count result."]
    pub fn row_count(&self, history: &History) -> usize {
        history
            .lanes()
            .iter()
            .enumerate()
            .map(|(i, lane)| {
                if self.collapsed.contains(&i) {
                    1
                } else {
                    lane.depths().count().max(1)
                }
            })
            .sum()
    }

    /// Visit only vertically visible rows, including empty registered lanes.
    pub fn rows<'a>(&'a self, history: &'a History) -> impl Iterator<Item = TimelineRow> + 'a {
        history
            .lanes()
            .iter()
            .enumerate()
            .flat_map(|(lane, data)| {
                let empty = data.depths().next().is_none();
                let limit = if self.collapsed.contains(&lane) {
                    1
                } else {
                    usize::MAX
                };
                data.depths()
                    .chain(empty.then_some(0))
                    .take(limit)
                    .map(move |depth| (lane, depth))
            })
            .skip(self.first_row)
            .take(
                usize::try_from(
                    self.extent[1]
                        .saturating_sub(self.header_height)
                        .div_ceil(self.row_height.max(1)),
                )
                .unwrap_or(0),
            )
            .enumerate()
            .filter_map(|(index, (lane, depth))| {
                Some(TimelineRow {
                    lane,
                    depth,
                    y: self.header_height.checked_add(
                        u32::try_from(index)
                            .ok()?
                            .checked_mul(self.row_height.max(1))?,
                    )?,
                })
            })
    }

    /// Time offsets for the shared relative ruler, spaced approximately 100 pixels apart.
    pub fn ticks(&self) -> impl Iterator<Item = u64> {
        let count = u64::from(self.extent[0].saturating_sub(self.label_width) / 100).max(1);
        let target = self.duration.div_ceil(count).max(1);
        let power = 10_u64.pow(target.ilog10());
        let step = [1_u64, 2, 5, 10]
            .into_iter()
            .map(|n| power.saturating_mul(n))
            .find(|&n| n >= target)
            .unwrap_or(u64::MAX);
        (0..=self.duration / step).map(move |n| n * step)
    }

    /// Physical x coordinate for a relative ruler offset.
    #[must_use = "Use the tick pixel result."]
    pub fn tick_pixel(&self, offset: u64) -> u32 {
        let width = self.extent[0].saturating_sub(self.label_width);
        let delta = u128::from(offset.min(self.duration)) * u128::from(width)
            / u128::from(self.duration.max(1));
        self.label_width
            .saturating_add(u32::try_from(delta).unwrap_or(u32::MAX))
    }

    /// Number of recent frame columns that fit the overview strip.
    #[must_use = "Use the overview capacity."]
    pub fn overview_capacity(&self) -> usize {
        usize::try_from(self.extent[0].saturating_sub(self.label_width) / 5).unwrap_or(0)
    }

    /// One peak-duration representative per overview column. The entire
    /// retained range is represented, even when it exceeds pixel capacity.
    pub fn overview<'a>(
        &self,
        history: &'a History,
    ) -> impl Iterator<Item = (u32, FrameSummary, bool)> + 'a {
        let capacity = self.overview_capacity();
        let bucket = history.frames().len().div_ceil(capacity.max(1)).max(1);
        let mut frames = history.frames();
        let left = self.label_width;
        let selected = self.frame;
        let mut index = 0_u32;
        std::iter::from_fn(move || {
            if capacity == 0 {
                return None;
            }
            let mut peak = frames.next()?;
            let mut contains_selected = selected == Some(peak.id);
            for frame in frames.by_ref().take(bucket - 1) {
                contains_selected |= selected == Some(frame.id);
                if frame.duration_ns() > peak.duration_ns() {
                    peak = frame;
                }
            }
            let x = left.checked_add(index.checked_mul(5)?)?;
            index = index.checked_add(1)?;
            Some((x, peak, contains_selected))
        })
    }

    /// Resolve a click to the peak frame in that overview column.
    #[must_use = "Use the selected overview frame."]
    pub fn overview_hit(&self, history: &History, x: u32) -> Option<FrameSummary> {
        self.overview(history)
            .find(|(left, _, _)| x >= *left && x - *left < 5)
            .map(|(_, frame, _)| frame)
    }

    /// Intersect a query with the selected frame when frame-locked.
    fn bounds(&self, clock: Clock, start: u64, end: u64) -> Option<[u64; 2]> {
        let [lo, hi] = self.clocks.get(clock)?.clip.unwrap_or([0, u64::MAX]);
        let bounds = [start.max(lo), end.min(hi)];
        (bounds[0] <= bounds[1]).then_some(bounds)
    }

    /// Exact retained interval under a pixel, independent of display LOD.
    #[must_use = "Use the hit result."]
    pub fn hit<'a>(&self, history: &'a History, x: u32, y: u32) -> Option<(usize, &'a Span)> {
        if self.duration == 0 || x < self.label_width || x >= self.extent[0] || y >= self.extent[1]
        {
            return None;
        }
        let row = self
            .rows(history)
            .find(|row| y >= row.y && y - row.y < self.row_height.max(1))?;
        let lane = &history.lanes()[row.lane];
        let origin = self.clocks.get(lane.info().clock)?.origin;
        let width = self.extent[0] - self.label_width;
        let offset = |pixel| {
            u64::try_from(u128::from(pixel) * u128::from(self.duration) / u128::from(width))
                .unwrap_or(u64::MAX)
        };
        let start = origin.saturating_add(offset(x - self.label_width));
        let end = origin.saturating_add(offset(x - self.label_width + 1));
        let [start, end] = self.bounds(lane.info().clock, start, end)?;
        lane.visible(row.depth, start, end)
            .filter(|span| span.name().contains(&self.filter))
            .min_by_key(|span| span.end - span.start)
            .map(|span| (row.lane, span))
    }
}

#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Rect {
    bounds: [f32; 4],
    color: [u8; 4],
}

/// Visible label placement in physical pixels.
#[derive(Clone, Debug)]
pub struct TimelineLabel {
    /// The original trace interval, not an aggregated overview value.
    pub span: Span,
    /// Clipped physical rectangle of this interval.
    pub bounds: [f32; 4],
}

#[derive(Debug)]
struct Geometry {
    instances: Vec<Rect>,
    labels: Vec<TimelineLabel>,
}

impl Geometry {
    const fn new() -> Self {
        Self {
            instances: Vec::new(),
            labels: Vec::new(),
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixels are converted to normalized GPU coordinates."
    )]
    fn rect(&mut self, extent: [u32; 2], bounds: [f32; 4], color: [u8; 4]) {
        let [w, h] = extent.map(|v| v as f32);
        let [x0, y0, x1, y1] = bounds;
        self.instances.push(Rect {
            bounds: [
                2.0 * x0 / w - 1.0,
                1.0 - 2.0 * y0 / h,
                2.0 * x1 / w - 1.0,
                1.0 - 2.0 * y1 / h,
            ],
            color,
        });
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Overview bars use bounded pixel coordinates and frame duration ratios."
    )]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Normalized overview ratios are converted to render coordinates."
    )]
    fn overview(&mut self, history: &History, view: &TimelineView) {
        let bottom = view.header_height.saturating_sub(view.row_height) as f32;
        let row_height = view.row_height as f32;
        let top = bottom - row_height;
        let scale = history
            .frames()
            .map(FrameSummary::duration_ns)
            .max()
            .unwrap_or(1)
            .max(1);
        for (x, frame, selected) in view.overview(history) {
            let ratio = (frame.duration_ns() as f64 / scale as f64) as f32;
            let x = x as f32;
            let color = if selected {
                [250, 231, 141, 255]
            } else if frame.gpu == GpuFrame::Pending {
                [110, 125, 145, 255]
            } else if frame.duration_ns() > 33_333_333 {
                [219, 111, 92, 255]
            } else {
                [72, 179, 155, 255]
            };
            self.rect(
                view.extent,
                [
                    x,
                    ratio.mul_add(-(row_height - 4.0), bottom - 2.0).max(top),
                    x + 4.0,
                    bottom - 2.0,
                ],
                color,
            );
        }
    }

    fn prepare(&mut self, history: &History, view: &TimelineView) {
        self.instances.clear();
        self.labels.clear();
        let [width, height] = view.extent;
        if width <= view.label_width || height == 0 || view.duration == 0 {
            return;
        }
        self.background(history, view);
        self.intervals(history, view);
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixel coordinates enter floating-point rendering."
    )]
    fn background(&mut self, history: &History, view: &TimelineView) {
        let [width, height] = view.extent;
        self.rect(
            view.extent,
            [
                0.0,
                0.0,
                width as f32,
                view.header_height.min(height) as f32,
            ],
            [18, 24, 34, 255],
        );
        self.overview(history, view);
        for row in view.rows(history) {
            let y = row.y as f32;
            let bottom = row.y.saturating_add(view.row_height.max(1)).min(height) as f32;
            let bg = if row.lane % 2 == 0 {
                [24, 31, 42, 255]
            } else {
                [30, 39, 51, 255]
            };
            self.rect(view.extent, [0.0, y, width as f32, bottom], bg);
        }
        for tick in view.ticks() {
            let x = view.tick_pixel(tick) as f32;
            if x < width as f32 {
                self.rect(
                    view.extent,
                    [
                        x,
                        view.header_height.saturating_sub(view.row_height) as f32,
                        x + 1.0,
                        height as f32,
                    ],
                    [65, 77, 94, 255],
                );
            }
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Only viewport-relative nanoseconds and pixels enter floating-point rendering."
    )]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Pixel coordinates are clipped before conversion."
    )]
    #[expect(clippy::cast_sign_loss, reason = "Pixel coordinates are nonnegative.")]
    fn intervals(&mut self, history: &History, view: &TimelineView) {
        let [width, height] = view.extent;
        let timeline_width = width - view.label_width;
        let left = view.label_width as f32;
        for row in view.rows(history) {
            let lane = &history.lanes()[row.lane];
            let y = row.y as f32;
            let bottom = row.y.saturating_add(view.row_height.max(1)).min(height) as f32;
            let Some(ClockView { origin, .. }) = view.clocks.get(lane.info().clock) else {
                continue;
            };
            let Some([start, end]) = view.bounds(
                lane.info().clock,
                origin,
                origin.saturating_add(view.duration),
            ) else {
                continue;
            };
            let scale = f64::from(timeline_width) / view.duration as f64;
            let pixel =
                |ns: u64| (ns.saturating_sub(origin).min(view.duration) as f64 * scale) as f32;
            let mut last_tiny = None;
            for span in lane
                .display(
                    row.depth,
                    DisplayRange {
                        bounds: [start, end],
                        origin,
                        duration: view.duration,
                        pixels: timeline_width,
                        coalesce: view.filter.is_empty() && view.selected.is_none(),
                    },
                )
                .filter(|span| span.name().contains(&view.filter))
            {
                let x0 = pixel(span.start.max(start));
                let x1 = pixel(span.end.min(end));
                if x0 >= timeline_width as f32 {
                    continue;
                }
                // At overview scales one instance per occupied pixel is enough
                // for subpixel intervals; picking still uses the original spans.
                let tiny = x1 - x0 < 1.0;
                let bucket = x0.floor() as u32;
                let selected = view
                    .selected
                    .as_ref()
                    .is_some_and(|(lane, selected)| *lane == row.lane && selected == span);
                if tiny && last_tiny == Some(bucket) && !selected {
                    continue;
                }
                last_tiny = tiny.then_some(bucket);
                let bounds = [
                    left + x0,
                    (y + 1.0).min(bottom),
                    left + x1.max(x0 + 1.0).min(timeline_width as f32),
                    (bottom - 1.0).max(y + 1.0).min(bottom),
                ];
                if selected {
                    self.rect(view.extent, bounds, [250, 231, 141, 255]);
                    if bounds[2] - bounds[0] > 4.0 && bounds[3] - bounds[1] > 4.0 {
                        self.rect(
                            view.extent,
                            [
                                bounds[0] + 2.0,
                                bounds[1] + 2.0,
                                bounds[2] - 2.0,
                                bounds[3] - 2.0,
                            ],
                            span.color().to_le_bytes(),
                        );
                    }
                } else {
                    self.rect(view.extent, bounds, span.color().to_le_bytes());
                }
                if bounds[2] - bounds[0] >= 16.0 {
                    self.labels.push(TimelineLabel {
                        span: span.clone(),
                        bounds,
                    });
                }
            }
        }
    }
}

/// Retained timeline geometry, rendered in one instanced draw with no
/// per-event widgets, texture allocation, bind groups or GPU readback.
#[derive(Debug)]
pub struct TimelineRenderer {
    pipeline: wgpu::RenderPipeline,
    buffer: ResidentBuffer,
    geometry: Geometry,
    prepared: Option<(u64, u64, TimelineView)>,
    count: u32,
    generation: u64,
}

impl TimelineRenderer {
    /// Create a renderer for a host-owned native render target.
    #[must_use = "Use the new result."]
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("profiler timeline"),
            source: wgpu::ShaderSource::Wgsl(include_str!("timeline.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("profiler instanced rectangles"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Rect>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Unorm8x4],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            buffer: ResidentBuffer::new(device, "profiler instances", wgpu::BufferUsages::VERTEX),
            geometry: Geometry::new(),
            prepared: None,
            count: 0,
            generation: 0,
        }
    }

    /// Update the visible geometry, skipping unchanged frames and unchanged
    /// GPU buffer ranges.
    ///
    /// # Errors
    /// Reports instance count or GPU allocation overflow.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        history: &History,
        view: &TimelineView,
    ) -> anyhow::Result<BufferUpdate> {
        if self
            .prepared
            .as_ref()
            .is_some_and(|(identity, revision, previous)| {
                *identity == history.identity()
                    && *revision == history.revision()
                    && previous == view
            })
        {
            return Ok(BufferUpdate::default());
        }
        self.geometry.prepare(history, view);
        let count = u32::try_from(self.geometry.instances.len())?;
        let update = self.buffer.update(
            device,
            queue,
            bytemuck::cast_slice(&self.geometry.instances),
            0,
        )?;
        self.count = count;
        self.generation = self.generation.wrapping_add(1);
        if let Some((identity, revision, previous)) = &mut self.prepared {
            *identity = history.identity();
            *revision = history.revision();
            previous.clone_from(view);
        } else {
            self.prepared = Some((history.identity(), history.revision(), view.clone()));
        }
        Ok(update)
    }

    /// Encode the entire visible timeline into an existing render pass.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.count != 0 {
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.buffer.buffer().slice(..));
            pass.draw(0..6, 0..self.count);
        }
    }

    /// Labels corresponding to the prepared timeline geometry.
    #[must_use = "Use the labels result."]
    pub fn labels(&self) -> &[TimelineLabel] {
        &self.geometry.labels
    }

    /// Changes whenever visible geometry or label metadata is prepared.
    #[must_use = "Use the generation result."]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of visible rectangle instances after culling and LOD.
    #[must_use = "Use the instance count result."]
    pub const fn instance_count(&self) -> u32 {
        self.count
    }
}
