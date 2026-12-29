// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Format-derived, checked texture transfers. No asset decoding or color policy.

use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// The physical texel extent and dense block layout of a single aspect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureLayout {
    extent: wgpu::Extent3d,
    row_bytes: u32,
    block_rows: u32,
}

impl TextureLayout {
    /// Resolve logical dimensions to complete format blocks, including mip tails.
    /// For multi-planar formats dimensions are in selected-plane texels.
    /// # Errors
    /// Rejects empty extents, noncopyable aspects and size overflow.
    pub fn new(
        format: wgpu::TextureFormat,
        aspect: wgpu::TextureAspect,
        logical: wgpu::Extent3d,
    ) -> io::Result<Self> {
        let block = format
            .block_copy_size(Some(aspect))
            .filter(|_| format.aspect_specific_format(aspect).is_some())
            .ok_or_else(|| invalid("texture aspect is not copyable"))?;
        if logical.width == 0 || logical.height == 0 || logical.depth_or_array_layers == 0 {
            return Err(invalid("empty texture extent"));
        }
        let (bw, bh) = format.block_dimensions();
        let width = logical
            .width
            .checked_next_multiple_of(bw)
            .ok_or_else(|| invalid("texture width overflow"))?;
        let height = logical
            .height
            .checked_next_multiple_of(bh)
            .ok_or_else(|| invalid("texture height overflow"))?;
        let row_bytes = (width / bw)
            .checked_mul(block)
            .ok_or_else(|| invalid("texture row size overflow"))?;
        Ok(Self {
            extent: wgpu::Extent3d {
                width,
                height,
                ..logical
            },
            row_bytes,
            block_rows: height / bh,
        })
    }

    /// Physical extent passed to texture transfer commands.
    #[must_use = "Transfer complete format blocks"]
    pub const fn extent(self) -> wgpu::Extent3d {
        self.extent
    }

    /// Dense byte layout (no encoder-specific 256-byte alignment).
    #[must_use = "Use the format-derived row layout for transfers"]
    pub const fn dense(self) -> wgpu::TexelCopyBufferLayout {
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(self.row_bytes),
            rows_per_image: Some(self.block_rows),
        }
    }

    /// Block-row layout for encoder-mediated buffer/texture copies.
    ///
    /// # Errors
    /// Reports overflow when rounding to the required row alignment.
    pub fn encoder_copy(self) -> io::Result<wgpu::TexelCopyBufferLayout> {
        let stride = self
            .row_bytes
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            .ok_or_else(|| invalid("texture row stride overflow"))?;
        Ok(wgpu::TexelCopyBufferLayout {
            bytes_per_row: Some(stride),
            ..self.dense()
        })
    }

    /// Number of bytes in a dense block payload.
    /// # Errors
    /// Reports arithmetic overflow.
    pub fn dense_bytes(self) -> io::Result<u64> {
        self.required_bytes(self.dense())
    }

    /// Exclusive end of a strided payload, including its initial byte offset.
    /// Padding after its last row or image is not required.
    /// # Errors
    /// Rejects undersized or omitted required strides and arithmetic overflow.
    pub fn required_bytes(self, layout: wgpu::TexelCopyBufferLayout) -> io::Result<u64> {
        let layers = self.extent.depth_or_array_layers;
        if (layers > 1 || self.block_rows > 1) && layout.bytes_per_row.is_none()
            || layers > 1 && layout.rows_per_image.is_none()
        {
            return Err(invalid("missing texture source stride"));
        }
        let stride = layout.bytes_per_row.unwrap_or(self.row_bytes);
        let image_rows = layout.rows_per_image.unwrap_or(self.block_rows);
        if stride < self.row_bytes || image_rows < self.block_rows {
            return Err(invalid("texture source stride is too small"));
        }
        let preceding_rows =
            u64::from(layers - 1) * u64::from(image_rows) + u64::from(self.block_rows - 1);
        preceding_rows
            .checked_mul(u64::from(stride))
            .and_then(|bytes| bytes.checked_add(u64::from(self.row_bytes)))
            .and_then(|bytes| bytes.checked_add(layout.offset))
            .ok_or_else(|| invalid("texture payload size overflow"))
    }

    /// Dense bytes per texel-block row.
    #[must_use = "Use the dense block row size"]
    pub const fn row_bytes(self) -> u32 {
        self.row_bytes
    }
    /// Number of texel-block rows per image.
    #[must_use = "Use the selected plane block rows"]
    pub const fn block_rows(self) -> u32 {
        self.block_rows
    }
}

// Copy coordinates are local to the selected plane, not the luma plane.
fn mip_extent(
    texture: &wgpu::Texture,
    level: u32,
    aspect: wgpu::TextureAspect,
) -> io::Result<wgpu::Extent3d> {
    use wgpu::TextureAspect::{Plane0, Plane1};
    let format = texture.format();
    let mut extent = texture.size().mip_level_size(level, texture.dimension());
    if format.is_multi_planar_format() {
        let plane = match aspect {
            Plane0 => 0,
            Plane1 => 1,
            _ => return Err(invalid("multi-planar transfer requires one plane")),
        };
        let (x, y) = format.subsampling_factors(Some(plane));
        extent.width = extent.width.div_ceil(x);
        extent.height = extent.height.div_ceil(y);
    }
    Ok(extent)
}

/// A validated texture region, shared by upload and readback.
#[derive(Clone, Copy, Debug)]
pub struct TextureRegion<'a> {
    copy: wgpu::TexelCopyTextureInfo<'a>,
    layout: TextureLayout,
}

impl<'a> TextureRegion<'a> {
    /// Validate a physical, block-aligned region of an existing texture.
    /// # Errors
    /// Rejects invalid mip, origin, aspect, bounds, or sample count.
    pub fn new(copy: wgpu::TexelCopyTextureInfo<'a>, extent: wgpu::Extent3d) -> io::Result<Self> {
        let texture = copy.texture;
        let format = texture.format();
        if texture.sample_count() != 1 || copy.mip_level >= texture.mip_level_count() {
            return Err(invalid("texture transfer requires a single-sampled mip"));
        }
        let layout = TextureLayout::new(format, copy.aspect, extent)?;
        let bounds = TextureLayout::new(
            format,
            copy.aspect,
            mip_extent(texture, copy.mip_level, copy.aspect)?,
        )?
        .extent;
        let (bw, bh) = format.block_dimensions();
        let origin = copy.origin;
        let in_bounds = |start: u32, length: u32, limit: u32| {
            start.checked_add(length).is_some_and(|end| end <= limit)
        };
        if extent != layout.extent
            || !origin.x.is_multiple_of(bw)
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
                "texture region exceeds mip bounds or is misaligned",
            ));
        }
        if format.is_depth_stencil_format()
            && (origin.x != 0
                || origin.y != 0
                || extent.width != bounds.width
                || extent.height != bounds.height)
        {
            return Err(invalid(
                "depth and stencil transfers require complete mip planes",
            ));
        }
        Ok(Self { copy, layout })
    }

    /// The full selected mip, including all layers or depth slices.
    /// # Errors
    /// Rejects invalid mip or aspect.
    pub fn full_mip(
        texture: &'a wgpu::Texture,
        level: u32,
        aspect: wgpu::TextureAspect,
    ) -> io::Result<Self> {
        if level >= texture.mip_level_count() {
            return Err(invalid("invalid texture mip"));
        }
        let layout = TextureLayout::new(
            texture.format(),
            aspect,
            mip_extent(texture, level, aspect)?,
        )?;
        Self::new(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: level,
                origin: wgpu::Origin3d::ZERO,
                aspect,
            },
            layout.extent,
        )
    }

    /// Access the validated physical layout.
    #[must_use = "Use the validated physical transfer layout"]
    pub const fn layout(self) -> TextureLayout {
        self.layout
    }

    /// Queue a borrowed source region without repacking rows.
    /// # Errors
    /// Rejects missing destination usage, forbidden destination aspects or undersized data.
    #[track_caller]
    pub fn write(
        self,
        queue: &wgpu::Queue,
        bytes: &[u8],
        source: wgpu::TexelCopyBufferLayout,
    ) -> io::Result<()> {
        use wgpu::{TextureAspect, TextureFormat};
        self.require_usage(wgpu::TextureUsages::COPY_DST)?;
        if matches!(
            (self.copy.texture.format(), self.copy.aspect),
            (TextureFormat::Depth32Float, _)
                | (
                    TextureFormat::Depth32FloatStencil8,
                    TextureAspect::DepthOnly
                )
        ) {
            return Err(invalid("texture aspect cannot be uploaded"));
        }
        let supplied = u64::try_from(bytes.len()).map_err(io::Error::other)?;
        if self.layout.required_bytes(source)? > supplied {
            return Err(invalid("texture source data is truncated"));
        }
        queue.write_texture(self.copy, bytes, source, self.layout.extent);
        super::record(
            super::UploadSource::at(
                std::panic::Location::caller(),
                super::UploadKind::QueueTexture,
            ),
            supplied,
            None,
        );
        Ok(())
    }

    /// Queue an exactly sized dense payload for this region.
    /// # Errors
    /// Rejects incorrect payload size or incompatible destination.
    #[track_caller]
    pub fn write_dense(self, queue: &wgpu::Queue, bytes: &[u8]) -> io::Result<()> {
        if self.layout.dense_bytes()? != u64::try_from(bytes.len()).map_err(io::Error::other)? {
            return Err(invalid("texture payload does not match dense layout"));
        }
        self.write(queue, bytes, self.layout.dense())
    }

    /// Check the texture was allocated with the requested transfer usage.
    /// # Errors
    /// Reports missing usage.
    pub fn require_usage(self, usage: wgpu::TextureUsages) -> io::Result<()> {
        if !self.copy.texture.usage().contains(usage) {
            return Err(invalid("texture lacks transfer usage"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_mip_tail_and_strided_layer_sizes_are_exact() -> io::Result<()> {
        let extent = wgpu::Extent3d {
            width: 5,
            height: 3,
            depth_or_array_layers: 2,
        };
        let bc = TextureLayout::new(
            wgpu::TextureFormat::Bc3RgbaUnorm,
            wgpu::TextureAspect::All,
            extent,
        )?;
        assert_eq!(
            bc.extent(),
            wgpu::Extent3d {
                width: 8,
                height: 4,
                ..extent
            }
        );
        assert_eq!(
            bc.dense_bytes()?,
            64,
            "two BC3 block rows across two layers"
        );
        let rgba = TextureLayout::new(
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureAspect::All,
            extent,
        )?;
        assert_eq!(rgba.dense_bytes()?, 120, "dense uncompressed payload");
        let encoder = rgba.encoder_copy()?;
        assert_eq!(encoder.bytes_per_row, Some(256), "encoder row alignment");
        assert_eq!(encoder.rows_per_image, Some(3), "physical block rows");
        assert_eq!(
            rgba.required_bytes(encoder)?,
            1300,
            "last row needs no trailing stride padding"
        );

        let strided = wgpu::TexelCopyBufferLayout {
            offset: 7,
            bytes_per_row: Some(32),
            rows_per_image: Some(5),
        };
        assert_eq!(
            rgba.required_bytes(strided)?,
            251,
            "omit padding after final row"
        );
        assert!(
            rgba.required_bytes(wgpu::TexelCopyBufferLayout {
                bytes_per_row: Some(19),
                ..strided
            })
            .is_err()
        );
        assert!(
            rgba.required_bytes(wgpu::TexelCopyBufferLayout {
                rows_per_image: None,
                ..strided
            })
            .is_err()
        );
        assert!(
            rgba.required_bytes(wgpu::TexelCopyBufferLayout {
                offset: u64::MAX,
                ..strided
            })
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn texture_layout_rejects_noncopyable_aspects_and_overflow() {
        let extent = wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        };
        for (format, aspect) in [
            (wgpu::TextureFormat::Depth24Plus, wgpu::TextureAspect::All),
            (
                wgpu::TextureFormat::Depth32FloatStencil8,
                wgpu::TextureAspect::All,
            ),
            (
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureAspect::StencilOnly,
            ),
        ] {
            assert!(
                TextureLayout::new(format, aspect, extent).is_err(),
                "noncopyable aspect"
            );
        }
        for width in [0, u32::MAX] {
            assert!(
                TextureLayout::new(
                    wgpu::TextureFormat::Rgba8Unorm,
                    wgpu::TextureAspect::All,
                    wgpu::Extent3d { width, ..extent }
                )
                .is_err(),
                "invalid extent"
            );
        }
        let wide = TextureLayout::new(
            wgpu::TextureFormat::R8Unorm,
            wgpu::TextureAspect::All,
            wgpu::Extent3d {
                width: u32::MAX,
                ..extent
            },
        )
        .unwrap();
        assert!(
            wide.encoder_copy().is_err(),
            "aligned encoder stride cannot overflow"
        );
    }
}
