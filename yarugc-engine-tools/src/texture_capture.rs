// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::io;
use yarugc_engine::{gpu_work::Recording, readback::TextureReadback};

/// Submit the recording and capture the dense contents of an uncompressed
/// color texture's base mip, with no row padding.
///
/// # Errors
/// Rejects invalid texture regions, submission failures or mapping errors.
pub fn capture_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut recording: Recording,
    texture: &wgpu::Texture,
) -> io::Result<Vec<u8>> {
    let capture = TextureReadback::new(device, texture.as_image_copy(), texture.size())?;
    capture.record(recording.encoder());
    let _ = recording.submit(queue)?;
    capture.begin()?.wait(device, |rows| rows.to_dense_vec())
}
