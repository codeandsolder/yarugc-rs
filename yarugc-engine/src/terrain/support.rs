// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Rendering-only ground support offsets from actual GPU mesh triangles.
//!
//! The resulting buffer can be consumed by object/meshlet instance
//! transforms without any readback or change to the physical object pose.
use crate::geometry::{position::SplitPosition, unit_direction};
use crate::kernel::Kernel;
use anyhow::{Result, ensure};
use std::ops::Range;
use wgpu::util::DeviceExt;

mod candidates;
pub use candidates::SupportCandidates;

/// Shared visual pose ABI; compose after `SPLIT_POSITION_WGSL`.
pub const VISUAL_POSE_WGSL: &str = include_str!("visual_pose.wgsl.inc");

const SOURCE: &str = concat!(
    include_str!("../geometry/position.wgsl"),
    include_str!("visual_pose.wgsl.inc"),
    include_str!("support.wgsl.inc")
);

// Keep CPU geometry in f64 until the validated GPU ABI is produced.
fn narrow(point: [f64; 3]) -> Result<[f32; 4]> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "GPU vector ABI; finite representable output is checked"
    )]
    let [x, y, z] = point.map(|component| component as f32);
    ensure!(
        [x, y, z].into_iter().all(f32::is_finite),
        "support vector is not representable"
    );
    Ok([x, y, z, 0.0])
}

fn normalized(up: [f64; 3]) -> Result<[f32; 4]> {
    ensure!(
        up.into_iter().all(f64::is_finite),
        "nonfinite support direction"
    );
    // Scaling before the norm handles finite vectors at either extreme
    // of f64 without underflowing their length or overflowing its square.
    let scale = up.into_iter().map(f64::abs).fold(0.0, f64::max);
    ensure!(scale > 0.0, "zero support direction");
    let scaled = up.map(|component| component / scale);
    let length = scaled
        .into_iter()
        .map(|component| component * component)
        .sum::<f64>()
        .sqrt();
    narrow(scaled.map(|component| component / length))
}

fn valid_direction([x, y, z, _]: [f32; 4]) -> bool {
    unit_direction([x, y, z])
}

/// One indexed mesh and local support line, with a caller-owned result slot.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SupportQuery {
    point: [f32; 4],
    up: [f32; 4],
    range: [u32; 4],
    destination: [u32; 4],
}

impl SupportQuery {
    /// The point is the physical support location relative to the exact
    /// mesh anchor, computed in f64 before narrowing. A signed result is
    /// a visual offset in metres along `up`, not an authoritative height.
    ///
    /// # Errors
    /// Rejects invalid directions, coordinates and index/vertex layout.
    pub fn new(
        point: [f64; 3],
        up: [f64; 3],
        base_vertex: u32,
        indices: Range<u32>,
        vertex_stride: u32,
        destination: u32,
    ) -> Result<Self> {
        let point = narrow(point)?;
        let up = normalized(up)?;
        ensure!(
            indices.start < indices.end
                && (indices.end - indices.start).is_multiple_of(3)
                && vertex_stride >= 3,
            "invalid support triangle range"
        );
        Ok(Self {
            point,
            up,
            range: [
                base_vertex,
                indices.start,
                indices.end - indices.start,
                vertex_stride,
            ],
            destination: [destination, 0, 0, 0],
        })
    }
}

/// Signed visual displacement, or an explicit missing intersection.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SupportHit {
    offset: f32,
    valid: u32,
    padding: [u32; 2],
}
impl SupportHit {
    /// Signed offset in metres, absent if no valid covering triangle exists.
    #[must_use = "A missing triangle must not be treated as zero offset"]
    pub const fn offset_m(self) -> Option<f32> {
        if self.valid == 1 {
            Some(self.offset)
        } else {
            None
        }
    }
}

/// Canonical model origin and radial support direction for a group of
/// candidate triangles belonging to one visible instance.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PoseQuery {
    origin: SplitPosition,
    up: [f32; 4],
    range: [u32; 4],
}

impl PoseQuery {
    /// # Errors
    /// Rejects nonfinite origins, invalid directions or reversed ranges.
    pub fn new(origin: [f64; 3], up: [f64; 3], hits: Range<u32>) -> Result<Self> {
        let origin = SplitPosition::new(origin)?;
        let up = normalized(up)?;
        ensure!(hits.start <= hits.end, "invalid support pose range");
        Ok(Self {
            origin,
            up,
            range: [hits.start, hits.end, 0, 0],
        })
    }
}

/// Render-only high/low translation and correction. The fourth correction
/// component is one for a valid hit, zero for no covering triangle.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct VisualPose {
    /// Canonical split world origin, unchanged by support resolution.
    pub origin: SplitPosition,
    /// Visual displacement and valid-hit flag.
    pub correction: [f32; 4],
}

/// A batch reads immutable, already displaced and stitched render buffers.
///
/// Buffer layout is indexed triangles with XYZ as the first three f32 words
/// of each vertex. Multiple candidate patches for one object can be queried
/// independently and their outermost valid hit selected by its consumer.
#[derive(Debug)]
pub struct TerrainSupport {
    pipeline: Kernel,
    resolve: Kernel,
}

impl TerrainSupport {
    /// Construct both pipelines from the same resident shader module.
    #[must_use = "Use this pipeline for visible-object terrain support"]
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("visual terrain support"),
            source: wgpu::ShaderSource::Wgsl(SOURCE.into()),
        });
        Self {
            pipeline: Kernel::from_module(
                device,
                "visual terrain support",
                &shader,
                "support",
                &[],
            ),
            resolve: Kernel::from_module(
                device,
                "resolve visual poses",
                &shader,
                "resolve_poses",
                &[],
            ),
        }
    }

    /// Allocate one shared result buffer for all geometry batches. Result
    /// indices are assigned by the caller in anchor order, independently
    /// of the source mesh buffer or dispatch order.
    ///
    /// # Errors
    /// Rejects a result batch exceeding device storage limits.
    pub fn allocate_hits(device: &wgpu::Device, count: u32) -> Result<Option<wgpu::Buffer>> {
        if count == 0 {
            return Ok(None);
        }
        let size = u64::from(count) * u64::try_from(size_of::<SupportHit>())?;
        let limits = device.limits();
        ensure!(
            size <= limits
                .max_storage_buffer_binding_size
                .min(limits.max_buffer_size),
            "terrain support output limit"
        );
        Ok(Some(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("visual object support offsets"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })))
    }

    /// Encode after terrain geometry/morph writes, before using the
    /// resulting offsets in instance transforms. No GPU fence or readback.
    ///
    /// # Errors
    /// Rejects incompatible buffers, index ranges or device-limit overflow.
    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        vertices: &wgpu::Buffer,
        indices: &wgpu::Buffer,
        queries: &[SupportQuery],
        output: &wgpu::Buffer,
    ) -> Result<()> {
        if queries.is_empty() {
            return Ok(());
        }
        let vertex_words = vertices.size() / 4;
        let index_words = indices.size() / 4;
        ensure!(
            vertices.usage().contains(wgpu::BufferUsages::STORAGE)
                && indices.usage().contains(wgpu::BufferUsages::STORAGE)
                && vertices.size().is_multiple_of(4)
                && indices.size().is_multiple_of(4)
                && vertex_words >= 3
                && index_words >= 3
                && u32::try_from(vertex_words).is_ok()
                && u32::try_from(index_words).is_ok(),
            "incompatible terrain support buffers"
        );
        let output_count = output.size() / u64::try_from(size_of::<SupportHit>())?;
        let mut destinations = std::collections::HashSet::with_capacity(queries.len());
        ensure!(
            output.usage().contains(wgpu::BufferUsages::STORAGE)
                && output
                    .size()
                    .is_multiple_of(u64::try_from(size_of::<SupportHit>())?),
            "invalid terrain support output buffer"
        );
        for q in queries {
            ensure!(
                u64::from(q.destination[0]) < output_count && destinations.insert(q.destination[0]),
                "invalid or repeated terrain support destination"
            );
            let [base, start, count, stride] = q.range;
            ensure!(
                stride >= 3
                    && count >= 3
                    && count.is_multiple_of(3)
                    && q.point.into_iter().all(f32::is_finite)
                    && valid_direction(q.up)
                    && u64::from(base) * u64::from(stride) + 3 <= vertex_words
                    && u64::from(start) + u64::from(count) <= index_words,
                "terrain support range outside geometry buffer"
            );
        }
        let limits = device.limits();
        let query_bytes = u64::try_from(size_of_val(queries))?;
        let count = u32::try_from(queries.len())?;
        let hit_bytes = output.size();
        let storage_limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        ensure!(
            [vertices.size(), indices.size(), query_bytes, hit_bytes]
                .into_iter()
                .all(|size| size <= storage_limit),
            "terrain support storage limit"
        );
        let groups = Kernel::dispatch_shape(count, limits.max_compute_workgroups_per_dimension)?;
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("visible terrain support queries"),
            contents: bytemuck::cast_slice(queries),
            usage: wgpu::BufferUsages::STORAGE,
        });
        self.pipeline.encode(
            device,
            encoder,
            "visual support offsets",
            &[vertices, indices, &input, output],
            groups,
        )?;
        Ok(())
    }
    /// Reduce a hit batch to one render-only pose per instance.
    ///
    /// # Errors
    /// Rejects incompatible buffers, invalid ranges and device limit overflow.
    pub fn resolve_poses(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        hits: Option<&wgpu::Buffer>,
        poses: &[PoseQuery],
    ) -> Result<Option<wgpu::Buffer>> {
        if poses.is_empty() {
            return Ok(None);
        }
        let empty;
        let hit_stride = u64::try_from(size_of::<SupportHit>())?;
        let count = hits.map_or(0, |b| b.size() / hit_stride);
        let hits = if let Some(hits) = hits {
            ensure!(
                hits.usage().contains(wgpu::BufferUsages::STORAGE)
                    && hits.size() > 0
                    && hits.size().is_multiple_of(hit_stride),
                "invalid support hit buffer"
            );
            hits
        } else {
            empty = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("empty support hit buffer"),
                contents: &[0; size_of::<SupportHit>()],
                usage: wgpu::BufferUsages::STORAGE,
            });
            &empty
        };
        ensure!(
            poses.iter().all(|p| p.range[0] <= p.range[1]
                && u64::from(p.range[1]) <= count
                && p.origin
                    .high
                    .into_iter()
                    .chain(p.origin.low)
                    .all(f32::is_finite)
                && valid_direction(p.up)),
            "pose hit range outside buffer"
        );
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let pose_bytes = u64::try_from(size_of_val(poses))?;
        let n = u32::try_from(poses.len())?;
        let output_bytes = u64::from(n) * u64::try_from(size_of::<VisualPose>())?;
        ensure!(
            [pose_bytes, output_bytes, hits.size()]
                .into_iter()
                .all(|b| b <= limit),
            "visual pose storage limit"
        );
        let groups =
            Kernel::dispatch_shape(n.div_ceil(64), limits.max_compute_workgroups_per_dimension)?;
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("visual pose queries"),
            contents: bytemuck::cast_slice(poses),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resolved visual poses"),
            size: output_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let bind = self.resolve.bind_numbered(
            device,
            "visual pose resources",
            &[(3, hits), (4, &input), (5, &output)],
        );
        self.resolve
            .dispatch(encoder, "resolve visual poses", &bind, groups);
        Ok(Some(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn production_wgsl_terrain_support_is_valid()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let module = naga::front::wgsl::parse_str(SOURCE)?;
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)?;
        Ok(())
    }

    #[test]
    fn rejects_nonphysical_support_inputs() {
        assert!(SupportQuery::new([0.0; 3], [0.0; 3], 0, 0..3, 3, 0).is_err());
        assert!(SupportQuery::new([0.0; 3], [0.0, 1.0, 0.0], 0, 0..4, 3, 0).is_err());
        assert!(SupportQuery::new([0.0; 3], [0.0, 1.0, 0.0], 0, 0..3, 2, 0).is_err());
        assert!(SupportQuery::new([f64::MAX; 3], [0.0, 1.0, 0.0], 0, 0..3, 3, 0).is_err());
        assert!(PoseQuery::new([f64::NAN; 3], [0.0, 1.0, 0.0], 0..0).is_err());
    }

    #[test]
    fn extreme_finite_directions_keep_a_unit_norm() -> Result<()> {
        for up in [[f64::MAX; 3], [f64::from_bits(1); 3], [0.0, -f64::MAX, 0.0]] {
            let unit = normalized(up)?;
            assert!(
                valid_direction(unit),
                "finite nonzero direction remains normalizable"
            );
        }
        Ok(())
    }
}
