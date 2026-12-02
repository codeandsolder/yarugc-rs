// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Reusable texture staging and padding-free borrowed block rows.

use super::{PendingMap, invalid};
use std::io;

#[derive(Debug, Clone, Copy)]
struct RowLayout {
    bytes: usize,
    stride: u32,
    host_stride: usize,
    rows_per_image: u32,
    size: u64,
}

impl RowLayout {
    fn new(
        format: wgpu::TextureFormat,
        aspect: wgpu::TextureAspect,
        extent: wgpu::Extent3d,
    ) -> io::Result<Self> {
        let (bw, bh) = format.block_dimensions();
        let block = format
            .block_copy_size(Some(aspect))
            .filter(|_| format.aspect_specific_format(aspect).is_some())
            .ok_or_else(|| invalid("texture aspect is not copyable"))?;
        if extent.width == 0
            || extent.height == 0
            || extent.depth_or_array_layers == 0
            || !extent.width.is_multiple_of(bw)
            || !extent.height.is_multiple_of(bh)
        {
            return Err(invalid(
                "texture copy must contain complete nonempty blocks",
            ));
        }
        let bytes = (extent.width / bw)
            .checked_mul(block)
            .ok_or_else(|| invalid("texture row size overflow"))?;
        let stride = bytes
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            .ok_or_else(|| invalid("texture row stride overflow"))?;
        let rows_per_image = extent.height / bh;
        let size = u64::from(stride)
            .checked_mul(u64::from(rows_per_image))
            .and_then(|n| n.checked_mul(u64::from(extent.depth_or_array_layers)))
            .ok_or_else(|| invalid("texture staging size overflow"))?;
        usize::try_from(size).map_err(|_| invalid("texture staging exceeds host address space"))?;
        Ok(Self {
            bytes: usize::try_from(bytes).map_err(io::Error::other)?,
            stride,
            host_stride: usize::try_from(stride).map_err(io::Error::other)?,
            rows_per_image,
            size,
        })
    }

    const fn rows(self, bytes: &[u8]) -> TextureRows<'_> {
        TextureRows {
            bytes,
            layout: self,
        }
    }
}

/// The exact mapped texel-block rows, in layer/slice-major order.
/// Padding between rows is never exposed. No pixels are converted or copied.
#[derive(Debug)]
pub struct TextureRows<'a> {
    bytes: &'a [u8],
    layout: RowLayout,
}

impl TextureRows<'_> {
    /// Iterate over dense rows, including one row per block row of a compressed texture.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &[u8]> + '_ {
        self.bytes
            .chunks_exact(self.layout.host_stride)
            .map(|row| &row[..self.layout.bytes])
    }
}

/// A reusable texture-to-host staging allocation for one source subresource region.
///
/// The caller controls submission ordering, and must finish or drop any map before
/// recording another copy into this allocation.
#[derive(Debug)]
pub struct TextureReadback {
    texture: wgpu::Texture,
    mip_level: u32,
    origin: wgpu::Origin3d,
    aspect: wgpu::TextureAspect,
    extent: wgpu::Extent3d,
    layout: RowLayout,
    staging: wgpu::Buffer,
}

impl TextureReadback {
    /// Allocate staging for a single-sampled texture copy region.
    /// For compressed textures, use physical (block-aligned) copy extents.
    /// # Errors
    /// Rejects invalid mip levels, aspects, regions, usages, and staging sizes.
    pub fn new(
        device: &wgpu::Device,
        source: wgpu::TexelCopyTextureInfo<'_>,
        extent: wgpu::Extent3d,
    ) -> io::Result<Self> {
        let texture = source.texture;
        let format = texture.format();
        if texture.sample_count() != 1
            || !texture.usage().contains(wgpu::TextureUsages::COPY_SRC)
            || source.mip_level >= texture.mip_level_count()
        {
            return Err(invalid(
                "texture readback needs a copyable single-sample mip",
            ));
        }
        let bounds = texture
            .size()
            .mip_level_size(source.mip_level, texture.dimension())
            .physical_size(format);
        let (bw, bh) = format.block_dimensions();
        let origin = source.origin;
        let in_bounds = |start: u32, length: u32, limit: u32| {
            start.checked_add(length).is_some_and(|end| end <= limit)
        };
        if !origin.x.is_multiple_of(bw)
            || !origin.y.is_multiple_of(bh)
            || !in_bounds(origin.x, extent.width, bounds.width)
            || !in_bounds(origin.y, extent.height, bounds.height)
            || !in_bounds(
                origin.z,
                extent.depth_or_array_layers,
                bounds.depth_or_array_layers,
            )
        {
            return Err(invalid(
                "texture readback region exceeds mip bounds or is misaligned",
            ));
        }
        if format.is_depth_stencil_format()
            && (origin.x != 0
                || origin.y != 0
                || extent.width != bounds.width
                || extent.height != bounds.height)
        {
            return Err(invalid(
                "depth and stencil readbacks require complete mip planes",
            ));
        }
        let layout = RowLayout::new(format, source.aspect, extent)?;
        if layout.size > device.limits().max_buffer_size {
            return Err(invalid("texture staging exceeds device buffer limit"));
        }
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("texture readback"),
            size: layout.size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            texture: texture.clone(),
            mip_level: source.mip_level,
            origin,
            aspect: source.aspect,
            extent,
            layout,
            staging,
        })
    }

    /// Encode a copy at the caller's chosen point in its command stream.
    pub fn record(&self, encoder: &mut wgpu::CommandEncoder) {
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: self.mip_level,
                origin: self.origin,
                aspect: self.aspect,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.layout.stride),
                    rows_per_image: Some(self.layout.rows_per_image),
                },
            },
            self.extent,
        );
    }

    /// Begin exclusive mapping after submitting the recorded copy.
    /// # Errors
    /// Reports invalid staging map configuration.
    pub fn begin(&self) -> io::Result<PendingTextureReadback> {
        Ok(PendingTextureReadback {
            map: PendingMap::begin(&self.staging, 0..self.layout.size)?,
            layout: self.layout,
        })
    }
}

/// Exclusive pending texture map. Dropping this cancels or releases the map.
#[derive(Debug)]
pub struct PendingTextureReadback {
    map: PendingMap,
    layout: RowLayout,
}

impl PendingTextureReadback {
    /// Probe a submitted texture map and decode the unpadded rows once ready.
    /// # Errors
    /// Reports mapping failure or repeated consumption.
    pub fn try_read<R>(
        &mut self,
        decode: impl FnOnce(TextureRows<'_>) -> R,
    ) -> io::Result<Option<R>> {
        self.map.try_read(|bytes| decode(self.layout.rows(bytes)))
    }

    /// Wait for a diagnostic readback on native targets, then decode its rows.
    /// # Errors
    /// Reports device polling or mapping errors.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait<R>(
        self,
        device: &wgpu::Device,
        decode: impl FnOnce(TextureRows<'_>) -> R,
    ) -> io::Result<R> {
        self.map
            .wait(device, |bytes| decode(self.layout.rows(bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_rows_skip_padding_across_layers_and_compressed_blocks() -> io::Result<()> {
        for (format, extent, bytes, rows) in [
            (
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::Extent3d {
                    width: 3,
                    height: 2,
                    depth_or_array_layers: 2,
                },
                12,
                4,
            ),
            (
                wgpu::TextureFormat::Bc3RgbaUnorm,
                wgpu::Extent3d {
                    width: 8,
                    height: 12,
                    depth_or_array_layers: 3,
                },
                32,
                9,
            ),
            (
                wgpu::TextureFormat::Rgba16Float,
                wgpu::Extent3d {
                    width: 65,
                    height: 3,
                    depth_or_array_layers: 1,
                },
                520,
                3,
            ),
        ] {
            let layout = RowLayout::new(format, wgpu::TextureAspect::All, extent)?;
            let mut mapped = vec![255; usize::try_from(layout.size).map_err(io::Error::other)?];
            for (index, row) in mapped.chunks_exact_mut(layout.host_stride).enumerate() {
                row[..bytes].fill(u8::try_from(index).map_err(io::Error::other)?);
            }
            let view = layout.rows(&mapped);
            assert_eq!(view.rows().len(), rows);
            for (index, row) in view.rows().enumerate() {
                assert_eq!(
                    row,
                    vec![u8::try_from(index).map_err(io::Error::other)?; bytes]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn texture_layout_rejects_noncopyable_aspects_and_overflow() {
        let extent = wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        };
        assert!(
            RowLayout::new(
                wgpu::TextureFormat::Depth24Plus,
                wgpu::TextureAspect::All,
                extent
            )
            .is_err()
        );
        assert!(
            RowLayout::new(
                wgpu::TextureFormat::Depth32FloatStencil8,
                wgpu::TextureAspect::All,
                extent
            )
            .is_err()
        );
        assert!(
            RowLayout::new(
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureAspect::StencilOnly,
                extent
            )
            .is_err()
        );
        assert!(
            RowLayout::new(
                wgpu::TextureFormat::Bc1RgbaUnorm,
                wgpu::TextureAspect::All,
                wgpu::Extent3d { width: 3, ..extent }
            )
            .is_err()
        );
        for width in [0, u32::MAX] {
            assert!(
                RowLayout::new(
                    wgpu::TextureFormat::Rgba8Unorm,
                    wgpu::TextureAspect::All,
                    wgpu::Extent3d { width, ..extent }
                )
                .is_err()
            );
        }
    }
}
