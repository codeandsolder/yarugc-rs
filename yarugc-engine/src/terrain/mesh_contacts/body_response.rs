// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU body transforms and predictive, separated-surface impact impulses.
//!
//! This stage is intentionally not an overlap correction solver. Coincident
//! witnesses and contained solids request refinement instead of guessing
//! penetration axes. The existing articulated state buffer is authoritative.
use super::{Kernel, MeshContact, invalid, output_buffer, storage};
use crate::terrain::physics::RigidBody;
use crate::{
    gpu_work::{Recording, StorageAccess, TrackedStorage},
    readback::RecordedReadback,
};
use std::io;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
/// Animated collision-mesh instance attached to a rigid body.
pub struct BodyMeshInstance {
    /// Body index, remaining words reserved.
    pub metadata: [u32; 4],
    /// Mesh-local to body-local transform, including animated node pose.
    pub local: [[f32; 4]; 4],
    /// Instantaneous derivative of the local affine matrix (per second).
    ///
    /// Zero for an ordinary rigid-body collider. For a prescribed motor or
    /// animation this adds the surface velocity relative to the owning body's
    /// rigid motion.
    pub local_rate: [[f32; 4]; 4],
}

/// Compose resident physics bodies and animated local matrices directly
/// into the same matrix ABI consumed by the mesh query kernel.
#[derive(Debug)]
pub struct BodyMeshPoses {
    kernel: Kernel,
    bind: wgpu::BindGroup,
    bodies: TrackedStorage,
    instances: TrackedStorage,
    matrices: TrackedStorage,
    groups: u32,
}
impl BodyMeshPoses {
    /// # Errors
    /// Rejects invalid buffer dimensions, usage or dispatch size.
    pub fn new(
        device: &wgpu::Device,
        bodies: &TrackedStorage,
        instances: &TrackedStorage,
    ) -> io::Result<Self> {
        let count = buffer_count::<BodyMeshInstance>(device, instances.buffer())?;
        buffer_count::<RigidBody>(device, bodies.buffer())?;
        let matrices =
            output_buffer::<[[f32; 4]; 4]>(device, count, "resident physical mesh transforms")?;
        let kernel = Kernel::new(
            device,
            "compose body mesh poses",
            concat!(
                include_str!("../physics/body.wgsl"),
                include_str!("../physics/body_math.wgsl"),
                include_str!("body_poses.wgsl")
            ),
            "compose",
        );
        let bind = kernel.bind(
            device,
            "body mesh poses",
            &[bodies.buffer(), instances.buffer(), &matrices],
        )?;
        Ok(Self {
            kernel,
            bind,
            bodies: bodies.clone(),
            instances: instances.clone(),
            matrices: TrackedStorage::from_uninitialized(matrices),
            groups: count.div_ceil(64),
        })
    }
    #[must_use = "Bind the authoritative mesh matrices"]
    /// Resident composed instance matrices.
    pub const fn matrices(&self) -> &TrackedStorage {
        &self.matrices
    }
    /// Record the body-to-mesh transform composition.
    /// # Errors
    /// Rejects unavailable input storage or conflicting pending accesses.
    pub fn encode(&self, recording: &mut Recording) -> io::Result<()> {
        recording.encode_storage(
            &[
                StorageAccess::Read(&self.bodies),
                StorageAccess::Read(&self.instances),
                StorageAccess::Write(&self.matrices),
            ],
            |encoder| {
                self.kernel.dispatch(
                    encoder,
                    "compose physical mesh poses",
                    &self.bind,
                    [self.groups, 1, 1],
                );
            },
        )
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
/// Resolved or unresolved per-pair impact telemetry.
pub struct MeshImpact {
    /// World-space point and pre-solve closing normal speed (m/s).
    pub point_speed: [f32; 4],
    /// Actual impulse on A (N s), normal impulse magnitude.
    pub impulse_normal: [f32; 4],
    /// 0 no contact, 1 impulse, 2 separating, 3 refine/unresolved.
    ///
    /// Second and third words retain the original triangle IDs.
    pub metadata: [u32; 4],
}

const SOURCE: &str = concat!(
    include_str!("../physics/body.wgsl"),
    include_str!("../physics/body_math.wgsl"),
    include_str!("../physics/sphere_pair_math.wgsl"),
    include_str!("impulse.wgsl")
);

fn buffer_count<T>(device: &wgpu::Device, buffer: &wgpu::Buffer) -> io::Result<u32> {
    let stride = size_of::<T>() as u64;
    let count = u32::try_from(buffer.size() / stride).map_err(io::Error::other)?;
    if count == 0
        || !buffer.size().is_multiple_of(stride)
        || !buffer.usage().contains(wgpu::BufferUsages::STORAGE)
        || buffer.size() > device.limits().max_storage_buffer_binding_size
        || count.div_ceil(64) > device.limits().max_compute_workgroups_per_dimension
    {
        return Err(invalid("invalid resident mesh physics buffer"));
    }
    Ok(count)
}

fn adjacency(count: u32, links: &[MeshImpactLink]) -> io::Result<(Vec<u32>, Vec<u32>)> {
    let count = usize::try_from(count).map_err(io::Error::other)?;
    let entries = links
        .len()
        .checked_mul(2)
        .and_then(|len| u32::try_from(len).ok())
        .ok_or_else(|| invalid("mesh response adjacency exceeds index domain"))?;
    // Count and prefix-sum once, then fill the contiguous CSR array in
    // original pair order. No allocation per body or incremental ID growth.
    let extent = count
        .checked_add(1)
        .ok_or_else(|| invalid("mesh adjacency count overflow"))?;
    let mut offsets = vec![0_u32; extent];
    for link in links {
        let [a, b] = link.bodies.map(|id| id as usize);
        if a == b || a >= count || b >= count {
            return Err(invalid("invalid mesh response body mapping"));
        }
        offsets[a + 1] += 1;
        offsets[b + 1] += 1;
    }
    for i in 1..offsets.len() {
        offsets[i] += offsets[i - 1];
    }
    let mut cursors = offsets[..count].to_vec();
    let mut ids = vec![0; entries as usize];
    for (index, link) in links.iter().enumerate() {
        let index = u32::try_from(index).map_err(io::Error::other)?;
        for body in link.bodies {
            let cursor = &mut cursors[body as usize];
            ids[*cursor as usize] = index;
            *cursor += 1;
        }
    }
    Ok((offsets, ids))
}

/// The two owning bodies and their corresponding animated mesh instances.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct MeshImpactLink {
    /// Indices of the two rigid bodies.
    pub bodies: [u32; 2],
    /// Indices of the corresponding mesh instances.
    pub instances: [u32; 2],
}

/// One symmetric Jacobi impact sweep.
///
/// Body poses remain unchanged; impulses are written back to their
/// authoritative state buffer.
#[derive(Debug)]
pub struct MeshImpulses {
    prediction: Kernel,
    gather: Kernel,
    predict_bind: wgpu::BindGroup,
    gather_bind: wgpu::BindGroup,
    states: TrackedStorage,
    instances: TrackedStorage,
    contacts: TrackedStorage,
    impacts: TrackedStorage,
    pair_groups: u32,
    body_groups: u32,
}
impl MeshImpulses {
    /// Bind query results in the same order as the two-body link array.
    ///
    /// # Errors
    /// Rejects invalid mappings, aliased resources and buffer sizes. The
    /// authoritative states require storage usage; no copy destination is needed.
    pub fn new(
        device: &wgpu::Device,
        states: &TrackedStorage,
        instances: &TrackedStorage,
        contacts: &TrackedStorage,
        links: &[MeshImpactLink],
    ) -> io::Result<Self> {
        let bodies = buffer_count::<RigidBody>(device, states.buffer())?;
        let pairs = buffer_count::<MeshContact>(device, contacts.buffer())?;
        let instance_count = buffer_count::<BodyMeshInstance>(device, instances.buffer())?;
        if links.len() != pairs as usize
            || states.buffer() == contacts.buffer()
            || states.buffer() == instances.buffer()
            || links
                .iter()
                .any(|link| link.instances.iter().any(|&i| i >= instance_count))
        {
            return Err(invalid("invalid mesh impact buffer mapping"));
        }
        let (offsets, ids) = adjacency(bodies, links)?;
        let links = storage(
            device,
            "mesh impact body links",
            bytemuck::cast_slice(links),
        )?;
        let offsets = storage(
            device,
            "mesh body adjacency offsets",
            bytemuck::cast_slice(&offsets),
        )?;
        let ids = storage(
            device,
            "mesh body adjacency IDs",
            bytemuck::cast_slice(&ids),
        )?;
        let raw = output_buffer::<MeshImpact>(device, pairs, "unrelaxed mesh impulses")?;
        let impacts = output_buffer::<MeshImpact>(device, pairs, "applied mesh impulses")?;
        let prediction = Kernel::new(device, "predict mesh impulses", SOURCE, "predict_impulses");
        let gather = Kernel::new(device, "gather mesh impulses", SOURCE, "gather_impulses");
        let predict_bind = prediction.bind_numbered(
            device,
            "mesh impulse inputs",
            &[
                (0, states.buffer()),
                (1, contacts.buffer()),
                (2, &links),
                (3, &raw),
                (8, instances.buffer()),
            ],
        );
        let gather_bind = gather.bind_numbered(
            device,
            "mesh impulse gather",
            &[
                (2, &links),
                (3, &raw),
                (4, &offsets),
                (5, &ids),
                (6, states.buffer()),
                (7, &impacts),
            ],
        );
        Ok(Self {
            prediction,
            gather,
            predict_bind,
            gather_bind,
            states: states.clone(),
            instances: instances.clone(),
            contacts: contacts.clone(),
            impacts: TrackedStorage::from_uninitialized(impacts),
            pair_groups: pairs.div_ceil(64),
            body_groups: bodies.div_ceil(64),
        })
    }
    /// Record the symmetric impulse prediction and gather passes.
    /// # Errors
    /// Rejects missing or conflicting input/output storage accesses.
    pub fn encode(&self, recording: &mut Recording) -> io::Result<()> {
        recording.encode_storage(
            &[
                StorageAccess::ReadWrite(&self.states),
                StorageAccess::Read(&self.instances),
                StorageAccess::Read(&self.contacts),
                StorageAccess::Write(&self.impacts),
            ],
            |encoder| {
                self.prediction.dispatch(
                    encoder,
                    "predict mesh impulses",
                    &self.predict_bind,
                    [self.pair_groups, 1, 1],
                );
                self.gather.dispatch(
                    encoder,
                    "gather reciprocal mesh impulses",
                    &self.gather_bind,
                    [self.body_groups, 1, 1],
                );
            },
        )
    }

    /// Snapshot authoritative body states for regression validation.
    /// # Errors
    /// Rejects an unrelated pending write. The source must have `COPY_SRC` usage.
    pub fn snapshot_states(
        &self,
        device: &wgpu::Device,
        recording: &mut Recording,
    ) -> io::Result<RecordedReadback<RigidBody>> {
        self.states.reserve_read(recording)?;
        let buffer = self.states.buffer();
        Ok(RecordedReadback::copy(
            device,
            recording,
            buffer,
            0,
            buffer.size(),
        ))
    }

    /// Resident impact telemetry for downstream GPU consumers.
    #[must_use = "Consume actual impulses and unresolved contacts"]
    pub const fn impacts(&self) -> &TrackedStorage {
        &self.impacts
    }

    /// Record impact telemetry for asynchronous readback.
    /// # Errors
    /// Rejects uninitialized impacts or an unrelated pending write.
    pub fn snapshot(
        &self,
        device: &wgpu::Device,
        recording: &mut Recording,
    ) -> io::Result<RecordedReadback<MeshImpact>> {
        self.impacts.reserve_read(recording)?;
        let buffer = self.impacts.buffer();
        Ok(RecordedReadback::copy(
            device,
            recording,
            buffer,
            0,
            buffer.size(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contiguous_adjacency_preserves_pair_order_and_empty_body_ranges() -> io::Result<()> {
        let links = [[3, 0], [1, 3], [3, 4], [0, 4], [3, 0]].map(|pair| MeshImpactLink {
            bodies: pair,
            instances: pair,
        });
        let (offsets, ids) = adjacency(6, &links)?;
        assert_eq!(offsets, [0, 3, 4, 4, 8, 10, 10]);
        assert_eq!(ids, [0, 3, 4, 1, 0, 1, 2, 4, 2, 3]);
        assert_eq!(adjacency(3, &[])?, (vec![0; 4], vec![]));
        for pair in [[0, 0], [0, 6], [u32::MAX, 1]] {
            assert!(
                adjacency(
                    6,
                    &[MeshImpactLink {
                        bodies: pair,
                        instances: pair
                    }]
                )
                .is_err()
            );
        }
        Ok(())
    }
}
