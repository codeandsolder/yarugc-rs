// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Generate ordered rectangles and visible glyph cells in one compute pass.

use super::{
    Draw, TraceGeometry, batch, buffer_entry,
    pixels::{Grid, Resolve},
};
use crate::{buffer::ResidentBuffer, gpu_work::GpuContext};
use anyhow::{Context, Result, ensure};
use std::num::NonZeroU64;
use yarugc_upload::{DeviceUploadExt, QueueUploadExt};

/// Glyph metadata indexed by the process-stable scope ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct TraceGlyphRange {
    /// Offset into the retained glyph ID table.
    pub offset: u32,
    /// Number of glyph cells in the label.
    pub count: u32,
}

/// Shared atlas output buffers, independent of the UI renderer.
#[derive(Clone, Copy, Debug)]
pub struct TraceLabelOutput<'a> {
    /// Storage array of 16-byte positioned glyph cells.
    pub cells: &'a wgpu::Buffer,
    /// Indirect arguments with an initially zero atomic instance count.
    pub arguments: &'a wgpu::Buffer,
    /// Maximum writable cell count.
    pub capacity: u32,
    /// Physical cell dimensions from the atlas.
    pub cell_size: [f32; 2],
    /// Packed straight RGBA tint.
    pub color: u32,
}

/// Optional shared-atlas output for the combined geometry compute pass.
#[derive(Clone, Copy, Debug)]
pub struct TraceLabels<'a> {
    /// Append-only glyph ranges indexed by scope.
    pub ranges: &'a [TraceGlyphRange],
    /// Append-only atlas glyph indices.
    pub ids: &'a [u32],
    /// Bounded output supplied by the UI renderer.
    pub output: TraceLabelOutput<'a>,
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct LabelView {
    cell_size: [f32; 2],
    capacity: u32,
    color: u32,
    range_count: u32,
    id_count: u32,
    padding: [u32; 2],
    grid: Grid,
}

#[derive(Debug)]
pub(super) struct Prepared {
    pipeline: wgpu::ComputePipeline,
    array_pipeline: Option<wgpu::ComputePipeline>,
    layout: wgpu::BindGroupLayout,
    view: wgpu::Buffer,
    ranges: ResidentBuffer,
    ids: ResidentBuffer,
    directory: batch::Directory,
    array_layout: Option<wgpu::BindGroupLayout>,
    pages: Vec<Page>,
    counts: Vec<u32>,
    destinations: Vec<Destination>,
    dummy_cells: wgpu::Buffer,
    dummy_arguments: wgpu::Buffer,
    dummy_ranges: wgpu::Buffer,
    dummy_ids: wgpu::Buffer,
    label_buffers: Option<(wgpu::Buffer, wgpu::Buffer)>,
    using_labels: bool,
    grid: Grid,
    resolve: Option<Resolve>,
    dummy_winners: wgpu::Buffer,
    dense_picker: Option<super::dense_pick::DensePicker>,
}

pub(super) const RECT_BYTES: u64 = 20;

/// Packed geometry pages preserve the original draw order. A draw block
/// always fits one page: its input interval storage has a larger stride.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Destination {
    pub(super) page: usize,
    pub(super) start: u32,
}

fn plan_pages(
    records: impl IntoIterator<Item = u32>,
    limit: u32,
    counts: &mut Vec<u32>,
    destinations: &mut Vec<Destination>,
) -> Result<()> {
    counts.clear();
    destinations.clear();
    for count in records {
        ensure!(
            count > 0 && count <= limit,
            "trace block exceeds geometry page capacity"
        );
        if counts.last().is_none_or(|&used| used > limit - count) {
            counts.push(0);
        }
        let page = counts.len() - 1;
        destinations.push(Destination {
            page,
            start: counts[page],
        });
        counts[page] += count;
    }
    Ok(())
}

#[derive(Debug)]
struct Page {
    buffer: wgpu::Buffer,
    binding: Option<wgpu::BindGroup>,
    pixels: Option<PixelPage>,
}

#[derive(Debug)]
struct PixelPage {
    winners: wgpu::Buffer,
    output: wgpu::Buffer,
    binding: wgpu::BindGroup,
}

fn allocate(
    device: &wgpu::Device,
    label: &'static str,
    size: u64,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: false,
    })
}

fn storage_binding(buffer: &wgpu::Buffer, limit: u64) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer,
        offset: 0,
        size: NonZeroU64::new(buffer.size().min(limit)),
    })
}

fn output_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let uniform = wgpu::BufferBindingType::Uniform;
    let read = wgpu::BufferBindingType::Storage { read_only: true };
    let write = wgpu::BufferBindingType::Storage { read_only: false };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("trace geometry and glyph output"),
        entries: &[
            buffer_entry(
                0,
                uniform,
                false,
                size_of::<LabelView>() as u64,
                wgpu::ShaderStages::COMPUTE,
            ),
            buffer_entry(1, read, false, 8, wgpu::ShaderStages::COMPUTE),
            buffer_entry(2, read, false, 4, wgpu::ShaderStages::COMPUTE),
            buffer_entry(3, write, false, 16, wgpu::ShaderStages::COMPUTE),
            buffer_entry(4, write, false, 16, wgpu::ShaderStages::COMPUTE),
            buffer_entry(5, uniform, true, batch::BYTES, wgpu::ShaderStages::COMPUTE),
            buffer_entry(6, write, false, 4, wgpu::ShaderStages::COMPUTE),
            buffer_entry(7, write, false, 4, wgpu::ShaderStages::COMPUTE),
        ],
    })
}

impl Prepared {
    pub(super) fn new(device: &wgpu::Device, geometry: &TraceGeometry) -> Self {
        let layout = output_layout(device);
        let array_layout = batch::layout(device);
        let array_pipeline = array_layout.as_ref().map(|inputs| {
            geometry.compute_pipeline(
                device,
                &layout,
                inputs,
                "trace shared-lease batch",
                concat!(
                    include_str!("../interval_array.wgsl"),
                    "\n",
                    include_str!("../geometry.wgsl"),
                    "\n",
                    include_str!("../pixels.wgsl"),
                    "\n",
                    include_str!("../batch.wgsl"),
                    "\n",
                    include_str!("../prepare.wgsl")
                ),
                "prepare_geometry",
            )
        });
        let pipeline = geometry.compute_pipeline(
            device,
            &layout,
            &geometry.interval_layout,
            "trace combined geometry",
            concat!(
                include_str!("../geometry.wgsl"),
                "\n",
                include_str!("../interval_single.wgsl"),
                "\n",
                include_str!("../pixels.wgsl"),
                "\n",
                include_str!("../batch.wgsl"),
                "\n",
                include_str!("../prepare.wgsl")
            ),
            "prepare_geometry",
        );
        let view = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("trace glyph dimensions"),
            contents: bytemuck::bytes_of(&<LabelView as bytemuck::Zeroable>::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        Self {
            pipeline,
            array_pipeline,
            layout,
            view,
            ranges: ResidentBuffer::new(device, "trace glyph ranges", wgpu::BufferUsages::STORAGE),
            ids: ResidentBuffer::new(device, "trace glyph IDs", wgpu::BufferUsages::STORAGE),
            directory: batch::Directory::new(device),
            array_layout,
            pages: Vec::new(),
            counts: Vec::new(),
            destinations: Vec::new(),
            dummy_cells: allocate(
                device,
                "unused trace glyph cells",
                16,
                wgpu::BufferUsages::STORAGE,
            ),
            dummy_arguments: allocate(
                device,
                "unused trace glyph arguments",
                16,
                wgpu::BufferUsages::STORAGE,
            ),
            dummy_ranges: allocate(
                device,
                "unused trace glyph ranges",
                8,
                wgpu::BufferUsages::STORAGE,
            ),
            dummy_ids: allocate(
                device,
                "unused trace glyph IDs",
                4,
                wgpu::BufferUsages::STORAGE,
            ),
            label_buffers: None,
            using_labels: false,
            grid: Grid::default(),
            resolve: None,
            dense_picker: None,
            dummy_winners: allocate(
                device,
                "unused trace pixel winners",
                4,
                wgpu::BufferUsages::STORAGE,
            ),
        }
    }

    pub(super) fn invalidate_bindings(&mut self) {
        for page in &mut self.pages {
            page.binding = None;
        }
    }

    fn bind_pages(
        &mut self,
        device: &wgpu::Device,
        output: TraceLabelOutput<'_>,
        changed: bool,
    ) -> Result<()> {
        if changed {
            self.invalidate_bindings();
        }
        let limit = device.limits().max_storage_buffer_binding_size;
        let ranges = if self.using_labels {
            self.ranges.buffer()
        } else {
            &self.dummy_ranges
        };
        let ids = if self.using_labels {
            self.ids.buffer()
        } else {
            &self.dummy_ids
        };
        for page in self.pages.iter_mut().take(self.counts.len()) {
            if page.binding.is_some() {
                continue;
            }
            page.binding = Some(
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("trace geometry and glyph resources"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: self.view.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: storage_binding(ranges, limit),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: storage_binding(ids, limit),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: output.cells.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: output.arguments.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: self.directory.buffer(),
                                offset: 0,
                                size: NonZeroU64::new(batch::BYTES),
                            }),
                        },
                        wgpu::BindGroupEntry {
                            binding: 6,
                            resource: page.buffer.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 7,
                            resource: if self.grid.count() == 0 {
                                &self.dummy_winners
                            } else {
                                &page
                                    .pixels
                                    .as_ref()
                                    .context("missing allocated pixel page")?
                                    .winners
                            }
                            .as_entire_binding(),
                        },
                    ],
                }),
            );
        }
        Ok(())
    }

    fn allocate_pages(&mut self, device: &wgpu::Device, draws: &[Draw], grid: Grid) -> Result<()> {
        let limit = device
            .limits()
            .max_buffer_size
            .min(device.limits().max_storage_buffer_binding_size);
        // The dense pass stores only the packed color of each candidate.
        // Sparse rectangles consume five words, with the same storage binding.
        let stride = if grid.count() == 0 { RECT_BYTES } else { 4 };
        let max_records = u32::try_from(limit / stride)
            .unwrap_or(u32::MAX)
            .min(u32::MAX / u32::try_from(stride / 4)?);
        plan_pages(
            draws
                .iter()
                .map(|draw| draw.records.end - draw.records.start),
            max_records,
            &mut self.counts,
            &mut self.destinations,
        )?;
        for (index, &count) in self.counts.iter().enumerate() {
            if self
                .pages
                .get(index)
                .is_some_and(|page| page.buffer.size() >= u64::from(count) * stride)
            {
                continue;
            }
            let capacity = count
                .checked_next_power_of_two()
                .unwrap_or(u32::MAX)
                .min(max_records);
            let page = Page {
                buffer: allocate(
                    device,
                    "GPU-prepared trace candidates",
                    u64::from(capacity) * stride,
                    wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX,
                ),
                binding: None,
                pixels: None,
            };
            if index == self.pages.len() {
                self.pages.push(page);
            } else {
                self.pages[index] = page;
            }
        }
        // Pages outside the active view may be reused, but stale bindings
        // are invalidated whenever any shared resource changes.
        Ok(())
    }

    fn allocate_pixels(&mut self, device: &wgpu::Device, grid: Grid) {
        let count = grid.count();
        if (self.grid.count() == 0) != (count == 0) {
            self.invalidate_bindings();
        }
        self.grid = grid;
        if count == 0 {
            return;
        }
        let resolve = self.resolve.get_or_insert_with(|| Resolve::new(device));
        let output_size = u64::from(count) * RECT_BYTES;
        let winner_size = u64::from(grid.winner_count()) * 4;
        for page in self.pages.iter_mut().take(self.counts.len()) {
            if page.pixels.as_ref().is_some_and(|pixels| {
                pixels.winners.size() >= winner_size && pixels.output.size() >= output_size
            }) {
                continue;
            }
            let winners = allocate(
                device,
                "trace screen-space winners",
                winner_size,
                wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            );
            let output = allocate(
                device,
                "trace screen-space rectangles",
                output_size,
                wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX,
            );
            let binding = resolve.bind(device, &self.view, &winners, &page.buffer, &output);
            page.pixels = Some(PixelPage {
                winners,
                output,
                binding,
            });
            page.binding = None;
        }
    }

    fn upload_labels(
        &mut self,
        gpu: GpuContext<'_>,
        ranges: &[TraceGlyphRange],
        ids: &[u32],
        output: TraceLabelOutput<'_>,
    ) -> Result<bool> {
        let enabled = !ranges.is_empty() && !ids.is_empty() && output.capacity != 0;
        let mut changed = self.using_labels != enabled;
        self.using_labels = enabled;
        if enabled {
            ensure!(
                output
                    .cell_size
                    .iter()
                    .all(|value| value.is_finite() && *value > 0.0),
                "invalid trace glyph dimensions"
            );
            ensure!(
                u64::from(output.capacity) * 16 <= output.cells.size()
                    && output.arguments.size() >= 16,
                "trace glyph output too small"
            );
            let range_bytes = bytemuck::cast_slice(ranges);
            let id_bytes = bytemuck::cast_slice(ids);
            let limit = gpu.device.limits().max_storage_buffer_binding_size;
            ensure!(
                u64::try_from(range_bytes.len())? <= limit
                    && u64::try_from(id_bytes.len())? <= limit,
                "trace glyph metadata exceeds storage limit"
            );
            changed |= self
                .ranges
                .update(gpu.device, gpu.queue, range_bytes, range_bytes.len())?
                .reallocated;
            changed |= self
                .ids
                .update(gpu.device, gpu.queue, id_bytes, id_bytes.len())?
                .reallocated;
        }
        if self
            .label_buffers
            .as_ref()
            .is_none_or(|(cells, arguments)| {
                *cells != *output.cells || *arguments != *output.arguments
            })
        {
            changed = true;
            self.label_buffers = Some((output.cells.clone(), output.arguments.clone()));
        }
        gpu.queue.upload_buffer(
            &self.view,
            0,
            bytemuck::bytes_of(&LabelView {
                cell_size: output.cell_size,
                capacity: if enabled { output.capacity } else { 0 },
                color: output.color,
                range_count: u32::try_from(ranges.len())?,
                id_count: u32::try_from(ids.len())?,
                padding: [0; 2],
                grid: self.grid,
            }),
        );
        Ok(changed)
    }

    pub(super) fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        geometry: &TraceGeometry,
        encoder: &mut wgpu::CommandEncoder,
        labels: Option<TraceLabels<'_>>,
    ) -> Result<()> {
        self.allocate_pages(gpu.device, &geometry.draws, geometry.pixel_grid)?;
        self.allocate_pixels(gpu.device, geometry.pixel_grid);
        if geometry.draws.is_empty() {
            return Ok(());
        }
        let global = geometry
            .global
            .as_ref()
            .context("missing trace geometry viewport")?;
        let dummy_cells = self.dummy_cells.clone();
        let dummy_arguments = self.dummy_arguments.clone();
        let labels = labels.unwrap_or(TraceLabels {
            ranges: &[],
            ids: &[],
            output: TraceLabelOutput {
                cells: &dummy_cells,
                arguments: &dummy_arguments,
                capacity: 0,
                cell_size: [1.0; 2],
                color: 0,
            },
        });
        let changed = self.upload_labels(gpu, labels.ranges, labels.ids, labels.output)?;
        let blocks_changed = self.directory.upload(
            gpu,
            &geometry.draws,
            &self.destinations,
            self.array_layout.as_ref(),
        )?;
        self.bind_pages(gpu.device, labels.output, changed || blocks_changed)?;
        if self.grid.count() != 0 {
            for page in self.pages.iter().take(self.counts.len()) {
                let pixels = page.pixels.as_ref().context("missing screen-space page")?;
                encoder.clear_buffer(
                    &pixels.winners,
                    0,
                    Some(u64::from(self.grid.winner_count()) * 4),
                );
            }
        }
        self.dispatch(encoder, global)?;
        if let Some(resolve) = self.resolve.as_ref().filter(|_| self.grid.count() != 0) {
            resolve.encode(
                gpu.device,
                encoder,
                self.pages
                    .iter()
                    .take(self.counts.len())
                    .map(|page| page.pixels.as_ref().map(|pixels| &pixels.binding)),
                self.grid.count(),
            )?;
        }
        Ok(())
    }

    fn dispatch(&self, encoder: &mut wgpu::CommandEncoder, global: &wgpu::BindGroup) -> Result<()> {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("prepare trace geometry and glyphs"),
            timestamp_writes: None,
        });
        let mut current = None;
        for dispatch in self.directory.dispatches() {
            if current != Some(dispatch.array) {
                let pipeline = if dispatch.array {
                    self.array_pipeline
                        .as_ref()
                        .context("missing native trace array pipeline")?
                } else {
                    &self.pipeline
                };
                pass.set_pipeline(pipeline);
                current = Some(dispatch.array);
            }
            let binding = self.pages[dispatch.page]
                .binding
                .as_ref()
                .context("missing prepared trace page binding")?;
            pass.set_bind_group(0, global, &[dispatch.lane_offset]);
            pass.set_bind_group(1, &dispatch.binding, &[]);
            pass.set_bind_group(2, binding, &[dispatch.offset]);
            let [x, y, z] = dispatch.shape;
            pass.dispatch_workgroups(x, y, z);
        }
        Ok(())
    }

    pub(super) fn encode_dense_pick(
        &mut self,
        gpu: GpuContext<'_>,
        geometry: &TraceGeometry,
        encoder: &mut wgpu::CommandEncoder,
        point: [u32; 2],
    ) -> Result<Option<super::RecordedTraceHit>> {
        if self.grid.count() == 0 {
            return Ok(None);
        }
        let mut picker = self.dense_picker.take().unwrap_or_else(|| {
            super::dense_pick::DensePicker::new(gpu.device, geometry, self.array_layout.as_ref())
        });
        let result = picker.encode(gpu, geometry, encoder, point, self);
        self.dense_picker = Some(picker);
        result.map(Some)
    }

    pub(super) const fn pick_view(&self) -> &wgpu::Buffer {
        &self.view
    }

    pub(super) const fn pick_directory(&self) -> &batch::Directory {
        &self.directory
    }

    pub(super) fn winner_buffers(&self) -> impl Iterator<Item = &wgpu::Buffer> {
        self.pages
            .iter()
            .take(self.counts.len())
            .filter_map(|page| page.pixels.as_ref().map(|pixels| &pixels.winners))
    }

    pub(super) fn dispatch_count(&self) -> usize {
        self.directory.dispatches().len()
    }

    pub(super) fn instance_count(&self) -> u32 {
        self.counts
            .iter()
            .map(|&count| {
                if self.grid.count() == 0 {
                    count
                } else {
                    self.grid.count()
                }
            })
            .fold(0, u32::saturating_add)
    }

    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        for (page, &count) in self.pages.iter().zip(&self.counts) {
            let (buffer, count) = page
                .pixels
                .as_ref()
                .filter(|_| self.grid.count() != 0)
                .map_or((&page.buffer, count), |pixels| {
                    (&pixels.output, self.grid.count())
                });
            pass.set_vertex_buffer(0, buffer.slice(..u64::from(count) * RECT_BYTES));
            pass.draw(0..4, 0..count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_pages_preserve_exact_block_order_and_bound_capacity() -> Result<()> {
        let mut counts = Vec::new();
        let mut destinations = Vec::new();
        plan_pages([7, 3, 10, 1, 8, 2], 10, &mut counts, &mut destinations)?;
        assert_eq!(
            counts,
            [10, 10, 9, 2],
            "pages are bounded without splitting input blocks"
        );
        assert_eq!(
            destinations
                .iter()
                .map(|entry| (entry.page, entry.start))
                .collect::<Vec<_>>(),
            [(0, 0), (0, 7), (1, 0), (2, 0), (2, 1), (3, 0)],
            "draw order is deterministic"
        );
        plan_pages([2, 1], 10, &mut counts, &mut destinations)?;
        assert_eq!(counts, [3], "smaller views have no stale active pages");
        assert!(
            plan_pages([11], 10, &mut counts, &mut destinations).is_err(),
            "reject oversized blocks"
        );
        Ok(())
    }
}
