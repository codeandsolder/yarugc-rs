// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Retained, selectable triangle geometry for engineering inspection viewports.

use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::scene::{SceneConfig, Viewport};

type Vec3 = [f32; 3];

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0].mul_add(b[0], a[1].mul_add(b[1], a[2] * b[2]))
}
fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1].mul_add(b[2], -a[2] * b[1]),
        a[2].mul_add(b[0], -a[0] * b[2]),
        a[0].mul_add(b[1], -a[1] * b[0]),
    ]
}

/// Orthographic orbit camera, in a shared normalized geometry frame.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// Azimuth in radians.
    pub yaw: f32,
    /// Elevation in radians.
    pub pitch: f32,
    /// Magnification relative to the normalized geometry frame.
    pub zoom: f32,
    /// Horizontal and vertical translation in normalized device coordinates.
    pub pan: [f32; 2],
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.65,
            pitch: 0.5,
            zoom: 1.35,
            pan: [0.; 2],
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
}

impl Camera {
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
        Some((right, up, forward, [fit / aspect, fit]))
    }

    fn uniform(self, aspect: f32, color: [f32; 3], wireframe: bool) -> Option<ViewUniform> {
        let (r, u, f, [sx, sy]) = self.basis(aspect)?;
        Some(ViewUniform {
            x: [r[0] * sx, r[1] * sx, r[2] * sx, self.pan[0]],
            y: [u[0] * sy, u[1] * sy, u[2] * sy, self.pan[1]],
            z: [f[0] * 0.25, f[1] * 0.25, f[2] * 0.25, 0.5],
            color: [color[0], color[1], color[2], f32::from(u8::from(wireframe))],
        })
    }

    fn ray(self, aspect: f32, point: [f32; 2]) -> Option<(Vec3, Vec3)> {
        let (right, up, forward, [sx, sy]) = self.basis(aspect)?;
        let horizontal = (point[0] - self.pan[0]) / sx;
        let vertical = (point[1] - self.pan[1]) / sy;
        Some((
            std::array::from_fn(|i| {
                right[i].mul_add(horizontal, up[i].mul_add(vertical, -2. * forward[i]))
            }),
            forward,
        ))
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Vertex {
    position: Vec3,
    normal: Vec3,
    group: u32,
}

fn intersection(
    origin: Vec3,
    direction: Vec3,
    first: Vec3,
    second: Vec3,
    third: Vec3,
) -> Option<f32> {
    let edge1 = sub(second, first);
    let edge2 = sub(third, first);
    let perpendicular = cross(direction, edge2);
    let det = dot(edge1, perpendicular);
    if det.abs() <= f32::EPSILON * dot(edge1, edge1).sqrt() * dot(edge2, edge2).sqrt() {
        return None;
    }
    let offset = sub(origin, first);
    let bary_u = dot(offset, perpendicular) / det;
    let transverse = cross(offset, edge1);
    let bary_v = dot(direction, transverse) / det;
    let distance = dot(edge2, transverse) / det;
    (bary_u >= 0. && bary_v >= 0. && bary_u + bary_v <= 1. && (0. ..=4.).contains(&distance))
        .then_some(distance)
}

/// GPU-resident geometry. Group identities remain independent of the camera.
#[derive(Debug)]
pub struct InspectionMesh {
    vertices: Vec<Vertex>,
    buffer: wgpu::Buffer,
    uniform: wgpu::Buffer,
    selection: wgpu::Buffer,
    groups: Vec<u32>,
    bind: wgpu::BindGroup,
    vertex_count: u32,
}

impl InspectionMesh {
    /// Update selection flags without touching the geometry buffer.
    pub fn select(&mut self, queue: &wgpu::Queue, groups: &[u32]) {
        self.groups.fill(0);
        for &group in groups {
            if let Some(flag) = self.groups.get_mut(group as usize).filter(|_| group != 0) {
                *flag = 1;
            }
        }
        queue.write_buffer(&self.selection, 0, bytemuck::cast_slice(&self.groups));
    }

    /// Pick the frontmost group in normalized viewport coordinates (x right, y up).
    /// Returns zero when the ray misses. Uses the same projection as the shader.
    #[must_use = "The picked group is the result of the ray query."]
    pub fn pick(&self, camera: Camera, aspect: f32, point: [f32; 2]) -> u32 {
        let Some((origin, direction)) = camera.ray(aspect, point) else {
            return 0;
        };
        self.vertices
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|t| {
                intersection(
                    origin,
                    direction,
                    t[0].position,
                    t[1].position,
                    t[2].position,
                )
                .map(|distance| (distance, t[0].group))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(0, |(_, group)| group)
    }
}

/// Shared solid/wireframe inspection pipeline for native or browser surfaces.
#[derive(Debug)]
pub struct InspectionRenderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

impl InspectionRenderer {
    /// Create a renderer matching the supplied scene attachments.
    #[must_use = "The renderer owns the shared GPU pipeline."]
    pub fn new(device: &wgpu::Device, config: SceneConfig) -> Self {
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
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("inspection geometry"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Uint32],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.color, blend: None, write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: config.depth, depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(), bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState { count: config.samples, ..Default::default() },
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, layout }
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
            stream.len().is_multiple_of(18) && stream.len() / 18 == ids.len(),
            "invalid triangle stream"
        );
        ensure!(!ids.is_empty(), "empty geometry");
        ensure!(
            ids.iter().all(|&id| id > 0 && id <= group_count),
            "invalid selection group"
        );
        ensure!(stream.iter().all(|x| x.is_finite()), "nonfinite vertex");
        let count = u32::try_from(stream.len() / 6)?;
        let bytes = u64::from(count) * size_of::<Vertex>() as u64;
        let flags = (u64::from(group_count) + 1) * 4;
        let limits = device.limits();
        ensure!(
            bytes <= limits.max_buffer_size
                && flags <= limits.max_buffer_size
                && flags <= limits.max_storage_buffer_binding_size,
            "geometry exceeds device limits"
        );
        let vertices: Vec<Vertex> = stream
            .as_chunks::<6>()
            .0
            .iter()
            .zip(ids.iter().flat_map(|&id| [id; 3]))
            .map(|(v, group)| Vertex {
                position: [v[0], v[1], v[2]],
                normal: [v[3], v[4], v[5]],
                group,
            })
            .collect();
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("inspection vertices"),
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("inspection camera"),
            size: size_of::<ViewUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let groups = vec![0_u32; usize::try_from(group_count)? + 1];
        let selection = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("inspection group selection"),
            contents: bytemuck::cast_slice(&groups),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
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
            ],
        });
        Ok(InspectionMesh {
            vertices,
            buffer,
            uniform,
            selection,
            groups,
            bind,
            vertex_count: count,
        })
    }

    /// Write only view state before recording the draw.
    ///
    /// # Errors
    /// Rejects invalid camera state or aspect ratio.
    pub fn prepare(
        queue: &wgpu::Queue,
        mesh: &InspectionMesh,
        camera: Camera,
        aspect: f32,
        color: [f32; 3],
        wireframe: bool,
    ) -> Result<()> {
        let uniform = camera
            .uniform(aspect, color, wireframe)
            .ok_or_else(|| anyhow::anyhow!("invalid inspection camera"))?;
        queue.write_buffer(&mesh.uniform, 0, bytemuck::bytes_of(&uniform));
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
    fn camera_ray_matches_projection() {
        let camera = Camera {
            pan: [0.2, -0.1],
            ..Camera::default()
        };
        for aspect in [0.5, 1., 2.] {
            let uniform = camera.uniform(aspect, [1.; 3], false).unwrap();
            let point = [0.15, -0.3];
            let (origin, dir) = camera.ray(aspect, point).unwrap();
            let p = std::array::from_fn(|i| dir[i].mul_add(2., origin[i]));
            assert!(
                (dot(p, uniform.x[..3].try_into().unwrap()) + uniform.x[3] - point[0]).abs() < 1e-6
            );
            assert!(
                (dot(p, uniform.y[..3].try_into().unwrap()) + uniform.y[3] - point[1]).abs() < 1e-6
            );
        }
    }
    #[test]
    fn ray_hits_only_visible_depth_range() {
        let a = [-1., -1., 0.];
        let b = [1., -1., 0.];
        let c = [0., 1., 0.];
        assert_eq!(intersection([0., 0., -2.], [0., 0., 1.], a, b, c), Some(2.));
        assert_eq!(intersection([3., 0., -2.], [0., 0., 1.], a, b, c), None);
        assert_eq!(intersection([0., 0., 1.], [0., 0., 1.], a, b, c), None);
    }
}
