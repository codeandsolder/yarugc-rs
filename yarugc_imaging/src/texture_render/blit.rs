// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use crate::AlphaMode;
use wgpu::{Device, TextureFormat, TextureView};

/// One-to-one texture presentation with explicit alpha conversion.
///
/// Works on both native WGPU and browser WebGPU. The source binding is
/// retained across frames and replaced only when the source allocation
/// changes. Source and target must be single-sampled 2D views of the same
/// physical extent, on the same device, with the supplied alpha representation.
/// The source must have texture binding usage; the target must support render
/// attachment usage and the selected pipeline format. This pass replaces the
/// destination pixels; it does not blend, resample, or perform color management.
#[derive(Debug)]
pub struct TextureBlitter {
    device: Device,
    layout: wgpu::BindGroupLayout,
    binding: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
}

impl TextureBlitter {
    /// Create a presentation pipeline and bind the initial source texture.
    #[must_use = "Reuse the blitter until its target format or alpha contract changes."]
    pub fn new(
        device: &Device,
        format: TextureFormat,
        source: &TextureView,
        source_alpha: AlphaMode,
        target_alpha: AlphaMode,
    ) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Texture blit source"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let binding = Self::bind_source(device, &layout, source);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Texture blit presentation layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("texture_blit.wgsl"));
        let entry_point = match (source_alpha, target_alpha) {
            (AlphaMode::Straight, AlphaMode::Premultiplied) => "premultiply",
            (AlphaMode::Premultiplied, AlphaMode::Straight) => "unpremultiply",
            _ => "copy",
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Texture blit presentation"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            device: device.clone(),
            layout,
            binding,
            pipeline,
        }
    }

    fn bind_source(
        device: &Device,
        layout: &wgpu::BindGroupLayout,
        source: &TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Texture blit source binding"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(source),
            }],
        })
    }

    /// Rebind a resized or replaced source, retaining the pipeline and layout.
    pub fn set_source(&mut self, source: &TextureView) {
        self.binding = Self::bind_source(&self.device, &self.layout, source);
    }

    /// Encode the conversion into the caller's recording.
    pub fn copy(&self, encoder: &mut wgpu::CommandEncoder, target: &TextureView) {
        super::fullscreen_pass(
            encoder,
            "Texture blit presentation",
            target,
            &self.pipeline,
            &self.binding,
        );
    }
}
