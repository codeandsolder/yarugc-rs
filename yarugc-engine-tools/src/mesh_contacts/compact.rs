// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use super::{Geometry, IDENTITY, Result, benchmark, cases, pose, sample, write_matrix};
use yarugc_engine::gpu_work::TrackedStorage;
use yarugc_engine::terrain::mesh_contacts::{
    CandidateDispatch, Domain, MeshCatalog, MeshPair, Midphase, QuerySettings,
};

pub(super) fn check(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    geometry: &[Geometry],
) -> Result<()> {
    let catalog = MeshCatalog::new(
        device,
        &geometry.iter().map(Geometry::source).collect::<Vec<_>>(),
    )?;
    let mut cases = cases()?;
    let distant = u32::try_from(cases.poses.len())?;
    cases.poses.push(pose(0.3, 500.0, 500.0, 500.0));
    let singular = u32::try_from(cases.poses.len())?;
    cases.poses.push([[0.; 4]; 4]);
    cases.pairs.extend((0..4096).map(|_| MeshPair {
        meshes: [1, 1],
        transforms: [0, distant],
    }));
    cases.pairs.push(MeshPair {
        meshes: [1, 1],
        transforms: [0, singular],
    });
    let matrices = TrackedStorage::from_data(
        device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("broadphase fixture poses"),
            contents: bytemuck::cast_slice(&cases.poses),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        },
    )?;
    let settings = QuerySettings {
        margin: 0.1,
        mode: Midphase::VoxelBvh,
        domain: Domain::ClosedSolid,
        dispatch: CandidateDispatch::Direct,
    };
    let direct = catalog.queries(device, &matrices, &cases.pairs, settings)?;
    let compact = catalog.queries(
        device,
        &matrices,
        &cases.pairs,
        QuerySettings {
            dispatch: CandidateDispatch::Compact,
            ..settings
        },
    )?;
    let expected = sample(device, queue, &direct)?;
    let actual = sample(device, queue, &compact)?;
    for (a, b) in expected.iter().zip(&actual) {
        assert_eq!(
            a.features, b.features,
            "Compaction must preserve contact feature identities"
        );
        assert_eq!(a.point_a, b.point_a, "Compaction must preserve witness A");
        assert_eq!(a.point_b, b.point_b, "Compaction must preserve witness B");
        assert_eq!(
            a.normal, b.normal,
            "Compaction must preserve contact normal"
        );
    }
    assert_eq!(
        actual.last().map(|a| a.features[3]),
        Some(1),
        "Compaction must retain the invalid-input status"
    );
    benchmark(device, queue, "direct_sparse", &direct, &expected)?;
    benchmark(device, queue, "compact_sparse", &compact, &actual)?;
    // The same batch must reset its atomic counter on every dispatch and
    // clear old results when the resident poses move away.
    write_matrix(
        device,
        queue,
        &matrices,
        0,
        bytemuck::bytes_of(&pose(0.0, 900.0, 900.0, 900.0)),
    )?;
    let expected = sample(device, queue, &direct)?;
    let actual = sample(device, queue, &compact)?;
    for (a, b) in expected.iter().zip(&actual) {
        assert_eq!(
            a.features, b.features,
            "Dual traversal must preserve feature identities"
        );
        assert_eq!(
            a.point_a, b.point_a,
            "Dual traversal must preserve witness A"
        );
    }
    write_matrix(device, queue, &matrices, 0, bytemuck::bytes_of(&IDENTITY))?;
    println!(
        "MESH_COMPACT pairs={} exact=true invalid_pose_preserved=true repeated_pose_updates=true",
        actual.len()
    );
    Ok(())
}
