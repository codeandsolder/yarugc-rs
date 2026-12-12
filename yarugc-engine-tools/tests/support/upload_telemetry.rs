// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Verify source attribution and accounting at the real GPU upload boundary.
use super::{Result, device};
use std::num::NonZeroUsize;
use yarugc_engine::{
    gpu_work::{Recording, TrackedStorage},
    readback::PendingMap,
    upload::{
        self, DeviceUploadExt, LeasePlacement, QueueUploadExt, UploadCount, UploadKind, WriteRing,
    },
};

#[test]
#[ignore = "requires a working wgpu adapter"]
fn every_host_upload_path_is_counted_once() -> Result<()> {
    let (_, device, queue) = device()?;
    let before = upload::snapshot();
    let data = [1_u32, 2, 3, 4];
    let buffer = device.init_buffer(&wgpu::util::BufferInitDescriptor {
        label: Some("initial upload"),
        contents: bytemuck::bytes_of(&data),
        usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
    })?;
    let _chunks = upload::init_from_chunks(
        &device,
        "chunk upload",
        wgpu::BufferUsages::COPY_SRC,
        [b"abc".as_slice(), b"defgh".as_slice()].into_iter(),
    )?;
    queue.upload_buffer(&buffer, 0, bytemuck::bytes_of(&99_u32));
    upload_textures(&device, &queue)?;
    let tracked = TrackedStorage::from_data(
        &device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("tracked init"),
            contents: &[0; 8],
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        },
    )?;
    let mut abandoned =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    abandoned.upload_storage(&device, &tracked, 0, &[7; 8])?;
    drop(abandoned);
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    recording.upload_storage(&device, &tracked, 0, &[9; 8])?;
    let mut ring = WriteRing::new(
        &device,
        "mapped",
        LeasePlacement::Staging,
        wgpu::BufferUsages::COPY_SRC,
        8,
        NonZeroUsize::MIN,
    )?;
    let lease = {
        let mut write = ring.try_acquire()?.ok_or("no mapped lease")?;
        assert!(write.append(&[1, 2, 3, 4, 5]));
        write.publish().ok_or("failed publish")?
    };
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test readback"),
        size: 32,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    recording
        .encoder()
        .copy_buffer_to_buffer(&buffer, 0, &output, 0, 16);
    recording
        .encoder()
        .copy_buffer_to_buffer(tracked.buffer(), 0, &output, 16, 8);
    lease.copy_to(recording.encoder(), &output, 24)?;
    let _ = recording.submit(&queue)?;
    lease.retire();
    let bytes = PendingMap::begin(&output, 0..32)?.wait(&device, <[u8]>::to_vec)?;
    assert_eq!(&bytes[..16], bytemuck::bytes_of(&[99_u32, 2, 3, 4]));
    assert_eq!(&bytes[16..24], &[9; 8]);
    assert_eq!(&bytes[24..], &[1, 2, 3, 4, 5, 0, 0, 0]);
    verify_counts(&upload::snapshot().since(&before));
    Ok(())
}

fn upload_textures(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<()> {
    let descriptor = wgpu::TextureDescriptor {
        label: Some("texture upload"),
        size: wgpu::Extent3d {
            width: 2,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    };
    let texture = device.create_texture(&descriptor);
    assert!(
        queue
            .upload_texture(
                texture.as_image_copy(),
                &[255; 15],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(8),
                    rows_per_image: Some(2),
                },
                texture.size(),
            )
            .is_err(),
        "a truncated texture payload is rejected before upload accounting"
    );
    queue.upload_texture(
        texture.as_image_copy(),
        &[255; 16],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8),
            rows_per_image: Some(2),
        },
        texture.size(),
    )?;
    let _initialized = device.init_texture(
        queue,
        &descriptor,
        wgpu::util::TextureDataOrder::LayerMajor,
        &[128; 16],
    );
    Ok(())
}

fn verify_counts(delta: &upload::UploadSnapshot) {
    let counts = |kind| {
        delta
            .sources
            .iter()
            .filter(|(source, _)| {
                source.file.ends_with("upload_telemetry.rs") && source.kind == kind
            })
            .fold(UploadCount::default(), |sum, (_, count)| UploadCount {
                calls: sum.calls + count.calls,
                bytes: sum.bytes + count.bytes,
            })
    };
    for (kind, calls, bytes) in [
        (UploadKind::Initialize, 3, 32),
        (UploadKind::QueueBuffer, 1, 4),
        (UploadKind::QueueTexture, 1, 16),
        (UploadKind::RecordedBuffer, 2, 16),
        (UploadKind::MappedStaging, 1, 5),
        (UploadKind::InitializeTexture, 1, 16),
    ] {
        assert_eq!(
            counts(kind),
            UploadCount { calls, bytes },
            "{kind:?} must attribute only the actual host payload to the caller"
        );
    }
}
