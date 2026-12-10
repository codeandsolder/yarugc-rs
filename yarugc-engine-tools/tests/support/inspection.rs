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

use yarugc_engine::{
    gpu_work::{GpuContext, Recording},
    graphics::{GraphicsSettings, Reconstruction},
    inspection::{
        ComparisonLayout, ComparisonScene, ComparisonStyle, InspectionHit, PanelSelection,
        PendingComparisonPick, PickOutcome,
    },
};

const COMPARISON_EXTENT: [u32; 2] = [257, 256];
const LEFT_TRIANGLE: [f64; 2] = [21., 136.];
const MIDDLE_TRIANGLE: [f64; 2] = [106., 136.];
const RIGHT_TRIANGLE: [f64; 2] = [235., 136.];

struct ComparisonProbe<'a> {
    gpu: GpuContext<'a>,
    scene: ComparisonScene,
    target: wgpu::TextureView,
    readback: TextureReadback,
}

impl<'a> ComparisonProbe<'a> {
    fn new(gpu: GpuContext<'a>, settings: GraphicsSettings) -> Result<Self> {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("native comparison contract"),
            size: wgpu::Extent3d {
                width: COMPARISON_EXTENT[0],
                height: COMPARISON_EXTENT[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let readback = TextureReadback::new(
            gpu.device,
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: 136, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: COMPARISON_EXTENT[0],
                height: 1,
                depth_or_array_layers: 1,
            },
        )?;
        let layout = ComparisonLayout::new(COMPARISON_EXTENT, 3, PanelSelection::All)?;
        let mut scene = ComparisonScene::new(
            gpu.device,
            format,
            settings,
            layout,
            ComparisonStyle::default(),
        )?;
        scene.set_mesh(gpu.device, 0, &STREAM, &[31, 32], 64)?;
        scene.set_mesh(gpu.device, 1, &STREAM, &[41, 42], 64)?;
        scene.set_mesh(gpu.device, 2, &STREAM, &[51, 52], 64)?;
        Ok(Self {
            gpu,
            scene,
            target: target.create_view(&wgpu::TextureViewDescriptor::default()),
            readback,
        })
    }

    fn recording(&self) -> Recording {
        Recording::new(
            self.gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        )
    }

    fn present(&mut self, camera: Camera, pickable: bool) -> Result<bool> {
        let mut recording = self.recording();
        let frame = self
            .scene
            .encode(self.gpu, &mut recording, &self.target, camera, false)?;
        let _ = recording.submit(self.gpu.queue)?;
        frame.mark_presented(pickable).map_err(Into::into)
    }

    fn colors(&self) -> Result<[[u8; 4]; 3]> {
        let mut recording = self.recording();
        self.readback.record(recording.encoder());
        let _ = recording.submit(self.gpu.queue)?;
        let samples = self.readback.begin()?.wait(self.gpu.device, |rows| {
            let row = rows.rows().next().ok_or("missing comparison row")?;
            let pixel = |x: usize| -> std::result::Result<[u8; 4], &str> {
                row.get(x * 4..x * 4 + 4)
                    .ok_or("missing comparison pixel")?
                    .try_into()
                    .map_err(|_| "invalid comparison pixel")
            };
            Ok::<_, &str>([pixel(21)?, pixel(106)?, pixel(235)?])
        })??;
        Ok(samples)
    }

    fn request(&mut self, point: [f64; 2]) -> Result<PendingComparisonPick> {
        self.scene
            .request_pick(self.gpu, point)?
            .ok_or_else(|| "expected a pickable panel".into())
    }

    fn expect_hit(&mut self, point: [f64; 2], slot: u32, group: u32) -> Result<()> {
        let pending = self.request(point)?;
        assert_eq!(
            self.finish(pending)?,
            PickOutcome::Hit(InspectionHit { slot, group }),
            "pick returns exact resident slot and group"
        );
        Ok(())
    }

    fn finish(&self, mut pending: PendingComparisonPick) -> Result<PickOutcome> {
        self.gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
        let result = pending.try_take()?.ok_or("GPU pick not completed")?;
        assert!(
            pending.try_take().is_err(),
            "a completed request cannot be consumed twice"
        );
        Ok(result)
    }

    fn layout(&mut self, selection: PanelSelection) -> Result<()> {
        let layout = ComparisonLayout::new(COMPARISON_EXTENT, 3, selection)?;
        self.scene
            .configure(self.gpu.device, self.scene.graphics(), layout)?;
        Ok(())
    }
}

fn comparison_camera() -> Camera {
    Camera {
        yaw: 0.,
        pitch: 0.,
        zoom: 1.,
        ..Camera::default()
    }
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn comparison_native_partition_residency_and_selection() -> Result<()> {
    let (_, device, queue) = device()?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let mut probe = ComparisonProbe::new(gpu, GraphicsSettings::default())?;
    let camera = comparison_camera();
    assert!(
        probe.scene.request_pick(gpu, MIDDLE_TRIANGLE)?.is_none(),
        "no pick before first publication"
    );
    assert!(
        !probe.present(camera, true)?,
        "native reconstruction requires no history settling"
    );
    probe.expect_hit(LEFT_TRIANGLE, 0, 31)?;
    probe.expect_hit(MIDDLE_TRIANGLE, 1, 41)?;
    probe.expect_hit(RIGHT_TRIANGLE, 2, 52)?;
    let base = probe.colors()?;
    assert!(
        base.iter().all(|pixel| pixel[3] == 255),
        "each resident slot presents opaque geometry"
    );
    probe.scene.select(&queue, 1, &[41])?;
    assert!(
        !probe.present(camera, true)?,
        "selection needs no settling in native mode"
    );
    let selected = probe.colors()?;
    assert_eq!(
        selected[0], base[0],
        "selection does not modify first panel"
    );
    assert_ne!(
        selected[1], base[1],
        "selection is visible in the selected panel"
    );
    assert_eq!(selected[2], base[2], "selection does not modify last panel");
    probe.scene.select(&queue, 1, &[])?;
    assert!(
        !probe.present(camera, true)?,
        "selection removal needs no settling"
    );
    assert_eq!(
        probe.colors()?,
        base,
        "cleared selection restores all panel colors"
    );
    probe.expect_hit([84.99, 128.], 0, 0)?;
    probe.expect_hit([85., 128.], 1, 0)?;
    assert!(
        probe.scene.request_pick(gpu, [257., 128.])?.is_none(),
        "right framebuffer edge is outside"
    );

    probe.layout(PanelSelection::Single(2))?;
    assert!(
        probe.scene.request_pick(gpu, MIDDLE_TRIANGLE)?.is_none(),
        "changed panel layout invalidates previous display"
    );
    assert!(
        !probe.present(camera, true)?,
        "single panel presents without settling"
    );
    probe.expect_hit([64., 153.], 2, 51)?;
    probe.layout(PanelSelection::All)?;
    assert!(
        !probe.present(camera, true)?,
        "restored comparison presents without settling"
    );
    probe.expect_hit(MIDDLE_TRIANGLE, 1, 41)?;

    // Rejected geometry is transactional. A valid replacement supersedes
    // pending picks and becomes visible only after another presentation.
    assert!(
        probe.scene.set_mesh(&device, 1, &STREAM, &[], 64).is_err(),
        "malformed replacement is rejected"
    );
    probe.expect_hit(MIDDLE_TRIANGLE, 1, 41)?;
    let old = probe.request(MIDDLE_TRIANGLE)?;
    probe.scene.set_mesh(&device, 1, &[], &[], 0)?;
    assert_eq!(
        probe.finish(old)?,
        PickOutcome::Superseded,
        "replacing geometry supersedes pending readback"
    );
    assert!(
        !probe.present(camera, true)?,
        "empty slot presents without settling"
    );
    probe.expect_hit(MIDDLE_TRIANGLE, 1, 0)?;
    probe.expect_hit(RIGHT_TRIANGLE, 2, 52)?;
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn comparison_native_publication_and_supersession() -> Result<()> {
    let (_, device, queue) = device()?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let mut probe = ComparisonProbe::new(gpu, GraphicsSettings::default())?;
    let camera = comparison_camera();
    assert!(
        !probe.present(camera, true)?,
        "initial native frame does not settle"
    );
    let first = probe.request(LEFT_TRIANGLE)?;
    let latest = probe.request(MIDDLE_TRIANGLE)?;
    assert_eq!(
        probe.finish(first)?,
        PickOutcome::Superseded,
        "latest request supersedes earlier request"
    );
    assert_eq!(
        probe.finish(latest)?,
        PickOutcome::Hit(InspectionHit { slot: 1, group: 41 }),
        "latest request returns the correct triangle"
    );

    let previous = probe.request(MIDDLE_TRIANGLE)?;
    let changed = Camera {
        pan: [0.2, 0.],
        ..camera
    };
    let mut recording = probe.recording();
    let frame = probe
        .scene
        .encode(gpu, &mut recording, &probe.target, changed, false)?;
    assert!(
        frame.mark_presented(true).is_err(),
        "cannot publish unsubmitted camera"
    );
    assert!(
        probe.scene.request_pick(gpu, MIDDLE_TRIANGLE).is_err(),
        "recording is still open"
    );
    drop(recording);
    assert_eq!(
        probe.finish(previous)?,
        PickOutcome::Hit(InspectionHit { slot: 1, group: 41 }),
        "abandoned encoding preserves previous display and pick"
    );

    let old = probe.request(MIDDLE_TRIANGLE)?;
    assert!(
        !probe.present(changed, true)?,
        "changed camera presents without settling"
    );
    assert_eq!(
        probe.finish(old)?,
        PickOutcome::Superseded,
        "newly presented camera supersedes old query"
    );
    let old = probe.request(MIDDLE_TRIANGLE)?;
    probe.scene.select(&queue, 1, &[41])?;
    assert_eq!(
        probe.finish(old)?,
        PickOutcome::Superseded,
        "selection change supersedes prior pick"
    );
    let old = probe.request(MIDDLE_TRIANGLE)?;
    probe.scene.hide();
    assert_eq!(
        probe.finish(old)?,
        PickOutcome::Superseded,
        "hide supersedes prior pick"
    );
    assert!(
        !probe.present(camera, false)?,
        "unpickable native presentation does not settle"
    );
    assert!(
        probe.scene.request_pick(gpu, MIDDLE_TRIANGLE)?.is_none(),
        "modal frame is not pickable"
    );
    assert!(
        !probe.present(camera, true)?,
        "restored native presentation does not settle"
    );
    let old = probe.request(MIDDLE_TRIANGLE)?;
    drop(probe);
    let mut old = old;
    assert_eq!(
        old.try_take()?,
        Some(PickOutcome::Superseded),
        "dropping scene supersedes outstanding queries"
    );
    Ok(())
}

#[test]
#[ignore = "requires a working wgpu adapter"]
fn comparison_temporal_history_preserves_geometry_queries() -> Result<()> {
    let (_, device, queue) = device()?;
    let gpu = GpuContext {
        device: &device,
        queue: &queue,
    };
    let graphics = GraphicsSettings {
        reconstruction: Reconstruction::TemporalAa,
        ..GraphicsSettings::default()
    };
    let mut probe = ComparisonProbe::new(gpu, graphics)?;
    let camera = comparison_camera();
    assert!(
        probe.present(camera, true)?,
        "temporal first frame begins settling"
    );
    let pending = probe.request(MIDDLE_TRIANGLE)?;
    assert!(
        probe.present(camera, true)?,
        "temporal history continues settling"
    );
    assert_eq!(
        probe.finish(pending)?,
        PickOutcome::Hit(InspectionHit { slot: 1, group: 41 }),
        "temporal jitter preserves geometry query"
    );
    // Presentation-only changes do not discard render history or picks.
    let pending = probe.request(MIDDLE_TRIANGLE)?;
    probe.scene.configure(
        &device,
        GraphicsSettings {
            vsync: false,
            ..graphics
        },
        probe.scene.layout(),
    )?;
    assert_eq!(
        probe.finish(pending)?,
        PickOutcome::Hit(InspectionHit { slot: 1, group: 41 }),
        "vsync-only change preserves geometry query"
    );
    for _ in 2..15 {
        assert!(
            probe.present(camera, true)?,
            "temporal history settles over sixteen frames"
        );
    }
    assert!(
        !probe.present(camera, true)?,
        "sixteenth presentation finishes settling"
    );
    let pending = probe.request(MIDDLE_TRIANGLE)?;
    let changed = Camera {
        zoom: 1.2,
        ..camera
    };
    assert!(
        probe.present(changed, true)?,
        "camera change restarts settling"
    );
    assert_eq!(
        probe.finish(pending)?,
        PickOutcome::Superseded,
        "camera change supersedes previous geometry query"
    );
    Ok(())
}
