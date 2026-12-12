// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Resident indexed geometry and conservative GPU cluster culling.
//!
//! The application chooses its hierarchy cut and material order. Uploaded
//! geometry stays resident and only the selected cluster IDs and camera
//! change between views.

/// View-dependent error projection and ordered level-of-detail selection.
pub mod lod;
/// CPU ray picking of immutable indexed meshes.
pub mod picking;
/// Precise floating-origin positions and projected material phases.
pub mod position;
/// Physical-pixel projection and unprojection for interactive 3D tools.
pub mod projection;
/// Stable dense GPU instance slots with transactional cut planning.
pub mod residency;
use crate::kernel::Kernel;
use bytemuck::{Pod, Zeroable};
use std::{io, ops::Range};
use yarugc_upload::{DeviceUploadExt, QueueUploadExt};

/// Shared cluster ABI and conservative back-face test for specialized shaders.
pub const CLUSTER_WGSL: &str = include_str!("cluster.wgsl");

/// Complete GPU cluster visibility kernel.
pub const CULL_WGSL: &str = concat!(include_str!("cluster.wgsl"), include_str!("cull.wgsl"));

const WORKGROUP_SIZE: u32 = 64;
const INDIRECT_STRIDE: u64 = size_of::<wgpu::util::DrawIndexedIndirectArgs>() as u64;

fn dot(left: [f64; 3], right: [f64; 3]) -> f64 {
    left[0].mul_add(right[0], left[1].mul_add(right[1], left[2] * right[2]))
}

fn cross(left: [f64; 3], right: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        left[j].mul_add(right[k], -left[k] * right[j])
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Packed render vertex, shared by indexed geometry and terrain refinement.
///
/// Terrain reuses the scalar and secondary UV channels for elevation,
/// water depth, river coverage and radial components; material policy
/// determines their interpretation. All fields are tightly packed f32s.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SurfaceVertex {
    /// Position relative to the geometry anchor.
    pub position: [f32; 3],
    /// Unit normal or source radial direction.
    pub normal: [f32; 3],
    /// Linear RGB.
    pub color: [f32; 3],
    /// Primary texture coordinates.
    pub uv: [f32; 2],
    /// Alpha cutoff, or terrain elevation channel.
    pub alpha_cutoff: f32,
    /// Secondary texture coordinates, or terrain material parameters.
    pub uv2: [f32; 2],
    /// Local horizontal coordinates.
    pub local_xz: [f32; 2],
}

/// GPU metadata for an immutable indexed triangle cluster.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GpuCluster {
    /// Bounding sphere center and radius in the geometry coordinate frame.
    pub sphere: [f32; 4],
    /// Normal axis and minimum cosine. A nonpositive cosine disables culling.
    pub cone: [f32; 4],
    /// First index, index count, and two reserved words.
    pub indexed: [u32; 4],
}

/// Camera in the same coordinate frame as the resident cluster spheres.
#[derive(Clone, Copy, Debug)]
pub struct CullView {
    /// Six inward-facing normalized WebGPU clip-space planes.
    pub planes: [[f32; 4]; 6],
    /// Perspective eye position.
    pub eye: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct CullUniform {
    planes: [[f32; 4]; 6],
    eye: [f32; 4],
    count: [u32; 4],
}

fn storage_size<T>(len: usize, limit: u64) -> io::Result<u64> {
    let bytes = u64::try_from(len)
        .ok()
        .and_then(|len| len.checked_mul(size_of::<T>() as u64))
        .filter(|&bytes| bytes > 0 && bytes <= limit)
        .ok_or_else(|| invalid("resident geometry buffer exceeds the device limit"))?;
    Ok(bytes)
}

fn validate_geometry<V>(
    vertices: &[V],
    indices: &[u32],
    clusters: &[GpuCluster],
) -> io::Result<()> {
    if indices
        .iter()
        .any(|&index| index as usize >= vertices.len())
    {
        return Err(invalid("resident geometry index outside the vertex array"));
    }
    for cluster in clusters {
        let [first, count, reserved_a, reserved_b] = cluster.indexed;
        if reserved_a != 0
            || reserved_b != 0
            || count == 0
            || !count.is_multiple_of(3)
            || first
                .checked_add(count)
                .is_none_or(|end| end as usize > indices.len())
        {
            return Err(invalid("invalid resident cluster triangle range"));
        }
        if !cluster
            .sphere
            .into_iter()
            .chain(cluster.cone)
            .all(f32::is_finite)
            || cluster.sphere[3] < 0.0
            || cluster.cone[3] > 1.0
            || (cluster.cone[3] > 0.0
                && !unit_direction([cluster.cone[0], cluster.cone[1], cluster.cone[2]]))
        {
            return Err(invalid("invalid resident cluster bounds"));
        }
    }
    Ok(())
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

fn upload<T: Pod>(
    device: &wgpu::Device,
    label: &'static str,
    data: &[T],
    usage: wgpu::BufferUsages,
) -> io::Result<wgpu::Buffer> {
    device.init_buffer(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage,
    })
}

/// One resident immutable mesh and its GPU-selected indirect draw stream.
#[derive(Debug)]
pub struct ResidentClusters {
    vertex: wgpu::Buffer,
    index: wgpu::Buffer,
    metadata: wgpu::Buffer,
    selected: wgpu::Buffer,
    commands: wgpu::Buffer,
    uniform: wgpu::Buffer,
    kernel: Kernel,
    binding: wgpu::BindGroup,
    capacity: u32,
    selected_count: u32,
    dispatch: [u32; 3],
    dispatch_limit: u32,
}

impl ResidentClusters {
    /// Upload the geometry and cluster metadata once.
    ///
    /// # Errors
    /// Rejects invalid topology, bounds, allocation sizes or dispatch capacity.
    pub fn new<V: Pod>(
        device: &wgpu::Device,
        vertices: &[V],
        indices: &[u32],
        clusters: &[GpuCluster],
    ) -> io::Result<Self> {
        validate_geometry(vertices, indices, clusters)?;
        let limits = device.limits();
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        storage_size::<V>(vertices.len(), limits.max_buffer_size)?;
        storage_size::<u32>(indices.len(), limits.max_buffer_size)?;
        storage_size::<GpuCluster>(clusters.len(), limit)?;
        let selected_bytes = storage_size::<u32>(clusters.len(), limit)?;
        let command_bytes =
            storage_size::<wgpu::util::DrawIndexedIndirectArgs>(clusters.len(), limit)?;
        let capacity = u32::try_from(clusters.len()).map_err(io::Error::other)?;
        Kernel::dispatch_shape(
            capacity.div_ceil(WORKGROUP_SIZE),
            limits.max_compute_workgroups_per_dimension,
        )?;
        let vertex = upload(
            device,
            "resident cluster vertices",
            vertices,
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::STORAGE,
        )?;
        let index = upload(
            device,
            "resident cluster indices",
            indices,
            wgpu::BufferUsages::INDEX | wgpu::BufferUsages::STORAGE,
        )?;
        let metadata = upload(
            device,
            "resident cluster bounds",
            clusters,
            wgpu::BufferUsages::STORAGE,
        )?;
        let selected = allocate(
            device,
            "selected cluster IDs",
            selected_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let commands = allocate(
            device,
            "GPU cluster indirect draws",
            command_bytes,
            wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_SRC,
        );
        let uniform = allocate(
            device,
            "cluster cull camera",
            size_of::<CullUniform>() as u64,
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        let kernel = Kernel::new(device, "resident cluster culling", CULL_WGSL, "cull");
        let binding = kernel.bind(
            device,
            "resident cluster cull buffers",
            &[&metadata, &selected, &commands, &uniform],
        )?;
        Ok(Self {
            vertex,
            index,
            metadata,
            selected,
            commands,
            uniform,
            kernel,
            binding,
            capacity,
            selected_count: 0,
            dispatch: [0, 1, 1],
            dispatch_limit: limits.max_compute_workgroups_per_dimension,
        })
    }

    /// Resident render vertex storage, also available to compute passes.
    #[must_use = "Bind the resident vertex buffer for rendering or compute"]
    pub const fn vertices(&self) -> &wgpu::Buffer {
        &self.vertex
    }

    /// Resident triangle indices, also available to compute passes.
    #[must_use = "Bind the resident index buffer for rendering or compute"]
    pub const fn indices(&self) -> &wgpu::Buffer {
        &self.index
    }

    /// Resident cluster metadata.
    #[must_use = "Bind the cluster bounds for downstream compute"]
    pub const fn metadata(&self) -> &wgpu::Buffer {
        &self.metadata
    }

    /// GPU-written indirect commands, in the caller's selected cluster order.
    #[must_use = "Use the commands after recording culling"]
    pub const fn commands(&self) -> &wgpu::Buffer {
        &self.commands
    }

    /// Number of currently selected cluster slots.
    #[must_use = "Use the count to bound indirect draws"]
    pub const fn selected_count(&self) -> u32 {
        self.selected_count
    }

    /// Publish an ordered hierarchy cut without reuploading geometry.
    /// A missing view emits all selected draws without visibility rejection.
    ///
    /// # Errors
    /// Rejects invalid IDs, count, camera or dispatch dimensions.
    pub fn select(
        &mut self,
        queue: &wgpu::Queue,
        selected: &[u32],
        view: Option<CullView>,
    ) -> io::Result<()> {
        let count = u32::try_from(selected.len()).map_err(io::Error::other)?;
        if count > self.capacity || selected.iter().any(|&id| id >= self.capacity) {
            return Err(invalid("selected cluster IDs exceed resident capacity"));
        }
        let dispatch = Kernel::dispatch_shape(count.div_ceil(WORKGROUP_SIZE), self.dispatch_limit)?;
        if let Some(view) = view {
            validate_view(view)?;
        }
        if count > 0 {
            queue.upload_buffer(&self.selected, 0, bytemuck::cast_slice(selected));
        }
        self.selected_count = count;
        self.dispatch = dispatch;
        self.write_view(queue, view);
        Ok(())
    }

    /// Change the camera or disable culling while retaining the selected cut.
    ///
    /// # Errors
    /// Rejects nonfinite camera coordinates or planes.
    pub fn set_view(&self, queue: &wgpu::Queue, view: Option<CullView>) -> io::Result<()> {
        if let Some(view) = view {
            validate_view(view)?;
        }
        self.write_view(queue, view);
        Ok(())
    }

    fn write_view(&self, queue: &wgpu::Queue, view: Option<CullView>) {
        let mut uniform = CullUniform::zeroed();
        uniform.count[0] = self.selected_count;
        if let Some(view) = view {
            let [x, y, z] = view.eye;
            uniform.planes = view.planes;
            uniform.eye = [x, y, z, 1.0];
            uniform.count[1] = 1;
        }
        queue.upload_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
    }

    /// Record indirect command generation for the current cut, applying visibility
    /// rejection only when a view was supplied.
    pub fn encode_commands(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.selected_count != 0 {
            self.kernel.dispatch(
                encoder,
                "resident cluster visibility",
                &self.binding,
                self.dispatch,
            );
        }
    }

    /// Draw a selected slot range with the application's bound material pipeline.
    ///
    /// Returns false for empty or out-of-range slots. The device must support
    /// multi-draw indexed indirect, as required by the calling renderer.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, range: Range<u32>) -> bool {
        if range.is_empty() || range.end > self.selected_count {
            return false;
        }
        pass.set_vertex_buffer(0, self.vertex.slice(..));
        pass.set_index_buffer(self.index.slice(..), wgpu::IndexFormat::Uint32);
        pass.multi_draw_indexed_indirect(
            &self.commands,
            u64::from(range.start) * INDIRECT_STRIDE,
            range.end - range.start,
        );
        true
    }
    /// Capture each GPU-selected cluster with an unambiguous draw namespace.
    /// # Errors
    /// Propagates invalid command ranges and exhausted primitive ordinals.
    pub fn draw_primitives(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        range: Range<u32>,
        sequence: &mut crate::primitive::PrimitiveSequence,
        category: u32,
    ) -> io::Result<()> {
        let count = range
            .end
            .checked_sub(range.start)
            .ok_or_else(|| io::Error::other("invalid primitive cluster range"))?;
        if range.end > self.selected_count {
            return Err(io::Error::other("invalid primitive cluster range"));
        }
        if count == 0 {
            return Ok(());
        }
        pass.set_vertex_buffer(0, self.vertex.slice(..));
        pass.set_index_buffer(self.index.slice(..), wgpu::IndexFormat::Uint32);
        sequence.draw_indirect(
            pass,
            category,
            &self.commands,
            u64::from(range.start) * INDIRECT_STRIDE,
            count,
        )
    }
}

pub(super) fn unit_direction(normal: [f32; 3]) -> bool {
    let squared = normal
        .into_iter()
        .map(|x| f64::from(x).powi(2))
        .sum::<f64>();
    (squared - 1.0).abs() <= 8.0 * f64::from(f32::EPSILON)
}

fn validate_view(view: CullView) -> io::Result<()> {
    if !view
        .eye
        .into_iter()
        .chain(view.planes.into_iter().flatten())
        .all(f32::is_finite)
    {
        return Err(invalid("nonfinite cluster camera"));
    }
    if view.planes.iter().any(|plane| {
        let normal = [plane[0], plane[1], plane[2]];
        if normal.into_iter().all(|x| x == 0.0) {
            plane[3] < 0.0
        } else {
            !unit_direction(normal)
        }
    }) {
        return Err(invalid(
            "cluster frustum plane must be normalized or disabled",
        ));
    }
    Ok(())
}

/// Extract inward WebGPU frustum planes from a column-major view-projection matrix.
///
/// A degenerate infinite-far plane is disabled. Normalization uses f64 so a
/// very small or large finite projection does not overflow a squared norm.
#[must_use = "Use the planes for conservative world-space sphere culling"]
#[expect(
    clippy::cast_possible_truncation,
    reason = "The normalized planes use the f32 uniform ABI."
)]
pub fn frustum_planes(columns: [[f32; 4]; 4]) -> [[f32; 4]; 6] {
    let row = |r| columns.map(|column| f64::from(column[r]));
    let [x, y, z, w] = [row(0), row(1), row(2), row(3)];
    let combine =
        |a: [f64; 4], b: [f64; 4], sign: f64| std::array::from_fn(|i| sign.mul_add(b[i], a[i]));
    [
        combine(w, x, 1.0),
        combine(w, x, -1.0),
        combine(w, y, 1.0),
        combine(w, y, -1.0),
        z,
        combine(w, z, -1.0),
    ]
    .map(|plane| {
        let length = plane[0].hypot(plane[1]).hypot(plane[2]);
        if length == 0.0 || !length.is_finite() {
            return [0.0, 0.0, 0.0, f32::MAX];
        }
        let normalized = plane.map(|component| (component / length) as f32);
        if normalized.into_iter().all(f32::is_finite) {
            normalized
        } else {
            [0.0, 0.0, 0.0, f32::MAX]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composed_visibility_shader_is_valid() -> Result<(), Box<dyn std::error::Error>> {
        let module = naga::front::wgsl::parse_str(CULL_WGSL)?;
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)?;
        Ok(())
    }

    #[test]
    fn dispatch_covers_large_cuts_without_overflow() -> io::Result<()> {
        assert_eq!(Kernel::dispatch_shape(0, 2)?, [0, 1, 1]);
        assert_eq!(Kernel::dispatch_shape(1, 2)?, [1, 1, 1]);
        assert_eq!(Kernel::dispatch_shape(3, 2)?, [2, 2, 1]);
        assert!(
            Kernel::dispatch_shape(5, 2).is_err(),
            "device workgroup capacity must be enforced"
        );
        assert_eq!(
            Kernel::dispatch_shape(u32::MAX.div_ceil(WORKGROUP_SIZE), 65_535)?,
            [65_535, 1_025, 1]
        );
        Ok(())
    }

    #[test]
    fn identity_matrix_uses_webgpu_clip_planes() {
        let planes = frustum_planes([
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 1., 0.],
            [0., 0., 0., 1.],
        ]);
        assert_eq!(planes[0], [1., 0., 0., 1.]);
        assert_eq!(planes[1], [-1., 0., 0., 1.]);
        assert_eq!(planes[4], [0., 0., 1., 0.]);
        assert_eq!(planes[5], [0., 0., -1., 1.]);
    }

    #[test]
    fn cluster_range_validation_rejects_bad_indices_and_bounds() {
        let mut cluster = GpuCluster {
            sphere: [0., 0., 0., 1.],
            cone: [0., 0., 1., 1.],
            indexed: [0, 3, 0, 0],
        };
        assert!(
            validate_geometry(&[0_u32; 3], &[0, 1, 2], &[cluster]).is_ok(),
            "valid cluster must be accepted"
        );
        assert!(
            validate_geometry(&[0_u32; 3], &[0, 1, 3], &[cluster]).is_err(),
            "out-of-range vertex rejected"
        );
        cluster.indexed[0] = u32::MAX;
        assert!(
            validate_geometry(&[0_u32; 3], &[0, 1, 2], &[cluster]).is_err(),
            "overflowing range rejected"
        );
        cluster.indexed = [0, 3, 0, 0];
        cluster.sphere[3] = -1.;
        assert!(
            validate_geometry(&[0_u32; 3], &[0, 1, 2], &[cluster]).is_err(),
            "negative sphere radius rejected"
        );
    }
}
