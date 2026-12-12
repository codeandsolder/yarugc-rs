// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Separate experiment: opaque precolored glyph tiles versus transparent coverage.
//! Fixed cell backgrounds are known and opaque; this is not general pixel damage.

use super::*;
use yarugc::upload::{DeviceUploadExt, QueueUploadExt};

const GLYPHS: &str = " 0123456789.km";
const CELLS: u32 = 8;
const TILE_W: u16 = 16;
const TILE_H: u16 = 32;
const ATLAS_W: u16 = 256;
const BG: [[u8; 3]; 2] = [[16, 24, 32], [24, 32, 40]];

pub(super) fn glyph_atlas(
    device: &Device,
    queue: &Queue,
    compositor: &Compositor,
) -> BenchResult<(Surface, Surface)> {
    // Use Glyphon, not a synthetic pattern or a new font rasterizer.
    let mut fs = font_system();
    let buffers: Vec<_> = GLYPHS
        .chars()
        .map(|c| shape(&mut fs, &c.to_string()))
        .collect();
    let cache = glyphon::Cache::new(device);
    let mut atlas = glyphon::TextAtlas::new(device, queue, &cache, FORMAT);
    let renderer =
        glyphon::TextRenderer::new(&mut atlas, device, wgpu::MultisampleState::default(), None);
    let mut viewport = glyphon::Viewport::new(device, &cache);
    viewport.update(
        queue,
        glyphon::Resolution {
            width: u32::from(ATLAS_W),
            height: u32::from(TILE_H),
        },
    );
    let mut renderer = renderer;
    let mut swash = glyphon::SwashCache::new();
    let alpha = compositor
        .create_surface(
            [u32::from(ATLAS_W), u32::from(TILE_H)],
            AlphaMode::Premultiplied,
        )
        .ok_or("unsupported atlas extent")?;
    assert!(
        buffers.len() <= usize::from(ATLAS_W / TILE_W),
        "glyphs exceed atlas width"
    );
    renderer.prepare(
        device,
        queue,
        &mut fs,
        &mut atlas,
        &viewport,
        (0..ATLAS_W / TILE_W).zip(&buffers).map(|(i, b)| {
            let x = i * TILE_W;
            glyphon::TextArea {
                buffer: b,
                left: f32::from(x) + 2.0,
                top: 4.0,
                scale: 1.0,
                bounds: glyphon::TextBounds {
                    left: i32::from(x),
                    top: 0,
                    right: i32::from(x + TILE_W),
                    bottom: i32::from(TILE_H),
                },
                default_color: glyphon::Color::rgb(255, 255, 255),
                custom_glyphs: &[],
            }
        }),
        &mut swash,
    )?;
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    renderer.render(&atlas, &viewport, &mut clear_pass(&mut enc, &alpha))?;
    let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
    let coverage = pixels(device, queue, &alpha)?;
    let (coverage_pixels, remainder) = coverage.as_chunks::<4>();
    assert!(remainder.is_empty(), "incomplete RGBA pixel");
    assert!(
        coverage_pixels.iter().any(|p| p[3] > 128),
        "glyph atlas should contain visible ink"
    );
    assert!(
        coverage_pixels.iter().all(|p| p[0].abs_diff(p[3]) <= 1
            && p[1].abs_diff(p[3]) <= 1
            && p[2].abs_diff(p[3]) <= 1),
        "white glyph coverage must be premultiplied"
    );
    // Bake exactly the same coverage over both known backgrounds. The atlas
    // preparation itself is outside the steady-state timing.
    let opaque = compositor
        .create_surface(
            [u32::from(ATLAS_W), u32::from(TILE_H) * 2],
            AlphaMode::Premultiplied,
        )
        .ok_or("unsupported opaque atlas extent")?;
    let mut data = Vec::with_capacity(coverage.len() * 2);
    for bg in BG {
        for p in coverage_pixels {
            let a = u16::from(p[3]);
            for channel in bg {
                data.push(u8::try_from(
                    (255 * a + u16::from(channel) * (255 - a) + 127) / 255,
                )?);
            }
            data.push(255);
        }
    }
    queue.upload_texture(
        opaque.texture().as_image_copy(),
        &data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(u32::from(ATLAS_W) * 4),
            rows_per_image: Some(u32::from(TILE_H) * 2),
        },
        opaque.texture().size(),
    )?;
    Ok((alpha, opaque))
}

struct Pipelines {
    layout: wgpu::BindGroupLayout,
    alpha: wgpu::RenderPipeline,
    opaque: wgpu::RenderPipeline,
    mixed: wgpu::RenderPipeline,
    background: wgpu::RenderPipeline,
    full_alpha: wgpu::RenderPipeline,
    full_opaque: wgpu::RenderPipeline,
}
impl Pipelines {
    fn new(device: &Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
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
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(include_str!("opaque.wgsl").into()),
        });
        let pipe = |v, f, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(f),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(v),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(f),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: FORMAT,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: if v == "tile_vs" {
                        wgpu::PrimitiveTopology::TriangleStrip
                    } else {
                        wgpu::PrimitiveTopology::TriangleList
                    },
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let alpha = pipe(
            "tile_vs",
            "alpha_fs",
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        let opaque = pipe("tile_vs", "opaque_fs", None);
        let mixed = pipe("tile_vs", "mixed_fs", None);
        let background = pipe("tile_vs", "background_fs", None);
        let full_alpha = pipe(
            "full_vs",
            "full_fs",
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        let full_opaque = pipe("full_vs", "full_fs", None);
        Self {
            layout,
            alpha,
            opaque,
            mixed,
            background,
            full_alpha,
            full_opaque,
        }
    }
    fn bind(&self, device: &Device, surface: &Surface, ids: &wgpu::Buffer) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(surface.view()),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: ids.as_entire_binding(),
                },
            ],
        })
    }
}

pub(super) fn glyph_ids(frame: u32, changed: usize) -> BenchResult<Vec<u32>> {
    let mut ids = Vec::with_capacity(COUNT * CELLS as usize);
    for i in 0..COUNT {
        let text = &strings(i)[selected(frame, changed, i) % 2];
        let mut result = [0; CELLS as usize];
        let len = text.chars().count();
        assert!(
            len <= result.len(),
            "benchmark text exceeds fixed glyph cells"
        );
        for (c, slot) in text.chars().zip(result[CELLS as usize - len..].iter_mut()) {
            *slot = u32::try_from(
                GLYPHS
                    .chars()
                    .position(|g| g == c)
                    .ok_or("glyph missing from fixed atlas")?,
            )?;
        }
        ids.extend(result);
    }
    Ok(ids)
}

fn pass<'a>(
    encoder: &'a mut CommandEncoder,
    target: &Surface,
    load: wgpu::LoadOp<wgpu::Color>,
) -> RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target.view(),
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}

fn tiles(
    pass: &mut RenderPass<'_>,
    pipeline: &wgpu::RenderPipeline,
    binding: &wgpu::BindGroup,
    count: usize,
) -> BenchResult<()> {
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, binding, &[]);
    let instances = u32::try_from(count)?
        .checked_mul(CELLS)
        .ok_or("instance count overflow")?;
    pass.draw(0..4, 0..instances);
    Ok(())
}

fn full(pass: &mut RenderPass<'_>, pipeline: &wgpu::RenderPipeline, binding: &wgpu::BindGroup) {
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, binding, &[]);
    pass.draw(0..3, 0..1);
}

pub(super) fn compare(a: &[u8], b: &[u8]) -> BenchResult<()> {
    assert_eq!(
        a.len(),
        b.len(),
        "readback images must have the same extent"
    );
    let max = a
        .iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .ok_or("empty render readback")?;
    assert!(max <= 2, "opaque and transparent output differ by {max}");
    Ok(())
}

struct Experiment {
    p: Pipelines,
    alpha_panel: Surface,
    opaque_panel: Surface,
    background: Surface,
    transparent_final: Surface,
    opaque_final: Surface,
    ids: wgpu::Buffer,
    ab: wgpu::BindGroup,
    ob: wgpu::BindGroup,
    bgb: wgpu::BindGroup,
    apb: wgpu::BindGroup,
    opb: wgpu::BindGroup,
}

impl Experiment {
    fn new(device: &Device, queue: &Queue, compositor: &Compositor) -> BenchResult<Self> {
        let (alpha, opaque) = glyph_atlas(device, queue, compositor)?;
        let p = Pipelines::new(device);
        let surface = || {
            compositor
                .create_surface([WIDTH, HEIGHT], AlphaMode::Premultiplied)
                .ok_or("unsupported benchmark surface extent")
        };
        let alpha_panel = surface()?;
        let opaque_panel = surface()?;
        let background = surface()?;
        let transparent_final = surface()?;
        let opaque_final = surface()?;
        let ids = device.init_buffer(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&glyph_ids(1, COUNT)?),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        })?;
        let ab = p.bind(device, &alpha, &ids);
        let ob = p.bind(device, &opaque, &ids);
        let bgb = p.bind(device, &background, &ids);
        let apb = p.bind(device, &alpha_panel, &ids);
        let opb = p.bind(device, &opaque_panel, &ids);
        Ok(Self {
            p,
            alpha_panel,
            opaque_panel,
            background,
            transparent_final,
            opaque_final,
            ids,
            ab,
            ob,
            bgb,
            apb,
            opb,
        })
    }
    fn verify(&self, device: &Device, queue: &Queue) -> BenchResult<()> {
        let Self {
            p,
            alpha_panel,
            opaque_panel,
            background,
            transparent_final,
            opaque_final,
            ab,
            ob,
            bgb,
            apb,
            opb,
            ..
        } = self;
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        tiles(
            &mut clear_pass(&mut enc, background),
            &p.background,
            ab,
            COUNT,
        )?;
        tiles(&mut clear_pass(&mut enc, alpha_panel), &p.alpha, ab, COUNT)?;
        tiles(
            &mut clear_pass(&mut enc, opaque_panel),
            &p.opaque,
            ob,
            COUNT,
        )?;
        {
            let mut pass = clear_pass(&mut enc, transparent_final);
            full(&mut pass, &p.full_opaque, bgb);
            full(&mut pass, &p.full_alpha, apb);
        }
        full(&mut clear_pass(&mut enc, opaque_final), &p.full_opaque, opb);
        let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
        compare(
            &pixels(device, queue, transparent_final)?,
            &pixels(device, queue, opaque_final)?,
        )?;
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        tiles(&mut clear_pass(&mut enc, opaque_final), &p.mixed, ab, COUNT)?;
        let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
        compare(
            &pixels(device, queue, transparent_final)?,
            &pixels(device, queue, opaque_final)?,
        )?;
        eprintln!(
            "OPAQUE,verified_equal_pixels,atlas_bytes_alpha,{},atlas_bytes_two_backgrounds,{}",
            u32::from(ATLAS_W) * u32::from(TILE_H) * 4,
            u32::from(ATLAS_W) * u32::from(TILE_H) * 2 * 4
        );

        Ok(())
    }
    fn bench_updates(&self, device: &Device, queue: &Queue) -> BenchResult<()> {
        let Self {
            p,
            alpha_panel,
            opaque_panel,
            transparent_final,
            ids,
            ab,
            ob,
            ..
        } = self;
        // Compare whole-layer redraws and logical cell updates. Alpha path needs
        // to restore the background before drawing coverage into a retained panel.
        for changed in [1, 8, 64, COUNT] {
            for kind in [
                "transparent_full_layer",
                "opaque_full_panel",
                "mixed_full_panel",
                "alpha_restore_changed_cells",
                "opaque_changed_cells",
                "mixed_changed_cells",
            ] {
                let timer = Timings::new(device);
                // Start from identical all-A data and a valid opaque panel.
                queue.upload_buffer(ids, 0, bytemuck::cast_slice(&glyph_ids(1, COUNT)?));
                let mut enc =
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                tiles(
                    &mut clear_pass(&mut enc, opaque_panel),
                    &p.opaque,
                    ob,
                    COUNT,
                )?;
                let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                for f in 0..SAMPLES {
                    let values = glyph_ids(f, changed)?;
                    queue.upload_buffer(
                        ids,
                        0,
                        bytemuck::cast_slice(&values[..changed * CELLS as usize]),
                    );
                    let mut enc =
                        device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                    enc.write_timestamp(&timer.query, f * 2);
                    match kind {
                        "transparent_full_layer" => {
                            tiles(&mut clear_pass(&mut enc, alpha_panel), &p.alpha, ab, COUNT)?;
                        }
                        "opaque_full_panel" => tiles(
                            &mut clear_pass(&mut enc, opaque_panel),
                            &p.opaque,
                            ob,
                            COUNT,
                        )?,
                        "mixed_full_panel" => {
                            tiles(&mut clear_pass(&mut enc, opaque_panel), &p.mixed, ab, COUNT)?;
                        }
                        "mixed_changed_cells" => tiles(
                            &mut pass(&mut enc, opaque_panel, wgpu::LoadOp::Load),
                            &p.mixed,
                            ab,
                            changed,
                        )?,
                        "alpha_restore_changed_cells" => {
                            let mut pass = pass(&mut enc, opaque_panel, wgpu::LoadOp::Load);
                            tiles(&mut pass, &p.background, ab, changed)?;
                            tiles(&mut pass, &p.alpha, ab, changed)?;
                        }
                        "opaque_changed_cells" => tiles(
                            &mut pass(&mut enc, opaque_panel, wgpu::LoadOp::Load),
                            &p.opaque,
                            ob,
                            changed,
                        )?,
                        _ => unreachable!(),
                    }
                    enc.write_timestamp(&timer.query, f * 2 + 1);
                    let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
                }
                let (med, p95) = stats(timer.finish(device, queue)?);
                eprintln!("OPAQUE,{kind},{changed},{med:.2},{p95:.2}");
                if kind != "transparent_full_layer" {
                    compare(
                        &pixels(device, queue, transparent_final)?,
                        &pixels(device, queue, opaque_panel)?,
                    )?;
                }
            }
        }

        Ok(())
    }
    fn bench_composition(&self, device: &Device, queue: &Queue) -> BenchResult<()> {
        let Self {
            p,
            transparent_final,
            bgb,
            apb,
            opb,
            ..
        } = self;
        // Identical native-resolution pixels: two-layer opaque+alpha composition
        // vs one premixed panel. No scaling, filtering or alpha conversion here.
        for kind in ["compose_two_layers", "compose_one_opaque"] {
            let timer = Timings::new(device);
            for f in 0..SAMPLES {
                let mut enc =
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                enc.write_timestamp(&timer.query, f * 2);
                {
                    let mut pass = pass(&mut enc, transparent_final, wgpu::LoadOp::Load);
                    if kind == "compose_two_layers" {
                        full(&mut pass, &p.full_opaque, bgb);
                        full(&mut pass, &p.full_alpha, apb);
                    } else {
                        full(&mut pass, &p.full_opaque, opb);
                    }
                }
                enc.write_timestamp(&timer.query, f * 2 + 1);
                let _ = yarugc::upload::submit_commands(queue, [enc.finish()])?;
            }
            let (med, p95) = stats(timer.finish(device, queue)?);
            eprintln!("OPAQUE,{kind},256,{med:.2},{p95:.2}");
        }
        Ok(())
    }
}

pub(super) fn run(device: &Device, queue: &Queue, compositor: &Compositor) -> BenchResult<()> {
    let experiment = Experiment::new(device, queue, compositor)?;
    experiment.verify(device, queue)?;
    experiment.bench_updates(device, queue)?;
    experiment.bench_composition(device, queue)
}
