// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Queue-ordered physics updates without full-body scratch copies.

use super::{Result, device};
use wgpu::util::DeviceExt;
use yarugc_engine::{
    readback::PendingReadback,
    terrain::{
        mesh_contacts::{BodyMeshInstance, MeshContact, MeshImpact, MeshImpactLink, MeshImpulses},
        physics::{PresentationHistory, PresentationTime, RenderPose, RigidBody},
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
    let mut commands = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    solver.encode(&mut commands);
    let output = solver.snapshot_states(&device, &mut commands);
    let events = solver.snapshot(&device, &mut commands);
    solver.encode(&mut commands);
    let repeated = solver.snapshot_states(&device, &mut commands);
    let repeated_events = solver.snapshot(&device, &mut commands);
    queue.submit([commands.finish()]);
    let pending = (
        output.begin(),
        events.begin(),
        repeated.begin(),
        repeated_events.begin(),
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
    history: &PresentationHistory,
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    tick: u64,
    fraction: f32,
) -> Result<yarugc_engine::readback::RecordedReadback<RenderPose>> {
    history.interpolate(device, encoder, PresentationTime { tick, fraction })?;
    Ok(history.snapshot(device, encoder))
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
    let mut history = PresentationHistory::from_states(&device, &bodies)?;
    assert_eq!(history.history_bytes(), 2 * 2 * 48);
    let mut commands = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    assert!(sample(&history, &device, &mut commands, epoch, 0.).is_err());
    history.capture(&mut commands);
    let first = sample(&history, &device, &mut commands, epoch, 0.)?;
    commands.copy_buffer_to_buffer(&replacement, 0, &bodies, 0, bodies.size());
    history.capture(&mut commands);
    // Mutate the live storage again; captured states must remain independent.
    commands.clear_buffer(&bodies, 0, None);
    let midpoint = sample(&history, &device, &mut commands, epoch + 1, 0.5)?;
    let last = sample(&history, &device, &mut commands, epoch + 10, 0.)?;
    queue.submit([commands.finish()]);
    let pending = [first.begin(), midpoint.begin(), last.begin()];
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
