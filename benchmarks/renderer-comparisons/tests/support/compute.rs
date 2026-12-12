// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Fixed-cell direct writes: native-size inverse coverage, no blending.

use super::*;
use yarugc::upload::{DeviceUploadExt, QueueUploadExt};

const AW: u32 = 256;
const AH: u32 = 32;
const TILE_W: u32 = 16;
const TILE_H: u32 = 32;
const CELLS: usize = COUNT * 8;

#[derive(Clone, Copy)]
struct Bounds {
    min: [u32; 2],
    max: [u32; 2],
}

impl Bounds {
    const fn empty() -> Self {
        Self {
            min: [TILE_W, TILE_H],
            max: [0, 0],
        }
    }

    fn include(&mut self, x: u32, y: u32) {
        self.min[0] = self.min[0].min(x);
        self.min[1] = self.min[1].min(y);
        self.max[0] = self.max[0].max(x + 1);
        self.max[1] = self.max[1].max(y + 1);
    }

    fn union(self, other: Self) -> Self {
        Self {
            min: [self.min[0].min(other.min[0]), self.min[1].min(other.min[1])],
            max: [self.max[0].max(other.max[0]), self.max[1].max(other.max[1])],
        }
    }

    const fn extent(self) -> [u32; 2] {
        [
            self.max[0].saturating_sub(self.min[0]),
            self.max[1].saturating_sub(self.min[1]),
        ]
    }
}

const fn pack(a: [u32; 2]) -> u32 {
    a[0] | (a[1] << 16)
}

fn jobs(
    old: &[u32],
    new: &[u32],
    bounds: &[Bounds],
    changed_only: bool,
) -> BenchResult<Vec<[u32; 4]>> {
    assert_eq!(old.len(), new.len(), "glyph states must have the same size");
    let mut result = Vec::new();
    for (i, (&a, &b)) in old.iter().zip(new).enumerate() {
        if changed_only && a == b {
            continue;
        }
        let r = bounds
            .get(a as usize)
            .ok_or("old glyph missing from bounds")?
            .union(
                *bounds
                    .get(b as usize)
                    .ok_or("new glyph missing from bounds")?,
            );
        let size = r.extent();
        if changed_only && size.contains(&0) {
            continue;
        }
        result.push([u32::try_from(i)?, b, pack(r.min), pack(size)]);
    }
    Ok(result)
}

fn atlas_texture(
    device: &Device,
    queue: &Queue,
    format: wgpu::TextureFormat,
    width: u32,
    data: &[u8],
) -> BenchResult<wgpu::TextureView> {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("inverse coverage atlas"),
        size: wgpu::Extent3d {
            width,
            height: AH,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    queue.upload_texture(
        texture.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width),
            rows_per_image: Some(AH),
        },
        texture.size(),
    )?;
    Ok(texture.create_view(&wgpu::TextureViewDescriptor::default()))
}

fn compute_layout(device: &Device) -> wgpu::BindGroupLayout {
    let vis = wgpu::ShaderStages::COMPUTE;
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: vis,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: vis,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: vis,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: vis,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: FORMAT,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
        ],
    })
}

fn graphics_layout(device: &Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("glyph overwrite graphics layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    })
}

struct Fixture {
    mask8: wgpu::TextureView,
    mask4: wgpu::TextureView,
    inverse: Vec<u8>,
    bounds: Vec<Bounds>,
    layout: wgpu::BindGroupLayout,
    graphics_layout: wgpu::BindGroupLayout,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
}
impl Fixture {
    fn new(device: &Device, queue: &Queue, compositor: &Compositor) -> BenchResult<Self> {
        let (alpha, _) = opaque::glyph_atlas(device, queue, compositor)?;
        let coverage = pixels(device, queue, &alpha)?;
        let (rgba, remainder) = coverage.as_chunks::<4>();
        assert!(remainder.is_empty(), "incomplete RGBA pixel");
        let inverse: Vec<u8> = rgba.iter().map(|p| 255 - p[3]).collect();
        let (pairs, remainder) = inverse.as_chunks::<2>();
        assert!(remainder.is_empty(), "incomplete pair of coverage values");
        let packed = pairs
            .iter()
            .map(|p| -> BenchResult<u8> {
                let quantize = |a| u8::try_from((u16::from(a) + 8) / 17);
                Ok(quantize(p[0])? | (quantize(p[1])? << 4))
            })
            .collect::<BenchResult<Vec<_>>>()?;
        let mut bounds = vec![Bounds::empty(); (AW / TILE_W) as usize];
        for y in 0..AH {
            for x in 0..AW {
                if inverse[(y * AW + x) as usize] != 255 {
                    bounds[(x / TILE_W) as usize].include(x % TILE_W, y);
                }
            }
        }
        let mask8 = atlas_texture(device, queue, wgpu::TextureFormat::R8Unorm, AW, &inverse)?;
        let mask4 = atlas_texture(device, queue, wgpu::TextureFormat::R8Uint, AW / 2, &packed)?;
        let layout = compute_layout(device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let graphics_layout = graphics_layout(device);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compute glyph cells"),
            source: wgpu::ShaderSource::Wgsl(include_str!("compute.wgsl").into()),
        });
        Ok(Self {
            mask8,
            mask4,
            inverse,
            bounds,
            layout,
            graphics_layout,
            shader,
            pipeline_layout,
        })
    }

    fn bind(&self, device: &Device, buffer: &wgpu::Buffer, target: &Surface) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&self.mask8),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.mask4),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(target.view()),
                },
            ],
        })
    }

    fn pipeline(&self, device: &Device, variant: Variant) -> wgpu::ComputePipeline {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(variant.name),
            layout: Some(&self.pipeline_layout),
            module: &self.shader,
            entry_point: Some("write_cells"),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &[
                    ("packed", f64::from(u8::from(variant.packed))),
                    ("white", f64::from(u8::from(variant.white))),
                    ("tight", f64::from(u8::from(variant.damage.tight()))),
                    ("lanes", f64::from(variant.lanes)),
                ],
                ..Default::default()
            },
            cache: None,
        })
    }

    fn graphics(
        &self,
        device: &Device,
        buffer: &wgpu::Buffer,
        tight: bool,
    ) -> (wgpu::RenderPipeline, wgpu::BindGroup) {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&self.graphics_layout)],
            immediate_size: 0,
        });
        let constants = [
            ("tight", f64::from(u8::from(tight))),
            ("packed", 0.0),
            ("white", 1.0),
        ];
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.graphics_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&self.mask8),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.mask4),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: buffer.as_entire_binding(),
                },
            ],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("glyph overwrite graphics"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("glyph_vs"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &constants,
                    ..Default::default()
                },
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("glyph_fs"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &constants,
                    ..Default::default()
                },
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        (pipeline, binding)
    }

    fn expected(&self, ids: &[u32], packed: bool, white: bool) -> BenchResult<Vec<u8>> {
        let mut result = vec![0; (WIDTH * HEIGHT * 4) as usize];
        for (i, &glyph) in ids.iter().enumerate() {
            let slot = i / 8;
            let row = slot / 16;
            let col = slot % 16;
            let bg = if (row + col) % 2 == 0 {
                [16_u32, 24, 32]
            } else {
                [24_u32, 32, 40]
            };
            for y in 0..TILE_H {
                for x in 0..TILE_W {
                    let p = self.inverse[(y * AW + glyph * TILE_W + x) as usize];
                    let t = if packed {
                        u32::from((u16::from(p) + 8) / 17) * 17
                    } else {
                        u32::from(p)
                    };
                    let dx = col * 128 + (i % 8) * 16 + x as usize;
                    let dy = row * 32 + y as usize;
                    let offset = (dy * WIDTH as usize + dx) * 4;
                    for c in 0..3 {
                        result[offset + c] = if white {
                            255 - u8::try_from(((255 - bg[c]) * t + 127) / 255)?
                        } else {
                            u8::try_from((bg[c] * t + 127) / 255)?
                        };
                    }
                    result[offset + 3] = 255;
                }
            }
        }
        Ok(result)
    }
}

#[derive(Clone, Copy)]
enum Damage {
    Full,
    Changed,
    Tight,
}
impl Damage {
    const fn tight(self) -> bool {
        matches!(self, Self::Tight)
    }
    const fn changed_only(self) -> bool {
        !matches!(self, Self::Full)
    }
}

#[derive(Clone, Copy)]
struct Variant {
    name: &'static str,
    packed: bool,
    white: bool,
    damage: Damage,
    lanes: u32,
}

fn encode(
    encoder: &mut CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    binding: &wgpu::BindGroup,
    n: usize,
) -> BenchResult<()> {
    if n == 0 {
        return Ok(());
    }
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, binding, &[]);
    pass.dispatch_workgroups(u32::try_from(n)?, 1, 1);
    Ok(())
}

const BASE: Variant = Variant {
    name: "r8_full_cells",
    packed: false,
    white: true,
    damage: Damage::Full,
    lanes: 64,
};
const VARIANTS: [Variant; 7] = [
    BASE,
    Variant {
        name: "r8_changed_glyph",
        damage: Damage::Changed,
        ..BASE
    },
    Variant {
        name: "r8_tight",
        damage: Damage::Tight,
        ..BASE
    },
    Variant {
        name: "r8_tight_32",
        lanes: 32,
        damage: Damage::Tight,
        ..BASE
    },
    Variant {
        name: "r8_tight_128",
        lanes: 128,
        damage: Damage::Tight,
        ..BASE
    },
    Variant {
        name: "r4_tight",
        packed: true,
        damage: Damage::Tight,
        ..BASE
    },
    Variant {
        name: "r8_black_tight",
        white: false,
        damage: Damage::Tight,
        ..BASE
    },
];

struct Experiment {
    fixture: Fixture,
    panel: Surface,
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
    initial: Vec<u32>,
}

impl Experiment {
    fn new(device: &Device, queue: &Queue, compositor: &Compositor) -> BenchResult<Self> {
        let fixture = Fixture::new(device, queue, compositor)?;
        let panel = compositor
            .create_surface([WIDTH, HEIGHT], AlphaMode::Premultiplied)
            .ok_or("unsupported benchmark surface extent")?;
        let buffer = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&vec![[0_u32; 4]; CELLS]),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        })?;
        let binding = fixture.bind(device, &buffer, &panel);
        let initial = opaque::glyph_ids(1, COUNT)?;
        Ok(Self {
            fixture,
            panel,
            buffer,
            binding,
            initial,
        })
    }
    fn bench_compute(&self, device: &Device, queue: &Queue) -> BenchResult<()> {
        let Self {
            fixture,
            panel,
            buffer,
            binding,
            initial,
        } = self;
        eprintln!(
            "COMPUTE,variant,changed_readouts,jobs,pixels_written,cpu_update_med_us,gpu_med_us,gpu_p95_us"
        );
        // Prepare both directions of each transition once, so timing excludes
        // formatting/shaping. Time list construction and upload separately.
        for variant in VARIANTS {
            let pipeline = fixture.pipeline(device, variant);
            let init = fixture.pipeline(
                device,
                Variant {
                    damage: Damage::Full,
                    ..variant
                },
            );
            let all = jobs(initial, initial, &fixture.bounds, false)?;
            for changed in [1, 8, 64, COUNT] {
                let alternate = opaque::glyph_ids(0, changed)?;
                let begin = jobs(
                    initial,
                    &alternate,
                    &fixture.bounds,
                    variant.damage.changed_only(),
                )?;
                let end = jobs(
                    &alternate,
                    initial,
                    &fixture.bounds,
                    variant.damage.changed_only(),
                )?;
                let count = begin.len();
                let work = if variant.damage.tight() {
                    begin
                        .iter()
                        .map(|j| u64::from(j[3] & 65535) * u64::from(j[3] >> 16))
                        .sum::<u64>()
                } else {
                    count as u64 * 512
                };
                queue.upload_buffer(buffer, 0, bytemuck::cast_slice(&all));
                let mut enc =
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                encode(&mut enc, &init, binding, all.len())?;
                let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                opaque::compare(
                    &pixels(device, queue, panel)?,
                    &fixture.expected(initial, variant.packed, variant.white)?,
                )?;
                // Validate BOTH directions including ink erasure, and unchanged cells.
                for (list, expected) in [(&begin, &alternate), (&end, initial)] {
                    queue.upload_buffer(buffer, 0, bytemuck::cast_slice(list));
                    let mut enc =
                        device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                    encode(&mut enc, &pipeline, binding, list.len())?;
                    let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                    opaque::compare(
                        &pixels(device, queue, panel)?,
                        &fixture.expected(expected, variant.packed, variant.white)?,
                    )?;
                }
                let timer = Timings::new(device);
                let mut cpu = Vec::new();
                for sample in 0..SAMPLES {
                    let start = Instant::now();
                    let (old, new) = if sample % 2 == 0 {
                        (initial, &alternate)
                    } else {
                        (&alternate, initial)
                    };
                    let list = jobs(old, new, &fixture.bounds, variant.damage.changed_only())?;
                    queue.upload_buffer(buffer, 0, bytemuck::cast_slice(&list));
                    cpu.push(start.elapsed().as_secs_f64() * 1e6);
                    let mut enc =
                        device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                    enc.write_timestamp(&timer.query, sample * 2);
                    encode(&mut enc, &pipeline, binding, list.len())?;
                    enc.write_timestamp(&timer.query, sample * 2 + 1);
                    let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                }
                let (cpu_med, _) = stats(cpu);
                let (gpu_med, p95) = stats(timer.finish(device, queue)?);
                eprintln!(
                    "COMPUTE,{},{changed},{count},{work},{cpu_med:.2},{gpu_med:.2},{p95:.2}",
                    variant.name
                );
            }
        }
        Ok(())
    }
    fn bench_graphics(&self, device: &Device, queue: &Queue) -> BenchResult<()> {
        let Self {
            fixture,
            panel,
            buffer,
            binding,
            initial,
        } = self;
        // Graphics overwrite with the identical sparse job list, bounds and atlas.
        for tight in [false, true] {
            let (pipeline, bind) = fixture.graphics(device, buffer, tight);
            let init = fixture.pipeline(device, BASE);
            let all = jobs(initial, initial, &fixture.bounds, false)?;
            for changed in [1, 8, 64, COUNT] {
                let alternate = opaque::glyph_ids(0, changed)?;
                let begin = jobs(initial, &alternate, &fixture.bounds, true)?;
                let end = jobs(&alternate, initial, &fixture.bounds, true)?;
                let count = begin.len();
                let work = if tight {
                    begin
                        .iter()
                        .map(|j| u64::from(j[3] & 65535) * u64::from(j[3] >> 16))
                        .sum::<u64>()
                } else {
                    count as u64 * 512
                };
                queue.upload_buffer(buffer, 0, bytemuck::cast_slice(&all));
                let mut enc =
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                encode(&mut enc, &init, binding, all.len())?;
                let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                let draw = |enc: &mut CommandEncoder, n: usize| {
                    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: panel.view(),
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                    pass.set_pipeline(&pipeline);
                    pass.set_bind_group(0, &bind, &[]);
                    pass.draw(0..4, 0..u32::try_from(n)?);
                    Ok::<(), Box<dyn std::error::Error>>(())
                };
                for (list, expected) in [(&begin, &alternate), (&end, initial)] {
                    queue.upload_buffer(buffer, 0, bytemuck::cast_slice(list));
                    let mut enc =
                        device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                    draw(&mut enc, list.len())?;
                    let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                    opaque::compare(
                        &pixels(device, queue, panel)?,
                        &fixture.expected(expected, false, true)?,
                    )?;
                }
                let timer = Timings::new(device);
                let mut cpu = Vec::new();
                for sample in 0..SAMPLES {
                    let start = Instant::now();
                    let (old, new) = if sample % 2 == 0 {
                        (initial, &alternate)
                    } else {
                        (&alternate, initial)
                    };
                    let list = jobs(old, new, &fixture.bounds, true)?;
                    queue.upload_buffer(buffer, 0, bytemuck::cast_slice(&list));
                    cpu.push(start.elapsed().as_secs_f64() * 1e6);
                    let mut enc =
                        device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                    enc.write_timestamp(&timer.query, sample * 2);
                    draw(&mut enc, list.len())?;
                    enc.write_timestamp(&timer.query, sample * 2 + 1);
                    let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                }
                let (cpu_med, _) = stats(cpu);
                let (gpu_med, p95) = stats(timer.finish(device, queue)?);
                let name = if tight {
                    "graphics_r8_tight"
                } else {
                    "graphics_r8_changed_glyph"
                };
                eprintln!(
                    "COMPUTE,{name},{changed},{count},{work},{cpu_med:.2},{gpu_med:.2},{p95:.2}"
                );
            }
        }
        Ok(())
    }
    fn quantization(&self) -> BenchResult<()> {
        let Self {
            fixture, initial, ..
        } = self;
        let expected8 = fixture.expected(initial, false, true)?;
        let expected4 = fixture.expected(initial, true, true)?;
        let errors: Vec<u8> = expected8
            .iter()
            .zip(&expected4)
            .map(|(left, right)| left.abs_diff(*right))
            .collect();
        eprintln!(
            "COMPUTE,quantization,max_error,{},mean_abs_error,{:.4},atlas_r8_bytes,{},atlas_r4_bytes,{}",
            errors.iter().max().ok_or("empty quantization comparison")?,
            errors.iter().map(|&e| f64::from(e)).sum::<f64>()
                / f64::from(u32::try_from(errors.len())?),
            AW * AH,
            AW * AH / 2
        );
        Ok(())
    }
}

pub(super) fn run(device: &Device, queue: &Queue, compositor: &Compositor) -> BenchResult<()> {
    let experiment = Experiment::new(device, queue, compositor)?;
    experiment.bench_compute(device, queue)?;
    experiment.bench_graphics(device, queue)?;
    experiment.quantization()
}

#[test]
fn jobs_cover_old_and_new_glyphs_and_skip_unchanged_cells() -> BenchResult<()> {
    let bounds = [
        Bounds::empty(),
        Bounds {
            min: [2, 4],
            max: [5, 9],
        },
        Bounds {
            min: [4, 3],
            max: [8, 7],
        },
    ];
    let old = [1, 0, 2];
    let new = [2, 1, 2];
    let sparse = jobs(&old, &new, &bounds, true)?;
    assert_eq!(
        sparse,
        vec![
            [0, 2, pack([2, 3]), pack([6, 6])],
            [1, 1, pack([2, 4]), pack([3, 5])],
        ]
    );
    let erase = jobs(&[1], &[0], &bounds, true)?;
    assert_eq!(erase, vec![[0, 0, pack([2, 4]), pack([3, 5])]]);
    let full = jobs(&old, &new, &bounds, false)?;
    assert_eq!(full.len(), old.len());
    assert_eq!(full[2], [2, 2, pack([4, 3]), pack([4, 4])]);
    assert!(jobs(&[3], &[0], &bounds, true).is_err());
    Ok(())
}
