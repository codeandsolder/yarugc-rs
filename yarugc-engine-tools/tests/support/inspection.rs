// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU picking must preserve the prepared color draw and exact group flags.

use super::{Result, device};
use yarugc_engine::{
    inspection::{Camera, InspectionFrame, InspectionMesh, InspectionRenderer, PickQuery},
    readback::TextureReadback,
    scene::{SceneAttachments, SceneConfig, Viewport},
};

const STREAM: [f32; 36] = [
    -0.85, 0., -0.55, 0., 1., 0., -0.15, 0., -0.55, 0., 1., 0., -0.5, 0., 0.55, 0., 1., 0., 0.15,
    0., -0.55, 0., 1., 0., 0.85, 0., -0.55, 0., 1., 0., 0.5, 0., 0.55, 0., 1., 0.,
];

struct Probe<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    renderer: InspectionRenderer,
    attachments: SceneAttachments,
    view: wgpu::TextureView,
    readback: TextureReadback,
    viewport: Viewport,
}

impl<'a> Probe<'a> {
    fn new(device: &'a wgpu::Device, queue: &'a wgpu::Queue) -> Result<Self> {
        let config = SceneConfig {
            color: wgpu::TextureFormat::Rgba8Unorm,
            depth: wgpu::TextureFormat::Depth32Float,
            samples: 1,
            clear_color: wgpu::Color::TRANSPARENT,
            clear_depth: 1.,
            retain_depth: false,
            postprocess_color: false,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("inspection color contract"),
            size: wgpu::Extent3d {
                width: 256,
                height: 256,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: config.color,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let readback = TextureReadback::new(
            device,
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: 153, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: 256,
                height: 1,
                depth_or_array_layers: 1,
            },
        )?;
        Ok(Self {
            device,
            queue,
            view,
            readback,
            renderer: InspectionRenderer::new(device, config, false)?,
            attachments: SceneAttachments::new(device, [256, 256], config)?,
            viewport: Viewport::horizontal_panel([256, 256], 1, 0)?,
        })
    }

    fn sample(
        &self,
        mesh: &mut InspectionMesh,
        selection: &[u32],
        wireframe: bool,
    ) -> Result<([[u8; 4]; 2], u32)> {
        let camera = Camera {
            yaw: 0.,
            pitch: 0.,
            zoom: 1.,
            ..Camera::default()
        };
        mesh.select(self.queue, selection);
        InspectionRenderer::prepare(
            self.queue,
            mesh,
            InspectionFrame {
                camera,
                previous: None,
                aspect: self.viewport.aspect(),
                jitter_ndc: [0.; 2],
                color: [0.56, 0.7, 0.89],
                wireframe,
            },
        )?;
        let query =
            PickQuery::at_pixel(self.viewport, [64., 153.]).ok_or("invalid sample pixel")?;
        // Insert a pick between preparing and recording the color pass. The
        // color pass must still use its own unmodified camera uniform.
        let mut pending =
            self.renderer
                .request_pick(self.device, self.queue, mesh, camera, query)?;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = self.attachments.begin(&mut encoder, &self.view, None);
            self.renderer.draw(&mut pass, mesh, self.viewport);
        }
        self.readback.record(&mut encoder);
        let _ = yarugc_engine::upload::submit_commands(self.queue, [encoder.finish()])?;
        let pixels = self.readback.begin()?.wait(self.device, |rows| {
            let row = rows.rows().next().ok_or("missing sample row")?;
            let left: [u8; 4] = row
                .get(64 * 4..65 * 4)
                .ok_or("missing left pixel")?
                .try_into()
                .map_err(|_| "invalid left pixel")?;
            let right: [u8; 4] = row
                .get(192 * 4..193 * 4)
                .ok_or("missing right pixel")?
                .try_into()
                .map_err(|_| "invalid right pixel")?;
            Ok::<_, &str>([left, right])
        })??;
        Ok((pixels, pending.try_take()?.ok_or("pick not completed")?))
    }
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn inspection_color_flags_and_independent_pick_uniform() -> Result<()> {
    let (_, device, queue) = device()?;
    let probe = Probe::new(&device, &queue)?;
    let mut mesh = probe.renderer.upload(&device, &STREAM, &[31, 32], 64)?;
    let (base, group) = probe.sample(&mut mesh, &[], false)?;
    assert_eq!(group, 31);
    assert!(
        base.iter().all(|p| p[2] > p[0] && p[3] == 255),
        "unselected triangles: {base:?}"
    );
    let (first, _) = probe.sample(&mut mesh, &[31], false)?;
    let (second, _) = probe.sample(&mut mesh, &[32], false)?;
    let (both, _) = probe.sample(&mut mesh, &[31, 32], false)?;
    let (cleared, _) = probe.sample(&mut mesh, &[], false)?;
    assert!(first[0][0] > first[0][2]);
    assert_eq!(first[1], base[1]);
    assert!(second[1][0] > second[1][2]);
    assert_eq!(second[0], base[0]);
    assert_eq!(both, [first[0], second[1]]);
    assert_eq!(cleared, base);
    let mut replacement = probe.renderer.upload(&device, &STREAM, &[32, 31], 64)?;
    let (replaced, group) = probe.sample(&mut replacement, &[32], true)?;
    assert_eq!(group, 32);
    assert!(replaced[0][0] > replaced[0][2] && replaced[1][2] > replaced[1][0]);
    Ok(())
}
