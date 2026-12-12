// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Real GPU qualification for the fallible allocation and recorded-copy boundary.
use super::{Result, device};
use yarugc_engine::{
    gpu_work::{Recording, TrackedStorage},
    readback::PendingMap,
    upload::{self, DeviceUploadExt, UploadKind},
};

#[test]
#[ignore = "requires a working wgpu adapter"]
fn failed_mapping_does_not_publish_upload_or_storage_write() -> Result<()> {
    let (_, device, queue) = device()?;
    verify_initialization(&device, &queue)?;
    verify_failed_upload(&device)
}

fn verify_initialization(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<()> {
    let payload = [1_u8, 2, 3, 4, 5];
    let descriptor = wgpu::util::BufferInitDescriptor {
        label: Some("contiguous upload"),
        contents: &payload,
        usage: wgpu::BufferUsages::COPY_SRC,
    };
    let contiguous = device.init_buffer(&descriptor)?;
    let chunks = upload::init_from_chunks(
        device,
        "chunked upload",
        descriptor.usage,
        [&payload[..2], &payload[2..]].into_iter(),
    )?;
    let empty = device.init_buffer(&wgpu::util::BufferInitDescriptor {
        contents: &[],
        ..descriptor
    })?;
    assert_eq!(
        empty.size(),
        0,
        "empty payload must not allocate mapped storage"
    );
    assert_eq!(contiguous.size(), 8, "contiguous copy-aligned size");
    assert_eq!(chunks.size(), 8, "chunked copy-aligned size");
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("upload content readback"),
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    recording
        .encoder()
        .copy_buffer_to_buffer(&contiguous, 0, &output, 0, 8);
    recording
        .encoder()
        .copy_buffer_to_buffer(&chunks, 0, &output, 8, 8);
    assert!(
        upload::record_buffer(device, recording.encoder(), &output, 2, &[1; 4]).is_err(),
        "unaligned copy must fail before recording"
    );
    let _ = recording.submit(queue)?;
    let bytes = PendingMap::begin(&output, 0..16)?.wait(device, <[u8]>::to_vec)?;
    assert_eq!(
        bytes,
        [1, 2, 3, 4, 5, 0, 0, 0].repeat(2),
        "both initialization modes preserve bytes and padding"
    );

    Ok(())
}

fn verify_failed_upload(device: &wgpu::Device) -> Result<()> {
    let payload = [1_u8, 2, 3, 4, 5];
    let descriptor = wgpu::util::BufferInitDescriptor {
        label: Some("contiguous upload"),
        contents: &payload,
        usage: wgpu::BufferUsages::COPY_SRC,
    };
    let target = TrackedStorage::allocate(
        device,
        &wgpu::BufferDescriptor {
            label: Some("uninitialized tracked destination"),
            size: 8,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        },
    );
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    assert!(
        target.reserve_read(&recording).is_err(),
        "destination initially lacks published contents"
    );
    let before = upload::snapshot();
    let _health = upload::device_health::DeviceHealth::observe(
        device,
        upload::device_health::UncapturedErrors::Terminal,
        |_| {},
    );
    device.destroy();
    assert!(
        device.init_buffer(&descriptor).is_err(),
        "lost device accepted mapped initialization"
    );
    assert!(
        upload::init_from_chunks(
            device,
            "lost chunk upload",
            descriptor.usage,
            [&payload[..2], &payload[2..]].into_iter()
        )
        .is_err(),
        "lost device accepted chunked mapped initialization"
    );
    assert!(
        recording
            .upload_storage(device, &target, 0, &[7; 8])
            .is_err(),
        "lost device accepted recorded staging"
    );
    assert!(
        target.reserve_read(&recording).is_err(),
        "failed map initialized tracked storage"
    );
    let delta = upload::snapshot().since(&before);
    assert!(
        !delta
            .sources
            .keys()
            .any(|source| source.file.ends_with("upload_failure.rs")
                && matches!(
                    source.kind,
                    UploadKind::Initialize | UploadKind::RecordedBuffer
                )),
        "failed mappings counted as supplied payloads"
    );
    // The test uses an actual destroyed WGPU device; never submit the recording.
    drop(recording);
    Ok(())
}
