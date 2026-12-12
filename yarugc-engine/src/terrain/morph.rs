// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Resident material-complete indexed terrain geometry with immutable morph endpoints.

use super::arena::PatchAnchor;
use crate::{geometry::SurfaceVertex, gpu_work::GpuContext, kernel::Kernel};
use anyhow::{Context, Result, ensure};
use std::sync::Arc;
use wgpu::util::DrawIndexedIndirectArgs;
use yarugc_upload::{DeviceUploadExt, QueueUploadExt};

const WGSL: &str = include_str!("morph.wgsl");
const WORKGROUP_SIZE: u32 = 64;

/// Reusable compute pipeline for terrain geometry handoffs.
#[derive(Clone, Debug)]
pub struct MorphKernel(Arc<Kernel>);

impl MorphKernel {
    /// Compile one pipeline shared by all replacement surfaces on the device.
    #[must_use = "Reuse this pipeline for replacement surfaces"]
    pub fn new(device: &wgpu::Device) -> Self {
        Self(Arc::new(Kernel::new(
            device,
            "terrain surface morph",
            WGSL,
            "morph",
        )))
    }
}

/// Material-complete endpoints with one common indexed topology.
/// Layer-major vertex arrays use the same local anchor at both endpoints.
#[derive(Clone, Copy, Debug)]
pub struct MorphInput<'a> {
    /// Original displayed endpoint.
    pub visual: &'a [SurfaceVertex],
    /// Replacement endpoint in the identical vertex order.
    pub physical: &'a [SurfaceVertex],
    /// Triangle indices relative to one layer.
    pub indices: &'a [u32],
    /// Number of equally sized surface layers.
    pub layers: u32,
    /// Precise common origin and material phase.
    pub anchor: PatchAnchor,
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    layer_vertices: u32,
    layers: u32,
    index_count: u32,
    groups: [u32; 3],
    bytes: u64,
}

impl Layout {
    fn validate(input: &MorphInput<'_>, limits: &wgpu::Limits) -> Result<Self> {
        let count = u32::try_from(input.visual.len())?;
        let index_count = u32::try_from(input.indices.len())?;
        ensure!(
            input.layers > 0
                && count > 0
                && count.is_multiple_of(input.layers)
                && input.visual.len() == input.physical.len()
                && i32::try_from(count).is_ok(),
            "incompatible terrain morph endpoints"
        );
        let layer_vertices = count / input.layers;
        ensure!(
            index_count > 0
                && index_count.is_multiple_of(3)
                && input.indices.iter().all(|&index| index < layer_vertices),
            "invalid terrain morph triangle indices"
        );
        ensure!(
            input
                .visual
                .iter()
                .chain(input.physical)
                .all(|vertex| bytemuck::cast::<_, [f32; 16]>(*vertex)
                    .into_iter()
                    .all(f32::is_finite)),
            "nonfinite terrain morph endpoint"
        );
        ensure!(
            input
                .anchor
                .position
                .high
                .into_iter()
                .chain(input.anchor.position.low)
                .all(f32::is_finite)
                && input
                    .anchor
                    .phase
                    .fraction
                    .into_iter()
                    .all(|f| (0.0..1.0).contains(&f))
                && input
                    .anchor
                    .phase
                    .cells
                    .into_iter()
                    .all(|cell| cell < i32::MAX),
            "invalid terrain morph anchor"
        );
        let bytes = u64::from(count) * size_of::<SurfaceVertex>() as u64;
        let index_bytes = u64::from(index_count) * size_of::<u32>() as u64;
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        ensure!(
            bytes.max(index_bytes) <= limit,
            "terrain morph storage limit"
        );
        let groups = Kernel::dispatch_shape(
            count.div_ceil(WORKGROUP_SIZE),
            limits.max_compute_workgroups_per_dimension,
        )?;
        Ok(Self {
            layer_vertices,
            layers: input.layers,
            index_count,
            groups,
            bytes,
        })
    }
}

fn factor(morph: f64) -> Result<f32> {
    ensure!(
        morph.is_finite() && (0.0..=1.0).contains(&morph),
        "invalid terrain morph factor"
    );
    #[expect(
        clippy::cast_possible_truncation,
        reason = "The validated unit interval is narrowed to the shader parameter."
    )]
    let value = morph as f32;
    Ok(if value <= 0.0 { 0.0 } else { value })
}

/// Resident shared draw/support geometry with immutable source endpoints.
///
/// This owner is deliberately not `Clone`. A cut handoff can retain it in an
/// `Arc`, but only a unique mutable owner may advance its displayed morph.
/// Each successful update submits its own compute commands before publishing
/// the new factor; callers cannot accidentally batch conflicting uniform writes
/// into a later submission or cancel an encoded update.
#[derive(Debug)]
pub struct MorphedSurface {
    kernel: MorphKernel,
    anchor: PatchAnchor,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    anchor_bind: wgpu::BindGroup,
    morph_bind: wgpu::BindGroup,
    params: wgpu::Buffer,
    layout: Layout,
    last_morph: Option<u32>,
}

impl MorphedSurface {
    /// Validate and upload both endpoints, shared indices and anchor, then
    /// submit the initial morph before returning the drawable owner.
    ///
    /// # Errors
    /// Rejects inconsistent geometry, nonfinite attributes, invalid factors
    /// and device storage or dispatch limits, or rejected initial submission.
    pub fn new(
        gpu: GpuContext<'_>,
        kernel: &MorphKernel,
        anchor_layout: &wgpu::BindGroupLayout,
        input: MorphInput<'_>,
        morph: f64,
    ) -> Result<Self> {
        let layout = Layout::validate(&input, &gpu.device.limits())?;
        factor(morph)?;
        let device = gpu.device;
        let storage = |label, vertices: &[SurfaceVertex]| {
            device.init_buffer(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let visual = storage("original terrain morph endpoint", input.visual)?;
        let physical = storage("replacement terrain morph endpoint", input.physical)?;
        let vertices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("morphed terrain draw and support vertices"),
            size: layout.bytes,
            usage: wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terrain morph factor"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let morph_bind = kernel.0.bind(
            device,
            "terrain morph resources",
            &[&visual, &physical, &vertices, &params],
        )?;
        let indices = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("terrain morph shared indices"),
            contents: bytemuck::cast_slice(input.indices),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::STORAGE,
        })?;
        let anchor = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("terrain morph anchor"),
            contents: bytemuck::bytes_of(&input.anchor),
            usage: wgpu::BufferUsages::STORAGE,
        })?;
        let anchor_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terrain morph anchor binding"),
            layout: anchor_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: anchor.as_entire_binding(),
            }],
        });
        let mut surface = Self {
            kernel: kernel.clone(),
            anchor: input.anchor,
            vertices,
            indices,
            anchor_bind,
            morph_bind,
            params,
            layout,
            last_morph: None,
        };
        surface.set_morph(gpu, morph)?;
        Ok(surface)
    }

    /// Submit a new display factor, returning false for an identical GPU factor.
    ///
    /// # Errors
    /// Rejects an invalid factor or failed GPU submission without publishing the factor.
    pub fn set_morph(&mut self, gpu: GpuContext<'_>, morph: f64) -> Result<bool> {
        let value = factor(morph)?;
        if self.last_morph == Some(value.to_bits()) {
            return Ok(false);
        }
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("update terrain surface morph"),
            });
        gpu.queue.upload_buffer(
            &self.params,
            0,
            bytemuck::cast_slice(&[value, 0.0, 0.0, 0.0]),
        );
        self.kernel.0.dispatch(
            &mut encoder,
            "morph displayed terrain",
            &self.morph_bind,
            self.layout.groups,
        );
        let _ = yarugc_upload::submit_commands(gpu.queue, [encoder.finish()])?;
        self.last_morph = Some(value.to_bits());
        Ok(true)
    }

    /// The actual displayed vertex buffer, shared with support queries.
    #[must_use = "Bind the same displayed geometry for rendering and support"]
    pub const fn vertices(&self) -> &wgpu::Buffer {
        &self.vertices
    }

    /// Immutable indices shared by all layers.
    #[must_use = "Use the same indexed topology for every morph factor"]
    pub const fn indices(&self) -> &wgpu::Buffer {
        &self.indices
    }

    /// Common material and position anchor.
    #[must_use = "Retain the precise world origin when evaluating support"]
    pub const fn anchor(&self) -> PatchAnchor {
        self.anchor
    }

    /// Storage binding for the single common terrain anchor.
    #[must_use = "Bind the anchor alongside the displayed geometry"]
    pub const fn anchor_bind(&self) -> &wgpu::BindGroup {
        &self.anchor_bind
    }

    /// Number of surface layers.
    #[must_use = "Use one material draw for each surface layer"]
    pub const fn layers(&self) -> u32 {
        self.layout.layers
    }

    /// The common indexed draw range, addressed to the requested layer.
    ///
    /// # Errors
    /// Rejects a layer outside the uploaded geometry.
    pub fn draw(&self, layer: u32) -> Result<DrawIndexedIndirectArgs> {
        ensure!(
            layer < self.layout.layers,
            "terrain morph layer out of range"
        );
        let base_vertex = self
            .layout
            .layer_vertices
            .checked_mul(layer)
            .context("terrain morph base vertex overflow")?;
        Ok(DrawIndexedIndirectArgs {
            index_count: self.layout.index_count,
            instance_count: 1,
            first_index: 0,
            base_vertex: i32::try_from(base_vertex)?,
            first_instance: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::Zeroable;

    #[test]
    fn production_wgsl_surface_morph_is_valid() -> Result<()> {
        let module = naga::front::wgsl::parse_str(WGSL)
            .map_err(|error| anyhow::anyhow!(error.emit_to_string(WGSL)))?;
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)?;
        Ok(())
    }

    #[test]
    fn validates_shared_topology_before_upload() -> Result<()> {
        let vertices = [SurfaceVertex::zeroed(); 6];
        let anchor = PatchAnchor::zeroed();
        let limits = wgpu::Limits::default();
        let mut input = MorphInput {
            visual: &vertices,
            physical: &vertices,
            indices: &[0, 1, 2],
            layers: 2,
            anchor,
        };
        let layout = Layout::validate(&input, &limits)?;
        assert_eq!(layout.layer_vertices, 3, "common triangle per layer");
        input.indices = &[0, 1, 3];
        assert!(
            Layout::validate(&input, &limits).is_err(),
            "an index cannot escape its layer"
        );
        input.indices = &[0, 1, 2];
        input.physical = &vertices[..3];
        assert!(
            Layout::validate(&input, &limits).is_err(),
            "endpoints must have identical extents"
        );
        input.physical = &vertices;
        input.layers = 0;
        assert!(
            Layout::validate(&input, &limits).is_err(),
            "zero layers are not drawable"
        );
        input.layers = 2;
        let mut bad_vertices = vertices;
        bad_vertices[0].uv[0] = f32::NAN;
        input.physical = &bad_vertices;
        assert!(
            Layout::validate(&input, &limits).is_err(),
            "nonfinite vertex attributes rejected"
        );
        input.physical = &vertices;
        input.anchor.phase.fraction[0] = 1.0;
        assert!(
            Layout::validate(&input, &limits).is_err(),
            "invalid half-open material phase"
        );
        input.anchor = anchor;
        let limited = wgpu::Limits {
            max_storage_buffer_binding_size: 16,
            ..limits
        };
        assert!(
            Layout::validate(&input, &limited).is_err(),
            "undersized storage rejected before allocation"
        );
        assert!(factor(f64::NAN).is_err(), "nonfinite morph rejected");
        assert!(factor(1.01).is_err(), "extrapolation is not a morph");
        assert_eq!(
            factor(-0.0)?.to_bits(),
            0.0_f32.to_bits(),
            "zero has one canonical GPU identity"
        );
        Ok(())
    }
}
