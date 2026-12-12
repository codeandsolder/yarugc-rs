// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

#![recursion_limit = "256"]

//! Actual GPU benchmark for arbitrary relative mesh poses.
#[path = "mesh_contacts/compact.rs"]
mod compact;
#[path = "mesh_contacts/containment.rs"]
mod containment;
#[path = "mesh_contacts/envelope.rs"]
mod envelope;
#[path = "mesh_contacts/impact.rs"]
mod impact;
#[path = "mesh_contacts/order.rs"]
mod order;
#[path = "mesh_contacts/packed.rs"]
mod packed;
#[path = "mesh_contacts/planes.rs"]
mod planes;
#[path = "mesh_contacts/sweep.rs"]
mod sweep;
#[path = "mesh_contacts/timing.rs"]
mod timing;
use std::{error::Error, io, time::Instant};
use yarugc_engine::gpu_work::Recording;
use yarugc_engine::gpu_work::TrackedStorage;
use yarugc_engine::terrain::mesh_contacts::{
    CandidateDispatch, Domain, MeshBatch, MeshCatalog, MeshContact, MeshPair, MeshQueries,
    MeshSource, Midphase, QuerySettings,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Matrix = [[f32; 4]; 4];
const IDENTITY: Matrix = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];

fn pose(angle: f32, x: f32, y: f32, z: f32) -> Matrix {
    let (sin, cos) = angle.sin_cos();
    [
        [cos, sin, 0., 0.],
        [-sin, cos, 0., 0.],
        [0., 0., 1., 0.],
        [x, y, z, 1.],
    ]
}
fn sample<T: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    queries: &MeshBatch<T>,
) -> Result<Vec<T>> {
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let encoder = &mut recording;
    queries.encode(encoder)?;
    let snapshot = queries.snapshot(device, encoder)?;
    let _ = recording.submit(queue)?;
    let mut pending = snapshot.begin()?;
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok(pending
        .try_take()?
        .ok_or_else(|| io::Error::other("missing mesh query results"))?)
}

struct Geometry {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
}
impl Geometry {
    fn source(&self) -> MeshSource<'_> {
        MeshSource {
            positions: &self.positions,
            indices: &self.indices,
        }
    }
    fn tile(&mut self, x: f32, y: f32, size: f32) -> Result<()> {
        let i = u32::try_from(self.positions.len())?;
        self.positions.extend([
            [x, y, 0.],
            [x + size, y, 0.],
            [x + size, y + size, 0.],
            [x, y + size, 0.],
        ]);
        self.indices.extend([i, i + 1, i + 2, i, i + 2, i + 3]);
        Ok(())
    }
}

fn geometry() -> Result<[Geometry; 3]> {
    let triangle = Geometry {
        positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        indices: vec![0, 1, 2],
    };
    let mut frame = Geometry {
        positions: Vec::new(),
        indices: Vec::new(),
    };
    for y in 0..16_u16 {
        for x in 0..16_u16 {
            if !(3..13).contains(&x) || !(3..13).contains(&y) {
                frame.tile(f32::from(x) - 8., f32::from(y) - 8., 1.)?;
            }
        }
    }
    let panel = Geometry {
        positions: vec![[0., -0.2, 0.], [4., -0.2, 0.], [4., 0.2, 0.], [0., 0.2, 0.]],
        indices: vec![0, 1, 2, 0, 2, 3],
    };
    Ok([triangle, frame, panel])
}

struct Cases {
    poses: Vec<Matrix>,
    pairs: Vec<MeshPair>,
    rotations: std::ops::Range<usize>,
}
fn cases() -> Result<Cases> {
    let mut poses = vec![
        IDENTITY,
        pose(0., 0., 0., 0.05),
        pose(0., 0., 0., 0.25),
        pose(0., 0.7, 0.7, 0.),
        pose(0., 0.2, 0.2, 0.),
        pose(0., 0., 0., 0.),
    ];
    // Crossing vertical triangle; endpoints lie on opposite sides.
    poses.push([
        [1., 0., 0., 0.],
        [0., 0., 1., 0.],
        [0., -1., 0., 0.],
        [0.2, 0.2, -0.5, 1.],
    ]);
    poses.push([
        [2., 0., 0., 0.],
        [0.4, 0.5, 0., 0.],
        [0., 0., 2., 0.],
        [0.1, 0.1, 0.02, 1.],
    ]);
    let mut pairs = (1..=4)
        .map(|i| MeshPair {
            meshes: [0, 0],
            transforms: [0, i],
        })
        .collect::<Vec<_>>();
    pairs.extend([
        MeshPair {
            meshes: [0, 0],
            transforms: [0, 6],
        },
        MeshPair {
            meshes: [0, 0],
            transforms: [0, 7],
        },
        MeshPair {
            meshes: [0, 1],
            transforms: [0, 0],
        },
        MeshPair {
            meshes: [2, 1],
            transforms: [5, 0],
        },
    ]);
    let test_count = pairs.len();
    // The rotating panel is translated toward the square frame. Its
    // corner may touch at some orientations and stay in the hole at others.
    for i in 0..360_u16 {
        let angle = f32::from(i).to_radians();
        let index = u32::try_from(poses.len())?;
        poses.push(pose(angle, 2.0, 0.0, 0.025));
        pairs.push(MeshPair {
            meshes: [2, 1],
            transforms: [index, 0],
        });
    }
    let rotation_end = pairs.len();
    for i in 0..36_u16 {
        let angle = f32::from(i) * std::f32::consts::TAU / 36.0;
        let index = u32::try_from(poses.len())?;
        poses.push(pose(angle, 12.0, 3.0 * angle.sin(), 0.05));
        pairs.push(MeshPair {
            meshes: [1, 1],
            transforms: [index, 0],
        });
    }
    Ok(Cases {
        poses,
        pairs,
        rotations: test_count..rotation_end,
    })
}

const fn direct_settings(mode: Midphase) -> QuerySettings {
    QuerySettings {
        margin: 0.1,
        mode,
        domain: Domain::Surface,
        dispatch: CandidateDispatch::Direct,
    }
}

fn check(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<()> {
    let geometry = geometry()?;
    sweep::check(device, queue, &geometry[2])?;
    containment::check(device, queue)?;
    impact::check(device, queue)?;
    compact::check(device, queue, &geometry)?;
    envelope::check(device, queue, &geometry)?;
    order::check(device, queue, &geometry)?;
    planes::check(device, queue, &geometry)?;
    packed::check(device, queue, &geometry)?;
    check_traversals(device, queue, &geometry)
}

fn check_traversals(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    geometry: &[Geometry],
) -> Result<()> {
    let catalog = MeshCatalog::new(
        device,
        &geometry.iter().map(Geometry::source).collect::<Vec<_>>(),
    )?;
    let Cases {
        poses,
        pairs,
        rotations,
    } = cases()?;
    let matrices = TrackedStorage::from_data(
        device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("test resident animated matrices"),
            contents: bytemuck::cast_slice(&poses),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        },
    )?;
    let plain = catalog.queries(device, &matrices, &pairs, direct_settings(Midphase::Bvh))?;
    let voxels = catalog.queries(
        device,
        &matrices,
        &pairs,
        direct_settings(Midphase::VoxelBvh),
    )?;
    let a = sample(device, queue, &plain)?;
    let b = sample(device, queue, &voxels)?;
    for (i, (a, b)) in a.iter().zip(&b).enumerate() {
        assert_eq!(a.features, b.features, "feature mismatch {i}: {a:?} {b:?}");
        assert_eq!(a.point_a, b.point_a, "point mismatch {i}");
        assert_eq!(a.point_b, b.point_b, "point mismatch {i}");
        assert_eq!(
            a.features[3], 0,
            "Separated fixture must not report an invalid result"
        );
    }
    check_fixtures(&a);
    check_resident_rotation(
        device,
        queue,
        &matrices,
        &voxels,
        &a[rotations],
        catalog.resident_bytes(),
    )?;
    let dual = catalog.queries(
        device,
        &matrices,
        &pairs,
        direct_settings(Midphase::DualBvh),
    )?;
    let dual_voxel = catalog.queries(
        device,
        &matrices,
        &pairs,
        direct_settings(Midphase::DualVoxelBvh),
    )?;
    let c = sample(device, queue, &dual)?;
    let d = sample(device, queue, &dual_voxel)?;
    for other in [&c, &d] {
        for (i, (a, b)) in a.iter().zip(other).enumerate() {
            assert_eq!(
                a.features, b.features,
                "dual feature mismatch {i}: {a:?} {b:?}"
            );
            assert_eq!(a.point_a, b.point_a, "dual point A {i}");
            assert_eq!(a.point_b, b.point_b, "dual point B {i}");
        }
    }
    for (name, q, results) in [
        ("bvh", &plain, &a),
        ("voxel_bvh", &voxels, &b),
        ("dual_bvh", &dual, &c),
        ("dual_voxel", &dual_voxel, &d),
    ] {
        benchmark(device, queue, name, q, results)?;
    }
    Ok(())
}

fn check_resident_rotation(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    matrices: &TrackedStorage,
    voxels: &MeshQueries,
    rotating: &[MeshContact],
    resident_bytes: u64,
) -> Result<()> {
    check_rotations(rotating)?;
    let hits = rotating.iter().filter(|c| c.features[2] > 0).count();
    assert!(
        hits > 0 && hits < rotating.len(),
        "Rotating fixture must include both hit and miss cases"
    );
    // Modify only the resident pose, not the mesh or bind group.
    write_matrix(
        device,
        queue,
        matrices,
        5 * 64,
        bytemuck::bytes_of(&pose(0., 3., 0., 0.)),
    )?;
    let updated = sample(device, queue, voxels)?;
    assert!(
        updated[7].features[2] > 0,
        "Updated transform must produce a contact"
    );
    write_matrix(
        device,
        queue,
        matrices,
        5 * 64,
        bytemuck::bytes_of(&IDENTITY),
    )?;
    println!(
        "MESH_ROTATION cases={} hits={hits} resident_bytes={resident_bytes} exact_mode_agreement=true",
        rotating.len()
    );
    Ok(())
}

fn check_fixtures(a: &[MeshContact]) {
    for (i, expected) in [true, false, false, true, true, true, false, false]
        .into_iter()
        .enumerate()
    {
        assert_eq!(a[i].features[2] > 0, expected, "fixture {i}: {:?}", a[i]);
    }
    assert!(
        (a[0].point_a[3] - 0.0025).abs() < 1e-6,
        "Separated witnesses must retain their squared separation"
    );
    assert!(
        a[4].point_a[3] < 1e-10,
        "Crossing surfaces must have zero separation"
    );
    assert!(
        a[5].point_a[3] < 0.000_401,
        "Near-contact pair must remain within the distance threshold"
    );
}

fn check_rotations(rotating: &[MeshContact]) -> Result<()> {
    for (i, result) in rotating.iter().enumerate() {
        let angle = f64::from(u16::try_from(i)?).to_radians();
        let (sin, cos) = angle.sin_cos();
        let mut gap = f64::INFINITY;
        for x in [0.0_f64, 4.0] {
            for y in [-0.2_f64, 0.2] {
                let px = x.mul_add(cos, (-y).mul_add(sin, 2.0));
                let py = x.mul_add(sin, y * cos);
                gap = gap.min(5.0 - px.abs()).min(5.0 - py.abs());
            }
        }
        let expected = gap.max(0.0).hypot(0.025);
        assert_eq!(
            result.features[2] > 0,
            expected <= 0.1,
            "analytic rotating case {i}"
        );
        if result.features[2] > 0 {
            assert!(
                (f64::from(result.point_a[3]).sqrt() - expected).abs() < 2e-5,
                "analytic distance case {i}: {result:?} expected {expected}"
            );
        }
    }
    Ok(())
}
fn write_matrix(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    matrices: &TrackedStorage,
    offset: u64,
    bytes: &[u8],
) -> Result<()> {
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    recording.upload_storage(device, matrices, offset, bytes)?;
    let _ = recording.submit(queue)?;
    Ok(())
}

fn benchmark(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    name: &str,
    queries: &MeshQueries,
    results: &[MeshContact],
) -> Result<()> {
    let mut times = Vec::new();
    for _ in 0..12 {
        let start = Instant::now();
        let mut encoder = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        for _ in 0..16 {
            queries.encode(&mut encoder)?;
        }
        let _ = encoder.submit(queue)?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        times.push(start.elapsed().as_secs_f64() * 1000. / 16.);
    }
    times.sort_by(f64::total_cmp);
    let sums = |i: usize| {
        results
            .iter()
            .map(|r| u64::from(r.statistics[i]))
            .sum::<u64>()
    };
    println!(
        "MESH_BENCH mode={name} pairs={} median_ms={:.6} visits={} triangle_tests={} mask_rejections={}",
        results.len(),
        times[6],
        sums(0),
        sums(1),
        sums(2)
    );

    Ok(())
}

fn main() -> Result<()> {
    use yarugc_engine::device::{
        AdapterSelection, DeviceRequest, ENCODER_TIMESTAMPS, NativeInstance, OptionalCapability,
    };
    let instance = NativeInstance::new(wgpu::Backends::VULKAN);
    let packed_only = std::env::args().any(|arg| arg == "--packed-only");
    let name = std::env::args().skip(1).find(|arg| arg != "--packed-only");
    let selection = name.as_deref().map_or(
        AdapterSelection::Power(wgpu::PowerPreference::None),
        AdapterSelection::Name,
    );
    let adapter = pollster::block_on(instance.select(selection, None, wgpu::Features::empty()))?;
    println!("MESH_GPU adapter={}", adapter.get_info().name);
    let (device, queue) = pollster::block_on(
        DeviceRequest {
            optional_capabilities: vec![OptionalCapability::new(ENCODER_TIMESTAMPS)],
            ..Default::default()
        }
        .open(&adapter),
    )?;
    if packed_only {
        packed::check(&device, &queue, &geometry()?)
    } else {
        check(&device, &queue)
    }
}
