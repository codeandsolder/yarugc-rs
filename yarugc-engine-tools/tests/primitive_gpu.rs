// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Verify actual integer raster output across repeated indirect commands.
#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeSet;
use yarugc_engine::{
    device::{AdapterSelection, DeviceRequest, NativeInstance},
    gpu_work::Recording,
    primitive::{self, PrimitiveCapture, PrimitiveSequence},
    raster_statistics::{self, RasterStatistics},
    upload::DeviceUploadExt,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let source = format!(
        "enable primitive_index;\n{}\n{}",
        primitive::WGSL,
        r"
struct Out {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) instance: u32,
};
@vertex fn vs(@builtin(vertex_index) v:u32,@builtin(instance_index) i:u32)->Out {
    let corner=array<vec2<f32>,3>(vec2<f32>(-0.35,-0.35),vec2<f32>(0.35,-0.35),vec2<f32>(0.0,0.35));
    let column=primitive_namespace.draw%2u;
    let row=i;
    let center=vec2<f32>(f32(column)-0.5,f32(row)-0.5);
    let z=select(0.5,0.75,primitive_namespace.category==2u);
    return Out(vec4<f32>(corner[v]+center,z,1.0),i);
}
@fragment fn fs(input:Out,@builtin(primitive_index) p:u32)->@location(0) vec4<u32> {
    return primitive_key(input.instance,p);
}
"
    );
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("exact primitive test shader"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("exact primitive test"),
        bind_group_layouts: &[],
        immediate_size: primitive::IMMEDIATE_SIZE,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("primitive fixture"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: primitive::FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[test]
#[ignore = "requires a Vulkan adapter with primitive indices and immediates"]
fn exact_visible_ids_for_reused_indirect_geometry() -> TestResult {
    let instance = NativeInstance::new(wgpu::Backends::VULKAN);
    let adapter = pollster::block_on(instance.select(
        AdapterSelection::Power(wgpu::PowerPreference::HighPerformance),
        None,
        primitive::FEATURES | raster_statistics::FEATURES,
    ))?;
    let (device, queue) = pollster::block_on(
        DeviceRequest {
            descriptor: wgpu::DeviceDescriptor {
                required_features: primitive::FEATURES | raster_statistics::FEATURES,
                required_limits: wgpu::Limits {
                    max_immediate_size: primitive::IMMEDIATE_SIZE,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        }
        .open(&adapter),
    )?;
    let target = PrimitiveCapture::new(&device, [32, 32], wgpu::TextureFormat::Depth32Float, 0.0)?;
    let pipeline = pipeline(&device);
    let indices = device.init_buffer(&wgpu::util::BufferInitDescriptor {
        label: Some("shared triangle"),
        contents: bytemuck::cast_slice(&[0_u32, 1, 2]),
        usage: wgpu::BufferUsages::INDEX,
    })?;
    let commands = device.init_buffer(&wgpu::util::BufferInitDescriptor {
        label: Some("identical indirect commands"),
        contents: bytemuck::cast_slice(&[3_u32, 2, 0, 0, 0, 3, 2, 0, 0, 0]),
        usage: wgpu::BufferUsages::INDIRECT,
    })?;
    let mut recording =
        Recording::new(device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default()));
    let statistics = RasterStatistics::new(&device, 2)?;
    let mut seq = PrimitiveSequence::default();
    {
        let mut pass = target.begin(recording.encoder());
        pass.set_pipeline(&pipeline);
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
        statistics.measure(&mut pass, 0, |pass| {
            seq.draw_indirect(pass, 1, &commands, 0, 2)
        })??;
        seq.bind(&mut pass, 2)?;
        // A closer triangle exactly occludes the first indirect draw's
        // bottom instance. The other three identities survive unchanged.
        statistics.measure(&mut pass, 1, |pass| pass.draw_indexed(0..3, 0, 0..1))?;
    }
    target.record(recording.encoder());
    let snapshot = statistics.resolve(&device, &mut recording);
    let _ = recording.submit(&queue)?;
    let mut pending = snapshot.begin()?;
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let counters = pending.try_take()?.ok_or("statistics not mapped")?;
    assert_eq!(counters.len(), 2);
    assert_eq!(
        counters[0].clipper_invocations, 4,
        "two draws, two instances each"
    );
    assert_eq!(
        counters[1].clipper_invocations, 1,
        "one foreground triangle"
    );
    assert!(
        counters.iter().all(|scope| scope.fragment_invocations > 0),
        "both scopes execute fragments"
    );
    let keys = target.read()?.wait(&device, |rows| {
        rows.rows()
            .flat_map(|row| row.as_chunks::<16>().0.iter().map(primitive::decode))
            .collect::<BTreeSet<_>>()
    })?;
    assert_eq!(
        keys,
        BTreeSet::from([
            [0; 4],
            [1, 0, 1, 0],
            [1, 1, 0, 0],
            [1, 1, 1, 0],
            [2, 2, 0, 0]
        ]),
        "exact visible tuples must distinguish individual reused indirect draws and instances, and exclude occluded geometry"
    );
    Ok(())
}
