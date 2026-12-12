// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Retained, selectable triangle geometry for engineering inspection viewports.

mod comparison;
pub use comparison::{
    ComparisonLayout, ComparisonScene, ComparisonStyle, InspectionHit, PanelSelection,
    PendingComparisonPick, PickOutcome, RecordedComparison,
};

use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use std::future::Future;
use yarugc_upload::{DeviceUploadExt, QueueUploadExt};

use crate::{
    readback::PendingMap,
    scene::{SceneAttachments, SceneConfig, Viewport},
};

type Vec3 = [f32; 3];

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0].mul_add(b[0], a[1].mul_add(b[1], a[2] * b[2]))
}
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1].mul_add(b[2], -a[2] * b[1]),
        a[2].mul_add(b[0], -a[0] * b[2]),
        a[0].mul_add(b[1], -a[1] * b[0]),
    ]
}

/// Right-handed model orientation relative to the inspection axes.
///
/// A rotation is incorporated into the view basis, so both rasterization
/// and GPU picking operate on the same retained vertices.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Orientation {
    rows: [Vec3; 3],
}

impl Orientation {
    /// Definition-space axes.
    pub const IDENTITY: Self = Self {
        rows: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
    };

    /// Validate a row-major rotation matrix.
    ///
    /// # Errors
    /// Rejects nonfinite, nonorthonormal and left-handed matrices.
    pub fn from_rows(rows: [[f32; 3]; 3]) -> Result<Self> {
        ensure!(
            rows.iter().flatten().all(|v| v.is_finite()),
            "nonfinite orientation"
        );
        // Rounding a physical f64 rotation to GPU f32 may perturb its
        // unit lengths and orthogonality by a few representable values.
        let tolerance = 16. * f32::EPSILON;
        let [x, y, z] = rows;
        let error = (dot(x, x) - 1.)
            .abs()
            .max((dot(y, y) - 1.).abs())
            .max((dot(z, z) - 1.).abs())
            .max(dot(x, y).abs())
            .max(dot(x, z).abs())
            .max(dot(y, z).abs())
            .max((dot(cross(x, y), z) - 1.).abs());
        ensure!(error <= tolerance, "orientation is not a proper rotation");
        Ok(Self { rows })
    }

    fn inverse_vector(self, vector: Vec3) -> Vec3 {
        std::array::from_fn(|i| dot([self.rows[0][i], self.rows[1][i], self.rows[2][i]], vector))
    }
}

impl Default for Orientation {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Orthographic orbit camera, in a shared normalized geometry frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Azimuth in radians.
    pub yaw: f32,
    /// Elevation in radians.
    pub pitch: f32,
    /// Magnification relative to the normalized geometry frame.
    pub zoom: f32,
    /// Horizontal and vertical translation in normalized device coordinates.
    pub pan: [f32; 2],
    /// Orientation of the model around its normalized physical center.
    pub orientation: Orientation,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.65,
            pitch: 0.5,
            zoom: 1.35,
            pan: [0.; 2],
            orientation: Orientation::IDENTITY,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct ViewUniform {
    x: [f32; 4],
    y: [f32; 4],
    z: [f32; 4],
    color: [f32; 4],
    pick_window: [f32; 4],
    previous_x: [f32; 4],
    previous_y: [f32; 4],
    previous_z: [f32; 4],
    jitter: [f32; 4],
}

impl Camera {
    /// Whether this camera defines a finite, positive-scale view.
    #[must_use = "Reject invalid camera state before recording."]
    pub fn is_valid(self) -> bool {
        self.basis(1.).is_some()
    }

    /// Maximum framebuffer pixels per normalized model unit for this viewport.
    /// Both axes use the very same f32 projection scale as the shader.
    #[must_use = "Use this projection bound for screen-space error budgets."]
    pub fn projected_extent(self, viewport: Viewport) -> Option<f64> {
        let (_, _, _, [sx, sy]) = self.basis(viewport.aspect())?;
        let [_, _, width, height] = viewport.rect();
        Some((f64::from(sx) * f64::from(width)).max(f64::from(sy) * f64::from(height)) * 0.5)
    }

    fn basis(self, aspect: f32) -> Option<(Vec3, Vec3, Vec3, [f32; 2])> {
        if !(aspect.is_finite()
            && aspect > 0.
            && self.zoom.is_finite()
            && self.zoom > 0.
            && self.yaw.is_finite()
            && self.pitch.is_finite()
            && self.pan.iter().all(|n| n.is_finite()))
        {
            return None;
        }
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let right = [cy, sy, 0.];
        let forward = [sy * cp, -cy * cp, -sp];
        let up = cross(forward, right);
        let fit = self.zoom * aspect.min(1.);
        let scale = [fit / aspect, fit];
        if !scale
            .into_iter()
            .all(|value| value.is_finite() && value > 0.)
        {
            return None;
        }
        let [right, up, forward] = [right, up, forward].map(|v| self.orientation.inverse_vector(v));
        Some((right, up, forward, scale))
    }

    fn uniform(self, aspect: f32, color: [f32; 3], wireframe: bool) -> Option<ViewUniform> {
        let (r, u, f, [sx, sy]) = self.basis(aspect)?;
        Some(ViewUniform {
            x: [r[0] * sx, r[1] * sx, r[2] * sx, self.pan[0]],
            y: [u[0] * sy, u[1] * sy, u[2] * sy, self.pan[1]],
            z: [f[0] * 0.25, f[1] * 0.25, f[2] * 0.25, 0.5],
            color: [color[0], color[1], color[2], f32::from(u8::from(wireframe))],
            pick_window: [0., 0., 1., 1.],
            previous_x: [0.; 4],
            previous_y: [0.; 4],
            previous_z: [0.; 4],
            jitter: [0.; 4],
        })
    }

    fn pick_uniform(self, query: PickQuery) -> Result<ViewUniform> {
        ensure!(
            query.extent.iter().all(|v| v.is_finite() && *v > 0.)
                && query.ndc.iter().all(|v| (-1. ..=1.).contains(v)),
            "invalid inspection pick window"
        );
        let mut uniform = self
            .uniform(query.extent[0] / query.extent[1], [0.; 3], false)
            .ok_or_else(|| anyhow::anyhow!("invalid inspection camera"))?;
        uniform.pick_window = [query.ndc[0], query.ndc[1], query.extent[0], query.extent[1]];
        Ok(uniform)
    }
}

// A triangle stream is already in the shader's six-float vertex layout.
const FLOATS_PER_VERTEX: usize = 6;
const FLOATS_PER_TRIANGLE: usize = 3 * FLOATS_PER_VERTEX;

/// A query at the center of one pixel-sized region of the inspection viewport.
#[derive(Clone, Copy, Debug)]
pub struct PickQuery {
    extent: [f32; 2],
    ndc: [f32; 2],
}

impl PickQuery {
    /// Locate the framebuffer pixel containing a physical pointer position.
    ///
    /// The pick uses the actual pixel center, not the fractional pointer
    /// location, and rejects points or sample centers outside this viewport.
    #[must_use = "Use the validated pixel query when requesting a pick"]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "The final pixel-center NDC coordinates use the shader's f32 ABI."
    )]
    pub fn at_pixel(viewport: Viewport, point: [f64; 2]) -> Option<Self> {
        let [x, y, width, height] = viewport.rect().map(f64::from);
        let contains =
            |[px, py]: [f64; 2]| (x..x + width).contains(&px) && (y..y + height).contains(&py);
        if !contains(point) {
            return None;
        }
        let [px, py] = point.map(|v| v.floor() + 0.5);
        if !contains([px, py]) {
            return None;
        }
        let [_, _, w, h] = viewport.rect();
        Some(Self {
            extent: [w, h],
            ndc: [
                (2.0 * (px - x) / width - 1.0) as f32,
                (1.0 - 2.0 * (py - y) / height) as f32,
            ],
        })
    }
}

/// A submitted one-pixel integer ID pass. No CPU triangle data is retained.
#[derive(Debug)]
pub struct PendingPick(PendingMap);

fn decode_group(bytes: &[u8]) -> std::io::Result<u32> {
    Ok(u32::from_le_bytes(
        bytes.try_into().map_err(std::io::Error::other)?,
    ))
}

impl PendingPick {
    /// Probe the submitted GPU query; zero means no visible triangle.
    ///
    /// # Errors
    /// Mapping or decoding failure, including repeated consumption.
    pub fn try_take(&mut self) -> std::io::Result<Option<u32>> {
        self.0.try_read(decode_group)?.transpose()
    }

    /// Await the query result without blocking the browser.
    ///
    /// # Errors
    /// Reports failed or disconnected mappings.
    #[cfg_attr(
        target_arch = "wasm32",
        expect(
            clippy::future_not_send,
            reason = "WebGPU buffer mappings are confined to the JavaScript thread"
        )
    )]
    pub fn read(self) -> impl Future<Output = std::io::Result<u32>> {
        self.0.read(decode_group)
    }
}

/// Retained CPU mirror of the GPU selection buffer. Track membership changes
/// rather than clearing and retransmitting every group on each cut update.
#[derive(Debug)]
struct SelectionFlags {
    flags: Vec<u32>,
    max_group: u32,
    selected: Vec<u32>,
    scratch: Vec<u32>,
}

impl SelectionFlags {
    fn new(max_group: u32) -> Self {
        Self {
            flags: vec![0; max_group as usize / 32 + 1],
            max_group,
            selected: Vec::new(),
            scratch: Vec::new(),
        }
    }

    fn update(&mut self, groups: &[u32]) -> Option<std::ops::RangeInclusive<usize>> {
        self.scratch.clear();
        self.scratch.extend(
            groups
                .iter()
                .copied()
                .filter(|&id| id != 0 && id <= self.max_group),
        );
        self.scratch.sort_unstable();
        self.scratch.dedup();
        let mut old = self.selected.iter().copied().peekable();
        let mut new = self.scratch.iter().copied().peekable();
        let mut first = usize::MAX;
        let mut last = 0;
        loop {
            let change = match (old.peek(), new.peek()) {
                (Some(a), Some(b)) if a == b => {
                    old.next();
                    new.next();
                    continue;
                }
                (Some(a), Some(b)) if a < b => old.next().map(|id| (id, 0)),
                (Some(_), Some(_)) => new.next().map(|id| (id, 1)),
                (Some(_), None) => old.next().map(|id| (id, 0)),
                (None, Some(_)) => new.next().map(|id| (id, 1)),
                (None, None) => break,
            };
            if let Some((id, flag)) = change {
                let index = id as usize / 32;
                let bit = 1_u32 << (id % 32);
                if flag == 0 {
                    self.flags[index] &= !bit;
                } else {
                    self.flags[index] |= bit;
                }
                first = first.min(index);
                last = last.max(index);
            }
        }
        std::mem::swap(&mut self.selected, &mut self.scratch);
        (first <= last).then_some(first..=last)
    }
}

/// GPU-resident geometry. Group identities remain independent of the camera.
#[derive(Debug)]
pub struct InspectionMesh {
    buffer: wgpu::Buffer,
    uniform: wgpu::Buffer,
    pick_uniform: wgpu::Buffer,
    selection: wgpu::Buffer,
    groups: SelectionFlags,
    bind: wgpu::BindGroup,
    pick_bind: wgpu::BindGroup,
    vertex_count: u32,
}

impl InspectionMesh {
    /// Update selection flags without touching the geometry buffer.
    pub fn select(&mut self, queue: &wgpu::Queue, groups: &[u32]) {
        if let Some(changed) = self.groups.update(groups) {
            let offset = (*changed.start() as u64) * size_of::<u32>() as u64;
            queue.upload_buffer(
                &self.selection,
                offset,
                bytemuck::cast_slice(&self.groups.flags[changed]),
            );
        }
    }
}

#[derive(Clone, Copy)]
enum InspectionPass {
    Color,
    Temporal,
    Pick,
}

fn create_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    config: SceneConfig,
    pass: InspectionPass,
) -> wgpu::RenderPipeline {
    let (vertex_entry, fragment_entry) = match pass {
        InspectionPass::Color => ("vs", "fs"),
        InspectionPass::Temporal => ("vs", "fs_temporal"),
        InspectionPass::Pick => ("vs_pick", "fs_pick"),
    };
    let target = |format| {
        Some(wgpu::ColorTargetState {
            format,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        })
    };
    let targets = [
        target(config.color),
        target(wgpu::TextureFormat::Rgba32Float),
    ];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("inspection geometry"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vertex_entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: (FLOATS_PER_VERTEX * size_of::<f32>()) as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment_entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &targets[..if matches!(pass, InspectionPass::Temporal) {
                2
            } else {
                1
            }],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: config.depth,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: config.samples,
            ..Default::default()
        },
        multiview_mask: None,
        cache: None,
    })
}

/// Per-panel current/previous orthographic cameras and scene jitter.
#[derive(Clone, Copy, Debug)]
pub struct InspectionFrame {
    /// Current unjittered camera.
    pub camera: Camera,
    /// Last submitted unjittered camera, or none for invalid history.
    pub previous: Option<Camera>,
    /// Current panel aspect ratio, before rounding internal resolution.
    pub aspect: f32,
    /// Camera projection jitter in NDC.
    pub jitter_ndc: [f32; 2],
    /// Panel palette.
    pub color: [f32; 3],
    /// Show triangle edges.
    pub wireframe: bool,
}

/// Shared solid/wireframe inspection pipeline for native or browser surfaces.
#[derive(Debug)]
pub struct InspectionRenderer {
    pipeline: wgpu::RenderPipeline,
    config: SceneConfig,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    layout: wgpu::BindGroupLayout,
    pick_pipeline: wgpu::RenderPipeline,
    pick_texture: wgpu::Texture,
    pick_view: wgpu::TextureView,
    pick_attachments: SceneAttachments,
}

impl InspectionRenderer {
    /// Create a renderer matching the supplied scene attachments.
    ///
    /// # Errors
    /// Invalid pick attachment configuration.
    pub fn new(device: &wgpu::Device, config: SceneConfig, temporal: bool) -> Result<Self> {
        ensure!(
            !temporal || config.samples == 1,
            "temporal reconstruction requires single sampling"
        );
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("inspection mesh bindings"),
            entries: &[
                entry(
                    0,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    wgpu::BufferBindingType::Uniform,
                ),
                entry(
                    1,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
                entry(
                    2,
                    wgpu::ShaderStages::VERTEX,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("inspection pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("inspection shading"),
            source: wgpu::ShaderSource::Wgsl(include_str!("inspection.wgsl").into()),
        });
        let pipeline = create_pipeline(
            device,
            &pipeline_layout,
            &shader,
            config,
            if temporal {
                InspectionPass::Temporal
            } else {
                InspectionPass::Color
            },
        );
        let pick_config = SceneConfig {
            color: wgpu::TextureFormat::R32Uint,
            samples: 1,
            clear_color: wgpu::Color::TRANSPARENT,
            retain_depth: false,
            postprocess_color: false,
            ..config
        };
        let pick_pipeline = create_pipeline(
            device,
            &pipeline_layout,
            &shader,
            pick_config,
            InspectionPass::Pick,
        );
        let extent = wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        let pick_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("inspection pick ID"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: pick_config.color,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let pick_view = pick_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let pick_attachments = SceneAttachments::new(device, [1, 1], pick_config)?;
        Ok(Self {
            pipeline,
            config,
            pipeline_layout,
            shader,
            layout,
            pick_pipeline,
            pick_texture,
            pick_view,
            pick_attachments,
        })
    }

    /// Reconfigure color sampling and temporal output without recreating mesh bindings.
    ///
    /// # Errors
    /// Rejects multisampling when temporal metadata is requested.
    pub fn configure(&mut self, device: &wgpu::Device, samples: u32, temporal: bool) -> Result<()> {
        ensure!(
            matches!(samples, 1 | 2 | 4 | 8 | 16) && (!temporal || samples == 1),
            "invalid inspection sampling"
        );
        self.config.samples = samples;
        self.pipeline = create_pipeline(
            device,
            &self.pipeline_layout,
            &self.shader,
            self.config,
            if temporal {
                InspectionPass::Temporal
            } else {
                InspectionPass::Color
            },
        );
        Ok(())
    }

    /// Upload positions/normals (six floats per vertex) with one nonzero group per triangle.
    ///
    /// # Errors
    /// Invalid stream lengths, nonfinite geometry, out-of-range groups or device limits.
    pub fn upload(
        &self,
        device: &wgpu::Device,
        stream: &[f32],
        ids: &[u32],
        group_count: u32,
    ) -> Result<InspectionMesh> {
        ensure!(
            stream.len().is_multiple_of(FLOATS_PER_TRIANGLE)
                && stream.len() / FLOATS_PER_TRIANGLE == ids.len(),
            "invalid triangle stream"
        );
        ensure!(!ids.is_empty(), "empty geometry");
        ensure!(
            ids.iter().all(|&id| id > 0 && id <= group_count),
            "invalid selection group"
        );
        ensure!(stream.iter().all(|x| x.is_finite()), "nonfinite vertex");
        let count = u32::try_from(stream.len() / FLOATS_PER_VERTEX)?;
        let bytes = u64::from(count) * (FLOATS_PER_VERTEX * size_of::<f32>()) as u64;
        let group_bytes = u64::try_from(ids.len())? * size_of::<u32>() as u64;
        let flags = (u64::from(group_count) / 32 + 1) * 4;
        let limits = device.limits();
        ensure!(
            bytes <= limits.max_buffer_size
                && flags <= limits.max_buffer_size
                && flags <= limits.max_storage_buffer_binding_size
                && group_bytes <= limits.max_buffer_size
                && group_bytes <= limits.max_storage_buffer_binding_size,
            "geometry exceeds device limits"
        );
        let buffer = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("inspection vertices"),
            contents: bytemuck::cast_slice(stream),
            usage: wgpu::BufferUsages::VERTEX,
        })?;
        let triangle_groups = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("inspection triangle groups"),
            contents: bytemuck::cast_slice(ids),
            usage: wgpu::BufferUsages::STORAGE,
        })?;
        let uniform_buffer = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size_of::<ViewUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let uniform = uniform_buffer("inspection camera");
        let pick_uniform = uniform_buffer("inspection pick camera");
        let groups = SelectionFlags::new(group_count);
        let selection = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: Some("inspection group selection"),
            contents: bytemuck::cast_slice(&groups.flags),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        })?;
        let make_bind = |uniform: &wgpu::Buffer| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("inspection draw bind"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: selection.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: triangle_groups.as_entire_binding(),
                    },
                ],
            })
        };
        let bind = make_bind(&uniform);
        let pick_bind = make_bind(&pick_uniform);
        Ok(InspectionMesh {
            buffer,
            uniform,
            pick_uniform,
            selection,
            groups,
            bind,
            pick_bind,
            vertex_count: count,
        })
    }

    /// Submit a single-sample, one-pixel ID pass against the resident mesh.
    /// The normal render projection and depth comparison are preserved. No
    /// extra CPU geometry or full-frame ID attachment is needed.
    ///
    /// # Errors
    /// Invalid camera or pick window, rejected submission, or failed staging map setup.
    pub fn request_pick(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mesh: &InspectionMesh,
        camera: Camera,
        query: PickQuery,
    ) -> Result<PendingPick> {
        let uniform = camera.pick_uniform(query)?;
        queue.upload_buffer(&mesh.pick_uniform, 0, bytemuck::bytes_of(&uniform));
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("inspection ID readback"),
            size: 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("inspection pick pass"),
        });
        {
            let mut pass = self
                .pick_attachments
                .begin(&mut encoder, &self.pick_view, None);
            pass.set_pipeline(&self.pick_pipeline);
            pass.set_bind_group(0, &mesh.pick_bind, &[]);
            pass.set_vertex_buffer(0, mesh.buffer.slice(..));
            pass.draw(0..mesh.vertex_count, 0..1);
        }
        encoder.copy_texture_to_buffer(
            self.pick_texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: None,
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let _ = yarugc_upload::submit_commands(queue, [encoder.finish()])?;
        Ok(PendingPick(PendingMap::begin(&staging, 0..4)?))
    }

    /// Write current and previous camera state before recording the draw.
    ///
    /// # Errors
    /// Rejects invalid camera state or aspect ratio.
    pub fn prepare(
        queue: &wgpu::Queue,
        mesh: &InspectionMesh,
        frame: InspectionFrame,
    ) -> Result<()> {
        let mut uniform = frame
            .camera
            .uniform(frame.aspect, frame.color, frame.wireframe)
            .ok_or_else(|| anyhow::anyhow!("invalid inspection camera"))?;
        if let Some(previous) = frame.previous {
            let previous = previous
                .uniform(frame.aspect, frame.color, frame.wireframe)
                .ok_or_else(|| anyhow::anyhow!("invalid previous inspection camera"))?;
            uniform.previous_x = previous.x;
            uniform.previous_y = previous.y;
            uniform.previous_z = previous.z;
            uniform.jitter[2] = 1.;
        }
        ensure!(
            frame.jitter_ndc.iter().all(|v| v.is_finite()),
            "nonfinite inspection jitter"
        );
        uniform.jitter[..2].copy_from_slice(&frame.jitter_ndc);
        queue.upload_buffer(&mesh.uniform, 0, bytemuck::bytes_of(&uniform));
        Ok(())
    }

    /// Draw resident geometry into a viewport of an existing render pass.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, mesh: &InspectionMesh, viewport: Viewport) {
        viewport.apply(pass);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &mesh.bind, &[]);
        pass.set_vertex_buffer(0, mesh.buffer.slice(..));
        pass.draw(0..mesh.vertex_count, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    #[test]
    fn selection_flags_only_report_changed_word_ranges() {
        let mut flags = SelectionFlags::new(100_000);
        assert_eq!(flags.flags.len(), 3126);
        for groups in [
            vec![99_000, 99_000, 0, u32::MAX],
            vec![99_000],
            vec![99_001, 99_000],
            vec![99_000, 99_001, 0],
            vec![99_001, 3],
            vec![1, 31, 32, 63, 64, 100_000],
            vec![],
            vec![],
        ] {
            let before = flags.flags.clone();
            let changed = flags.update(&groups);
            // Independent dense bitset oracle, including duplicate and invalid IDs.
            let expected: Vec<_> = (0..flags.flags.len())
                .map(|word| {
                    (0..32_u32)
                        .filter(|&bit| {
                            let id = u32::try_from(word).unwrap_or_default() * 32 + bit;
                            id != 0 && id <= 100_000 && groups.contains(&id)
                        })
                        .fold(0_u32, |mask, bit| mask | (1 << bit))
                })
                .collect();
            assert_eq!(flags.flags, expected);
            let mut dirty = before
                .iter()
                .zip(&expected)
                .enumerate()
                .filter_map(|(i, (a, b))| (a != b).then_some(i));
            let exact = dirty
                .next()
                .map(|first| first..=dirty.next_back().unwrap_or(first));
            assert_eq!(changed, exact);
        }
    }

    #[test]
    fn shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("inspection.wgsl")).unwrap();
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap();
    }
    #[test]
    fn pixel_pick_uses_actual_panel_and_sample_center() -> Result<()> {
        let viewport = Viewport::horizontal_panel([11, 5], 3, 1)?;
        assert_eq!(viewport.rect(), [3.0, 0.0, 4.0, 5.0]);
        for point in [[3.01, 0.01], [3.99, 0.99]] {
            let query = PickQuery::at_pixel(viewport, point).context("valid pixel")?;
            assert_eq!(query.extent, [4.0, 5.0]);
            assert_eq!(query.ndc, [-0.75, 0.8]);
        }
        for point in [[2.99, 0.0], [7.0, 0.0], [3.0, 5.0], [f64::NAN, 1.0]] {
            assert!(PickQuery::at_pixel(viewport, point).is_none());
        }
        Ok(())
    }

    #[test]
    fn pick_window_preserves_camera_projection() -> Result<()> {
        let camera = Camera {
            pan: [0.2, -0.1],
            ..Camera::default()
        };
        for extent in [[320., 640.], [640., 640.], [1280., 640.]] {
            let original = camera
                .uniform(extent[0] / extent[1], [0.; 3], false)
                .context("valid camera")?;
            let query = PickQuery {
                extent,
                ndc: [0.15, -0.3],
            };
            let picked = camera.pick_uniform(query)?;
            assert_eq!(picked.x, original.x);
            assert_eq!(picked.y, original.y);
            assert_eq!(picked.z, original.z);
            assert_eq!(picked.pick_window, [0.15, -0.3, extent[0], extent[1]]);
        }
        for query in [
            PickQuery {
                extent: [0., 10.],
                ndc: [0.; 2],
            },
            PickQuery {
                extent: [10., 10.],
                ndc: [2., 0.],
            },
            PickQuery {
                extent: [10., 10.],
                ndc: [f32::NAN, 0.],
            },
        ] {
            assert!(camera.pick_uniform(query).is_err());
        }
        Ok(())
    }

    #[test]
    fn oriented_model_projection_shares_the_same_inverse() -> Result<()> {
        let orientation = Orientation::from_rows([[0., -1., 0.], [1., 0., 0.], [0., 0., 1.]])?;
        let reference = Camera::default();
        let oriented = Camera {
            orientation,
            ..reference
        };
        let local = [0.2, -0.3, 0.1];
        let world = [0.3, 0.2, 0.1];
        let uniform = reference.uniform(1., [1.; 3], false).unwrap();
        let transformed = oriented.uniform(1., [1.; 3], false).unwrap();
        for (a, b) in [
            (uniform.x, transformed.x),
            (uniform.y, transformed.y),
            (uniform.z, transformed.z),
        ] {
            let expected = dot(world, a[..3].try_into()?) + a[3];
            let actual = dot(local, b[..3].try_into()?) + b[3];
            assert!((actual - expected).abs() <= 2. * f32::EPSILON);
        }
        assert!(Orientation::from_rows([[2., 0., 0.], [0., 1., 0.], [0., 0., 1.]]).is_err());
        assert!(Orientation::from_rows([[-1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]).is_err());
        assert!(Orientation::from_rows([[f32::NAN, 0., 0.], [0., 1., 0.], [0., 0., 1.]]).is_err());
        Ok(())
    }

    #[test]
    fn group_readback_decodes_exact_u32() -> Result<()> {
        for group in [0, 31, 32, u32::MAX] {
            assert_eq!(decode_group(&group.to_le_bytes())?, group);
        }
        assert!(decode_group(&[0; 3]).is_err());
        Ok(())
    }
}
