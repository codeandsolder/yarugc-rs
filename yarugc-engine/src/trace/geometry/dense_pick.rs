// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Resolve exact original event identity from prepared pixel winners.

use super::{RecordedTraceHit, TraceGeometry, batch, buffer_entry, pick, prepare};
use crate::gpu_work::GpuContext;
use anyhow::{Context, Result};
use std::num::NonZeroU64;

#[derive(Debug)]
pub(super) struct DensePicker {
    layout: wgpu::BindGroupLayout,
    ordinary: wgpu::ComputePipeline,
    arrays: Option<wgpu::ComputePipeline>,
    point: wgpu::Buffer,
    result: wgpu::Buffer,
    pages: Vec<PageBinding>,
}

#[derive(Debug)]
struct PageBinding {
    winners: wgpu::Buffer,
    directory: wgpu::Buffer,
    group: wgpu::BindGroup,
}

impl DensePicker {
    pub(super) fn new(
        device: &wgpu::Device,
        geometry: &TraceGeometry,
        array_layout: Option<&wgpu::BindGroupLayout>,
    ) -> Self {
        let uniform = wgpu::BufferBindingType::Uniform;
        let stages = wgpu::ShaderStages::COMPUTE;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("dense trace winner inspection"),
            entries: &[
                buffer_entry(0, uniform, false, 16, stages),
                buffer_entry(
                    1,
                    uniform,
                    false,
                    size_of::<prepare::LabelView>() as u64,
                    stages,
                ),
                buffer_entry(2, uniform, true, batch::BYTES, stages),
                buffer_entry(
                    3,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    false,
                    4,
                    stages,
                ),
                buffer_entry(
                    4,
                    wgpu::BufferBindingType::Storage { read_only: false },
                    false,
                    size_of::<super::TraceHit>() as u64,
                    stages,
                ),
            ],
        });
        let ordinary = geometry.compute_pipeline(
            device,
            &layout,
            &geometry.interval_layout,
            "dense trace winner",
            concat!(
                include_str!("../geometry.wgsl"),
                "\n",
                include_str!("../interval_single.wgsl"),
                "\n",
                include_str!("../pixels.wgsl"),
                "\n",
                include_str!("../batch.wgsl"),
                "\n",
                include_str!("../hit.wgsl"),
                "\n",
                include_str!("../dense_pick.wgsl")
            ),
            "pick_pixel",
        );
        let arrays = array_layout.map(|inputs| {
            geometry.compute_pipeline(
                device,
                &layout,
                inputs,
                "dense shared-lease winner",
                concat!(
                    include_str!("../interval_array.wgsl"),
                    "\n",
                    include_str!("../geometry.wgsl"),
                    "\n",
                    include_str!("../pixels.wgsl"),
                    "\n",
                    include_str!("../batch.wgsl"),
                    "\n",
                    include_str!("../hit.wgsl"),
                    "\n",
                    include_str!("../dense_pick.wgsl")
                ),
                "pick_pixel",
            )
        });
        let point = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dense trace pointer"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            layout,
            ordinary,
            arrays,
            point,
            result: pick::hit_buffer(device),
            pages: Vec::new(),
        }
    }

    fn bind_pages(&mut self, device: &wgpu::Device, prepared: &prepare::Prepared) {
        let directory = prepared.pick_directory().buffer();
        let mut count = 0;
        for (index, winners) in prepared.winner_buffers().enumerate() {
            count = index + 1;
            if self
                .pages
                .get(index)
                .is_some_and(|page| page.winners == *winners && page.directory == *directory)
            {
                continue;
            }
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("dense trace winner resources"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.point.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: prepared.pick_view().as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: directory,
                            offset: 0,
                            size: NonZeroU64::new(batch::BYTES),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: winners.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self.result.as_entire_binding(),
                    },
                ],
            });
            let page = PageBinding {
                winners: winners.clone(),
                directory: directory.clone(),
                group,
            };
            if index == self.pages.len() {
                self.pages.push(page);
            } else {
                self.pages[index] = page;
            }
        }
        self.pages.truncate(count);
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pointer position uses shader pixel centers."
    )]
    pub(super) fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        geometry: &TraceGeometry,
        encoder: &mut wgpu::CommandEncoder,
        point: [u32; 2],
        prepared: &prepare::Prepared,
    ) -> Result<RecordedTraceHit> {
        self.bind_pages(gpu.device, prepared);
        gpu.queue.write_buffer(
            &self.point,
            0,
            bytemuck::bytes_of(&[point[0], point[1], 0, 0]),
        );
        encoder.clear_buffer(&self.result, 0, None);
        let global = geometry
            .global
            .as_ref()
            .context("missing dense trace viewport")?;
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("inspect retained screen-space winner"),
                timestamp_writes: None,
            });
            let directory = prepared.pick_directory();
            let pipeline = if directory.uses_array() {
                self.arrays
                    .as_ref()
                    .context("missing dense lease array pipeline")?
            } else {
                &self.ordinary
            };
            pass.set_pipeline(pipeline);
            let y = point[1] as f32 + 0.5;
            for dispatch in directory.dispatches() {
                if !geometry.row_contains(dispatch.lane_offset, y) {
                    continue;
                }
                let page = self
                    .pages
                    .get(dispatch.page)
                    .context("missing dense pick page")?;
                pass.set_bind_group(0, global, &[dispatch.lane_offset]);
                pass.set_bind_group(1, &dispatch.binding, &[]);
                pass.set_bind_group(2, &page.group, &[dispatch.offset]);
                pass.dispatch_workgroups(1, 1, 1);
            }
        }
        Ok(pick::copy_hit(gpu.device, encoder, &self.result))
    }
}
