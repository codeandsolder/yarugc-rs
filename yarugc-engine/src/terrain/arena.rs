// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Resident GPU grid geometry with shared indexing and forkable ownership.

use super::slots::{CopyStats, SlotCut, SlotPayload, SlotPlan, UploadMode, UploadStats};
use crate::{
    buffer::changed_upload_span,
    geometry::position::{SplitPosition, TexturePhase},
    gpu_work::{GpuContext, Recording, Submission},
};
use anyhow::{Context, Result, ensure};
use bytemuck::Pod;
use std::{collections::HashSet, ops::Range};
use wgpu::{Buffer, BufferUsages, util::DrawIndexedIndirectArgs};
use yarugc_upload::{DeviceUploadExt, QueueUploadExt};

/// One uniform patch layout, including all its independent surface layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchLayout {
    cells: u32,
    points: u32,
    layers: u32,
    indices: u32,
    stride: usize,
}

impl PatchLayout {
    /// Validate the complete grid/index/vertex layout without allocating.
    ///
    /// # Errors
    /// Rejects empty grids, zero layers, non-word-aligned vertex records
    /// and dimensions exceeding indexed drawing or host address limits.
    pub fn new(cells: u32, layers: u32, vertex_stride: usize) -> Result<Self> {
        ensure!(
            cells > 0 && layers > 0 && vertex_stride > 0 && vertex_stride.is_multiple_of(4),
            "invalid terrain patch layout"
        );
        let side = cells.checked_add(1).context("terrain grid side overflow")?;
        let points = side
            .checked_mul(side)
            .context("terrain grid point overflow")?;
        let indices = cells
            .checked_mul(cells)
            .and_then(|n| n.checked_mul(6))
            .context("terrain patch index overflow")?;
        ensure!(
            indices.checked_mul(2).is_some(),
            "terrain winding pattern overflow"
        );
        let layer_points = points
            .checked_mul(layers)
            .context("terrain layer point overflow")?;
        ensure!(
            i32::try_from(layer_points).is_ok(),
            "terrain patch vertex address overflow"
        );
        let stride = usize::try_from(layer_points)?
            .checked_mul(vertex_stride)
            .context("terrain patch byte extent overflow")?;
        Ok(Self {
            cells,
            points,
            layers,
            indices,
            stride,
        })
    }

    /// Points in each surface layer.
    #[must_use = "Use the point count for surface vertex addressing"]
    pub const fn points(self) -> u32 {
        self.points
    }

    /// Triangulated index count for one layer.
    #[must_use = "Use the index count for indexed drawing"]
    pub const fn index_count(self) -> u32 {
        self.indices
    }

    /// Packed vertex bytes of all surface layers in a slot.
    #[must_use = "Use the fixed slot extent for source storage"]
    pub const fn slot_bytes(self) -> usize {
        self.stride
    }

    /// Number of independent surface layers.
    #[must_use = "Use the layer count for material binding"]
    pub const fn layers(self) -> u32 {
        self.layers
    }

    /// Indexed draw address for one physical slot and layer.
    ///
    /// # Errors
    /// Rejects an invalid layer or overflowing base vertex.
    pub fn draw(self, slot: u32, positive: bool, layer: u32) -> Result<DrawIndexedIndirectArgs> {
        ensure!(layer < self.layers, "invalid terrain layer");
        let base = slot
            .checked_mul(self.layers)
            .and_then(|n| n.checked_add(layer))
            .and_then(|n| n.checked_mul(self.points))
            .context("terrain slot vertex address overflow")?;
        Ok(DrawIndexedIndirectArgs {
            index_count: self.indices,
            instance_count: 1,
            first_index: if positive { 0 } else { self.indices },
            base_vertex: i32::try_from(base)?,
            first_instance: 0,
        })
    }

    fn patterns(self) -> Vec<u32> {
        let side = self.cells + 1;
        let mut indices = Vec::with_capacity((self.indices * 2) as usize);
        for positive in [true, false] {
            for row in 0..self.cells {
                for col in 0..self.cells {
                    let a = row * side + col;
                    let (b, c, d) = (a + 1, a + side, a + side + 1);
                    indices.extend(if positive {
                        [a, b, c, b, d, c]
                    } else {
                        [a, c, b, b, c, d]
                    });
                }
            }
        }
        indices
    }
}

/// Split-position patch anchor with stable material texture phase.
///
/// The first two four-word vectors are used for translation between
/// neighboring patch frames. The remaining words are material coordinates.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PatchAnchor {
    /// Split world origin.
    pub position: SplitPosition,
    /// Projected material phase.
    pub phase: TexturePhase,
}

impl PatchAnchor {
    /// Build a terrain anchor for material coordinates projected onto the
    /// local XZ plane. Other projections can supply their own `TexturePhase`.
    ///
    /// # Errors
    /// Rejects invalid repeat frequencies or projected lattice overflow.
    pub fn xz(position: SplitPosition, repeats_per_metre: f32) -> Result<Self> {
        let [x, _, z] = position.reconstruct();
        Ok(Self {
            position,
            phase: TexturePhase::new([x, z], repeats_per_metre)?,
        })
    }
}

/// Shared patch anchor shader declaration. Compose after `SPLIT_POSITION_WGSL`.
pub const PATCH_ANCHOR_WGSL: &str = include_str!("patch_anchor.wgsl");

/// One visible patch in the ordered draw cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchDraw {
    /// Physical slot.
    pub slot: u32,
    /// Whether to use the positive winding pattern.
    pub positive: bool,
}

/// Fixed-capacity GPU arena for all visible terrain surface layers.
///
/// Source payloads, local dependency identities, immutable grid indices,
/// final vertices, anchors, and the draw cut are owned together.
#[derive(Debug)]
pub struct PatchArena<K, A> {
    layout: PatchLayout,
    capacity: u32,
    sources: SlotCut<K, A>,
    mode: Option<UploadMode>,
    vertices: Buffer,
    anchors: Buffer,
    anchor_bind: wgpu::BindGroup,
    indices: Buffer,
    indirect: Buffer,
    commands: Vec<DrawIndexedIndirectArgs>,
    visible: u32,
}

impl<K: Copy + Eq, A: Pod + Copy> PatchArena<K, A> {
    /// Shared vertex-stage read-only anchor binding.
    #[must_use = "Use the layout for both terrain pipeline and arena"]
    pub fn anchor_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("terrain patch anchors"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        })
    }

    /// Allocate the arena and reusable positive/negative winding patterns.
    ///
    /// # Errors
    /// Rejects extents that exceed GPU buffer, storage binding or indexed
    /// draw address limits before allocating resources.
    pub fn new(
        device: &wgpu::Device,
        anchor_layout: &wgpu::BindGroupLayout,
        layout: PatchLayout,
        capacity: u32,
    ) -> Result<Self> {
        Self::allocate(device, anchor_layout, layout, capacity, None)
    }

    fn allocate(
        device: &wgpu::Device,
        anchor_layout: &wgpu::BindGroupLayout,
        layout: PatchLayout,
        capacity: u32,
        indices: Option<Buffer>,
    ) -> Result<Self> {
        let sources = SlotCut::new(capacity, layout.stride)?;
        let last = capacity
            .checked_sub(1)
            .context("zero terrain slot capacity")?;
        let draw = layout.draw(last, true, layout.layers - 1)?;
        ensure!(
            i64::from(draw.base_vertex) + i64::from(layout.points) - 1 <= i64::from(i32::MAX),
            "terrain arena exceeds vertex address limit"
        );
        let size = |stride: usize| -> Result<u64> {
            u64::from(capacity)
                .checked_mul(u64::try_from(stride)?)
                .context("terrain arena extent overflow")
        };
        let vertex_size = size(layout.stride)?;
        let anchor_size = size(size_of::<A>())?;
        let index_size = u64::from(layout.indices) * 8;
        let command_size = size(
            size_of::<DrawIndexedIndirectArgs>()
                .checked_mul(usize::try_from(layout.layers)?)
                .context("terrain command extent overflow")?,
        )?;
        let limits = device.limits();
        ensure!(
            [vertex_size, anchor_size, index_size, command_size]
                .into_iter()
                .all(|size| size <= limits.max_buffer_size),
            "terrain arena exceeds GPU buffer limit"
        );
        ensure!(
            [vertex_size, anchor_size, index_size]
                .into_iter()
                .all(|size| size <= limits.max_storage_buffer_binding_size),
            "terrain arena exceeds storage binding limit"
        );
        let buffer = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let shared = BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC;
        let vertices = buffer(
            "resident terrain vertices",
            vertex_size,
            shared | BufferUsages::VERTEX,
        );
        let anchors = buffer("resident terrain anchors", anchor_size, shared);
        let anchor_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terrain patch anchor binding"),
            layout: anchor_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: anchors.as_entire_binding(),
            }],
        });
        let indices = if let Some(indices) = indices {
            indices
        } else {
            device.init_buffer(&wgpu::util::BufferInitDescriptor {
                label: Some("shared patch winding patterns"),
                contents: bytemuck::cast_slice(&layout.patterns()),
                usage: BufferUsages::INDEX | BufferUsages::STORAGE,
            })?
        };
        let indirect = buffer(
            "terrain patch indirect commands",
            command_size,
            BufferUsages::INDIRECT | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        );
        Ok(Self {
            layout,
            capacity,
            sources,
            mode: None,
            vertices,
            anchors,
            anchor_bind,
            indices,
            indirect,
            commands: Vec::new(),
            visible: 0,
        })
    }

    /// Read the immutable source ownership and capture exact dependencies.
    #[must_use = "Use the current published slot owner"]
    pub const fn sources(&self) -> &SlotCut<K, A> {
        &self.sources
    }

    /// Final drawn/contact vertices.
    #[must_use = "Bind the arena vertices directly"]
    pub const fn vertices(&self) -> &Buffer {
        &self.vertices
    }

    /// Per-slot anchor records.
    #[must_use = "Bind the arena anchor buffer directly"]
    pub const fn anchors(&self) -> &Buffer {
        &self.anchors
    }

    /// Anchor binding for the terrain rendering pipeline.
    #[must_use = "Bind the arena anchor group"]
    pub const fn anchor_bind(&self) -> &wgpu::BindGroup {
        &self.anchor_bind
    }

    /// Shared index patterns, positive then negative.
    #[must_use = "Bind the shared grid index buffer"]
    pub const fn indices(&self) -> &Buffer {
        &self.indices
    }

    /// Indirect commands stored in surface-layer-major order.
    #[must_use = "Bind the current indirect draw commands"]
    pub const fn indirect(&self) -> &Buffer {
        &self.indirect
    }

    /// Current number of drawn patches per layer.
    #[must_use = "Use the exact logical command count"]
    pub const fn visible_count(&self) -> u32 {
        self.visible
    }

    /// Number of physical patch slots.
    #[must_use = "Use the arena slot bound for source generation"]
    pub const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Grid/layer layout of the arena.
    #[must_use = "Use the shared layout for direct draws and support queries"]
    pub const fn layout(&self) -> PatchLayout {
        self.layout
    }

    pub(super) fn record_sources(&mut self, submission: &Submission) {
        self.sources.record(submission);
    }

    /// Reset source ownership on a change of authoritative source.
    pub fn clear_sources(&mut self) {
        self.sources.clear();
        self.mode = None;
        self.visible = 0;
        self.commands.clear();
    }

    /// Publish packed source writes into the final draw buffer.
    ///
    /// # Errors
    /// Rejects an obsolete plan or invalid GPU destination.
    pub fn upload_packed(
        &mut self,
        queue: &wgpu::Queue,
        plan: SlotPlan<K, A>,
    ) -> Result<UploadStats> {
        self.check_mode(UploadMode::Packed, &plan)?;
        let stats = self
            .sources
            .upload(plan, [], queue, &self.vertices, &self.anchors)?;
        self.mode = Some(UploadMode::Packed);
        Ok(stats)
    }

    /// Publish raw source writes after encoding derived geometry updates.
    ///
    /// # Errors
    /// Rejects an obsolete plan, invalid derived slot or GPU destination.
    pub(super) fn upload_raw(
        &mut self,
        queue: &wgpu::Queue,
        plan: SlotPlan<K, A>,
        raw: &Buffer,
        derived: impl IntoIterator<Item = u32>,
    ) -> Result<UploadStats> {
        self.check_mode(UploadMode::RawSource, &plan)?;
        let stats = self
            .sources
            .upload(plan, derived, queue, raw, &self.anchors)?;
        self.mode = Some(UploadMode::RawSource);
        Ok(stats)
    }

    pub(super) fn check_mode(&self, mode: UploadMode, plan: &SlotPlan<K, A>) -> Result<()> {
        ensure!(
            self.mode.is_none_or(|old| old == mode) && plan.mode() == mode,
            "terrain source representation changed without clearing ownership"
        );
        ensure!(self.sources.owns(plan), "stale terrain arena plan");
        Ok(())
    }

    /// Build and publish the layer-major indirect draw cut, excluding
    /// replaced patches before this call. Identical command bytes are
    /// retained; shrinking the logical cut needs no trailing clear.
    ///
    /// # Errors
    /// Rejects duplicate or nonresident slots before writing commands.
    pub fn write_commands(&mut self, queue: &wgpu::Queue, draws: &[PatchDraw]) -> Result<usize> {
        let mut seen = HashSet::with_capacity(draws.len());
        for draw in draws {
            ensure!(
                seen.insert(draw.slot) && self.sources.get(draw.slot).is_some(),
                "invalid or duplicate terrain draw slot"
            );
        }
        let mut commands = Vec::with_capacity(draws.len() * usize::try_from(self.layout.layers)?);
        for layer in 0..self.layout.layers {
            for draw in draws {
                commands.push(self.layout.draw(draw.slot, draw.positive, layer)?);
            }
        }
        let bytes = bytemuck::cast_slice(&commands);
        let span = changed_upload_span(bytemuck::cast_slice(&self.commands), bytes)?;
        let written = if let Some(span) = span {
            queue.upload_buffer(
                &self.indirect,
                u64::try_from(span.start)?,
                &bytes[span.clone()],
            );
            span.len()
        } else {
            0
        };
        self.visible = u32::try_from(draws.len())?;
        self.commands = commands;
        Ok(written)
    }

    /// Byte offset of one layer's indirect commands.
    ///
    /// # Errors
    /// Rejects an invalid layer.
    pub fn indirect_offset(&self, layer: u32) -> Result<u64> {
        ensure!(layer < self.layout.layers, "invalid indirect layer");
        Ok(u64::from(self.visible)
            * u64::from(layer)
            * u64::try_from(size_of::<DrawIndexedIndirectArgs>())?)
    }

    /// Fork packed geometry and publish the exact same validated source plan.
    ///
    /// The caller submits the encoder before drawing the returned cut.
    /// Only unchanged ranges are copied from the old arena; host writes
    /// cannot be overwritten by a queued old-slot copy.
    /// # Errors
    /// Rejects invalid destination layout, source mode or prospective cut.
    pub fn fork_packed(
        &self,
        gpu: GpuContext<'_>,
        encoder: &mut Recording,
        anchor_layout: &wgpu::BindGroupLayout,
        inputs: impl IntoIterator<Item = (u32, SlotPayload<K, A>)>,
    ) -> Result<(Self, UploadStats)> {
        let plan = self.sources.plan(inputs, UploadMode::Packed)?;
        let (mut next, copies) = self.fork_plan(
            gpu.device,
            encoder.encoder(),
            anchor_layout,
            &plan,
            &HashSet::new(),
        )?;
        let mut stats = next.upload_packed(gpu.queue, plan)?;
        stats.copies = copies;
        next.record_sources(encoder.submission());
        Ok((next, stats))
    }

    // Only the engine may expose a fork after publishing its exact plan.
    pub(super) fn fork_plan(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        anchor_layout: &wgpu::BindGroupLayout,
        plan: &SlotPlan<K, A>,
        rewritten: &HashSet<u32>,
    ) -> Result<(Self, CopyStats)> {
        let mode = plan.mode();
        self.check_mode(mode, plan)?;
        let mut next = Self::allocate(
            device,
            anchor_layout,
            self.layout,
            self.capacity,
            Some(self.indices.clone()),
        )?;
        next.sources.clone_from(&self.sources);
        next.mode = self.mode;
        let stride = u64::try_from(self.layout.stride)?;
        let anchor_stride = u64::try_from(size_of::<A>())?;
        let mut vertex_ranges = Vec::new();
        let mut anchor_ranges = Vec::new();
        for entry in plan.uploads() {
            if self.sources.get(entry.slot).is_none() {
                continue;
            }
            // A complete stitch dispatch writes both surface layers. Old
            // final vertices are useless in that slot, even if raw data
            // and its allocation identity did not change.
            if !rewritten.contains(&entry.slot) {
                let offset = u64::from(entry.slot) * stride;
                match (mode, &entry.vertices) {
                    (_, None) => vertex_ranges.push(offset..offset + stride),
                    (UploadMode::Packed, Some(span)) => {
                        if span.start > 0 {
                            vertex_ranges.push(offset..offset + u64::try_from(span.start)?);
                        }
                        if span.end < self.layout.stride {
                            vertex_ranges.push(offset + u64::try_from(span.end)?..offset + stride);
                        }
                    }
                    (UploadMode::RawSource, Some(_)) => {}
                }
            }
            if !entry.anchor {
                let offset = u64::from(entry.slot) * anchor_stride;
                anchor_ranges.push(offset..offset + anchor_stride);
            }
        }
        let (vertex_bytes, vertex_commands) =
            record_copies(encoder, &self.vertices, &next.vertices, vertex_ranges)?;
        let (anchor_bytes, anchor_commands) =
            record_copies(encoder, &self.anchors, &next.anchors, anchor_ranges)?;
        Ok((
            next,
            CopyStats {
                vertex_bytes,
                anchor_bytes,
                commands: vertex_commands + anchor_commands,
            },
        ))
    }
}

fn coalesce(mut spans: Vec<Range<u64>>) -> Vec<Range<u64>> {
    spans.sort_unstable_by_key(|span| span.start);
    let mut result: Vec<Range<u64>> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = result.last_mut()
            && span.start <= last.end
        {
            last.end = last.end.max(span.end);
        } else {
            result.push(span);
        }
    }
    result
}

fn record_copies(
    encoder: &mut wgpu::CommandEncoder,
    old: &Buffer,
    next: &Buffer,
    spans: Vec<Range<u64>>,
) -> Result<(usize, usize)> {
    let spans = coalesce(spans);
    let mut bytes = 0;
    for span in &spans {
        let size = span.end - span.start;
        encoder.copy_buffer_to_buffer(old, span.start, next, span.start, size);
        bytes += usize::try_from(size)?;
    }
    Ok((bytes, spans.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preservation_ranges_coalesce_without_crossing_changed_bytes() {
        assert_eq!(
            coalesce(vec![32..48, 0..16, 24..32, 16..20, 64..68]),
            vec![0..20, 24..48, 64..68],
            "adjacent slots merge, changed ranges remain untouched"
        );
    }

    #[test]
    fn layout_indexes_all_layers_and_both_windings() -> Result<()> {
        let layout = PatchLayout::new(3, 3, 16)?;
        assert_eq!(layout.points(), 16, "closed square grid");
        assert_eq!(layout.index_count(), 54, "two triangles per cell");
        let patterns = layout.patterns();
        for (positive, negative) in patterns[..54]
            .as_chunks::<3>()
            .0
            .iter()
            .zip(patterns[54..].as_chunks::<3>().0)
        {
            assert_eq!(
                *positive,
                [negative[0], negative[2], negative[1]],
                "reverse every triangle"
            );
        }
        let draw = layout.draw(7, false, 2)?;
        assert_eq!(draw.base_vertex, 368, "slot-major layer address");
        assert_eq!(draw.first_index, 54, "negative pattern");
        assert!(layout.draw(0, true, 3).is_err(), "invalid layer");
        assert!(
            PatchLayout::new(u32::MAX, 1, 16).is_err(),
            "invalid grid extent"
        );
        assert!(
            PatchLayout::new(1, 1, 3).is_err(),
            "unaligned vertex stride"
        );
        Ok(())
    }
}
