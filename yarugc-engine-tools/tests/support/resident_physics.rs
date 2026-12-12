// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Queue-ordered physics updates without full-body scratch copies.

use super::{Result, device};
use yarugc_engine::{
    gpu_work::{Recording, StorageAccess, TrackedStorage},
    readback::PendingReadback,
    terrain::{
        TerrainRequest, TerrainSample,
        mesh_contacts::{BodyMeshInstance, MeshContact, MeshImpact, MeshImpactLink, MeshImpulses},
        physics::{
            Collider, ContactMaterial, ContactMaterialField, PhysicsConfig, PhysicsGpu, PinnedGrid,
            PresentationHistory, PresentationTime, RenderPose, RigidBody, StepBatch,
        },
    },
};

const IDENTITY: [[f32; 4]; 4] = [
    [1., 0., 0., 0.],
    [0., 1., 0., 0.],
    [0., 0., 1., 0.],
    [0., 0., 0., 1.],
];

const fn body() -> RigidBody {
    RigidBody {
        position: [-0.0, 0., 0., 1.],
        rotation: [0., 0., 0., 1.],
        velocity: [0., -0.0, 0., 0.],
        angular: [-0.0, 0., 0., 1.],
        inverse_inertia: [1., 1., 1., 0.],
        metadata: [0, 1, 0, 0],
        clock: [u32::MAX - 1, 17, 0, 0],
    }
}

fn storage<T: bytemuck::Pod>(
    device: &wgpu::Device,
    label: &str,
    values: &[T],
    additional_usage: wgpu::BufferUsages,
) -> std::io::Result<TrackedStorage> {
    TrackedStorage::from_data(
        device,
        &wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(values),
            usage: wgpu::BufferUsages::STORAGE | additional_usage,
        },
    )
}

fn take<T: bytemuck::Pod>(mut pending: PendingReadback<T>) -> Result<Vec<T>> {
    Ok(pending.try_take()?.ok_or("GPU snapshot unfinished")?)
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn rejected_recording_does_not_publish_its_resources() -> Result<()> {
    use yarugc_engine::gpu_work::SubmissionState;

    let (_, device, queue) = device()?;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("destroyed before submission"),
        size: 4,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let stamp = recording.submission().stamp();
    recording.encoder().clear_buffer(&buffer, 0, None);
    buffer.destroy();
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    assert!(recording.submit(&queue).is_err());
    assert_eq!(stamp.state(), SubmissionState::Abandoned);
    assert!(pollster::block_on(scope.pop()).is_some());

    let retry =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let stamp = retry.submission().stamp();
    let index = retry
        .submit(&queue)?
        .ok_or("native submission index missing")?;
    assert_eq!(stamp.state(), SubmissionState::Submitted);
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(index),
        timeout: Some(std::time::Duration::from_secs(10)),
    })?;
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn impulses_update_authoritative_storage_across_workgroups() -> Result<()> {
    let (_, device, queue) = device()?;
    // Two simultaneous contacts on one body; the other two bodies are in
    // different workgroups. The remaining records must not change at all.
    let mut initial = vec![body(); 130];
    initial[0].velocity[0] = -1.;
    initial[64].velocity[0] = 1.;
    initial[129].velocity[0] = 1.;
    let bodies = storage(
        &device,
        "authoritative bodies",
        &initial,
        wgpu::BufferUsages::COPY_SRC,
    )?;
    let links = [[0, 64], [0, 129]].map(|pair| MeshImpactLink {
        bodies: pair,
        instances: pair,
    });
    let instances = (0..130_u32)
        .map(|id| BodyMeshInstance {
            metadata: [id, 0, 0, 0],
            local: IDENTITY,
            local_rate: [[0.; 4]; 4],
        })
        .collect::<Vec<_>>();
    let instances = storage(
        &device,
        "body instances",
        &instances,
        wgpu::BufferUsages::empty(),
    )?;
    let contact = MeshContact {
        point_a: [0.; 4],
        point_b: [0.; 4],
        normal: [1., 0., 0., 0.],
        features: [11, 12, 1, 0],
        statistics: [0; 4],
    };
    let contacts = storage(
        &device,
        "immutable contacts",
        &[contact; 2],
        wgpu::BufferUsages::empty(),
    )?;
    // In particular, bodies has no COPY_DST usage. The old copy-back path
    // could not even construct a solver with this valid storage resource.
    let solver = MeshImpulses::new(&device, &bodies, &instances, &contacts, &links)?;
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let commands = &mut recording;
    solver.encode(commands)?;
    let output = solver.snapshot_states(&device, commands)?;
    let events = solver.snapshot(&device, commands)?;
    solver.encode(commands)?;
    let repeated = solver.snapshot_states(&device, commands)?;
    let repeated_events = solver.snapshot(&device, commands)?;
    let _ = recording.submit(&queue)?;
    let pending = (
        output.begin()?,
        events.begin()?,
        repeated.begin()?,
        repeated_events.begin()?,
    );
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let (output, events, repeated, repeated_events) = (
        take(pending.0)?,
        take(pending.1)?,
        take(pending.2)?,
        take(pending.3)?,
    );
    verify_impulses(&initial, &output, &events);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&repeated),
        bytemuck::cast_slice::<_, u8>(&output)
    );
    assert!(repeated_events.iter().all(|event| event.metadata[0] == 2));
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn mesh_results_survive_discard_and_exclude_cross_recording_writes() -> Result<()> {
    use yarugc_engine::terrain::mesh_contacts::{
        CandidateDispatch, Domain, MeshCatalog, MeshPair, MeshSource, Midphase, QuerySettings,
    };
    let (_, device, queue) = device()?;
    let make = || {
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()))
    };
    let catalog = MeshCatalog::new(
        &device,
        &[MeshSource {
            positions: &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            indices: &[0, 1, 2],
        }],
    )?;
    let mut near = IDENTITY;
    near[3][2] = 0.05;
    let input = TrackedStorage::allocate(
        &device,
        &wgpu::BufferDescriptor {
            label: Some("query transforms"),
            size: 128,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        },
    );
    let query = catalog.queries(
        &device,
        &input,
        &[MeshPair {
            meshes: [0, 0],
            transforms: [0, 1],
        }],
        QuerySettings {
            margin: 0.1,
            mode: Midphase::VoxelBvh,
            domain: Domain::Surface,
            dispatch: CandidateDispatch::Compact,
        },
    )?;
    let mut rejected = make();
    assert!(
        rejected
            .upload_storage(&device, &input, 0, bytemuck::bytes_of(&IDENTITY))
            .is_err()
    );
    assert!(query.encode(&mut rejected).is_err());
    let mut initialize = make();
    initialize.upload_storage(&device, &input, 0, bytemuck::cast_slice(&[IDENTITY, near]))?;
    let _ = initialize.submit(&queue)?;
    let mut abandoned = make();
    let mut reader = make();
    assert!(query.snapshot(&device, &mut reader).is_err());
    query.encode(&mut abandoned)?;
    assert!(query.snapshot(&device, &mut reader).is_err());
    assert!(
        reader
            .upload_storage(&device, &input, 0, bytemuck::bytes_of(&IDENTITY))
            .is_err()
    );
    drop(abandoned);
    assert!(query.snapshot(&device, &mut reader).is_err());
    query.encode(&mut reader)?;
    let first = query.snapshot(&device, &mut reader)?;
    let mut writer = make();
    assert!(query.encode(&mut writer).is_err());
    let _ = reader.submit(&queue)?;
    let mut far = near;
    far[3][2] = 5.;
    let far = [IDENTITY, far];
    writer.upload_storage(&device, &input, 0, bytemuck::cast_slice(&far))?;
    query.encode(&mut writer)?;
    // Discard both the transform replacement and the query over it.
    drop(writer);
    let mut retry = make();
    let retained = query.snapshot(&device, &mut retry)?;
    retry.upload_storage(&device, &input, 0, bytemuck::cast_slice(&far))?;
    query.encode(&mut retry)?;
    let distant = query.snapshot(&device, &mut retry)?;
    let _ = retry.submit(&queue)?;
    let [first, retained, distant] = [first.begin()?, retained.begin()?, distant.begin()?];
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let (first, retained, distant) = (take(first)?, take(retained)?, take(distant)?);
    assert!(first[0].features[2] > 0);
    assert_eq!(
        bytemuck::bytes_of(&first[0]),
        bytemuck::bytes_of(&retained[0])
    );
    assert_eq!(distant[0].features[2], 0);
    Ok(())
}

fn verify_impulses(initial: &[RigidBody], output: &[RigidBody], events: &[MeshImpact]) {
    assert_eq!(
        output.len(),
        initial.len(),
        "all authoritative bodies remain present"
    );
    assert_eq!(events.len(), 2, "one impact record per pair");
    for event in events {
        assert_eq!(
            event.metadata[..3],
            [1, 11, 12],
            "preserve resolved contact identity"
        );
        assert_eq!(
            event.impulse_normal,
            [1., 0., 0., 1.],
            "symmetric degree-two relaxation"
        );
    }
    for (index, (&old, &new)) in initial.iter().zip(output).enumerate() {
        let expected = match index {
            0 => 1.,
            64 | 129 => 0.,
            _ => {
                // Inactive bodies are byte-identical, including signed zeros.
                assert_eq!(
                    bytemuck::bytes_of(&new),
                    bytemuck::bytes_of(&old),
                    "inactive body {index} remains byte-identical"
                );
                continue;
            }
        };
        assert_eq!(
            new.velocity[0].to_bits(),
            f32::to_bits(expected),
            "analytic linear impulse for body {index}"
        );
        let unchanged = RigidBody {
            velocity: old.velocity,
            angular: old.angular,
            ..new
        };
        assert_eq!(
            bytemuck::bytes_of(&unchanged),
            bytemuck::bytes_of(&old),
            "only velocity fields may change for body {index}"
        );
        assert_eq!(
            new.angular[..3],
            [0.; 3],
            "centered contact produces no torque"
        );
    }
}

fn sample(
    history: &PresentationHistory,
    device: &wgpu::Device,
    encoder: &mut Recording,
    tick: u64,
    fraction: f32,
) -> Result<yarugc_engine::readback::RecordedReadback<RenderPose>> {
    history.interpolate(device, encoder, PresentationTime { tick, fraction })?;
    Ok(history.snapshot(device, encoder)?)
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn compact_history_preserves_per_body_ticks_and_immutable_captures() -> Result<()> {
    let (_, device, queue) = device()?;
    let initial = [body(); 2];
    let epoch = initial[0].completed_tick();
    let mut next = initial;
    next[0].position[0] = 8.;
    next[0].rotation = [0., 0., 0., -1.];
    next[0].clock[..2].copy_from_slice(&[2, 18]); // epoch + 4
    next[1].position[0] = 2.;
    next[1].clock[..2].copy_from_slice(&[u32::MAX, 17]); // stopped at epoch + 1
    let bodies = storage(
        &device,
        "live bodies",
        &initial,
        wgpu::BufferUsages::COPY_DST,
    )?;
    let replacement = storage(&device, "later bodies", &next, wgpu::BufferUsages::COPY_SRC)?;
    let mut history = PresentationHistory::new(&device, &bodies)?;
    assert_eq!(history.history_bytes(), 2 * 2 * 48);
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let commands = &mut recording;
    assert!(sample(&history, &device, commands, epoch, 0.).is_err());
    history.capture(commands)?;
    let first = sample(&history, &device, commands, epoch, 0.)?;
    commands.encode_storage(
        &[
            StorageAccess::Read(&replacement),
            StorageAccess::Write(&bodies),
        ],
        |encoder| {
            encoder.copy_buffer_to_buffer(
                replacement.buffer(),
                0,
                bodies.buffer(),
                0,
                bodies.buffer().size(),
            );
        },
    )?;
    history.capture(commands)?;
    // Mutate the live storage again; captured states must remain independent.
    commands.encode_storage(&[StorageAccess::Write(&bodies)], |encoder| {
        encoder.clear_buffer(bodies.buffer(), 0, None);
    })?;
    let midpoint = sample(&history, &device, commands, epoch + 1, 0.5)?;
    let last = sample(&history, &device, commands, epoch + 10, 0.)?;
    let _ = recording.submit(&queue)?;
    let pending = [first.begin()?, midpoint.begin()?, last.begin()?];
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let [first, midpoint, last] = pending.map(take);
    let (first, midpoint, last) = (first?, midpoint?, last?);
    assert_eq!(
        first
            .iter()
            .map(|pose| pose.position[0])
            .collect::<Vec<_>>(),
        [0., 0.]
    );
    assert_eq!(
        midpoint
            .iter()
            .map(|pose| pose.position[0])
            .collect::<Vec<_>>(),
        [3., 2.]
    );
    assert_eq!(
        last.iter().map(|pose| pose.position[0]).collect::<Vec<_>>(),
        [8., 2.]
    );
    assert!(
        midpoint
            .iter()
            .chain(&last)
            .all(|pose| pose.rotation[..3].iter().all(|v| v.abs() < 1e-6)
                && (pose.rotation[3] - 1.0).abs() < 1e-6)
    );
    Ok(())
}

fn flat_grid(device: &wgpu::Device) -> Result<PinnedGrid> {
    use yarugc_engine::i_love_proland::terrain::RegionChart;
    Ok(PinnedGrid::upload(
        device,
        RegionChart {
            radius_m: 600_000.,
            latitude_rad: 0.,
            longitude_rad: 0.,
            spacing_m: 16.,
            cells: 8,
        },
        TerrainRequest {
            origin_ticks: [0; 2],
            spacing_ticks: 16,
            slot: 0,
        },
        65,
        &vec![
            TerrainSample {
                bed_m: 0.,
                water_m: 0.,
                rgba: 0,
                water_kind: 0
            };
            65 * 65
        ],
    )?)
}

fn advance_and_capture(
    device: &wgpu::Device,
    commands: &mut Recording,
    terrain: &PinnedGrid,
    physics: &mut PhysicsGpu,
    history: &mut PresentationHistory,
    start_tick: u64,
) -> Result<()> {
    physics.encode(
        device,
        commands,
        terrain,
        StepBatch {
            start_tick,
            steps: 4,
            hz: 4,
        },
    )?;
    history.capture(commands)?;
    Ok(())
}

fn moving_body(device: &wgpu::Device, terrain: &PinnedGrid) -> Result<PhysicsGpu> {
    let mut initial = body();
    initial.position = [16., 16., 10., 1.];
    initial.velocity = [2., 0., 0., 0.];
    initial.clock = [0; 4];
    Ok(PhysicsGpu::new(
        device,
        terrain,
        0,
        PhysicsConfig {
            initial_tick: 0,
            hz: 4,
            gravity_m_s2: 0.,
            contact_slop_m: 0.001,
            solver_iterations: 4,
            material: ContactMaterialField::Uniform(ContactMaterial::RIGID),
            stop_at_contact: false,
        },
        &[initial],
        &[Collider::sphere([0.; 3], 1.5)],
    )?)
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn readback_requires_its_producing_submission() -> Result<()> {
    let (_, device, queue) = device()?;
    let terrain = flat_grid(&device)?;
    let physics = moving_body(&device, &terrain)?;
    let recording = || {
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()))
    };
    let mut producer = recording();
    let encoder = &mut producer;
    let premature = physics.snapshot(&device, encoder)?;
    let unrelated = physics.snapshot(&device, encoder)?;
    let abandoned = physics.snapshot(&device, encoder)?;
    assert!(premature.begin().is_err());
    let _ = recording().submit(&queue)?;
    assert!(unrelated.begin().is_err());
    drop(producer);
    assert!(abandoned.begin().is_err());

    let mut producer = recording();
    let encoder = &mut producer;
    let submitted = physics.snapshot(&device, encoder)?;
    let _ = producer.submit(&queue)?;
    let pending = submitted.begin()?;
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let bodies = take(pending)?;
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0].completed_tick(), 0);
    assert_eq!(bodies[0].position[0].to_bits(), 16.0_f32.to_bits());
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn body_reads_exclude_unrelated_physics_steps() -> Result<()> {
    let (_, device, queue) = device()?;
    let terrain = flat_grid(&device)?;
    let mut physics = moving_body(&device, &terrain)?;
    let mut history = PresentationHistory::new(&device, physics.states())?;
    let mut read_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let reader = &mut read_recording;
    let before = physics.snapshot(&device, reader)?;
    let mut write_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let writer = &mut write_recording;
    let batch = StepBatch {
        start_tick: 0,
        steps: 4,
        hz: 4,
    };
    assert!(
        physics.encode(&device, writer, &terrain, batch).is_err(),
        "A pending body snapshot must precede unrelated steps"
    );
    let mut capture_stamp_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let capture = &mut capture_stamp_recording;
    history.capture(capture)?;
    let _ = read_recording.submit(&queue)?;
    assert!(
        physics.encode(&device, writer, &terrain, batch).is_err(),
        "A presentation capture is also a body reader"
    );
    drop(capture_stamp_recording);
    physics.encode(&device, writer, &terrain, batch)?;
    let mut read_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let reader = &mut read_recording;
    assert!(
        physics.snapshot(&device, reader).is_err(),
        "Cannot read an unrelated pending physics write"
    );
    assert!(
        history.capture(reader).is_err(),
        "Capture cannot bypass the pending body write"
    );
    let after = physics.snapshot(&device, writer)?;
    let _ = write_recording.submit(&queue)?;
    let [before, after] = [before.begin()?, after.begin()?];
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let (before, after) = (take(before)?, take(after)?);
    assert_eq!(before[0].completed_tick(), 0);
    assert_eq!(after[0].completed_tick(), 4);
    assert!((before[0].position[0] - 16.).abs() < 1e-4);
    assert!((after[0].position[0] - 18.).abs() < 1e-4);
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn pose_reads_exclude_replacement_and_discard_preserves_output() -> Result<()> {
    let (_, device, queue) = device()?;
    let terrain = flat_grid(&device)?;
    let mut physics = moving_body(&device, &terrain)?;
    let mut history = PresentationHistory::new(&device, physics.states())?;
    let mut initial_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let commands = &mut initial_recording;
    assert!(
        history.snapshot(&device, commands).is_err(),
        "No initialized pose"
    );
    history.capture(commands)?;
    advance_and_capture(&device, commands, &terrain, &mut physics, &mut history, 0)?;
    let before = sample(&history, &device, commands, 2, 0.)?;
    let _ = initial_recording.submit(&queue)?;

    let mut read_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let reader = &mut read_recording;
    let retained = history.snapshot(&device, reader)?;
    let mut write_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let writer = &mut write_recording;
    let time = PresentationTime {
        tick: 4,
        fraction: 0.,
    };
    assert!(
        history.interpolate(&device, writer, time).is_err(),
        "Cannot replace a pose with a pending reader"
    );
    let _ = read_recording.submit(&queue)?;
    history.interpolate(&device, writer, time)?;
    let mut other_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let unrelated = &mut other_recording;
    assert!(
        history.snapshot(&device, unrelated).is_err(),
        "Cannot read poses pending unrelated interpolation"
    );
    assert!(
        history.capture(unrelated).is_err(),
        "Cannot overwrite history used by pending interpolation"
    );
    drop(write_recording);
    let recovered = history.snapshot(&device, unrelated)?;
    history.capture(unrelated)?;
    let updated = sample(&history, &device, unrelated, 4, 0.)?;
    let _ = other_recording.submit(&queue)?;
    let pending = [
        before.begin()?,
        retained.begin()?,
        recovered.begin()?,
        updated.begin()?,
    ];
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let [before, retained, recovered, updated] = pending.map(take);
    let (before, retained, recovered, updated) = (before?, retained?, recovered?, updated?);
    assert_eq!(
        before, retained,
        "Read recorded before replacement retains its pose"
    );
    assert_eq!(
        before, recovered,
        "Discarded interpolation preserves submitted output"
    );
    assert!((before[0].position[0] - 17.).abs() < 1e-4);
    assert!((updated[0].position[0] - 18.).abs() < 1e-4);
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn discarded_physics_and_pose_writes_preserve_submitted_clock_and_history() -> Result<()> {
    let (_, device, queue) = device()?;
    let terrain = flat_grid(&device)?;
    let mut physics = moving_body(&device, &terrain)?;
    let mut history = PresentationHistory::new(&device, physics.states())?;
    let mut first_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let commands = &mut first_recording;
    history.capture(commands)?;
    advance_and_capture(&device, commands, &terrain, &mut physics, &mut history, 0)?;
    assert_eq!(
        physics.submitted_tick(),
        0,
        "recording cannot advance submitted tick"
    );
    assert_eq!(
        physics.recording_tick(commands.submission())?,
        4,
        "same encoder sees its own writes"
    );
    let _ = first_recording.submit(&queue)?;
    verify_discarded_physics(&device, &queue, &terrain, &mut physics, &mut history)
}

fn verify_discarded_physics(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    terrain: &PinnedGrid,
    physics: &mut PhysicsGpu,
    history: &mut PresentationHistory,
) -> Result<()> {
    let mut abandon_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let discarded = &mut abandon_recording;
    advance_and_capture(device, discarded, terrain, physics, history, 4)?;
    assert_eq!(
        physics.submitted_tick(),
        4,
        "pending batch is not committed"
    );

    let mut retry_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let commands = &mut retry_recording;
    assert!(
        physics.recording_tick(commands.submission()).is_err(),
        "unrelated pending tick must be rejected"
    );
    assert!(
        sample(history, device, commands, 2, 0.).is_err(),
        "unrelated pending capture must be rejected"
    );
    drop(abandon_recording);
    assert_eq!(
        physics.recording_tick(commands.submission())?,
        4,
        "abandonment restores submitted baseline"
    );
    let prior = sample(history, device, commands, 2, 0.)?;
    advance_and_capture(device, commands, terrain, physics, history, 4)?;
    let pose = sample(history, device, commands, 6, 0.)?;
    let body = physics.snapshot(device, commands)?;
    let _ = retry_recording.submit(queue)?;
    assert_eq!(physics.submitted_tick(), 8, "retry advances exactly once");
    let mut prior = prior.begin()?;
    let mut pose = pose.begin()?;
    let mut body = body.begin()?;
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let before = prior.try_take()?.ok_or("missing prior pose")?;
    let after = pose.try_take()?.ok_or("missing retry pose")?;
    let final_state = body.try_take()?.ok_or("missing final physics state")?;
    assert!(
        (before[0].position[0] - 17.).abs() < 1e-4,
        "prior interpolation must survive discarded capture: {before:?}"
    );
    assert!(
        (after[0].position[0] - 19.).abs() < 1e-4,
        "retry interpolation must use actual submitted ticks: {after:?}"
    );
    assert!(
        (final_state[0].position[0] - 20.).abs() < 1e-4,
        "discarded steps must not execute: {final_state:?}"
    );
    assert_eq!(
        final_state[0].completed_tick(),
        8,
        "GPU and submitted clock must agree"
    );
    Ok(())
}
