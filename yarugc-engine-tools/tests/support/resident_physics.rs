// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Queue-ordered physics updates without full-body scratch copies.

use super::{Result, device};
use wgpu::util::DeviceExt;
use yarugc_engine::{
    gpu_work::{Recording, Submission},
    readback::PendingReadback,
    terrain::{
        TerrainRequest, TerrainSample,
        mesh_contacts::{BodyMeshInstance, MeshContact, MeshImpact, MeshImpactLink, MeshImpulses},
        physics::{
            Collider, ContactMaterial, ContactMaterialField, PhysicsConfig, PhysicsGpu, PinnedGrid,
            PresentationHistory, PresentationSource, PresentationTime, RenderPose, RigidBody,
            StepBatch,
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
) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(values),
        usage: wgpu::BufferUsages::STORAGE | additional_usage,
    })
}

fn take<T: bytemuck::Pod>(mut pending: PendingReadback<T>) -> Result<Vec<T>> {
    Ok(pending.try_take()?.ok_or("GPU snapshot unfinished")?)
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
    );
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
    );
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
    );
    // In particular, bodies has no COPY_DST usage. The old copy-back path
    // could not even construct a solver with this valid storage resource.
    let solver = MeshImpulses::new(&device, &bodies, &instances, &contacts, &links)?;
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (commands, submission) = recording.parts();
    solver.encode(commands);
    let output = solver.snapshot_states(&device, commands, submission);
    let events = solver.snapshot(&device, commands, submission);
    solver.encode(commands);
    let repeated = solver.snapshot_states(&device, commands, submission);
    let repeated_events = solver.snapshot(&device, commands, submission);
    let _ = recording.submit(&queue);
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
    history: &mut PresentationHistory,
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    submission: &Submission,
    tick: u64,
    fraction: f32,
) -> Result<yarugc_engine::readback::RecordedReadback<RenderPose>> {
    history.interpolate(
        device,
        encoder,
        submission,
        PresentationTime { tick, fraction },
    )?;
    Ok(history.snapshot(device, encoder, submission)?)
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
    );
    let replacement = storage(&device, "later bodies", &next, wgpu::BufferUsages::COPY_SRC);
    let mut history = PresentationHistory::new(&device, PresentationSource::External(&bodies))?;
    assert_eq!(history.history_bytes(), 2 * 2 * 48);
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (commands, submission) = recording.parts();
    assert!(sample(&mut history, &device, commands, submission, epoch, 0.).is_err());
    history.capture(commands, submission, PresentationSource::External(&bodies))?;
    let first = sample(&mut history, &device, commands, submission, epoch, 0.)?;
    commands.copy_buffer_to_buffer(&replacement, 0, &bodies, 0, bodies.size());
    history.capture(commands, submission, PresentationSource::External(&bodies))?;
    // Mutate the live storage again; captured states must remain independent.
    commands.clear_buffer(&bodies, 0, None);
    let midpoint = sample(&mut history, &device, commands, submission, epoch + 1, 0.5)?;
    let last = sample(&mut history, &device, commands, submission, epoch + 10, 0.)?;
    let _ = recording.submit(&queue);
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
    commands: &mut wgpu::CommandEncoder,
    submission: &Submission,
    terrain: &PinnedGrid,
    physics: &mut PhysicsGpu,
    history: &mut PresentationHistory,
    start_tick: u64,
) -> Result<()> {
    physics.encode(
        device,
        commands,
        submission,
        terrain,
        StepBatch {
            start_tick,
            steps: 4,
            hz: 4,
        },
    )?;
    history.capture(commands, submission, PresentationSource::Physics(physics))?;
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
    let (encoder, submission) = producer.parts();
    let premature = physics.snapshot(&device, encoder, submission)?;
    let unrelated = physics.snapshot(&device, encoder, submission)?;
    let abandoned = physics.snapshot(&device, encoder, submission)?;
    assert!(premature.begin().is_err());
    let _ = recording().submit(&queue);
    assert!(unrelated.begin().is_err());
    drop(producer);
    assert!(abandoned.begin().is_err());

    let mut producer = recording();
    let (encoder, submission) = producer.parts();
    let submitted = physics.snapshot(&device, encoder, submission)?;
    let _ = producer.submit(&queue);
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
    let mut history = PresentationHistory::new(&device, PresentationSource::Physics(&physics))?;
    let mut read_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (reader, read) = read_recording.parts();
    let before = physics.snapshot(&device, reader, read)?;
    let mut write_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (writer, write) = write_recording.parts();
    let batch = StepBatch {
        start_tick: 0,
        steps: 4,
        hz: 4,
    };
    assert!(
        physics
            .encode(&device, writer, write, &terrain, batch)
            .is_err(),
        "A pending body snapshot must precede unrelated steps"
    );
    let mut capture_stamp_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (capture, capture_stamp) = capture_stamp_recording.parts();
    history.capture(
        capture,
        capture_stamp,
        PresentationSource::Physics(&physics),
    )?;
    let _ = read_recording.submit(&queue);
    assert!(
        physics
            .encode(&device, writer, write, &terrain, batch)
            .is_err(),
        "A presentation capture is also a body reader"
    );
    drop(capture_stamp_recording);
    physics.encode(&device, writer, write, &terrain, batch)?;
    let mut read_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (reader, read) = read_recording.parts();
    assert!(
        physics.snapshot(&device, reader, read).is_err(),
        "Cannot read an unrelated pending physics write"
    );
    assert!(
        history
            .capture(reader, read, PresentationSource::Physics(&physics))
            .is_err(),
        "Capture cannot bypass the pending body write"
    );
    let after = physics.snapshot(&device, writer, write)?;
    let _ = write_recording.submit(&queue);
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
    let mut history = PresentationHistory::new(&device, PresentationSource::Physics(&physics))?;
    let mut initial_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (commands, initial) = initial_recording.parts();
    assert!(
        history.snapshot(&device, commands, initial).is_err(),
        "No initialized pose"
    );
    history.capture(commands, initial, PresentationSource::Physics(&physics))?;
    advance_and_capture(
        &device,
        commands,
        initial,
        &terrain,
        &mut physics,
        &mut history,
        0,
    )?;
    let before = sample(&mut history, &device, commands, initial, 2, 0.)?;
    let _ = initial_recording.submit(&queue);

    let mut read_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (reader, read) = read_recording.parts();
    let retained = history.snapshot(&device, reader, read)?;
    let mut write_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (writer, write) = write_recording.parts();
    let time = PresentationTime {
        tick: 4,
        fraction: 0.,
    };
    assert!(
        history.interpolate(&device, writer, write, time).is_err(),
        "Cannot replace a pose with a pending reader"
    );
    let _ = read_recording.submit(&queue);
    history.interpolate(&device, writer, write, time)?;
    let mut other_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (unrelated, other) = other_recording.parts();
    assert!(
        history.snapshot(&device, unrelated, other).is_err(),
        "Cannot read poses pending unrelated interpolation"
    );
    assert!(
        history
            .capture(unrelated, other, PresentationSource::Physics(&physics))
            .is_err(),
        "Cannot overwrite history used by pending interpolation"
    );
    drop(write_recording);
    let recovered = history.snapshot(&device, unrelated, other)?;
    history.capture(unrelated, other, PresentationSource::Physics(&physics))?;
    let updated = sample(&mut history, &device, unrelated, other, 4, 0.)?;
    let _ = other_recording.submit(&queue);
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
    let mut history = PresentationHistory::new(&device, PresentationSource::Physics(&physics))?;
    let mut first_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (commands, first) = first_recording.parts();
    history.capture(commands, first, PresentationSource::Physics(&physics))?;
    advance_and_capture(
        &device,
        commands,
        first,
        &terrain,
        &mut physics,
        &mut history,
        0,
    )?;
    assert_eq!(
        physics.submitted_tick(),
        0,
        "recording cannot advance submitted tick"
    );
    assert_eq!(
        physics.recording_tick(first)?,
        4,
        "same encoder sees its own writes"
    );
    let _ = first_recording.submit(&queue);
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
    let (discarded, abandon) = abandon_recording.parts();
    advance_and_capture(device, discarded, abandon, terrain, physics, history, 4)?;
    assert_eq!(
        physics.submitted_tick(),
        4,
        "pending batch is not committed"
    );

    let mut retry_recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let (commands, retry) = retry_recording.parts();
    assert!(
        physics.recording_tick(retry).is_err(),
        "unrelated pending tick must be rejected"
    );
    assert!(
        sample(history, device, commands, retry, 2, 0.).is_err(),
        "unrelated pending capture must be rejected"
    );
    drop(abandon_recording);
    assert_eq!(
        physics.recording_tick(retry)?,
        4,
        "abandonment restores submitted baseline"
    );
    let prior = sample(history, device, commands, retry, 2, 0.)?;
    advance_and_capture(device, commands, retry, terrain, physics, history, 4)?;
    let pose = sample(history, device, commands, retry, 6, 0.)?;
    let body = physics.snapshot(device, commands, retry)?;
    let _ = retry_recording.submit(queue);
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
