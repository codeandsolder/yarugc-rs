// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-positioned fixed-cell text runs sharing the retained readout atlas.

use super::{GlyphMap, ReadoutError, ReadoutRenderer, TextViewport};
use bytemuck::Zeroable;
use std::{collections::HashMap, sync::Arc};
use yarugc_upload::{DeviceUploadExt, QueueUploadExt};

use yarugc_imaging::PreparedOutlineGlyphs;

// A bounded cache for stable technical labels. Dynamic status strings are
// streamed separately; neither can evict a run referenced by the current draw.
const CACHE_BYTES: usize = 1024 * 1024;
const TRANSIENT: u32 = 1 << 31;

#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Run {
    bounds: [f32; 4],
    offset: u32,
    end: u32,
    length: u32,
    color: u32,
}

const _: () = assert!(size_of::<Run>() == 32, "WGSL text run layout");

#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Viewport {
    scale_cell: [f32; 4],
    extent: [f32; 2],
    runs: u32,
    resident_cells: u32,
}

const _: () = assert!(size_of::<Viewport>() == 32, "WGSL text viewport layout");

#[derive(Clone, Copy, Debug)]
struct GlyphRange {
    offset: u32,
    length: u32,
}

#[derive(Debug, Default)]
struct RunStore {
    resident: Vec<u32>,
    transient: Vec<u32>,
    cached: HashMap<Box<str>, GlyphRange>,
    cache_bytes: usize,
    runs: Vec<Run>,
    cells: u32,
}

impl RunStore {
    fn begin(&mut self) {
        self.transient.clear();
        self.runs.clear();
        self.cells = 0;
    }

    fn glyph_range(
        &mut self,
        glyphs: &GlyphMap,
        text: &str,
        cache: bool,
    ) -> Result<GlyphRange, ReadoutError> {
        if cache && let Some(&range) = self.cached.get(text) {
            return Ok(range);
        }
        let length = text.chars().count();
        let cost = length
            .saturating_mul(size_of::<u32>())
            .saturating_add(text.len())
            .saturating_add(size_of::<(Box<str>, GlyphRange)>());
        let resident = cache && self.cache_bytes.saturating_add(cost) <= CACHE_BYTES;
        let destination = if resident {
            &mut self.resident
        } else {
            &mut self.transient
        };
        let offset = u32::try_from(destination.len()).map_err(|_| ReadoutError::InvalidExtent)?;
        let length = u32::try_from(length).map_err(|_| ReadoutError::InvalidExtent)?;
        if offset
            .checked_add(length)
            .is_none_or(|end| end >= TRANSIENT)
        {
            return Err(ReadoutError::InvalidExtent);
        }
        let fallback = glyphs.get('?').unwrap_or(0);
        destination.extend(text.chars().map(|ch| glyphs.get(ch).unwrap_or(fallback)));
        let range = GlyphRange {
            offset: if resident { offset } else { offset | TRANSIENT },
            length,
        };
        if resident {
            self.cached.insert(text.into(), range);
            self.cache_bytes += cost;
        }
        Ok(range)
    }

    fn push(
        &mut self,
        bounds: [f32; 4],
        range: GlyphRange,
        color: [u8; 4],
    ) -> Result<(), ReadoutError> {
        if range.length == 0 {
            return Ok(());
        }
        self.cells = self
            .cells
            .checked_add(range.length)
            .ok_or(ReadoutError::InvalidExtent)?;
        self.runs.push(Run {
            bounds,
            offset: range.offset,
            end: self.cells,
            length: range.length,
            color: u32::from_le_bytes(color),
        });
        Ok(())
    }
}

/// Retained storage with an append-only prefix and mutable suffix.
#[derive(Debug)]
struct Storage<T> {
    buffer: wgpu::Buffer,
    prefix: usize,
    uploaded: Vec<T>,
    label: &'static str,
}

impl<T: bytemuck::Pod + PartialEq> Storage<T> {
    fn new(device: &wgpu::Device, label: &'static str) -> Self {
        Self {
            buffer: Self::allocate(device, label, size_of::<T>() as u64),
            prefix: 0,
            uploaded: Vec::new(),
            label,
        }
    }

    fn allocate(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    fn capacity(
        &self,
        device: &wgpu::Device,
        prefix: &[T],
        suffix: &[T],
    ) -> Result<u64, ReadoutError> {
        let bytes = u64::try_from(size_of_val(prefix).saturating_add(size_of_val(suffix)))
            .map_err(|_| ReadoutError::InvalidExtent)?;
        let limit = device
            .limits()
            .max_buffer_size
            .min(device.limits().max_storage_buffer_binding_size)
            & !3;
        if bytes > limit || prefix.len() < self.prefix {
            return Err(ReadoutError::InvalidExtent);
        }
        Ok(bytes
            .checked_next_power_of_two()
            .unwrap_or(limit)
            .min(limit))
    }

    fn prepare_growth(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        capacity: u64,
    ) -> Result<Option<wgpu::Buffer>, ReadoutError> {
        if capacity <= self.buffer.size() {
            return Ok(None);
        }
        let replacement = Self::allocate(device, self.label, capacity);
        if self.prefix != 0 {
            // Prepare the replacement without changing the published storage.
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("preserve resident text glyphs"),
            });
            encoder.copy_buffer_to_buffer(
                &self.buffer,
                0,
                &replacement,
                0,
                (self.prefix * size_of::<T>()) as u64,
            );
            let _ = yarugc_upload::submit_commands(queue, [encoder.finish()])
                .map_err(|_| ReadoutError::SubmissionRejected)?;
        }
        Ok(Some(replacement))
    }

    fn upload(
        &mut self,
        queue: &wgpu::Queue,
        replacement: Option<wgpu::Buffer>,
        prefix: &[T],
        suffix: &[T],
    ) -> bool {
        let grew = replacement.is_some();
        if let Some(replacement) = replacement {
            self.buffer = replacement;
        }
        let prefix_start = self.prefix;
        if prefix_start < prefix.len() {
            queue.upload_buffer(
                &self.buffer,
                (prefix_start * size_of::<T>()) as u64,
                bytemuck::cast_slice(&prefix[prefix_start..]),
            );
        }
        let moved = grew || self.prefix != prefix.len();
        self.prefix = prefix.len();
        let shared = suffix.len().min(self.uploaded.len());
        let first = if moved {
            0
        } else {
            suffix[..shared]
                .iter()
                .zip(&self.uploaded[..shared])
                .position(|(a, b)| a != b)
                .unwrap_or(shared)
        };
        let last = if moved || suffix.len() > shared {
            suffix.len()
        } else {
            suffix[..shared]
                .iter()
                .zip(&self.uploaded[..shared])
                .rposition(|(a, b)| a != b)
                .map_or(first, |index| index + 1)
        };
        if first < last {
            queue.upload_buffer(
                &self.buffer,
                ((self.prefix + first) * size_of::<T>()) as u64,
                bytemuck::cast_slice(&suffix[first..last]),
            );
        }
        self.uploaded.resize(suffix.len(), T::zeroed());
        if first < last {
            self.uploaded[first..last].copy_from_slice(&suffix[first..last]);
        }
        grew
    }
}

/// Dynamic technical text with GPU positioning and clipping. One descriptor
/// per run, cached glyph IDs for stable strings, one draw into the host pass.
#[derive(Debug)]
pub struct TextRunBatch {
    device: wgpu::Device,
    queue: wgpu::Queue,
    _atlas: PreparedOutlineGlyphs,
    glyphs: Arc<GlyphMap>,
    cell: [f32; 2],
    pipeline: wgpu::RenderPipeline,
    atlas_binding: wgpu::BindGroup,
    layout: wgpu::BindGroupLayout,
    binding: wgpu::BindGroup,
    viewport: wgpu::Buffer,
    runs: Storage<Run>,
    ids: Storage<u32>,
    store: RunStore,
    extent: [u32; 2],
    uploaded_view: ([u32; 2], u32, u32),
    count: u32,
}

pub(super) const fn buffer_entry(
    binding: u32,
    ty: wgpu::BufferBindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn run_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    viewport: &wgpu::Buffer,
    runs: &wgpu::Buffer,
    ids: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("GPU text runs"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: viewport.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: runs.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: ids.as_entire_binding(),
            },
        ],
    })
}

impl ReadoutRenderer {
    /// Create a directly rendered text run batch sharing this renderer's atlas.
    ///
    /// # Errors
    /// Reports an unsupported atlas binding configuration.
    pub fn text_runs(&self, format: wgpu::TextureFormat) -> Result<TextRunBatch, ReadoutError> {
        let device = &self.device;
        // The shared atlas layout has two vertex storage bindings and the
        // text run layout uses two more. Reject insufficient device limits
        // before asking wgpu to create the layout.
        if device.limits().max_storage_buffers_per_shader_stage < 4 {
            return Err(ReadoutError::InvalidExtent);
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("GPU text run layout"),
            entries: &[
                buffer_entry(0, wgpu::BufferBindingType::Uniform),
                buffer_entry(1, wgpu::BufferBindingType::Storage { read_only: true }),
                buffer_entry(2, wgpu::BufferBindingType::Storage { read_only: true }),
            ],
        });
        let viewport = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("text run viewport"),
            contents: bytemuck::bytes_of(&Viewport::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let pipeline = self.text_pipeline(format, &layout, "vs_run");
        let runs = Storage::new(device, "text run descriptors");
        let ids = Storage::new(device, "resident and transient text glyph IDs");
        let binding = run_binding(device, &layout, &viewport, &runs.buffer, &ids.buffer);
        // Fixed-cell glyph IDs are not read by the run entry point.
        let atlas_binding = self.create_batch_binding(&self.glyph_table)?;
        Ok(TextRunBatch {
            device: device.clone(),
            queue: self.queue.clone(),
            _atlas: self.atlas.clone(),
            glyphs: Arc::clone(&self.glyphs),
            cell: self.cell_size,
            pipeline,
            atlas_binding,
            layout,
            binding,
            viewport,
            runs,
            ids,
            store: RunStore::default(),
            extent: [0; 2],
            uploaded_view: ([0; 2], 0, 0),
            count: 0,
        })
    }

    pub(super) fn text_pipeline(
        &self,
        format: wgpu::TextureFormat,
        layout: &wgpu::BindGroupLayout,
        entry: &str,
    ) -> wgpu::RenderPipeline {
        let pipeline_layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("GPU text run pipeline layout"),
                bind_group_layouts: &[Some(&self.layout), Some(layout)],
                immediate_size: 0,
            });
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("GPU-positioned atlas text"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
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
}

impl TextRunBatch {
    /// Start a new batch, retaining the stable glyph cache and allocations.
    pub fn begin(&mut self, extent: [u32; 2]) {
        self.extent = extent;
        self.store.begin();
    }

    /// Physical glyph cell extent.
    #[must_use = "Use the cell size result."]
    pub const fn cell_size(&self) -> [f32; 2] {
        self.cell
    }

    /// Add transient text. The GPU computes placement and clips whole cells.
    ///
    /// # Errors
    /// Reports an unrepresentable glyph range.
    pub fn text(
        &mut self,
        bounds: [f32; 4],
        text: &str,
        color: [u8; 4],
    ) -> Result<(), ReadoutError> {
        self.add(bounds, text, color, false)
    }

    /// Add a stable label, mapping and uploading its glyph IDs only once
    /// while the bounded resident cache has room.
    ///
    /// # Errors
    /// Reports an unrepresentable glyph range.
    pub fn cached_text(
        &mut self,
        bounds: [f32; 4],
        text: &str,
        color: [u8; 4],
    ) -> Result<(), ReadoutError> {
        self.add(bounds, text, color, true)
    }

    fn add(
        &mut self,
        bounds: [f32; 4],
        text: &str,
        color: [u8; 4],
        cache: bool,
    ) -> Result<(), ReadoutError> {
        if text.is_empty() || !bounds.iter().all(|v| v.is_finite()) || self.extent.contains(&0) {
            return Ok(());
        }
        let range = self.store.glyph_range(&self.glyphs, text, cache)?;
        self.store.push(bounds, range, color)
    }

    /// Upload changed run descriptors and glyph sequences, not positioned quads.
    ///
    /// # Errors
    /// Reports unsupported extents, buffer limits or rejected storage copies.
    pub fn prepare(&mut self) -> Result<(), ReadoutError> {
        if self.extent.contains(&0) {
            return Err(ReadoutError::InvalidExtent);
        }
        let count =
            u32::try_from(self.store.runs.len()).map_err(|_| ReadoutError::InvalidExtent)?;
        let resident_cells =
            u32::try_from(self.store.resident.len()).map_err(|_| ReadoutError::InvalidExtent)?;
        let run_capacity = self.runs.capacity(&self.device, &[], &self.store.runs)?;
        let id_capacity =
            self.ids
                .capacity(&self.device, &self.store.resident, &self.store.transient)?;
        let viewport = if self.uploaded_view == (self.extent, count, resident_cells) {
            None
        } else {
            let view = TextViewport::new(self.extent, self.cell)?;
            Some(Viewport {
                scale_cell: view.scale_cell,
                extent: view.extent,
                runs: count,
                resident_cells,
            })
        };
        // Both replacements must be ready before changing either storage,
        // its binding, or the published viewport and instance count.
        let (runs_grew, ids_grew) = {
            let run_growth = self
                .runs
                .prepare_growth(&self.device, &self.queue, run_capacity)?;
            let id_growth = self
                .ids
                .prepare_growth(&self.device, &self.queue, id_capacity)?;
            (
                self.runs
                    .upload(&self.queue, run_growth, &[], &self.store.runs),
                self.ids.upload(
                    &self.queue,
                    id_growth,
                    &self.store.resident,
                    &self.store.transient,
                ),
            )
        };
        if let Some(viewport) = viewport {
            self.queue
                .upload_buffer(&self.viewport, 0, bytemuck::bytes_of(&viewport));
            self.uploaded_view = (self.extent, count, resident_cells);
        }
        if runs_grew || ids_grew {
            self.binding = run_binding(
                &self.device,
                &self.layout,
                &self.viewport,
                &self.runs.buffer,
                &self.ids.buffer,
            );
        }
        self.count = self.store.cells;
        Ok(())
    }

    /// Draw candidate glyph cells. Empty or clipped cells emit no fragments.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.count == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.atlas_binding, &[]);
        pass.set_bind_group(1, &self.binding, &[]);
        pass.draw(0..6, 0..self.count);
    }

    /// Candidate glyph cells, including spaces and cells culled by the GPU.
    #[must_use = "Use the submitted glyph cell count."]
    pub const fn cell_count(&self) -> u32 {
        self.count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "requires a working wgpu adapter"]
    fn rejected_cached_glyph_growth_keeps_the_published_batch()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::ReadoutStyle;
        use yarugc_imaging::texture_render::{Backend, Renderer};
        let instance = wgpu::Instance::default();
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let mut renderer = Renderer::new(Backend::VelloHybrid)?;
        let font = peniko::FontData::new(
            peniko::Blob::new(Arc::new(include_bytes!(
                "../../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf"
            ))),
            0,
        );
        let readouts = ReadoutRenderer::new(
            &mut renderer,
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
        let mut batch = readouts.text_runs(wgpu::TextureFormat::Rgba8Unorm)?;
        drop(readouts);
        drop(renderer);
        batch.begin([256, 96]);
        batch.cached_text([0.0, 0.0, 256.0, 32.0], "AB", [255; 4])?;
        batch.prepare()?;
        let _ = yarugc_upload::submit_commands(&queue, [])?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        let previous_runs = batch.runs.buffer.clone();
        let previous_ids = batch.ids.buffer.clone();
        let previous_binding = batch.binding.clone();
        let previous_view = batch.uploaded_view;
        let previous_count = batch.cell_count();
        batch.begin([512, 96]);
        batch.cached_text([0.0, 0.0, 512.0, 32.0], "AB", [255; 4])?;
        batch.cached_text([0.0, 32.0, 512.0, 64.0], "more resident glyphs", [255; 4])?;
        assert!(batch.runs.capacity(&device, &[], &batch.store.runs)? > previous_runs.size());
        assert!(
            batch
                .ids
                .capacity(&device, &batch.store.resident, &batch.store.transient)?
                > previous_ids.size()
        );
        previous_ids.destroy();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        assert_eq!(batch.prepare(), Err(ReadoutError::SubmissionRejected));
        assert!(pollster::block_on(scope.pop()).is_some());
        assert_eq!(
            batch.runs.buffer, previous_runs,
            "the descriptor allocation must not advance alone"
        );
        assert_eq!(
            batch.ids.buffer, previous_ids,
            "the rejected glyph copy must not publish"
        );
        assert_eq!(
            batch.binding, previous_binding,
            "the published bindings must not change"
        );
        drop((previous_runs, previous_ids, previous_binding));
        assert_eq!(batch.uploaded_view, previous_view);
        assert_eq!(batch.cell_count(), previous_count);
        Ok(())
    }

    #[test]
    fn stable_run_cache_survives_batch_reset_and_bounds_admission() -> Result<(), ReadoutError> {
        let glyphs = GlyphMap::new(BTreeMap::from([('A', 1), ('B', 2), ('?', 3), (' ', 0)]));
        let mut store = RunStore::default();
        let range = store.glyph_range(&glyphs, "AB µ", true)?;
        assert_eq!(
            store.resident,
            [1, 2, 0, 3],
            "fallback and spaces preserve cell indices"
        );
        let dynamic = store.glyph_range(&glyphs, "BB", false)?;
        assert_eq!(
            dynamic.offset, TRANSIENT,
            "transient glyphs use their own offset space"
        );
        store.push([0.0, 0.0, 50.0, 20.0], range, [255; 4])?;
        store.push([0.0, 20.0, 50.0, 40.0], dynamic, [255; 4])?;
        assert_eq!(
            store.runs.iter().map(|run| run.end).collect::<Vec<_>>(),
            [4, 6],
            "cumulative ends are monotonic"
        );
        store.begin();
        let reused = store.glyph_range(&glyphs, "AB µ", true)?;
        assert_eq!(
            (range.offset, range.length),
            (reused.offset, reused.length),
            "resident range is stable"
        );
        assert_eq!(store.resident.len(), 4, "cache hits append no glyph IDs");
        assert!(store.transient.is_empty(), "batch resets transient glyphs");
        store.cache_bytes = CACHE_BYTES;
        let uncached = store.glyph_range(&glyphs, "AAA", true)?;
        assert_eq!(
            uncached.offset, TRANSIENT,
            "full cache streams novel labels without eviction"
        );
        assert_eq!(store.cached.len(), 1, "cache admission is bounded");
        Ok(())
    }
}
