// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

// Native wgpu resource auto-trait resolution traverses the backend hub.
#![recursion_limit = "256"]

//! Shared blocking readbacks for native GPU diagnostics, not the engine runtime.

use std::{error::Error, io};
#[cfg(test)]
use yarugc_engine::upload::{DeviceUploadExt, QueueUploadExt};
use yarugc_engine::{gpu_work::Recording, readback::RecordedReadback};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Submit one encoder and retrieve both snapshots after a single device wait.
///
/// # Errors
/// Returns submission completion or mapping errors, or missing snapshots.
pub fn read_pair<A: bytemuck::Pod, B: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    recording: Recording,
    first: RecordedReadback<A>,
    second: RecordedReadback<B>,
) -> Result<(Vec<A>, Vec<B>)> {
    let _ = recording.submit(queue)?;
    let mut first = first.begin()?;
    let mut second = second.begin()?;
    device.poll(wgpu::PollType::wait_indefinitely())?;
    Ok((
        first
            .try_take()?
            .ok_or_else(|| io::Error::other("first diagnostic snapshot unfinished"))?,
        second
            .try_take()?
            .ok_or_else(|| io::Error::other("second diagnostic snapshot unfinished"))?,
    ))
}

mod texture_capture;
pub use texture_capture::capture_texture;

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::Zeroable;
    use yarugc_engine::i_love_proland::terrain::{Region, RegionCell, RegionChart};
    use yarugc_engine::planetmap::{
        Chunk,
        cache::{Neighborhood, RenderableChunk},
        cubemap::Face,
        grid::PatchGrid,
    };
    use yarugc_engine::readback::PendingMap;
    use yarugc_engine::{
        geometry::SurfaceVertex,
        gpu_work::GpuContext,
        terrain::{
            PageOutput, TerrainSample,
            arena::{PatchAnchor, PatchArena, PatchLayout},
            cut,
            regional::{
                RegionalConfig, RegionalInput, RegionalPoint, RegionalSurface, RegionalTile,
                RegionalUpdate,
            },
        },
    };

    use yarugc_engine::device::{
        AdapterSelection, Capability, DeviceRequest, ENCODER_TIMESTAMPS, NativeInstance,
    };

    fn vulkan_device() -> Result<(wgpu::Device, wgpu::Queue)> {
        let instance = NativeInstance::new(wgpu::Backends::VULKAN);
        let request = DeviceRequest::default();
        let adapter = pollster::block_on(instance.select(
            AdapterSelection::Power(wgpu::PowerPreference::None),
            None,
            &request,
        ))?;
        Ok(pollster::block_on(request.open(&adapter))?)
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn native_adapter_and_device_requirements_are_enforced() -> Result<()> {
        let instance = NativeInstance::new(wgpu::Backends::VULKAN);
        let request = DeviceRequest {
            optional_capabilities: vec![Capability::new(ENCODER_TIMESTAMPS)],
            limit_policy: yarugc_engine::device::LimitPolicy::BufferCapacity,
            ..Default::default()
        };
        let adapter = pollster::block_on(instance.select(
            AdapterSelection::Power(wgpu::PowerPreference::None),
            None,
            &request,
        ))?;
        let info = adapter.get_info();
        let named = pollster::block_on(instance.select(
            AdapterSelection::Name(&info.name),
            None,
            &request,
        ))?;
        assert_eq!(named.get_info().name, info.name);
        assert!(
            pollster::block_on(instance.select(AdapterSelection::Name(""), None, &request))
                .is_err()
        );
        let impossible = DeviceRequest {
            descriptor: wgpu::DeviceDescriptor {
                required_limits: wgpu::Limits {
                    max_texture_dimension_2d: u32::MAX,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            pollster::block_on(instance.select(
                AdapterSelection::Name(&info.name),
                None,
                &impossible
            ))
            .is_err(),
            "explicit adapter selection must reject unmet limits before device creation"
        );
        let (device, _) = pollster::block_on(request.open(&adapter))?;
        assert_eq!(
            device.limits().max_buffer_size,
            adapter.limits().max_buffer_size
        );
        assert_eq!(
            device.limits().max_storage_buffer_binding_size,
            adapter.limits().max_storage_buffer_binding_size
        );
        assert_eq!(
            device.features().contains(ENCODER_TIMESTAMPS),
            adapter.features().contains(ENCODER_TIMESTAMPS)
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn texture_readback_preserves_subregion_layers_and_reuse() -> Result<()> {
        use yarugc_engine::readback::TextureReadback;
        let (device, queue) = vulkan_device()?;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("readback fixture"),
            size: wgpu::Extent3d {
                width: 10,
                height: 8,
                depth_or_array_layers: 3,
            },
            mip_level_count: 2,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Uint,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let extent = wgpu::Extent3d {
            width: 3,
            height: 2,
            depth_or_array_layers: 2,
        };
        let source = wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 1,
            origin: wgpu::Origin3d { x: 1, y: 1, z: 1 },
            aspect: wgpu::TextureAspect::All,
        };
        let readback = TextureReadback::new(&device, source, extent)?;
        assert!(
            TextureReadback::new(&device, source, wgpu::Extent3d { width: 5, ..extent }).is_err()
        );
        for seed in [0_u8, 48] {
            let pixels = (seed..seed + 48).collect::<Vec<_>>();
            // Four rows split across two images, nonzero offset, padded
            // rows and an extra row between images. No final padding.
            let layout = wgpu::TexelCopyBufferLayout {
                offset: 5,
                bytes_per_row: Some(20),
                rows_per_image: Some(3),
            };
            let mut padded = vec![255; 97];
            for (index, row) in pixels.as_chunks::<12>().0.iter().enumerate() {
                let start = 5 + (index / 2 * 3 + index % 2) * 20;
                padded[start..start + 12].copy_from_slice(row);
            }
            assert!(
                queue
                    .upload_texture(source, &padded[..96], layout, extent)
                    .is_err(),
                "last byte of final layer must exist"
            );
            queue.upload_texture(source, &padded, layout, extent)?;
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            readback.record(&mut encoder);
            let _ = yarugc_engine::upload::submit_commands(&queue, [encoder.finish()])?;
            readback.begin()?.wait(&device, |rows| {
                assert_eq!(rows.rows().len(), 4);
                let (expected_rows, remainder) = pixels.as_chunks::<12>();
                assert!(remainder.is_empty(), "texture contains complete rows");
                for (actual, expected) in rows.rows().zip(expected_rows) {
                    assert_eq!(actual, expected);
                }
            })?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn texture_capture_preserves_odd_byte_rows_across_layers() -> Result<()> {
        let (device, queue) = vulkan_device()?;
        let extent = wgpu::Extent3d {
            width: 3,
            height: 2,
            depth_or_array_layers: 2,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("odd byte row fixture"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let pixels = [17, 24, 3, 42, 87, 11, 45, 99, 210, 8, 77, 13];
        queue.upload_texture(
            texture.as_image_copy(),
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(3),
                rows_per_image: Some(2),
            },
            extent,
        )?;
        let recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        assert_eq!(
            capture_texture(&device, &queue, recording, &texture)?,
            pixels,
            "all layers and the final short mapped row are preserved"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires Vulkan timestamps"]
    fn timestamp_ring_reservations_release_and_preserve_metadata() -> Result<()> {
        use yarugc_engine::timing::{TimestampRing, timestamp_buffers};
        let instance = NativeInstance::new(wgpu::Backends::VULKAN);
        let request = DeviceRequest {
            descriptor: wgpu::DeviceDescriptor {
                required_features: ENCODER_TIMESTAMPS,
                ..Default::default()
            },
            ..Default::default()
        };
        let adapter = pollster::block_on(instance.select(
            AdapterSelection::Power(wgpu::PowerPreference::None),
            None,
            &request,
        ))?;
        let (device, queue) = pollster::block_on(request.open(&adapter))?;
        assert!(
            timestamp_buffers(&device, 0, "invalid").is_err(),
            "zero queries rejected"
        );
        assert!(
            TimestampRing::<u64>::new(&device, &queue, 0, 2, "invalid").is_err(),
            "zero slots rejected"
        );
        assert!(
            TimestampRing::<u64>::new(&device, &queue, u32::MAX, 2, "invalid").is_err(),
            "overflow rejected"
        );
        let mut ring = TimestampRing::new(&device, &queue, 2, 2, "timestamp lifecycle")?;
        let mut foreign = TimestampRing::new(&device, &queue, 1, 2, "foreign ring")?;
        let mut token = ring.reserve(10_u64).expect("first slot");
        let cancelled = ring.reserve(11).expect("second slot");
        assert!(ring.reserve(12).is_none(), "full ring must not wait");
        assert!(
            ring.finish(&device, |_| {}).is_err(),
            "unsubmitted reservation must be reported"
        );
        drop(cancelled);
        let other = ring.reserve(13).expect("cancelled slot recovered");
        assert!(ring.submitted(other).is_err(), "unresolved token rejected");
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        assert!(
            foreign.resolve(&mut encoder, &mut token).is_err(),
            "foreign ring cannot resolve"
        );
        let base = token.query_base();
        for index in base..base + 4 {
            encoder.write_timestamp(ring.query_set(), index);
        }
        ring.resolve(&mut encoder, &mut token)?;
        assert!(
            ring.resolve(&mut encoder, &mut token).is_err(),
            "duplicate resolve rejected"
        );
        let _ = yarugc_engine::upload::submit_commands(&queue, [encoder.finish()])?;
        ring.submitted(token)?;
        let second = ring.reserve(14).expect("remaining slot");
        assert!(
            foreign.submitted(second).is_err(),
            "foreign submission rejected"
        );
        for frame in 20..24 {
            let mut token = ring
                .reserve(frame)
                .expect("available slot after collection");
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            for index in token.query_base()..token.query_base() + 4 {
                encoder.write_timestamp(ring.query_set(), index);
            }
            ring.resolve(&mut encoder, &mut token)?;
            let _ = yarugc_engine::upload::submit_commands(&queue, [encoder.finish()])?;
            ring.submitted(token)?;
            let mut samples = Vec::new();
            ring.finish(&device, |sample| samples.push(sample))?;
            let expected: Vec<_> = if frame == 20 {
                vec![10, 20]
            } else {
                vec![frame]
            };
            let mut actual: Vec<_> = samples.iter().map(|sample| sample.metadata).collect();
            actual.sort_unstable();
            assert_eq!(
                actual, expected,
                "submitted metadata must survive until collection"
            );
            assert!(
                samples.iter().all(|sample| sample.milliseconds.len() == 2
                    && sample
                        .milliseconds
                        .iter()
                        .all(|v| v.is_finite() && *v >= 0.0)),
                "two finite query-pair durations"
            );
        }
        assert_eq!(ring.missed(), 1, "full-ring miss tracked");
        assert_eq!(ring.wrapped(), 0, "no wrapped test sample");
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn resident_buffer_preserves_immutable_and_promoted_bytes_on_growth() -> Result<()> {
        use yarugc_engine::buffer::{BufferUpdate, ResidentBuffer};
        let (device, queue) = vulkan_device()?;
        let mut buffer =
            ResidentBuffer::new(&device, "resident geometry", wgpu::BufferUsages::VERTEX);
        let mut bytes = vec![17_u8; 16];
        bytes.extend([34; 8]);
        assert_eq!(
            buffer.update(&device, &queue, &bytes, 16)?,
            BufferUpdate {
                uploaded_bytes: 24,
                copied_bytes: 0,
                reallocated: true
            },
            "initial image"
        );
        bytes.extend([51; 28]);
        assert_eq!(
            buffer.update(&device, &queue, &bytes, 48)?,
            BufferUpdate {
                uploaded_bytes: 28,
                copied_bytes: 24,
                reallocated: true
            },
            "growth preserves immutable and matching mutable bytes"
        );
        bytes[48] = 68;
        assert_eq!(
            buffer.update(&device, &queue, &bytes, 48)?.uploaded_bytes,
            4,
            "one aligned changed word"
        );
        assert_eq!(
            buffer.update(&device, &queue, &bytes, 52)?.uploaded_bytes,
            0,
            "promotion requires no upload"
        );
        bytes.truncate(48);
        assert_eq!(
            buffer.update(&device, &queue, &bytes, 48)?.uploaded_bytes,
            48,
            "revoked prefix is rewritten"
        );
        assert!(
            buffer.update(&device, &queue, &bytes, 49).is_err(),
            "reject invalid update"
        );
        assert_eq!(buffer.len(), 48, "rejected update leaves image unchanged");
        bytes.extend([85; 8]);
        bytes.extend([102; 4]);
        assert_eq!(
            buffer.update(&device, &queue, &bytes, 56)?.uploaded_bytes,
            12,
            "append within capacity"
        );
        bytes[56] = 103;
        assert_eq!(
            buffer.update(&device, &queue, &bytes, 56)?.uploaded_bytes,
            4,
            "replace suffix"
        );
        let read = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("verify resident geometry"),
            size: u64::try_from(bytes.len())?,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(buffer.buffer(), 0, &read, 0, read.size());
        let _ = yarugc_engine::upload::submit_commands(&queue, [encoder.finish()])?;
        let actual = PendingMap::begin(&read, 0..read.size())?.wait(&device, <[u8]>::to_vec)?;
        assert_eq!(actual, bytes, "final GPU bytes match exact logical image");
        buffer.invalidate();
        assert!(buffer.is_empty(), "invalidate revokes logical image");
        let replacement = [42; 60];
        assert_eq!(
            buffer
                .update(&device, &queue, &replacement, 60)?
                .uploaded_bytes,
            60,
            "replacement cannot reuse revoked prefix"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn rejected_resident_growth_preserves_published_image() -> Result<()> {
        use yarugc_engine::{buffer::ResidentBuffer, upload::submit_commands};
        let (device, queue) = vulkan_device()?;
        let mut resident =
            ResidentBuffer::new(&device, "resident growth", wgpu::BufferUsages::VERTEX);
        let _ = resident.update(&device, &queue, &[17; 16], 16)?;
        let _ = submit_commands(&queue, [])?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        let previous = resident.buffer().clone();
        let mut bytes = vec![17; usize::try_from(previous.size())? + 4];
        bytes[16..].fill(42);
        previous.destroy();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        assert!(resident.update(&device, &queue, &bytes, 16).is_err());
        assert!(pollster::block_on(scope.pop()).is_some());
        assert_eq!(
            resident.len(),
            16,
            "failed copy must not publish the larger image"
        );
        assert_eq!(
            resident.buffer(),
            &previous,
            "failed copy must not replace the allocation"
        );
        drop(previous);
        // Explicit invalidation after loss must permit rebuilding without
        // attempting to preserve bytes from the destroyed allocation.
        resident.invalidate();
        let rebuilt = resident.update(&device, &queue, &bytes, 16)?;
        assert_eq!(rebuilt.uploaded_bytes, bytes.len());
        assert_eq!(rebuilt.copied_bytes, 0);
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rebuilt geometry readback"),
            size: u64::try_from(bytes.len())?,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(resident.buffer(), 0, &output, 0, output.size());
        let _ = submit_commands(&queue, [encoder.finish()])?;
        let actual = PendingMap::begin(&output, 0..output.size())?.wait(&device, <[u8]>::to_vec)?;
        assert_eq!(actual, bytes, "rebuild uploads the complete logical image");
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn packed_fork_coalesces_retained_ranges_without_overwriting_updates() -> Result<()> {
        use std::sync::Arc;
        use yarugc_engine::terrain::slots::{CopyStats, SlotPayload, UploadMode};
        let (device, queue) = vulkan_device()?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let layout = PatchLayout::new(1, 1, 4)?;
        let anchor_layout = PatchArena::<u32, u32>::anchor_layout(&device);
        let mut old = PatchArena::new(&device, &anchor_layout, layout, 4)?;
        let payload = |slot: u32, words: [u32; 4]| {
            (
                slot,
                SlotPayload {
                    identity: slot,
                    anchor: slot + 10,
                    bytes: Arc::from(bytemuck::cast_slice(&words)),
                },
            )
        };
        let initial = [payload(0, [1; 4]), payload(1, [2; 4]), payload(2, [3; 4])];
        let plan = old.sources().plan(initial, UploadMode::Packed)?;
        old.upload_packed(&queue, plan)?;
        let before = read_words::<u32>(gpu, old.vertices(), 0, 12)?;
        let encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        // Deliberately unsorted cut order; only the second word of slot 1
        // changes and a new fourth slot is appended.
        let mut recording = Recording::new(encoder);
        let encoder = &mut recording;
        let (next, stats) = old.fork_packed(
            gpu,
            encoder,
            &anchor_layout,
            [
                payload(3, [4; 4]),
                payload(2, [3; 4]),
                payload(0, [1; 4]),
                payload(1, [2, 42, 2, 2]),
            ],
        )?;
        assert_eq!(stats.vertex_bytes, 20, "one changed word plus the new slot");
        assert_eq!(stats.anchor_bytes, 4, "only the new anchor");
        assert_eq!(
            stats.copies,
            CopyStats {
                vertex_bytes: 44,
                anchor_bytes: 12,
                commands: 3
            },
            "two vertex ranges and one adjacent anchor range"
        );
        let _ = recording.submit(&queue)?;
        assert_eq!(
            read_words::<u32>(gpu, old.vertices(), 0, 12)?,
            before,
            "old arena preserved"
        );
        assert_eq!(
            read_words::<u32>(gpu, next.vertices(), 0, 16)?,
            [1, 1, 1, 1, 2, 42, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4],
            "partial host writes are not overwritten by copies"
        );
        assert_eq!(
            read_words::<u32>(gpu, next.anchors(), 0, 4)?,
            [10, 11, 12, 13],
            "coalesced anchors retain exact identity"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn regional_surface_specializes_grid_and_preserves_page_independence() -> Result<()> {
        let (device, queue) = vulkan_device()?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let region = regional_fixture()?;
        for cells in [2_u16, 16] {
            verify_regional_grid(gpu, &region, cells)?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn regional_compact_topology_preserves_mixed_lod_boundaries() -> Result<()> {
        let (device, queue) = vulkan_device()?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let grid = PatchGrid::new(8).ok_or_else(|| io::Error::other("fixture grid"))?;
        let mut chunks = Face::iter()
            .filter(|face| *face != Face::Px)
            .map(Chunk::root)
            .collect::<Vec<_>>();
        chunks.extend(
            Chunk::root(Face::Px)
                .children()
                .ok_or_else(|| io::Error::other("fixture children"))?,
        );
        let capacity = u32::try_from(chunks.len())?;
        let config = RegionalConfig {
            grid,
            capacity,

            sea_level: 7.,
            dry_depth: 1.25,
        };
        let cut = chunks
            .into_iter()
            .zip((0..capacity).rev())
            .map(|(chunk, slot)| RenderableChunk {
                chunk,
                slot,
                neighborhood: Neighborhood::default(),
            })
            .collect::<Vec<_>>();
        let topology = cut::build(grid, &cut)?;
        let sources = cut
            .iter()
            .map(|tile| regional_source(config, 160 + tile.slot * 32))
            .collect::<Result<Vec<_>>>()?;
        let tiles = cut
            .iter()
            .zip(&sources)
            .zip(&topology)
            .map(|((tile, source), topology)| RegionalTile {
                slot: tile.slot,
                chunk: tile.chunk,
                source,
                topology,
                anchor: PatchAnchor::zeroed(),
            })
            .collect::<Vec<_>>();
        let layout = PatchLayout::new(8, 2, size_of::<SurfaceVertex>())?;
        let anchor_layout = PatchArena::<Chunk, PatchAnchor>::anchor_layout(&device);
        let mut arena = PatchArena::new(&device, &anchor_layout, layout, capacity)?;
        let mut surface = RegionalSurface::new(&device, &regional_fixture()?, config)?;
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut recording;
        let stats = surface.encode(gpu, encoder, &mut arena, &tiles)?;
        assert_eq!(
            stats.topology_upload_bytes,
            u64::from(capacity) * 32 * 32,
            "compact mixed-cut descriptors"
        );
        let _ = recording.submit(&queue)?;
        let mesh = read_words::<SurfaceVertex>(
            gpu,
            arena.vertices(),
            0,
            grid.points() * 2 * usize::try_from(capacity)?,
        )?;
        verify_mixed_boundaries(grid, &tiles, &mesh)
    }

    fn verify_mixed_boundaries(
        grid: PatchGrid,
        tiles: &[RegionalTile<'_>],
        mesh: &[SurfaceVertex],
    ) -> Result<()> {
        let points = grid.points();
        let vertex = |address: u32, layer: usize| -> Result<SurfaceVertex> {
            let index = usize::try_from(address)?;
            mesh.get(index / points * points * 2 + layer * points + index % points)
                .copied()
                .ok_or_else(|| io::Error::other("fixture vertex outside mesh").into())
        };
        let mut interpolated = 0;
        for tile in tiles {
            let base = usize::try_from(tile.slot)? * points;
            for (local, seam) in tile.topology.boundary_stitches() {
                let address = u32::try_from(base + local)?;
                if seam.a == address && seam.b == address {
                    continue;
                }
                if seam.weight > 0. && seam.weight < 1. {
                    interpolated += 1;
                }
                for layer in 0..2 {
                    let a = vertex(seam.a, layer)?.position;
                    let b = vertex(seam.b, layer)?.position;
                    let actual = vertex(address, layer)?.position;
                    for axis in 0..3 {
                        let expected = (1. - seam.weight).mul_add(a[axis], seam.weight * b[axis]);
                        assert!(
                            (actual[axis] - expected).abs() < 0.001,
                            "mixed LOD seam position at {address}:{axis}"
                        );
                    }
                }
            }
            for (local, group) in tile.topology.boundary_normals() {
                let normal = vertex(u32::try_from(base + local)?, 0)?.normal;
                for source in group
                    .sources
                    .into_iter()
                    .filter(|source| *source != u32::MAX)
                {
                    let other = vertex(source, 0)?.normal;
                    assert!(
                        normal
                            .iter()
                            .zip(other)
                            .all(|(a, b)| (a - b).abs() < 0.0001),
                        "coincident boundary normals agree at slot {} vertex {local}",
                        tile.slot
                    );
                }
            }
        }
        assert!(
            interpolated > 0,
            "fixture exercises fractional seam interpolation"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn mapped_chunk_initialization_preserves_order_and_padding() -> Result<()> {
        use yarugc_engine::upload::init_from_chunks;
        let (device, queue) = vulkan_device()?;
        let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
        let chunks: [&[u8]; 4] = [&[1, 2, 3], &[], &[4], &[5, 6, 7]];
        let buffer = init_from_chunks(
            &device,
            "chunk initialization regression",
            usage,
            chunks.into_iter(),
        )?;
        assert_eq!(buffer.size(), 8, "copy-word-aligned extent");
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        assert_eq!(
            read_words::<u8>(gpu, &buffer, 0, 8)?,
            [1, 2, 3, 4, 5, 6, 7, 0],
            "direct mapped concatenation and zero padding"
        );
        assert_eq!(
            init_from_chunks(&device, "empty", usage, std::iter::empty())?.size(),
            0,
            "empty upload creates the same unmapped allocation as contiguous initialization"
        );
        assert!(
            init_from_chunks(
                &device,
                "illegal mapping",
                usage | wgpu::BufferUsages::MAP_READ,
                chunks.into_iter()
            )
            .is_err(),
            "mapped usage rejected before allocation"
        );
        Ok(())
    }

    fn regional_fixture() -> Result<Region> {
        let chart = RegionChart {
            radius_m: 600_000.,
            latitude_rad: 0.,
            longitude_rad: 0.,
            spacing_m: 100.,
            cells: 4,
        };
        let cells = (0..=chart.cells)
            .flat_map(|y| {
                (0..=chart.cells).map(move |x| {
                    RegionCell::new(
                        f64::from(x).mul_add(20., f64::from(y) * 4.),
                        None,
                        [0.3, 0.5, 0.2],
                    )
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Region::new(chart, cells, Vec::new())?)
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn abandoned_raw_terrain_replacement_preserves_submitted_slots() -> Result<()> {
        use yarugc_engine::terrain::{
            TerrainGpu, TerrainPointRequest, TerrainRequest, physics::ContactGrid,
        };
        let (device, queue) = vulkan_device()?;
        let mut terrain = TerrainGpu::new(&device, &regional_fixture()?, 9, 3)?;
        let grid = TerrainRequest {
            origin_ticks: [160, 320],
            spacing_ticks: 16,
            slot: 0,
        };
        let mut initial_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let commands = &mut initial_recording;
        terrain.encode(&device, commands, &[grid])?;
        assert!(
            terrain.grid_request(0, None).is_err(),
            "Unsubmitted grid cannot initialize a physics island"
        );
        let before = terrain.snapshot(&device, commands, 0)?;
        let _ = initial_recording.submit(&queue)?;

        let addresses = [[3200, 3200]; 81];
        let independent_snapshot = discard_raw_terrain_writes(
            GpuContext {
                device: &device,
                queue: &queue,
            },
            &mut terrain,
            grid,
            &addresses,
        )?;
        assert_eq!(
            terrain.grid_request(0, None)?,
            Some(grid),
            "Discard restores old collision identity"
        );
        assert_eq!(
            terrain.grid_request(1, None)?,
            None,
            "Discard cannot initialize an empty slot"
        );
        assert_eq!(
            terrain.grid_request(2, None)?,
            Some(TerrainRequest { slot: 2, ..grid }),
            "Independent slot submission survives discard"
        );

        let mut retry_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let commands = &mut retry_recording;
        let recovered = terrain.snapshot(&device, commands, 0)?;
        assert!(
            terrain.snapshot_samples(&device, commands, 1).is_err(),
            "Abandoned new slot remains uninitialized"
        );
        terrain.encode_points(
            &device,
            commands,
            &[TerrainPointRequest {
                slot: 0,
                addresses: &addresses,
            }],
        )?;
        let explicit = terrain.snapshot_samples(&device, commands, 0)?;
        let _ = retry_recording.submit(&queue)?;
        assert_eq!(
            terrain.grid_request(0, None)?,
            None,
            "Submitted point replacement invalidates physical grid"
        );
        verify_raw_terrain_replacement(&device, before, recovered, independent_snapshot, explicit)
    }

    fn verify_raw_terrain_replacement(
        device: &wgpu::Device,
        before: yarugc_engine::terrain::TerrainSnapshot,
        recovered: yarugc_engine::terrain::TerrainSnapshot,
        independent_snapshot: yarugc_engine::terrain::TerrainSnapshot,
        explicit: RecordedReadback<TerrainSample>,
    ) -> Result<()> {
        let mut before = before.begin()?;
        let mut recovered = recovered.begin()?;
        let mut independent = independent_snapshot.begin()?;
        let mut explicit = explicit.begin()?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        let before = before
            .try_take()?
            .ok_or_else(|| io::Error::other("missing initial grid"))?;
        let recovered = recovered
            .try_take()?
            .ok_or_else(|| io::Error::other("missing recovered grid"))?;
        let independent = independent
            .try_take()?
            .ok_or_else(|| io::Error::other("missing independent grid"))?;
        let explicit = explicit
            .try_take()?
            .ok_or_else(|| io::Error::other("missing point samples"))?;
        assert_eq!(
            before.request, recovered.request,
            "Recovered snapshot must retain its address"
        );
        assert_eq!(
            before.samples, recovered.samples,
            "Abandonment preserves all old sample bytes"
        );
        assert_eq!(
            before.samples, independent.samples,
            "Independent grid generation is deterministic"
        );
        assert!(
            explicit.iter().all(|sample| *sample == explicit[0]),
            "Repeated point addresses produce identical samples"
        );
        assert_ne!(
            before.samples, explicit,
            "Submitted replacement really changes GPU contents"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn terrain_ranges_share_slot_layout_for_grid_and_points() -> Result<()> {
        use yarugc_engine::terrain::{TerrainGpu, TerrainPointRequest, TerrainRequest};
        let (device, queue) = vulkan_device()?;
        let mut terrain = TerrainGpu::new(&device, &regional_fixture()?, 9, 2)?;
        let grid = TerrainRequest {
            origin_ticks: [160, 320],
            spacing_ticks: 16,
            slot: 0,
        };
        let addresses: Vec<_> = (0..81_u32)
            .map(|i| [3200 + 16 * (i % 9), 3200 + 16 * (i / 9)])
            .collect();
        let recording = || {
            Recording::new(
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
            )
        };
        let mut initial = recording();
        terrain.encode(&device, &mut initial, &[grid])?;
        terrain.encode_points(
            &device,
            &mut initial,
            &[TerrainPointRequest {
                slot: 1,
                addresses: &addresses,
            }],
        )?;
        let _ = initial.submit(&queue)?;
        let mut rejected = recording();
        for (slot, range) in [(0, 0..0), (0, 80..82), (0, 81..81), (2, 0..1)] {
            assert!(
                terrain
                    .snapshot_range(&device, &mut rejected, slot, range)
                    .is_err(),
                "invalid range or slot is rejected"
            );
        }
        assert!(
            terrain
                .snapshot_sample(&device, &mut rejected, 1, u32::MAX)
                .is_err(),
            "overflowing index is rejected"
        );
        let mut read = recording();
        // Rejected reads in another still-live recording must not reserve either slot.
        terrain.encode(&device, &mut read, &[grid])?;
        terrain.encode_points(
            &device,
            &mut read,
            &[TerrainPointRequest {
                slot: 1,
                addresses: &addresses,
            }],
        )?;
        let mut copies = Vec::new();
        for slot in 0..2 {
            copies.push(terrain.snapshot_samples(&device, &mut read, slot)?);
            copies.push(terrain.snapshot_range(&device, &mut read, slot, 7..19)?);
            copies.push(terrain.snapshot_sample(&device, &mut read, slot, 80)?);
        }
        let _ = read.submit(&queue)?;
        let mut maps = copies
            .into_iter()
            .map(RecordedReadback::begin)
            .collect::<io::Result<Vec<_>>>()?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        let data = maps
            .iter_mut()
            .map(|map| {
                map.try_take()?
                    .ok_or_else(|| io::Error::other("missing terrain range"))
            })
            .collect::<io::Result<Vec<_>>>()?;
        for group in data.chunks_exact(3) {
            assert_eq!(group[0].len(), 81, "whole slot contains all samples");
            assert_eq!(
                group[1],
                group[0][7..19],
                "range retains exact sample ordering"
            );
            assert_eq!(
                group[2],
                group[0][80..81],
                "last index stays within its slot"
            );
        }
        assert_ne!(
            data[0], data[3],
            "distinct grid and point addresses must not alias"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn invalid_resident_batches_publish_no_partial_slot_metadata() -> Result<()> {
        use yarugc_engine::terrain::{TerrainGpu, TerrainPointRequest, TerrainRequest};
        let (device, queue) = vulkan_device()?;
        let mut terrain = TerrainGpu::new(&device, &regional_fixture()?, 9, 2)?;
        let grid = TerrainRequest {
            origin_ticks: [160, 320],
            spacing_ticks: 16,
            slot: 0,
        };
        let addresses = [[3200, 3200]; 81];
        let point = TerrainPointRequest {
            slot: 0,
            addresses: &addresses,
        };
        let grid_at = |slot| TerrainRequest { slot, ..grid };
        let point_at = |slot| TerrainPointRequest { slot, ..point };
        let mut record = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        for slots in [[0, 0], [1, 0], [0, 2]] {
            assert!(
                terrain
                    .encode(&device, &mut record, &slots.map(grid_at))
                    .is_err(),
                "invalid grid batch order or destination"
            );
            assert!(
                terrain
                    .encode_points(&device, &mut record, &slots.map(point_at))
                    .is_err(),
                "invalid point batch order or destination"
            );
        }
        assert!(
            terrain
                .encode(
                    &device,
                    &mut record,
                    &[
                        grid,
                        TerrainRequest {
                            slot: 1,
                            spacing_ticks: 0,
                            ..grid
                        }
                    ]
                )
                .is_err(),
            "invalid grid payload"
        );
        assert!(
            terrain
                .encode_points(
                    &device,
                    &mut record,
                    &[
                        point,
                        TerrainPointRequest {
                            slot: 1,
                            addresses: &addresses[..80]
                        }
                    ]
                )
                .is_err(),
            "invalid point payload"
        );
        for slot in 0..2 {
            assert!(
                terrain
                    .snapshot_samples(&device, &mut record, slot)
                    .is_err(),
                "rejected batch did not publish any slot"
            );
        }
        terrain.encode(&device, &mut record, &[grid])?;
        terrain.encode_points(&device, &mut record, &[point_at(1)])?;
        let _ = record.submit(&queue)?;
        assert_eq!(
            terrain.grid_request(0, None)?,
            Some(grid),
            "valid grid retry publishes"
        );
        assert_eq!(
            terrain.grid_request(1, None)?,
            None,
            "point slot is not a collision grid"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn raw_terrain_reads_reserve_slots_until_submission_or_discard() -> Result<()> {
        use yarugc_engine::terrain::{TerrainGpu, TerrainRequest, physics::StepBatch};
        let (device, queue) = vulkan_device()?;
        let mut terrain = TerrainGpu::new(&device, &regional_fixture()?, 9, 1)?;
        let grid = TerrainRequest {
            origin_ticks: [160, 320],
            spacing_ticks: 16,
            slot: 0,
        };
        let replacement = TerrainRequest {
            origin_ticks: [3200, 3200],
            ..grid
        };
        let mut initial_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let commands = &mut initial_recording;
        terrain.encode(&device, commands, &[grid])?;
        let _ = initial_recording.submit(&queue)?;

        let mut first_reader_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let first = &mut first_reader_recording;
        let snapshot = terrain.snapshot(&device, first, 0)?;
        let mut second_reader_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let second = &mut second_reader_recording;
        let mut physics = raw_terrain_physics(&device, &terrain)?;
        let batch = StepBatch {
            start_tick: 0,
            steps: 1,
            hz: 240,
        };
        physics.encode(&device, second, &terrain, batch)?;
        let mut write_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let writer = &mut write_recording;
        assert!(
            terrain.encode(&device, writer, &[replacement]).is_err(),
            "Cannot reorder writes across recorded readers"
        );
        let _ = first_reader_recording.submit(&queue);
        assert!(
            terrain.encode(&device, writer, &[replacement]).is_err(),
            "Submitting one reader must not release another"
        );
        drop(second_reader_recording);
        terrain.encode(&device, writer, &[replacement])?;
        assert!(
            physics.encode(&device, writer, &terrain, batch).is_err(),
            "Physics cannot use its stale physical grid after replacement"
        );
        let updated = terrain.snapshot(&device, writer, 0)?;
        let _ = write_recording.submit(&queue)?;
        let mut old = snapshot.begin()?;
        let mut new = updated.begin()?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        let old = old
            .try_take()?
            .ok_or_else(|| io::Error::other("missing initial read"))?;
        let new = new
            .try_take()?
            .ok_or_else(|| io::Error::other("missing replacement read"))?;
        assert_eq!(
            old.request, grid,
            "Reader retains the original grid address"
        );
        assert_eq!(new.request, replacement, "Replacement publishes a new grid");
        assert_ne!(
            old.samples, new.samples,
            "Queued original read is independent of later replacement"
        );
        Ok(())
    }

    fn raw_terrain_physics(
        device: &wgpu::Device,
        terrain: &yarugc_engine::terrain::TerrainGpu,
    ) -> Result<yarugc_engine::terrain::physics::PhysicsGpu> {
        use yarugc_engine::terrain::physics::{
            Collider, ContactMaterial, ContactMaterialField, PhysicsConfig, PhysicsGpu, RigidBody,
        };
        Ok(PhysicsGpu::new(
            device,
            terrain,
            0,
            PhysicsConfig {
                initial_tick: 0,
                hz: 240,
                gravity_m_s2: 0.,
                contact_slop_m: 0.001,
                solver_iterations: 4,
                material: ContactMaterialField::Uniform(ContactMaterial::RIGID),
                stop_at_contact: false,
            },
            &[RigidBody {
                position: [4., 4., 1000., 1.],
                rotation: [0., 0., 0., 1.],
                velocity: [0.; 4],
                angular: [0.; 4],
                inverse_inertia: [1., 1., 1., 0.],
                metadata: [0, 1, 0, 0],
                clock: [0; 4],
            }],
            &[Collider::sphere([0.; 3], 0.5)],
        )?)
    }

    fn discard_raw_terrain_writes(
        gpu: GpuContext<'_>,
        terrain: &mut yarugc_engine::terrain::TerrainGpu,
        grid: yarugc_engine::terrain::TerrainRequest,
        addresses: &[[u32; 2]],
    ) -> Result<yarugc_engine::terrain::TerrainSnapshot> {
        use yarugc_engine::terrain::{TerrainPointRequest, TerrainRequest, physics::ContactGrid};
        let GpuContext { device, queue } = gpu;
        let mut pending_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let abandoned = &mut pending_recording;
        terrain.encode_points(
            device,
            abandoned,
            &[TerrainPointRequest { slot: 0, addresses }],
        )?;
        terrain.encode(device, abandoned, &[TerrainRequest { slot: 1, ..grid }])?;
        assert_eq!(
            terrain.grid_request(0, Some(abandoned.submission()))?,
            None,
            "Current recording sees its point replacement"
        );
        assert!(
            terrain.grid_request(0, None).is_err(),
            "Cannot expose obsolete physical grid"
        );
        let mut independent_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let commands = &mut independent_recording;
        assert!(
            terrain.snapshot_samples(device, commands, 0).is_err(),
            "Pending slot is not readable from another encoder"
        );
        assert!(
            terrain
                .encode(device, commands, &[TerrainRequest { slot: 1, ..grid }])
                .is_err(),
            "Pending slot cannot be overwritten by another encoder"
        );
        terrain.encode(device, commands, &[TerrainRequest { slot: 2, ..grid }])?;
        let independent_snapshot = terrain.snapshot(device, commands, 2)?;
        let _ = independent_recording.submit(queue);
        drop(pending_recording);

        Ok(independent_snapshot)
    }

    fn verify_compact_allocation(surface: &RegionalSurface, stats: RegionalUpdate, cells: u16) {
        let boundary = 4 * u64::from(cells);
        assert_eq!(
            surface.normal_scratch_bytes(),
            2 * boundary * 16,
            "compact normal allocation"
        );
        assert_eq!(
            stats.topology_upload_bytes,
            boundary * 32,
            "only boundary topology uploaded"
        );
        assert_eq!(
            stats.welded_vertices, boundary,
            "interior normals need no welding"
        );
    }

    fn verify_regional_grid(gpu: GpuContext<'_>, region: &Region, cells: u16) -> Result<()> {
        let GpuContext { device, queue } = gpu;
        let grid = PatchGrid::new(cells).ok_or_else(|| io::Error::other("fixture grid"))?;
        let config = RegionalConfig {
            grid,
            capacity: 2,

            sea_level: 7.,
            dry_depth: 1.25,
        };
        let mut surface = RegionalSurface::new(device, region, config)?;
        let layout = PatchLayout::new(u32::from(cells), 2, size_of::<SurfaceVertex>())?;
        let anchor_layout = PatchArena::<Chunk, PatchAnchor>::anchor_layout(device);
        let mut arena = PatchArena::new(device, &anchor_layout, layout, config.capacity)?;
        let chunk = Chunk::root(Face::Px);
        let slot = 1;
        let topology = cut::build(
            grid,
            &[RenderableChunk {
                chunk,
                slot,
                neighborhood: Neighborhood::default(),
            }],
        )?;
        let a = regional_source(config, 160)?;
        let b = regional_source(config, 1600)?;
        let tile = |source| RegionalTile {
            slot,
            chunk,
            anchor: PatchAnchor::zeroed(),
            source,
            topology: &topology[0],
        };
        verify_regional_residency(gpu, &mut surface, &mut arena, tile(&a), cells)?;
        let snapshot = arena.sources().capture([slot])?;
        let old_bytes = read_words::<u32>(
            gpu,
            arena.vertices(),
            u64::try_from(layout.slot_bytes())?,
            layout.slot_bytes() / 4,
        )?;
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut recording;
        let (next, stats) = surface.fork(gpu, encoder, &anchor_layout, &arena, &[tile(&b)])?;
        assert_eq!(
            stats.uploads.vertex_bytes,
            layout.slot_bytes(),
            "new sample coordinates require raw source refresh"
        );
        assert!(
            !snapshot.matches(next.sources()),
            "new sampling identity invalidates physical consumers"
        );
        assert!(
            snapshot.matches(arena.sources()),
            "previous display cut retains its source identity"
        );
        assert!(
            surface.changed_cut(&arena, &[tile(&a)]).is_err(),
            "old arena cannot reclaim evaluator ownership"
        );
        assert!(
            next.fork_packed(gpu, encoder, &anchor_layout, []).is_err(),
            "raw surface cannot be reused as packed geometry"
        );
        let _ = recording.submit(queue)?;
        assert_eq!(
            read_words::<u32>(
                gpu,
                arena.vertices(),
                u64::try_from(layout.slot_bytes())?,
                layout.slot_bytes() / 4
            )?,
            old_bytes,
            "old final vertices remain byte-identical across fork"
        );
        verify_regional_samples(gpu, &surface, &next, config)?;
        verify_regional_restitch(gpu, &mut surface, &anchor_layout, &next, tile(&b))
    }

    fn verify_regional_residency(
        gpu: GpuContext<'_>,
        surface: &mut RegionalSurface,
        arena: &mut PatchArena<Chunk, PatchAnchor>,
        tile: RegionalTile<'_>,
        cells: u16,
    ) -> Result<()> {
        let GpuContext { device, queue } = gpu;
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut recording;
        let stats = surface.encode(gpu, encoder, arena, &[tile])?;
        assert_eq!(stats.stitched_slots, 1, "initial full surface");
        verify_compact_allocation(surface, stats, cells);
        let _ = recording.submit(queue)?;
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut recording;
        let stats = surface.encode(gpu, encoder, arena, &[tile])?;
        assert_eq!(
            stats.uploads.vertex_bytes, 0,
            "same source is already resident"
        );
        assert_eq!(stats.welded_slots, 0, "unchanged cut has no derived work");
        assert_eq!(
            stats.topology_upload_bytes, 0,
            "unchanged cut uploads no topology"
        );
        let _ = recording.submit(queue)?;
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn abandoned_regional_cut_rebuilds_and_revokes_dependencies() -> Result<()> {
        let (device, queue) = vulkan_device()?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let grid = PatchGrid::new(8).ok_or_else(|| io::Error::other("fixture grid"))?;
        let config = RegionalConfig {
            grid,
            capacity: 2,

            sea_level: 7.,
            dry_depth: 1.25,
        };
        let layout = PatchLayout::new(8, 2, size_of::<SurfaceVertex>())?;
        let anchor_layout = PatchArena::<Chunk, PatchAnchor>::anchor_layout(&device);
        let mut arena = PatchArena::new(&device, &anchor_layout, layout, 2)?;
        let mut surface = RegionalSurface::new(&device, &regional_fixture()?, config)?;
        let chunk = Chunk::root(Face::Px);
        let topology = cut::build(
            grid,
            &[RenderableChunk {
                chunk,
                slot: 1,
                neighborhood: Neighborhood::default(),
            }],
        )?;
        let source = regional_source(config, 160)?;
        let tile = RegionalTile {
            slot: 1,
            chunk,
            anchor: PatchAnchor::zeroed(),
            source: &source,
            topology: &topology[0],
        };
        let mut publication_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut publication_recording;
        surface.encode(gpu, encoder, &mut arena, std::slice::from_ref(&tile))?;
        assert!(
            !arena.sources().is_submitted(),
            "Recorded cut must not masquerade as submitted"
        );
        assert!(
            arena.sources().available_in(encoder.submission()),
            "Same encoder may consume its geometry"
        );
        assert!(
            !arena.sources().available_in(
                Recording::new(
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default())
                )
                .submission()
            ),
            "Unrelated encoder must not reuse pending geometry"
        );
        assert!(
            arena.sources().capture([1]).is_err(),
            "Cannot capture an unsubmitted dependency"
        );
        drop(publication_recording);
        assert!(
            arena.sources().is_abandoned(),
            "Discard invalidates derived geometry"
        );
        let stats = submit_regional_cut(gpu, &mut surface, &mut arena, tile)?;
        assert_eq!(
            stats.uploads.vertex_bytes,
            layout.slot_bytes(),
            "Abandoned cut needs complete source refresh"
        );
        assert_eq!(
            stats.welded_slots, 1,
            "Abandoned derived geometry must be regenerated"
        );
        let before = read_words::<u32>(
            gpu,
            arena.vertices(),
            u64::try_from(layout.slot_bytes())?,
            layout.slot_bytes() / 4,
        )?;
        let snapshot = arena.sources().capture([1])?;
        verify_abandoned_regional_updates(
            gpu,
            &mut surface,
            &mut arena,
            tile,
            config,
            &before,
            &snapshot,
        )?;
        Ok(())
    }

    fn submit_regional_cut(
        gpu: GpuContext<'_>,
        surface: &mut RegionalSurface,
        arena: &mut PatchArena<Chunk, PatchAnchor>,
        tile: RegionalTile<'_>,
    ) -> Result<RegionalUpdate> {
        let mut publication_recording = Recording::new(
            gpu.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut publication_recording;
        let stats = surface.encode(gpu, encoder, arena, &[tile])?;
        let _ = publication_recording.submit(gpu.queue);
        Ok(stats)
    }

    fn verify_abandoned_regional_updates(
        gpu: GpuContext<'_>,
        surface: &mut RegionalSurface,
        arena: &mut PatchArena<Chunk, PatchAnchor>,
        tile: RegionalTile<'_>,
        config: RegionalConfig,
        before: &[u32],
        snapshot: &yarugc_engine::terrain::slots::SlotSnapshot,
    ) -> Result<()> {
        let device = gpu.device;
        let layout = arena.layout();
        // Abandon an in-place update after the previous cut was submitted.
        let other = regional_source(config, 1600)?;
        let changed = RegionalTile {
            source: &other,
            ..tile
        };
        let mut publication_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut publication_recording;
        surface.encode(gpu, encoder, arena, &[changed])?;
        drop(publication_recording);
        assert!(
            !snapshot.matches(arena.sources()),
            "Old dependency cannot validate abandoned writes"
        );
        submit_regional_cut(gpu, surface, arena, tile)?;
        assert_eq!(
            read_words::<u32>(
                gpu,
                arena.vertices(),
                u64::try_from(layout.slot_bytes())?,
                layout.slot_bytes() / 4
            )?,
            before,
            "Recovery restores exact earlier mesh bytes"
        );
        assert!(
            !snapshot.matches(arena.sources()),
            "Rebuilt identities never resurrect invalidated versions"
        );
        // A discarded fork must not invalidate the immutable previous cut.
        let retained = arena.sources().capture([1])?;
        let anchor_layout = PatchArena::<Chunk, PatchAnchor>::anchor_layout(device);
        let mut publication_recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut publication_recording;
        let (fork, _) = surface.fork(gpu, encoder, &anchor_layout, arena, &[changed])?;
        drop(publication_recording);
        assert!(
            fork.sources().is_abandoned(),
            "Abandoned fork cannot publish copied geometry"
        );
        assert!(
            retained.matches(arena.sources()),
            "Immutable prior cut remains available"
        );
        let stats = submit_regional_cut(gpu, surface, arena, tile)?;
        assert_eq!(
            stats.uploads.vertex_bytes,
            layout.slot_bytes(),
            "Evaluator scratch needs complete recovery after discarded fork"
        );
        assert_eq!(
            read_words::<u32>(
                gpu,
                arena.vertices(),
                u64::try_from(layout.slot_bytes())?,
                layout.slot_bytes() / 4
            )?,
            before,
            "Recover evaluator ownership on the original arena"
        );
        let stats = submit_regional_cut(gpu, surface, arena, tile)?;
        assert_eq!(
            stats.uploads.vertex_bytes, 0,
            "Recovered cut resumes ordinary incremental reuse"
        );
        Ok(())
    }

    fn verify_regional_restitch(
        gpu: GpuContext<'_>,
        surface: &mut RegionalSurface,
        anchor_layout: &wgpu::BindGroupLayout,
        arena: &PatchArena<Chunk, PatchAnchor>,
        mut relocated: RegionalTile<'_>,
    ) -> Result<()> {
        let GpuContext { device, queue } = gpu;
        let layout = arena.layout();
        relocated.anchor.phase.cells[0] = 1;
        let old_final = read_words::<u32>(
            gpu,
            arena.vertices(),
            u64::try_from(layout.slot_bytes())?,
            layout.slot_bytes() / 4,
        )?;
        let mut recording = Recording::new(
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        );
        let encoder = &mut recording;
        let (relocated_arena, stats) =
            surface.fork(gpu, encoder, anchor_layout, arena, &[relocated])?;
        assert_eq!(
            stats.stitched_slots, 1,
            "anchor change restitches the full slot"
        );
        assert_eq!(
            stats.uploads.vertex_bytes, 0,
            "immutable raw geometry remains resident"
        );
        assert_eq!(
            stats.uploads.copies.vertex_bytes, 0,
            "full stitch output needs no old final vertex copy"
        );
        assert_eq!(
            stats.uploads.copies.commands, 0,
            "changed anchor is uploaded, not copied"
        );
        let _ = recording.submit(queue)?;
        assert_eq!(
            read_words::<u32>(
                gpu,
                relocated_arena.vertices(),
                u64::try_from(layout.slot_bytes())?,
                layout.slot_bytes() / 4
            )?,
            old_final,
            "texture phase change regenerates identical final geometry"
        );

        Ok(())
    }

    fn regional_source(config: RegionalConfig, origin: u32) -> Result<RegionalInput> {
        let cells = config.grid.cells();
        let grid = config.grid;
        let side = cells + 1;
        let mut vertices = Vec::new();
        for z in [0., config.sea_level] {
            for row in 0..side {
                for col in 0..side {
                    vertices.push(SurfaceVertex {
                        position: [f32::from(col), f32::from(row), z],
                        normal: [0., 0., 1.],
                        ..SurfaceVertex::zeroed()
                    });
                }
            }
        }
        Ok(RegionalInput::new(
            bytemuck::cast_slice(&vertices).to_vec(),
            (0..side)
                .flat_map(|row| {
                    (0..side)
                        .map(move |col| [origin + u32::from(col) * 16, 160 + u32::from(row) * 16])
                })
                .collect(),
            vec![
                RegionalPoint {
                    radial_weight: [0., 0., 1., 1.]
                };
                grid.points()
            ],
        )?)
    }

    fn verify_regional_samples(
        gpu: GpuContext<'_>,
        surface: &RegionalSurface,
        arena: &PatchArena<Chunk, PatchAnchor>,
        config: RegionalConfig,
    ) -> Result<()> {
        let point_count = config.grid.points();
        let samples = read_words::<TerrainSample>(
            gpu,
            surface.terrain().samples(),
            u64::try_from(point_count * size_of::<TerrainSample>())?,
            point_count,
        )?;
        let mesh = read_words::<SurfaceVertex>(
            gpu,
            arena.vertices(),
            u64::try_from(arena.layout().slot_bytes())?,
            point_count * 2,
        )?;
        for (index, sample) in samples.iter().enumerate() {
            let land = mesh[index];
            let water = mesh[index + point_count];
            assert!(
                (land.position[2] - sample.bed_m).abs() < 0.0001,
                "refined land uses canonical samples"
            );
            let stage = if sample.water_kind == 0 {
                sample.bed_m - config.dry_depth
            } else {
                sample.water_m
            };
            assert!(
                (water.position[2] - stage).abs() < 0.0001,
                "specialized dry-depth water convention"
            );
            assert!(
                land.normal.iter().all(|v| v.is_finite()),
                "finite welded normal"
            );
        }
        let bytes = u64::try_from(point_count * size_of::<TerrainSample>())?;
        verify_page_outputs(gpu, surface.terrain(), &samples, bytes, point_count)?;
        Ok(())
    }

    fn verify_page_outputs(
        gpu: GpuContext<'_>,
        terrain: &yarugc_engine::terrain::TerrainGpu,
        samples: &[TerrainSample],
        bytes: u64,
        point_count: usize,
    ) -> Result<()> {
        use yarugc_engine::gpu_work::TrackedStorage;
        let GpuContext { device, queue } = gpu;
        let mut direct = None;
        for usage in [wgpu::BufferUsages::STORAGE, wgpu::BufferUsages::COPY_DST] {
            let offset = 16;
            let staging = TrackedStorage::zeroed(
                device,
                &wgpu::BufferDescriptor {
                    label: Some("canonical page result"),
                    size: offset + bytes * 3 + 16,
                    usage: usage | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                },
            );
            let mut recording = Recording::new(
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
            );
            assert!(
                terrain
                    .encode_pages(
                        device,
                        &mut recording,
                        PageOutput {
                            origins: &[[160, 160], [u32::MAX, 0]],
                            spacing_ticks: 16,
                            destination: &staging,
                            offset,
                        }
                    )
                    .is_err(),
                "invalid second page rejected before any batch"
            );
            terrain.encode_pages(
                device,
                &mut recording,
                PageOutput {
                    origins: &[[160, 160], [320, 160], [1600, 160]],
                    spacing_ticks: 16,
                    destination: &staging,
                    offset,
                },
            )?;
            let _ = recording.submit(queue)?;
            let after = read_words::<TerrainSample>(gpu, terrain.samples(), bytes, point_count)?;
            assert_eq!(
                after, samples,
                "page generation cannot overwrite visible sample slots"
            );
            let generated =
                read_words::<TerrainSample>(gpu, staging.buffer(), offset, point_count * 3)?;
            assert_eq!(
                &generated[point_count * 2..],
                samples,
                "direct and portable output match visible samples"
            );
            if let Some(expected) = &direct {
                assert_eq!(
                    &generated, expected,
                    "all portable pages match direct output"
                );
            } else {
                direct = Some(generated);
            }
            for guard in [0, offset + bytes * 3] {
                assert_eq!(
                    read_words::<u32>(gpu, staging.buffer(), guard, 4)?,
                    vec![0; 4],
                    "page output preserves neighboring bytes"
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn terrain_support_uses_displayed_triangles_and_preserves_physical_origins() -> Result<()> {
        use yarugc_engine::terrain::support::{
            PoseQuery, SupportHit, SupportQuery, TerrainSupport, VisualPose,
        };
        let (device, queue) = vulkan_device()?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let support = TerrainSupport::new(&device);
        // Deliberately use strided vertices, a nonzero base and reverse winding.
        // Lower plane y=-2, upper plane y=3, local query at y=0.
        let vertices = [
            [0.0_f32; 4],
            [-1.0, -2.0, -1.0, 99.0],
            [1.0, -2.0, -1.0, 99.0],
            [0.0, -2.0, 1.0, 99.0],
            [-1.0, 3.0, -1.0, 99.0],
            [1.0, 3.0, -1.0, 99.0],
            [0.0, 3.0, 1.0, 99.0],
        ];
        let indices = [0_u32, 1, 2, 0, 2, 1, 0, 1, u32::MAX];
        let buffer = |label, bytes: &[u8]| {
            device.init_buffer(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let vb = buffer("strided terrain vertices", bytemuck::cast_slice(&vertices))?;
        let ib = buffer("relative terrain indices", bytemuck::cast_slice(&indices))?;
        let hits = TerrainSupport::allocate_hits(&device, 4)?
            .ok_or_else(|| io::Error::other("missing hit buffer"))?;
        let up = [0.0, 1.0, 0.0];
        let lower = SupportQuery::new([0.0; 3], up, 1, 0..3, 4, 0)?;
        let upper = SupportQuery::new([0.0; 3], up, 4, 3..6, 4, 1)?;
        let miss = SupportQuery::new([10.0, 0.0, 0.0], up, 4, 3..6, 4, 2)?;
        let invalid_index = SupportQuery::new([0.0; 3], up, 4, 6..9, 4, 3)?;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        assert!(
            support
                .encode(&device, &mut encoder, &vb, &ib, &[lower, lower], &hits)
                .is_err(),
            "repeated output destinations must be rejected"
        );
        support.encode(
            &device,
            &mut encoder,
            &vb,
            &ib,
            &[upper, invalid_index],
            &hits,
        )?;
        support.encode(&device, &mut encoder, &vb, &ib, &[miss, lower], &hits)?;
        let origin = [6_000_000.012_3, -400_000.045_6, 500_000.078_9];
        let poses = [
            PoseQuery::new(origin, up, 0..2)?,
            PoseQuery::new(origin, up, 0..1)?,
            PoseQuery::new(origin, up, 2..4)?,
            PoseQuery::new(origin, up, 4..4)?,
        ];
        let result = support
            .resolve_poses(&device, &mut encoder, Some(&hits), &poses)?
            .ok_or_else(|| io::Error::other("missing pose output"))?;
        let empty = support
            .resolve_poses(
                &device,
                &mut encoder,
                None,
                &[PoseQuery::new(origin, [-1.0, 0.0, 0.0], 0..0)?],
            )?
            .ok_or_else(|| io::Error::other("missing empty pose output"))?;
        let _ = yarugc_engine::upload::submit_commands(&queue, [encoder.finish()])?;
        let offsets = read_words::<SupportHit>(gpu, &hits, 0, 4)?
            .into_iter()
            .map(SupportHit::offset_m)
            .collect::<Vec<_>>();
        assert_eq!(
            offsets,
            [Some(-2.0), Some(3.0), None, None],
            "signed support and out-of-range vertex handling"
        );
        verify_resolved_support(gpu, &result, origin)?;
        let no_hit = read_words::<VisualPose>(gpu, &empty, 0, 1)?;
        assert_eq!(
            no_hit[0].correction.map(f32::to_bits),
            [0; 4],
            "no geometry has no correction"
        );
        Ok(())
    }

    fn verify_resolved_support(
        gpu: GpuContext<'_>,
        result: &wgpu::Buffer,
        origin: [f64; 3],
    ) -> Result<()> {
        use yarugc_engine::terrain::support::VisualPose;
        let actual = read_words::<VisualPose>(gpu, result, 0, 4)?;
        for (pose, correction) in actual.iter().zip([
            [0.0, 3.0, 0.0, 1.0],
            [0.0, -2.0, 0.0, 1.0],
            [0.0; 4],
            [0.0; 4],
        ]) {
            assert_eq!(
                pose.correction, correction,
                "outermost valid triangle wins, no hit is explicit"
            );
            for (i, expected) in origin.into_iter().enumerate() {
                let reconstructed = pose.origin.reconstruct()[i];
                assert!(
                    (reconstructed - expected).abs() < 1e-7,
                    "canonical origin must retain sub-metre precision"
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn surface_morph_preserves_endpoints_and_ordered_shared_draws() -> Result<()> {
        use std::sync::Arc;
        use yarugc_engine::{
            geometry::position::SplitPosition,
            terrain::morph::{MorphInput, MorphKernel, MorphedSurface},
        };
        let (device, queue) = vulkan_device()?;
        let gpu = GpuContext {
            device: &device,
            queue: &queue,
        };
        let kernel = MorphKernel::new(&device);
        let anchor_layout = PatchArena::<u32, PatchAnchor>::anchor_layout(&device);
        let mut visual = [SurfaceVertex::zeroed(); 6];
        let mut physical = visual;
        for (i, (a, b)) in visual.iter_mut().zip(&mut physical).enumerate() {
            let x = f32::from(u16::try_from(i)?);
            a.position = [x, 0.0, 1.0];
            a.normal = [1.0, 0.0, 0.0];
            a.color = [0.1, 0.2, 0.3];
            b.position = [x, 4.0, 1.0];
            b.normal = [0.0, 1.0, 0.0];
            b.color = [0.5, 0.6, 0.7];
        }
        let origin = SplitPosition::new([6_000_000.012_3, -400_000.045_6, 500_000.078_9])?;
        let anchor = PatchAnchor::xz(origin, 0.003)?;
        let input = MorphInput {
            visual: &visual,
            physical: &physical,
            indices: &[0, 1, 2],
            layers: 2,
            anchor,
        };
        let surface = MorphedSurface::new(gpu, &kernel, &anchor_layout, input, 0.0)?;
        let first = read_words::<SurfaceVertex>(gpu, surface.vertices(), 0, 6)?;
        assert_eq!(
            bytemuck::cast_slice::<_, u32>(&first),
            bytemuck::cast_slice::<_, u32>(&visual),
            "zero morph is byte-exact"
        );
        assert_eq!(surface.draw(0)?.base_vertex, 0, "land range");
        assert_eq!(
            surface.draw(1)?.base_vertex,
            3,
            "second layer shares relative indices"
        );
        assert!(surface.draw(2).is_err(), "no layer outside topology");
        assert_eq!(
            surface.anchor().position,
            origin,
            "original split position unchanged"
        );
        let old = Arc::new(surface);
        let mut producer = Arc::clone(&old);
        assert!(
            Arc::get_mut(&mut producer).is_none(),
            "retained display snapshot prevents mutable morph ownership"
        );
        drop(old);
        let surface = Arc::get_mut(&mut producer)
            .ok_or_else(|| io::Error::other("missing unique replacement"))?;
        assert!(
            !surface.set_morph(gpu, -0.0)?,
            "same canonical GPU factor produces no submission"
        );
        assert!(surface.set_morph(gpu, 0.25)?, "first queued update");
        assert!(
            surface.set_morph(gpu, 0.75)?,
            "second queued update without waiting"
        );
        assert!(
            surface.set_morph(gpu, f64::NAN).is_err(),
            "invalid factor changes nothing"
        );
        let current = read_words::<SurfaceVertex>(gpu, surface.vertices(), 0, 6)?;
        for vertex in current {
            assert_eq!(
                vertex.position[1].to_bits(),
                3.0_f32.to_bits(),
                "last submission determines displayed position"
            );
            assert!(
                (vertex.normal[0] - 0.25_f32 / 0.625_f32.sqrt()).abs() < 1e-6,
                "intermediate normal is renormalized"
            );
            assert!(
                (vertex.color[0] - 0.4).abs() < 1e-6,
                "intermediate material channels are blended"
            );
        }
        assert!(surface.set_morph(gpu, 1.0)?, "physical endpoint");
        let last = read_words::<SurfaceVertex>(gpu, surface.vertices(), 0, 6)?;
        assert_eq!(
            bytemuck::cast_slice::<_, u32>(&last),
            bytemuck::cast_slice::<_, u32>(&physical),
            "final morph is byte-exact"
        );
        verify_rejected_morph(gpu, surface)
    }

    fn verify_rejected_morph(
        gpu: GpuContext<'_>,
        surface: &mut yarugc_engine::terrain::morph::MorphedSurface,
    ) -> Result<()> {
        surface.vertices().destroy();
        // Force native queue rejection after a previously successful factor.
        // A retry of the rejected factor must still attempt submission, not
        // return false as if the GPU had already generated that geometry.
        for _ in 0..2 {
            let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
            assert!(
                surface.set_morph(gpu, 0.5).is_err(),
                "rejected factor must not publish"
            );
            assert!(pollster::block_on(scope.pop()).is_some());
        }
        assert!(
            !surface.set_morph(gpu, 1.0)?,
            "last accepted factor is retained"
        );
        Ok(())
    }

    fn read_words<T: bytemuck::Pod>(
        gpu: GpuContext<'_>,
        source: &wgpu::Buffer,
        offset: u64,
        count: usize,
    ) -> Result<Vec<T>> {
        let size = u64::try_from(count * size_of::<T>())?;
        let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("regional surface regression readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(source, offset, &staging, 0, size);
        let _ = yarugc_engine::upload::submit_commands(gpu.queue, [encoder.finish()])?;
        Ok(
            PendingMap::begin(&staging, 0..size)?.wait(gpu.device, |bytes| {
                bytemuck::try_cast_slice::<_, T>(bytes)
                    .map(<[T]>::to_vec)
                    .map_err(|error| io::Error::other(error.to_string()))
            })??,
        )
    }

    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn staging_maps_release_on_success_error_and_cancellation() -> Result<()> {
        let (device, queue) = vulkan_device()?;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback ownership regression"),
            size: 32,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let pattern: [u8; 32] = std::array::from_fn(|i| u8::try_from(i).unwrap_or_default());
        queue.upload_buffer(&staging, 0, &pattern);
        let _ = yarugc_engine::upload::submit_commands(&queue, [])?;

        let mut mapping = PendingMap::begin(&staging, 8..20)?;
        device.poll(wgpu::PollType::wait_indefinitely())?;
        assert_eq!(
            mapping.try_read(<[u8]>::to_vec)?,
            Some(pattern[8..20].to_vec()),
            "mapped subrange must preserve GPU-written bytes"
        );
        assert!(
            mapping.try_read(<[u8]>::to_vec).is_err(),
            "mapping must be consumed exactly once"
        );

        let rejected = PendingMap::begin(&staging, 0..32)?.wait(&device, |_| {
            Err::<(), _>(io::Error::other("decoder rejected data"))
        })?;
        assert!(rejected.is_err(), "decoder failure must be returned");

        let cancelled = PendingMap::begin(&staging, 0..32)?;
        drop(cancelled);
        queue.upload_buffer(&staging, 0, &[73; 32]);
        let _ = yarugc_engine::upload::submit_commands(&queue, [])?;
        let recovered = PendingMap::begin(&staging, 0..32)?.wait(&device, <[u8]>::to_vec)?;
        assert_eq!(
            recovered,
            vec![73; 32],
            "cancelled map must release staging buffer for GPU reuse"
        );
        Ok(())
    }
    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn resident_cluster_culling_preserves_wide_near_cones_and_order() -> Result<()> {
        use yarugc_engine::geometry::{CullView, GpuCluster, ResidentClusters};

        let (device, queue) = vulkan_device()?;
        let vertices = [[0.0_f32; 3], [0.1, 0.0, 0.0], [0.0, 0.1, 0.0]];
        let indices = [0, 1, 2, 0, 1, 2, 0, 1, 2];
        let clusters = [
            GpuCluster {
                sphere: [0.0, 0.0, 0.0, 0.866],
                cone: [0.0, 0.0, 1.0, 0.5],
                indexed: [0, 3, 0, 0],
            },
            GpuCluster {
                sphere: [0.0, 0.0, 0.0, 0.15],
                cone: [0.0, 0.0, 1.0, 0.999],
                indexed: [3, 3, 0, 0],
            },
            GpuCluster {
                sphere: [0.0, 0.0, 0.0, 0.15],
                cone: [0.0, 0.0, 0.0, -1.0],
                indexed: [6, 3, 0, 0],
            },
        ];
        let mut mesh = ResidentClusters::new(&device, &vertices, &indices, &clusters)?;
        let view = CullView {
            planes: [[0.0, 0.0, 0.0, 1.0]; 6],
            eye: [0.0, 0.0, -1.0],
        };
        let selection = [2, 0, 1];
        mesh.select(&queue, &selection, Some(view))?;
        let commands = read_commands(&device, &queue, &mesh)?;
        assert_eq!(
            commands,
            [[3, 1, 6, 0, 0], [3, 1, 0, 0, 0], [0, 1, 3, 0, 0]],
            "wide cone intersects the visible hemisphere; only the narrow back-facing cluster may be rejected"
        );
        mesh.set_view(&queue, None)?;
        assert_eq!(
            read_commands(&device, &queue, &mesh)?,
            [[3, 1, 6, 0, 0], [3, 1, 0, 0, 0], [3, 1, 3, 0, 0]],
            "unculled command generation preserves all selected ranges"
        );
        mesh.set_view(&queue, Some(view))?;
        assert_eq!(
            read_commands(&device, &queue, &mesh)?,
            commands,
            "re-enabling culling restores the previous visibility without changing the cut"
        );
        mesh.set_view(
            &queue,
            Some(CullView {
                eye: [0.0, 0.0, 1.0],
                ..view
            }),
        )?;
        let commands = read_commands(&device, &queue, &mesh)?;
        assert_eq!(
            commands,
            [[3, 1, 6, 0, 0], [3, 1, 0, 0, 0], [3, 1, 3, 0, 0]],
            "front-facing view must preserve all selected ranges and their ordering"
        );
        assert!(
            mesh.select(&queue, &[3], Some(view)).is_err(),
            "invalid cut must not overwrite the current selection"
        );
        assert_eq!(
            mesh.selected_count(),
            3,
            "rejected update must retain the previous cut"
        );
        mesh.select(&queue, &[], Some(view))?;
        assert_eq!(
            mesh.selected_count(),
            0,
            "empty cut must retire old draw slots"
        );
        Ok(())
    }

    fn read_commands(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mesh: &yarugc_engine::geometry::ResidentClusters,
    ) -> Result<Vec<[u32; 5]>> {
        let size = u64::from(mesh.selected_count()) * 20;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resident cluster test commands"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        mesh.encode_commands(&mut encoder);
        encoder.copy_buffer_to_buffer(mesh.commands(), 0, &staging, 0, size);
        let _ = yarugc_engine::upload::submit_commands(queue, [encoder.finish()])?;
        Ok(PendingMap::begin(&staging, 0..size)?.wait(device, |bytes| {
            bytemuck::cast_slice::<u8, [u32; 5]>(bytes).to_vec()
        })?)
    }
}
