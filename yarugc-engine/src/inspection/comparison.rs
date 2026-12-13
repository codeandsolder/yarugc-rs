// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Surface-independent multi-panel inspection presentation and picking.
//!
//! The host owns the device, target texture and submission. Mesh residency,
//! panel layout, reconstruction history and asynchronous picking belong to the
//! comparison scene, identically on native GPU and WebGPU hosts.

use anyhow::{Context, Result, ensure};
use futures_channel::oneshot;
use num_traits::ToPrimitive;
use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
};

use super::{Camera, InspectionFrame, InspectionMesh, InspectionRenderer, PendingPick, PickQuery};
use crate::{
    gpu_work::{GpuContext, Recording, SubmissionStamp},
    graphics::{COLOR_FORMAT, GraphicsSettings, ScenePresenter, SceneTarget, TemporalTuning},
    scene::{SceneConfig, Viewport},
};

/// Model selection for a synchronized comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelSelection {
    /// Display all resident slots in order.
    #[default]
    All,
    /// Display one slot using the entire output.
    Single(u32),
}

/// Validated physical output partition, independent of the platform window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComparisonLayout {
    output: [u32; 2],
    slots: u32,
    selection: PanelSelection,
}

impl ComparisonLayout {
    /// Construct a layout with nonempty, exact pixel partitions.
    ///
    /// # Errors
    /// Invalid extent, slot count or active slot.
    pub fn new(output: [u32; 2], slots: u32, selection: PanelSelection) -> Result<Self> {
        ensure!(slots > 0, "inspection requires at least one mesh slot");
        let layout = Self {
            output,
            slots,
            selection,
        };
        if let PanelSelection::Single(index) = selection {
            ensure!(index < slots, "invalid active inspection panel");
        }
        let _ = Viewport::horizontal_partition(output, layout.visible_count(), 0)?;
        Ok(layout)
    }

    /// Physical output dimensions.
    #[must_use = "Configure the host output to match the scene."]
    pub const fn output(self) -> [u32; 2] {
        self.output
    }

    /// Total number of retained model slots, including hidden ones.
    #[must_use = "Use this count when addressing the resident mesh slots."]
    pub const fn slots(self) -> u32 {
        self.slots
    }

    /// Number of displayed panels.
    #[must_use = "Use this count for the visible comparison partition."]
    pub const fn visible_count(self) -> u32 {
        match self.selection {
            PanelSelection::All => self.slots,
            PanelSelection::Single(_) => 1,
        }
    }

    /// Map a visible position to its resident mesh slot.
    #[must_use = "Use the slot identity for scene selection."]
    pub const fn slot(self, column: u32) -> Option<u32> {
        if column >= self.visible_count() {
            return None;
        }
        Some(match self.selection {
            PanelSelection::All => column,
            PanelSelection::Single(index) => index,
        })
    }

    /// Exact integer origin and size of a displayed panel.
    ///
    /// # Errors
    /// Invalid column.
    pub fn partition(self, column: u32) -> Result<(u32, [u32; 2])> {
        Viewport::horizontal_partition(self.output, self.visible_count(), column)
    }

    /// Locate a framebuffer position in the exact displayed partition.
    ///
    /// Unlike floating division by the number of panels, this respects the
    /// integer edges even when the framebuffer width is not divisible.
    #[must_use = "Use the actual panel dimensions for interaction."]
    pub fn panel_at(self, point: [f64; 2]) -> Option<(u32, Viewport)> {
        if !(0.0..f64::from(self.output[0])).contains(&point[0])
            || !(0.0..f64::from(self.output[1])).contains(&point[1])
        {
            return None;
        }
        let pixel = u64::from(point[0].floor().to_u32()?);
        // Invert the floor(width * column / count) edge rule. Selecting
        // floor(x * count / width) would misclassify uneven boundaries.
        let column = u32::try_from(
            ((pixel + 1) * u64::from(self.visible_count()) - 1) / u64::from(self.output[0]),
        )
        .ok()?;
        let viewport =
            Viewport::horizontal_panel(self.output, self.visible_count(), column).ok()?;
        Some((self.slot(column)?, viewport))
    }

    /// Largest projection bound across all displayed panel partitions.
    ///
    /// The bound is in output pixels, independent of the internal
    /// reconstruction resolution. It is also available on CPU-only hosts.
    #[must_use = "Use the shared camera projection for LOD selection."]
    pub fn projected_extent(self, camera: Camera) -> Option<f64> {
        let mut extent: f64 = 0.;
        for column in 0..self.visible_count() {
            let viewport =
                Viewport::horizontal_panel(self.output, self.visible_count(), column).ok()?;
            extent = extent.max(camera.projected_extent(viewport)?);
        }
        Some(extent)
    }

    fn panels(self) -> impl Iterator<Item = (u32, u32)> {
        (0..self.visible_count())
            .filter_map(move |column| self.slot(column).map(|slot| (column, slot)))
    }
}

/// Visual configuration shared by the inspection render and reconstruction.
#[derive(Clone, Debug)]
pub struct ComparisonStyle {
    /// Output background, including empty model slots.
    pub background: wgpu::Color,
    /// Per-slot model colors, repeated cyclically.
    pub palette: Vec<[f32; 3]>,
    /// Depth format of the inspection geometry.
    pub depth_format: wgpu::TextureFormat,
    /// Temporal reconstruction policy.
    pub tuning: TemporalTuning,
}

impl Default for ComparisonStyle {
    fn default() -> Self {
        Self {
            background: wgpu::Color {
                r: 0.034,
                g: 0.045,
                b: 0.061,
                a: 1.,
            },
            palette: vec![[0.56, 0.70, 0.89], [0.33, 0.82, 0.72], [0.72, 0.59, 0.92]],
            depth_format: wgpu::TextureFormat::Depth24Plus,
            tuning: TemporalTuning {
                depth_relative_tolerance: 0.001,
                ..TemporalTuning::default()
            },
        }
    }
}

#[derive(Clone, Copy)]
struct PanelPlacement {
    slot: u32,
    viewport: Viewport,
    extent: [u32; 2],
}

#[derive(Clone, Copy)]
struct PanelAppearance {
    camera: Camera,
    color: [f32; 3],
    wireframe: bool,
}

#[derive(Debug)]
struct Panel {
    slot: u32,
    scene: SceneTarget<Camera>,
    bindings: Vec<wgpu::BindGroup>,
    viewport: Viewport,
}

impl Panel {
    fn new(
        device: &wgpu::Device,
        presenter: &ScenePresenter,
        graphics: GraphicsSettings,
        config: SceneConfig,
        placement: PanelPlacement,
        tuning: TemporalTuning,
    ) -> Result<Self> {
        let output = graphics
            .bounded_output(placement.extent, device.limits().max_texture_dimension_2d)
            .context("invalid reconstruction dimensions")?;
        let scene = SceneTarget::new(device, output, graphics, config, tuning)?;
        let bindings = scene
            .reconstruction()
            .output_views()
            .map(|view| presenter.bind(device, view))
            .collect();
        Ok(Self {
            slot: placement.slot,
            scene,
            bindings,
            viewport: placement.viewport.fit(output)?,
        })
    }

    fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        renderer: &InspectionRenderer,
        mesh: Option<&InspectionMesh>,
        recording: &mut Recording,
        appearance: PanelAppearance,
    ) -> Result<()> {
        let PanelAppearance {
            camera,
            color,
            wireframe,
        } = appearance;
        let reconstruction = self.scene.reconstruction();
        let extent = reconstruction.scene_extent();
        let viewport = Viewport::letterbox(extent, extent)?;
        if let Some(mesh) = mesh {
            let [_, _, width, height] = viewport.rect();
            let [x, y] = reconstruction.jitter_pixels();
            InspectionRenderer::prepare(
                gpu.queue,
                mesh,
                InspectionFrame {
                    camera,
                    previous: reconstruction.history(),
                    aspect: self.viewport.aspect(),
                    jitter_ndc: [2. * x / width, -2. * y / height],
                    color,
                    wireframe,
                },
            )?;
        }
        {
            let mut pass = self.scene.begin_with_motion(recording.encoder(), None)?;
            if let Some(mesh) = mesh {
                renderer.draw(&mut pass, mesh, viewport);
            }
        }
        let _ = self.scene.encode(gpu.device, recording, camera)?;
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
struct PresentedFrame {
    // The physical panel geometry can remain displayed after its resident
    // mesh changes, but that old frame can no longer be picked.
    mesh_current: bool,
    camera: Camera,
    panels: Vec<(u32, Viewport)>,
}

impl PresentedFrame {
    fn pick(&self, point: [f64; 2]) -> Option<(u32, PickQuery)> {
        self.panels.iter().find_map(|&(slot, viewport)| {
            PickQuery::at_pixel(viewport, point).map(|query| (slot, query))
        })
    }
}

/// An inspection result names the resident slot and its visible triangle group.
/// Group zero is a valid miss inside a displayed panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InspectionHit {
    /// Resident model slot.
    pub slot: u32,
    /// Visible triangle group or zero for background.
    pub group: u32,
}

/// Completion of an asynchronous inspection request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickOutcome {
    /// A newer request or scene mutation superseded this query.
    Superseded,
    /// Result from the still-current displayed geometry.
    Hit(InspectionHit),
}

#[derive(Debug)]
enum PickReadback {
    Mesh(PendingPick),
    Empty,
}

/// Owns the staging map and a revocable request identity. No viewport borrow
/// survives into asynchronous browser or native completion.
#[derive(Debug)]
pub struct PendingComparisonPick {
    readback: Option<PickReadback>,
    retirement: oneshot::Receiver<()>,
    slot: u32,
}

impl PendingComparisonPick {
    fn retired(&mut self) -> bool {
        !matches!(self.retirement.try_recv(), Ok(None))
    }

    fn outcome(&mut self, group: std::io::Result<u32>) -> std::io::Result<PickOutcome> {
        if self.retired() {
            Ok(PickOutcome::Superseded)
        } else {
            group.map(|group| {
                PickOutcome::Hit(InspectionHit {
                    slot: self.slot,
                    group,
                })
            })
        }
    }

    /// Poll from a native event loop without blocking. None means still pending.
    ///
    /// # Errors
    /// A current query failed, or its result was already consumed.
    pub fn try_take(&mut self) -> std::io::Result<Option<PickOutcome>> {
        let retired = self.retired();
        let readback = self
            .readback
            .as_mut()
            .ok_or_else(|| std::io::Error::other("pick already consumed"))?;
        if retired {
            self.readback = None;
            return Ok(Some(PickOutcome::Superseded));
        }
        let result = match readback {
            PickReadback::Mesh(pick) => match pick.try_take() {
                Ok(None) => return Ok(None),
                Ok(Some(group)) => Ok(group),
                Err(error) => Err(error),
            },
            PickReadback::Empty => Ok(0),
        };
        self.readback = None;
        self.outcome(result).map(Some)
    }

    /// Await completion without blocking a browser event loop.
    ///
    /// # Errors
    /// A current query failed, or its result was already consumed.
    #[cfg_attr(
        target_arch = "wasm32",
        expect(
            clippy::future_not_send,
            reason = "WebGPU maps belong to the JavaScript thread."
        )
    )]
    pub async fn read(mut self) -> std::io::Result<PickOutcome> {
        let readback = self
            .readback
            .take()
            .ok_or_else(|| std::io::Error::other("pick already consumed"))?;
        let result = await_current(&mut self.retirement, async {
            match readback {
                PickReadback::Mesh(pick) => pick.read().await,
                PickReadback::Empty => Ok(0),
            }
        })
        .await;
        match result {
            Some(group) => self.outcome(group),
            None => Ok(PickOutcome::Superseded),
        }
    }
}

// A sender is retained by the scene only while this query is current.
// Closing it wakes an already suspended readback; it must not wait for
// the GPU mapping callback to observe retirement.
async fn await_current<T>(
    retirement: &mut oneshot::Receiver<()>,
    work: impl Future<Output = T>,
) -> Option<T> {
    let mut work = pin!(work);
    poll_fn(|cx| {
        if std::pin::Pin::new(&mut *retirement).poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        let result = work.as_mut().poll(cx);
        if !matches!(retirement.try_recv(), Ok(None)) {
            return Poll::Ready(None);
        }
        result.map(Some)
    })
    .await
}

/// Host-independent retained scene. The host supplies the final target and
/// explicitly publishes the submitted frame, so neither abandoned encoders nor
/// an unpresented camera can become pickable.
#[derive(Debug)]
pub struct ComparisonScene {
    renderer: InspectionRenderer,
    presenter: ScenePresenter,
    config: SceneConfig,
    style: ComparisonStyle,
    graphics: GraphicsSettings,
    layout: ComparisonLayout,
    panels: Vec<Panel>,
    meshes: Vec<Option<InspectionMesh>>,
    presented: Option<PresentedFrame>,
    latest_pick: Option<oneshot::Sender<()>>,
    last_recording: Option<SubmissionStamp>,
    previous_camera: Option<Camera>,
    previous_wireframe: bool,
    settle: u8,
}

const SETTLE_FRAMES: u8 = 16;

impl ComparisonScene {
    /// Allocate the renderer and reconstruction targets for a validated layout.
    ///
    /// # Errors
    /// Invalid style, device dimensions or graphics configuration.
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        graphics: GraphicsSettings,
        layout: ComparisonLayout,
        style: ComparisonStyle,
    ) -> Result<Self> {
        ensure!(
            !style.palette.is_empty() && style.palette.iter().flatten().all(|v| v.is_finite()),
            "invalid inspection palette"
        );
        let config = SceneConfig {
            color: COLOR_FORMAT,
            depth: style.depth_format,
            samples: graphics.samples,
            clear_color: style.background,
            clear_depth: 1.,
            retain_depth: false,
            postprocess_color: false,
        };
        let presenter = ScenePresenter::new(device, format);
        let panels =
            Self::build_panels(device, &presenter, graphics, config, layout, style.tuning)?;
        let renderer =
            InspectionRenderer::new(device, config, graphics.reconstruction.is_temporal())?;
        let meshes = std::iter::repeat_with(|| None)
            .take(usize::try_from(layout.slots())?)
            .collect();
        Ok(Self {
            renderer,
            presenter,
            config,
            style,
            graphics,
            layout,
            panels,
            meshes,
            presented: None,
            latest_pick: None,
            last_recording: None,
            previous_camera: None,
            previous_wireframe: false,
            settle: SETTLE_FRAMES,
        })
    }

    fn build_panels(
        device: &wgpu::Device,
        presenter: &ScenePresenter,
        graphics: GraphicsSettings,
        config: SceneConfig,
        layout: ComparisonLayout,
        tuning: TemporalTuning,
    ) -> Result<Vec<Panel>> {
        ensure!(
            layout
                .output()
                .into_iter()
                .all(|v| v <= device.limits().max_texture_dimension_2d),
            "inspection viewport exceeds device dimensions"
        );
        layout
            .panels()
            .map(|(column, slot)| {
                let (_, extent) = layout.partition(column)?;
                let viewport =
                    Viewport::horizontal_panel(layout.output(), layout.visible_count(), column)?;
                Panel::new(
                    device,
                    presenter,
                    graphics,
                    config,
                    PanelPlacement {
                        slot,
                        viewport,
                        extent,
                    },
                    tuning,
                )
            })
            .collect()
    }

    fn ensure_idle(&self) -> Result<()> {
        ensure!(
            self.last_recording
                .as_ref()
                .is_none_or(|stamp| stamp.state() != crate::gpu_work::SubmissionState::Recording),
            "previous comparison recording is still open"
        );
        Ok(())
    }

    /// Current validated panel layout.
    #[must_use = "Use the same layout for host interactions."]
    pub const fn layout(&self) -> ComparisonLayout {
        self.layout
    }

    /// Accepted reconstruction and sampling settings.
    #[must_use = "Keep host graphics settings synchronized with the scene."]
    pub const fn graphics(&self) -> GraphicsSettings {
        self.graphics
    }

    /// Change physical layout or reconstruction settings without dropping resident meshes.
    /// No allocations or history reset occur when the configuration is unchanged.
    ///
    /// # Errors
    /// Invalid dimensions, changed resident slot count, or unfinished recording.
    pub fn configure(
        &mut self,
        device: &wgpu::Device,
        graphics: GraphicsSettings,
        layout: ComparisonLayout,
    ) -> Result<()> {
        self.ensure_idle()?;
        ensure!(
            layout.slots() == self.layout.slots(),
            "cannot change resident slot count"
        );
        if layout == self.layout
            && graphics
                == (GraphicsSettings {
                    vsync: graphics.vsync,
                    ..self.graphics
                })
        {
            self.graphics = graphics;
            return Ok(());
        }
        let config = SceneConfig {
            samples: graphics.samples,
            ..self.config
        };
        let panels = Self::build_panels(
            device,
            &self.presenter,
            graphics,
            config,
            layout,
            self.style.tuning,
        )?;
        if graphics.samples != self.graphics.samples
            || graphics.reconstruction.is_temporal() != self.graphics.reconstruction.is_temporal()
        {
            self.renderer.configure(
                device,
                graphics.samples,
                graphics.reconstruction.is_temporal(),
            )?;
        }
        self.panels = panels;
        self.config = config;
        self.graphics = graphics;
        self.layout = layout;
        self.invalidate_history();
        self.hide();
        Ok(())
    }

    /// Replace or clear one resident model. Empty streams clear the slot.
    ///
    /// # Errors
    /// Invalid mesh data, slot, GPU resource limits or unfinished recording.
    pub fn set_mesh(
        &mut self,
        device: &wgpu::Device,
        slot: u32,
        stream: &[f32],
        ids: &[u32],
        groups: u32,
    ) -> Result<()> {
        self.ensure_idle()?;
        let mesh = self
            .meshes
            .get_mut(usize::try_from(slot)?)
            .context("invalid inspection slot")?;
        *mesh = if stream.is_empty() && ids.is_empty() {
            None
        } else {
            Some(self.renderer.upload(device, stream, ids, groups)?)
        };
        self.invalidate_history();
        self.invalidate_pick();
        if let Some(frame) = &mut self.presented {
            frame.mesh_current = false;
        }
        Ok(())
    }

    /// Release all resident meshes and invalidate any displayed geometry.
    ///
    /// # Errors
    /// A comparison recording is still open.
    pub fn clear(&mut self) -> Result<()> {
        self.ensure_idle()?;
        self.meshes.fill_with(|| None);
        self.invalidate_history();
        self.hide();
        Ok(())
    }

    /// Change selection flags on a resident model, preserving its mesh.
    ///
    /// # Errors
    /// Invalid model slot or unfinished recording.
    pub fn select(&mut self, queue: &wgpu::Queue, slot: u32, groups: &[u32]) -> Result<()> {
        self.ensure_idle()?;
        let mesh = self
            .meshes
            .get_mut(usize::try_from(slot)?)
            .context("invalid inspection slot")?;
        if let Some(mesh) = mesh {
            mesh.select(queue, groups);
            self.invalidate_history();
        }
        self.invalidate_pick();
        Ok(())
    }

    fn invalidate_history(&mut self) {
        for panel in &mut self.panels {
            panel.scene.invalidate_history();
        }
        self.previous_camera = None;
        self.settle = SETTLE_FRAMES;
    }

    fn invalidate_pick(&mut self) {
        // Dropping the sender retires and wakes the independently owned query.
        self.latest_pick = None;
    }

    /// Suppress picks from the displayed frame (e.g. modal or hidden surface).
    /// Does not discard temporal reconstruction or resident meshes.
    pub fn hide(&mut self) {
        self.presented = None;
        self.invalidate_pick();
    }

    /// Reset reconstruction and picking after an external scene change.
    ///
    /// # Errors
    /// A comparison recording is still open.
    pub fn invalidate(&mut self) -> Result<()> {
        self.ensure_idle()?;
        self.invalidate_history();
        self.hide();
        Ok(())
    }

    /// Locate the actual displayed, possibly letterboxed panel for navigation.
    /// The viewport remains meaningful across a resident mesh replacement,
    /// even when the displayed model can no longer be picked.
    #[must_use = "Use the presented panel dimensions for camera manipulation."]
    pub fn presented_viewport_at(&self, point: [f64; 2]) -> Option<Viewport> {
        self.presented
            .as_ref()?
            .panels
            .iter()
            .find_map(|&(_, viewport)| PickQuery::at_pixel(viewport, point).map(|_| viewport))
    }

    /// Request a group at a displayed physical pixel. A request outside the
    /// last presented geometry returns None and supersedes any older query.
    ///
    /// # Errors
    /// GPU query setup or unfinished recording.
    pub fn request_pick(
        &mut self,
        gpu: GpuContext<'_>,
        point: [f64; 2],
    ) -> Result<Option<PendingComparisonPick>> {
        self.ensure_idle()?;
        self.invalidate_pick();
        let Some((frame, slot, query)) = self
            .presented
            .as_ref()
            .filter(|frame| frame.mesh_current)
            .and_then(|frame| frame.pick(point).map(|(slot, query)| (frame, slot, query)))
        else {
            return Ok(None);
        };
        let readback = match &self.meshes[usize::try_from(slot)?] {
            Some(mesh) => PickReadback::Mesh(self.renderer.request_pick(
                gpu.device,
                gpu.queue,
                mesh,
                frame.camera,
                query,
            )?),
            None => PickReadback::Empty,
        };
        let (current, retirement) = oneshot::channel();
        self.latest_pick = Some(current);
        Ok(Some(PendingComparisonPick {
            readback: Some(readback),
            retirement,
            slot,
        }))
    }

    /// Record reconstruction and presentation into a host-owned texture.
    /// The returned frame borrows the scene until the host publishes it.
    ///
    /// # Errors
    /// Invalid camera or GPU reconstruction state, or an unfinished recording.
    pub fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        recording: &mut Recording,
        view: &wgpu::TextureView,
        camera: Camera,
        wireframe: bool,
    ) -> Result<RecordedComparison<'_>> {
        self.ensure_idle()?;
        ensure!(camera.is_valid(), "invalid inspection camera");
        if self.previous_wireframe != wireframe {
            self.invalidate_history();
        }
        if self.previous_camera != Some(camera) {
            self.settle = SETTLE_FRAMES;
        }
        let stamp = recording.submission().stamp();
        self.last_recording = Some(stamp.clone());
        for panel in &mut self.panels {
            let slot = usize::try_from(panel.slot)?;
            panel.encode(
                gpu,
                &self.renderer,
                self.meshes[slot].as_ref(),
                recording,
                PanelAppearance {
                    camera,
                    color: self.style.palette[slot % self.style.palette.len()],
                    wireframe,
                },
            )?;
        }
        self.present_panels(recording, view)?;
        let frame = PresentedFrame {
            mesh_current: true,
            camera,
            panels: self
                .panels
                .iter()
                .map(|panel| (panel.slot, panel.viewport))
                .collect(),
        };
        Ok(RecordedComparison {
            scene: self,
            frame,
            stamp,
            wireframe,
        })
    }

    fn present_panels(&self, recording: &mut Recording, view: &wgpu::TextureView) -> Result<()> {
        let outputs = self
            .panels
            .iter()
            .map(|panel| panel.scene.reconstruction().output_index(Some(recording)))
            .collect::<Result<Vec<_>, _>>()?;
        let mut pass = recording
            .encoder()
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("inspection comparison presentation"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(self.style.background),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        for (panel, index) in self.panels.iter().zip(outputs) {
            panel.viewport.apply(&mut pass);
            let binding = panel
                .bindings
                .get(index)
                .context("missing inspection presentation binding")?;
            self.presenter.draw(&mut pass, binding);
        }
        Ok(())
    }
}

impl Drop for ComparisonScene {
    fn drop(&mut self) {
        self.invalidate_pick();
    }
}

/// A recorded frame is not pickable until the host submits and presents it.
/// Dropping this value leaves the previous displayed frame unchanged.
#[derive(Debug)]
#[must_use = "Publish this frame only after its recording has been submitted and displayed."]
pub struct RecordedComparison<'a> {
    scene: &'a mut ComparisonScene,
    frame: PresentedFrame,
    stamp: SubmissionStamp,
    wireframe: bool,
}

impl RecordedComparison<'_> {
    /// Publish this frame after successful submission and host presentation.
    /// Returns true while temporal reconstruction needs additional frames.
    ///
    /// # Errors
    /// Its own recording has not been submitted.
    pub fn mark_presented(self, pickable: bool) -> Result<bool> {
        ensure!(self.stamp.is_submitted(), "comparison frame not submitted");
        let scene = self.scene;
        if !pickable || scene.presented.as_ref() != Some(&self.frame) {
            scene.invalidate_pick();
        }
        scene.previous_camera = Some(self.frame.camera);
        scene.previous_wireframe = self.wireframe;
        scene.presented = pickable.then_some(self.frame);
        scene.settle = scene.settle.saturating_sub(1);
        Ok(scene.graphics.reconstruction.is_temporal() && scene.settle > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspended_pick_retires_without_waiting_for_gpu_map() {
        use std::{
            future::pending,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
            task::{Context, Wake, Waker},
        };
        struct Woken(AtomicBool);
        impl Wake for Woken {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let (current, mut retirement) = oneshot::channel();
        let woken = Arc::new(Woken(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&woken));
        let mut cx = Context::from_waker(&waker);
        let mut query = pin!(await_current(&mut retirement, pending::<u32>()));
        assert!(
            query.as_mut().poll(&mut cx).is_pending(),
            "GPU map is still pending"
        );
        drop(current);
        assert!(
            woken.0.load(Ordering::Relaxed),
            "retirement wakes the suspended query"
        );
        assert_eq!(
            query.as_mut().poll(&mut cx),
            Poll::Ready(None),
            "superseded query completes before the GPU map"
        );
    }

    #[test]
    fn exact_partition_lookup_matches_every_pixel() -> Result<()> {
        for width in 1..=31 {
            for slots in 1..=width {
                let layout = ComparisonLayout::new([width, 7], slots, PanelSelection::All)?;
                for column in 0..slots {
                    let (left, [extent, _]) = layout.partition(column)?;
                    let viewport = Viewport::horizontal_panel([width, 7], slots, column)?;
                    for pixel in left..left + extent {
                        for fraction in [0., 0.5, 0.999] {
                            assert_eq!(
                                layout.panel_at([f64::from(pixel) + fraction, 6.999]),
                                Some((column, viewport)),
                                "width={width}, slots={slots}, pixel={pixel}"
                            );
                        }
                    }
                }
                for outside in [
                    [-0.01, 0.],
                    [f64::from(width), 0.],
                    [0., 7.],
                    [0., -0.01],
                    [f64::NAN, 0.],
                ] {
                    assert!(
                        layout.panel_at(outside).is_none(),
                        "outside framebuffer never resolves to a panel"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn single_panel_preserves_resident_identity_and_validates_geometry() -> Result<()> {
        let single = ComparisonLayout::new([1, 7], 3, PanelSelection::Single(2))?;
        assert_eq!(
            single.visible_count(),
            1,
            "single mode displays only one panel"
        );
        assert_eq!(single.slots(), 3, "single mode retains all resident meshes");
        assert_eq!(
            single.slot(0),
            Some(2),
            "displayed column maps to resident slot"
        );
        assert_eq!(
            single.slot(1),
            None,
            "nonexistent visible column cannot map to slot"
        );
        assert_eq!(
            single.panel_at([0.75, 4.]),
            Some((2, Viewport::horizontal_panel([1, 7], 1, 0)?)),
            "single-mode hit retains resident identity"
        );
        assert!(
            ComparisonLayout::new([1, 7], 3, PanelSelection::All).is_err(),
            "all mode cannot fit three panels in one pixel"
        );
        assert!(
            ComparisonLayout::new([4, 7], 3, PanelSelection::Single(3)).is_err(),
            "invalid resident slot rejected"
        );
        assert!(
            ComparisonLayout::new([4, 0], 3, PanelSelection::All).is_err(),
            "zero-height framebuffer rejected"
        );
        assert!(
            ComparisonLayout::new([4, 7], 0, PanelSelection::All).is_err(),
            "no resident slots rejected"
        );
        assert!(
            ComparisonLayout::new([(1 << 24) + 1, 7], 1, PanelSelection::All).is_err(),
            "extent beyond exact float representation rejected"
        );
        Ok(())
    }
}
