// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Exact, frame-local visible primitive identities for opt-in diagnostics.
//!
//! Every individual draw gets a unique ordinal, including GPU-generated
//! indirect draws. Integer attachments preserve the entire tuple without
//! hashing, color-space conversion, blending, or reconstruction.

use crate::readback::{PendingTextureReadback, TextureReadback};
use std::io;

/// Native diagnostic feature requirements, independent of production rendering.
pub const FEATURES: wgpu::Features =
    wgpu::Features::PRIMITIVE_INDEX.union(wgpu::Features::IMMEDIATES);
/// Bytes of per-draw immediate state (category and draw ordinal).
pub const IMMEDIATE_SIZE: u32 = 8;
/// Complete diagnostic feature and immediate-state requirement.
pub const CAPABILITY: crate::device::Capability = crate::device::Capability::new(FEATURES)
    .with_minimum_limits(wgpu::Limits {
        max_immediate_size: IMMEDIATE_SIZE,
        ..wgpu::Limits::defaults()
    });
/// Integer render target format for all participating pipelines.
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Uint;
/// Common shader declarations, appended to optional primitive-index modules.
pub const WGSL: &str = r"
struct PrimitiveNamespace { category: u32, draw: u32 };
var<immediate> primitive_namespace: PrimitiveNamespace;
fn primitive_key(instance: u32, primitive: u32) -> vec4<u32> {
    return vec4<u32>(primitive_namespace.category, primitive_namespace.draw, instance, primitive);
}
";

/// Frame-local namespace allocator. Zero category is reserved for background.
#[derive(Debug, Default)]
pub struct PrimitiveSequence {
    next: u32,
}

impl PrimitiveSequence {
    /// Set the namespace for precisely one direct or indirect draw.
    /// # Errors
    /// Rejects category zero and exhausted draw ordinals.
    pub fn bind(&mut self, pass: &mut wgpu::RenderPass<'_>, category: u32) -> io::Result<()> {
        if category == 0 {
            return Err(io::Error::other("zero primitive category"));
        }
        let draw = self.next;
        self.next = draw
            .checked_add(1)
            .ok_or_else(|| io::Error::other("primitive draw ordinal overflow"))?;
        pass.set_immediates(0, bytemuck::cast_slice(&[category, draw]));
        Ok(())
    }

    /// Issue the same GPU-generated indexed commands individually. This
    /// preserves GPU culling without relying on backend multi-draw emulation
    /// or a shader draw-index builtin that can reset between emulated draws.
    /// # Errors
    /// Rejects invalid offsets or exhausted ordinals.
    pub fn draw_indirect(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        category: u32,
        buffer: &wgpu::Buffer,
        offset: u64,
        count: u32,
    ) -> io::Result<()> {
        let stride = size_of::<wgpu::util::DrawIndexedIndirectArgs>() as u64;
        let end = offset
            .checked_add(u64::from(count) * stride)
            .ok_or_else(|| io::Error::other("indirect range overflow"))?;
        if end > buffer.size()
            || !offset.is_multiple_of(4)
            || !buffer.usage().contains(wgpu::BufferUsages::INDIRECT)
        {
            return Err(io::Error::other("invalid indirect primitive range"));
        }
        for i in 0..count {
            self.bind(pass, category)?;
            pass.draw_indexed_indirect(buffer, offset + u64::from(i) * stride);
        }
        Ok(())
    }
}

/// Single-sample ID/depth attachments and checked readback.
#[derive(Debug)]
pub struct PrimitiveCapture {
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    depth_clear: f32,
    readback: TextureReadback,
}

impl PrimitiveCapture {
    /// Allocate independent integer and depth targets.
    /// # Errors
    /// Rejects invalid extent and missing diagnostic features.
    pub fn new(
        device: &wgpu::Device,
        extent: [u32; 2],
        depth_format: wgpu::TextureFormat,
        depth_clear: f32,
    ) -> io::Result<Self> {
        if !device.features().contains(FEATURES)
            || device.limits().max_immediate_size < IMMEDIATE_SIZE
            || extent.contains(&0)
            || extent
                .iter()
                .any(|&v| v > device.limits().max_texture_dimension_2d)
            || !depth_format.has_depth_aspect()
            || !(0.0..=1.0).contains(&depth_clear)
        {
            return Err(io::Error::other("invalid primitive capture configuration"));
        }
        let size = wgpu::Extent3d {
            width: extent[0],
            height: extent[1],
            depth_or_array_layers: 1,
        };
        let texture = |label, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let color = texture(
            "primitive identities",
            FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let depth = texture(
            "primitive depth",
            depth_format,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let readback = TextureReadback::new(device, color.as_image_copy(), size)?;
        Ok(Self {
            color: color.create_view(&wgpu::TextureViewDescriptor::default()),
            depth: depth.create_view(&wgpu::TextureViewDescriptor::default()),
            depth_clear,
            readback,
        })
    }

    /// Start a depth-tested pixel-center capture, with background ID zero.
    pub fn begin<'a>(&self, encoder: &'a mut wgpu::CommandEncoder) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("visible primitive identities"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(self.depth_clear),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: self
                    .depth
                    .texture()
                    .format()
                    .has_stencil_aspect()
                    .then_some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0),
                        store: wgpu::StoreOp::Discard,
                    }),
            }),
            ..Default::default()
        })
    }

    /// Record the integer attachment copy after rendering.
    pub fn record(&self, encoder: &mut wgpu::CommandEncoder) {
        self.readback.record(encoder);
    }

    /// Start mapping after the recording has been submitted.
    /// # Errors
    /// Propagates readback mapping errors.
    pub fn read(&self) -> io::Result<PendingTextureReadback> {
        self.readback.begin()
    }
}

/// Decode one little-endian integer attachment pixel.
#[must_use = "Use the decoded category, draw, instance and primitive indices"]
pub fn decode(bytes: &[u8; 16]) -> [u32; 4] {
    std::array::from_fn(|i| {
        u32::from_le_bytes([
            bytes[4 * i],
            bytes[4 * i + 1],
            bytes[4 * i + 2],
            bytes[4 * i + 3],
        ])
    })
}
