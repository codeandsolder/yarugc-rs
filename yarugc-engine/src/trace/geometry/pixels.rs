// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Bounded screen-space reduction for dense opaque timeline geometry.

use super::{TraceGpuView, TraceLaneRows, TraceScopeStyle, TraceViewport, buffer_entry};
use anyhow::{Context, Result};

/// Shared compute uniform: integer physical grid and render transform.
/// A zero width disables pixel reduction for the sparse rectangle path.
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct Grid {
    left: u32,
    width: u32,
    top: u32,
    rows: u32,
    extent: [f32; 2],
    row_height: f32,
    leaf_base: u32,
}

const _: () = assert!(size_of::<Grid>() == 32, "trace pixel grid layout");

impl Grid {
    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixel positions are render coordinates."
    )]
    pub(super) fn plan(
        view: TraceViewport,
        rows: &[TraceLaneRows],
        gpu: Option<TraceGpuView<'_>>,
        styles: &[TraceScopeStyle],
        candidates: u32,
        limits: &wgpu::Limits,
    ) -> Self {
        if view.row_height == 0 || view.left >= view.extent[0] {
            return Self::default();
        }
        // Source-over with translucent bars is order-dependent even when
        // covered by another translucent bar. Keep exact rectangle compositing.
        if styles
            .iter()
            .any(|style| style.visible != 0 && style.color >> 24 != 255)
        {
            return Self::default();
        }
        let mut top = u32::MAX;
        let mut bottom = 0;
        let mut phase = None;
        let lanes = rows
            .iter()
            .map(|row| (row.top, row.count))
            .chain(gpu.into_iter().map(|row| (row.top, row.count)));
        for (start, count) in lanes.filter(|&(start, count)| count != 0 && start < view.extent[1]) {
            let offset = start % view.row_height;
            if phase.is_some_and(|previous| previous != offset) {
                return Self::default();
            }
            phase = Some(offset);
            top = top.min(start);
            bottom = bottom.max(
                start
                    .saturating_add(count.saturating_mul(view.row_height))
                    .min(view.extent[1]),
            );
        }
        if top >= bottom {
            return Self::default();
        }
        let width = view.extent[0] - view.left;
        let Some(leaf_base) = width.checked_next_power_of_two() else {
            return Self::default();
        };
        let grid = Self {
            left: view.left,
            width,
            top,
            rows: (bottom - top).div_ceil(view.row_height),
            extent: view.extent.map(|value| value as f32),
            row_height: view.row_height as f32,
            leaf_base,
        };
        let Some(count) = grid.width.checked_mul(grid.rows) else {
            return Self::default();
        };
        let Some(winners) = grid
            .leaf_base
            .checked_mul(2)
            .and_then(|stride| stride.checked_mul(grid.rows))
        else {
            return Self::default();
        };
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        // One prepared instance per pixel/row rather than per event.
        // Require at least 16x reduction: lower density A/B measurements
        // were dominated by extra preparation rather than raster overdraw.
        if candidates <= count.saturating_mul(16)
            || u64::from(count) * super::prepare::RECT_BYTES > limit
            || u64::from(winners) * 4 > limit
        {
            return Self::default();
        }
        grid
    }

    pub(super) const fn count(self) -> u32 {
        self.width * self.rows
    }

    pub(super) const fn winner_count(self) -> u32 {
        self.leaf_base * 2 * self.rows
    }
}

#[derive(Debug)]
pub(super) struct Resolve {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

impl Resolve {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let read = wgpu::BufferBindingType::Storage { read_only: true };
        let write = wgpu::BufferBindingType::Storage { read_only: false };
        let compute = wgpu::ShaderStages::COMPUTE;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace pixel winner resolve"),
            entries: &[
                buffer_entry(
                    0,
                    wgpu::BufferBindingType::Uniform,
                    false,
                    size_of::<super::prepare::LabelView>() as u64,
                    compute,
                ),
                buffer_entry(1, read, false, 4, compute),
                buffer_entry(2, read, false, 4, compute),
                buffer_entry(3, write, false, super::prepare::RECT_BYTES, compute),
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("trace pixel winner resolve"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("../pixels.wgsl"),
                    "\n",
                    include_str!("../resolve_pixels.wgsl")
                )
                .into(),
            ),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("trace pixel winner resolve"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("trace pixel winner resolve"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("resolve_pixels"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        Self { layout, pipeline }
    }

    pub(super) fn bind(
        &self,
        device: &wgpu::Device,
        view: &wgpu::Buffer,
        winners: &wgpu::Buffer,
        records: &wgpu::Buffer,
        output: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("trace pixel winner resources"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: view.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: winners.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: records.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: output.as_entire_binding(),
                },
            ],
        })
    }

    pub(super) fn encode<'a>(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        bindings: impl Iterator<Item = Option<&'a wgpu::BindGroup>>,
        count: u32,
    ) -> Result<()> {
        let [x, y, z] = crate::kernel::Kernel::dispatch_shape(
            count.div_ceil(64),
            device.limits().max_compute_workgroups_per_dimension,
        )?;
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("resolve screen-space trace winners"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);
        for binding in bindings {
            pass.set_bind_group(0, binding.context("missing pixel resolve binding")?, &[]);
            pass.dispatch_workgroups(x, y, z);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hierarchical_pixel_winners_match_exhaustive_overlaps() {
        for width in [1_usize, 3, 8, 17, 127] {
            let base = width.next_power_of_two();
            let mut tree = vec![0_u32; base * 2];
            let mut reference = vec![0_u32; width];
            for (rank, (start, end)) in (0..width)
                .flat_map(|start| (start + 1..=width).map(move |end| (start, end)))
                .enumerate()
            {
                let rank = u32::try_from(rank + 1).unwrap();
                reference[start..end].fill(rank);
                let mut left = base + start;
                let mut right = base + end;
                while left < right {
                    if left & 1 != 0 {
                        tree[left] = tree[left].max(rank);
                        left += 1;
                    }
                    if right & 1 != 0 {
                        right -= 1;
                        tree[right] = tree[right].max(rank);
                    }
                    left /= 2;
                    right /= 2;
                }
            }
            for (x, expected) in reference.into_iter().enumerate() {
                let mut node = base + x;
                let mut actual = 0;
                while node != 0 {
                    actual = actual.max(tree[node]);
                    node /= 2;
                }
                assert_eq!(actual, expected, "hierarchical interval winner");
            }
        }
    }

    #[test]
    fn pixel_grid_is_bounded_and_only_reduces_opaque_aligned_geometry() {
        let view = TraceViewport {
            origin_ns: 0,
            duration_ns: 100,
            extent: [100, 100],
            left: 20,
            row_height: 10,
        };
        let mut rows = [TraceLaneRows {
            lane: 0,
            first_depth: 0,
            count: 2,
            top: 20,
        }];
        let limits = wgpu::Limits::default();
        assert_eq!(
            Grid::plan(view, &rows, None, &[], 10_000, &limits).count(),
            160
        );
        assert_eq!(Grid::plan(view, &rows, None, &[], 100, &limits).count(), 0);
        assert_eq!(
            Grid::plan(view, &rows, None, &[], 10_000, &limits).winner_count(),
            512
        );
        let style = TraceScopeStyle {
            color: 0x7fff_ffff,
            visible: 1,
        };
        assert_eq!(
            Grid::plan(view, &rows, None, &[style], 10_000, &limits).count(),
            0
        );
        rows[0].top = 95;
        assert_eq!(
            Grid::plan(view, &rows, None, &[], 10_000, &limits).count(),
            80
        );
    }
}
