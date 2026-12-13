// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared inspection scene and retained settings composition.
//!
//! The platform owns surface acquisition, device lifetime, input translation,
//! persistence and submission. A session owns all scene and modal routing;
//! the navigation state can outlive a GPU device and its session.

use std::error::Error;

use yarugc_engine::{
    gpu_work::{GpuContext, Recording},
    graphics::GraphicsSettings,
    inspection::{
        ComparisonLayout, ComparisonScene, Orientation, PendingComparisonPick, RecordedComparison,
    },
};
use yarugc_ui_core::core::{
    PointerEvent,
    keyboard::{KeyState, KeyboardEvent},
    pointer_event_state,
};

use super::{InspectionNavigation, NavigationEffect};
use crate::settings::{Settings, SettingsOverlay};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Physical host geometry at the last prepared frame.
#[derive(Clone, Copy, Debug)]
pub struct InspectionOutput {
    /// Physical framebuffer extent in pixels.
    pub extent: [u32; 2],
    /// Logical-to-physical UI scale.
    pub scale: f64,
}

impl Eq for InspectionOutput {}

impl PartialEq for InspectionOutput {
    fn eq(&self, other: &Self) -> bool {
        self.extent == other.extent && self.scale.to_bits() == other.scale.to_bits()
    }
}

/// The last physically displayed output, independently of mesh pick validity.
#[derive(Clone, Copy, Debug)]
struct DisplayedOutput {
    output: InspectionOutput,
    mesh_current: bool,
}

/// A complete inspection scene and modal on one device incarnation.
#[derive(Debug)]
pub struct InspectionSession {
    scene: ComparisonScene,
    settings: SettingsOverlay,
    output: Option<InspectionOutput>,
    displayed: Option<DisplayedOutput>,
    updated_settings: Option<Settings>,
    input_revision: Option<u64>,
}

impl InspectionSession {
    /// Combine the shared renderer and retained settings overlay.
    ///
    /// # Errors
    /// The initial scene graphics settings must equal the accepted settings.
    pub fn new(scene: ComparisonScene, settings: SettingsOverlay) -> Result<Self> {
        if scene.graphics() != settings.applied().graphics {
            return Err("inspection renderer and initial settings differ".into());
        }
        let updated_settings = Some(settings.applied().clone());
        Ok(Self {
            scene,
            settings,
            output: None,
            displayed: None,
            updated_settings,
            input_revision: None,
        })
    }

    /// Accepted graphics settings, including the host's presentation policy.
    #[must_use = "Use the accepted presentation settings for the host surface."]
    pub const fn graphics(&self) -> GraphicsSettings {
        self.scene.graphics()
    }

    /// Consume the initial snapshot and subsequently accepted updates.
    #[must_use = "Persist accepted settings snapshots in the host."]
    pub const fn take_settings_update(&mut self) -> Option<Settings> {
        self.updated_settings.take()
    }

    /// Whether the modal owns input.
    #[must_use = "Synchronize host focus and modal visibility."]
    pub const fn settings_open(&self) -> bool {
        self.settings.is_open()
    }

    /// Show or hide settings, cancelling the scene gesture and pending picks.
    /// Returns whether modal ownership changed. The navigation revision
    /// communicates contact retirement to the host.
    #[must_use = "Observe whether modal ownership changed."]
    pub fn set_settings_open(&mut self, navigation: &mut InspectionNavigation, open: bool) -> bool {
        if self.settings.is_open() == open {
            return false;
        }
        self.settings.set_open(open);
        self.cancel_geometry(navigation);
        true
    }

    /// Forward activation or focus loss without changing modal visibility.
    pub fn focus(&mut self, navigation: &mut InspectionNavigation, focused: bool) {
        self.settings.host_focus(focused);
        if !focused {
            self.cancel_geometry(navigation);
        }
    }

    /// Route a translated key. The modal consumes all keys, including shortcut
    /// capture and dismissal. Otherwise only a fresh key press triggers a
    /// configured action; the application owns the meaning of its action ID.
    pub fn keyboard(
        &mut self,
        navigation: &mut InspectionNavigation,
        event: KeyboardEvent,
    ) -> Option<String> {
        self.sync_contacts(navigation);
        if self.settings.is_open() {
            self.settings.keyboard(event);
            if !self.settings.is_open() {
                self.cancel_geometry(navigation);
            }
            return None;
        }
        if event.state != KeyState::Down || event.repeat {
            return None;
        }
        self.settings
            .applied()
            .action_for(&event)
            .map(str::to_owned)
    }

    fn cancel_contacts(&mut self, navigation: &mut InspectionNavigation) {
        navigation.cancel();
        self.input_revision = Some(navigation.input_revision());
        self.settings.cancel_pointers();
    }

    // Programmatic navigation changes use the same retirement revision.
    // Invalidate the previous presentation without incrementing it again.
    fn sync_contacts(&mut self, navigation: &InspectionNavigation) {
        let revision = navigation.input_revision();
        if self
            .input_revision
            .replace(revision)
            .is_some_and(|previous| previous != revision)
        {
            self.settings.cancel_pointers();
            self.scene.hide();
            self.displayed = None;
        }
    }

    fn cancel_geometry(&mut self, navigation: &mut InspectionNavigation) {
        self.cancel_contacts(navigation);
        self.scene.hide();
        self.displayed = None;
    }

    /// Invalidate a hidden, minimized or unavailable surface, preserving meshes.
    pub fn hide(&mut self, navigation: &mut InspectionNavigation) {
        self.cancel_geometry(navigation);
        self.settings.pause_animation();
        self.output = None;
    }

    /// Route translated input through the modal or the last displayed scene.
    ///
    /// Events for geometry that has not been displayed are suppressed instead
    /// of targeting a stale panel or a modal at its previous position.
    /// Scroll and pinch do not depend on mesh identity: they keep using the
    /// last displayed panel during a resident mesh replacement.
    pub fn pointer(
        &mut self,
        navigation: &mut InspectionNavigation,
        extent: [u32; 2],
        event: PointerEvent,
    ) -> NavigationEffect {
        self.sync_contacts(navigation);
        let Some(displayed) = self
            .displayed
            .filter(|frame| frame.output.extent == extent)
            .filter(|_| navigation.layout(extent) == Some(self.scene.layout()))
        else {
            self.cancel_geometry(navigation);
            return NavigationEffect::None;
        };
        if !displayed.mesh_current {
            // A press/release must never select geometry that was replaced.
            // Keep the displayed viewport for independent camera-only input.
            self.cancel_contacts(navigation);
            if self.settings.is_open()
                || !matches!(event, PointerEvent::Scroll(_) | PointerEvent::Gesture(_))
            {
                return NavigationEffect::None;
            }
        }
        if self.settings.is_open() {
            self.settings.pointer_event(event);
            return NavigationEffect::Redraw;
        }
        let viewport = pointer_event_state(&event).1.and_then(|state| {
            self.scene
                .presented_viewport_at([state.position.x, state.position.y])
        });
        navigation.pointer(&event, viewport)
    }

    /// Reconfigure the scene and modal at the physical frame boundary.
    ///
    /// Returns false for empty or temporarily invalid drawable geometry. The
    /// host should not acquire a frame in this case. A settings update is only
    /// published after successful graphics reconfiguration; the editor retains
    /// its rejected draft and diagnostic on failure.
    ///
    /// # Errors
    /// A valid layout cannot be allocated or the scale is invalid.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        navigation: &mut InspectionNavigation,
        output: InspectionOutput,
    ) -> Result<bool> {
        self.sync_contacts(navigation);
        if !output.scale.is_finite() || output.scale <= 0. {
            self.hide(navigation);
            return Err("invalid inspection UI scale".into());
        }
        if navigation.slots() != self.scene.layout().slots() {
            self.hide(navigation);
            return Err("inspection navigation and resident scene slots differ".into());
        }
        let Some(layout) = navigation.layout(output.extent) else {
            self.hide(navigation);
            return Ok(false);
        };
        if self.output != Some(output) || self.scene.layout() != layout {
            self.cancel_geometry(navigation);
            self.output = None;
        }
        self.scene
            .configure(device, self.scene.graphics(), layout)?;
        self.settings.resize(output.extent, output.scale);
        self.output = Some(output);
        self.apply_pending(device, navigation, layout);
        Ok(true)
    }

    fn apply_pending(
        &mut self,
        device: &wgpu::Device,
        navigation: &mut InspectionNavigation,
        layout: ComparisonLayout,
    ) {
        let was_open = self.settings.is_open();
        let scene = &mut self.scene;
        let updated = &mut self.updated_settings;
        let mut attempted = false;
        self.settings.apply_pending(|settings| {
            attempted = true;
            scene
                .configure(device, settings.graphics, layout)
                .map_err(|error| error.to_string())?;
            *updated = Some(settings.clone());
            Ok(())
        });
        if attempted || was_open != self.settings.is_open() {
            self.cancel_geometry(navigation);
        }
    }

    // A held gesture must never finish against replacement geometry, even
    // when the replacement is rendered before the next pointer event.
    fn invalidate_geometry(&mut self, navigation: &mut InspectionNavigation) {
        self.output = None;
        self.displayed = None;
        self.cancel_contacts(navigation);
    }

    /// Replace or clear one resident mesh slot. Prepare the next frame before
    /// encoding; held gestures cannot cross a successful mesh replacement.
    ///
    /// # Errors
    /// Invalid slot, mesh data or unfinished recording.
    pub fn set_mesh(
        &mut self,
        device: &wgpu::Device,
        navigation: &mut InspectionNavigation,
        slot: u32,
        stream: &[f32],
        ids: &[u32],
        groups: u32,
    ) -> Result<()> {
        self.scene.set_mesh(device, slot, stream, ids, groups)?;
        self.output = None;
        if let Some(frame) = &mut self.displayed {
            frame.mesh_current = false;
        }
        self.cancel_contacts(navigation);
        Ok(())
    }

    /// Clear all resident meshes.
    ///
    /// # Errors
    /// An earlier recording is unfinished.
    pub fn clear(&mut self, navigation: &mut InspectionNavigation) -> Result<()> {
        self.scene.clear()?;
        self.invalidate_geometry(navigation);
        Ok(())
    }

    /// Update selection flags on a resident model.
    ///
    /// # Errors
    /// Invalid slot or unfinished recording.
    pub fn select(&mut self, queue: &wgpu::Queue, slot: u32, groups: &[u32]) -> Result<()> {
        self.scene.select(queue, slot, groups)?;
        Ok(())
    }

    /// Orient the shared camera around the normalized model center.
    /// The new model coordinate frame invalidates displayed picks and temporal
    /// history. An unchanged orientation leaves them intact.
    ///
    /// # Errors
    /// An earlier recording is unfinished.
    pub fn set_orientation(
        &mut self,
        navigation: &mut InspectionNavigation,
        orientation: Orientation,
    ) -> Result<()> {
        if navigation.camera().orientation != orientation {
            self.scene.invalidate()?;
            navigation.set_orientation(orientation);
            self.invalidate_geometry(navigation);
        }
        Ok(())
    }

    /// Begin an asynchronous pick against the last displayed scene.
    ///
    /// # Errors
    /// GPU pick setup failure or unfinished recording.
    pub fn request_pick(
        &mut self,
        gpu: GpuContext<'_>,
        point: [f64; 2],
    ) -> Result<Option<PendingComparisonPick>> {
        Ok(self.scene.request_pick(gpu, point)?)
    }

    /// Record the scene and modal into a host-owned target.
    /// Call `prepare` with the current output before acquiring the surface.
    ///
    /// # Errors
    /// Unprepared layout or failed GPU rendering/composition.
    pub fn encode(
        &mut self,
        adapter: &wgpu::Adapter,
        gpu: GpuContext<'_>,
        navigation: &InspectionNavigation,
        recording: &mut Recording,
        target: &wgpu::TextureView,
    ) -> Result<RecordedInspection<'_>> {
        let Some(output) = self.output else {
            return Err("inspection output has not been prepared".into());
        };
        if navigation.layout(output.extent) != Some(self.scene.layout()) {
            return Err("inspection layout changed since preparation".into());
        }
        let pickable = !self.settings.is_open();
        let scene = self.scene.encode(
            gpu,
            recording,
            target,
            navigation.camera(),
            navigation.wireframe(),
        )?;
        self.settings
            .draw(adapter, gpu.device, gpu.queue, recording.encoder(), target)?;
        Ok(RecordedInspection {
            scene,
            pickable,
            animating: self.settings.needs_animation(),
            displayed: &mut self.displayed,
            output,
        })
    }
}

/// An encoded inspection frame. Its modal visibility is captured during
/// recording, not supplied independently by the host at publication time.
#[derive(Debug)]
#[must_use = "Submit and present the recording before publishing this frame."]
pub struct RecordedInspection<'a> {
    scene: RecordedComparison<'a>,
    pickable: bool,
    animating: bool,
    displayed: &'a mut Option<DisplayedOutput>,
    output: InspectionOutput,
}

impl RecordedInspection<'_> {
    /// Publish the submitted, displayed frame.
    /// Returns true while temporal reconstruction or modal animation needs another frame.
    ///
    /// # Errors
    /// Its own recording has not entered the queue.
    pub fn mark_presented(self) -> Result<bool> {
        let settling = self.scene.mark_presented(self.pickable)?;
        *self.displayed = Some(DisplayedOutput {
            output: self.output,
            mesh_current: true,
        });
        Ok(settling || self.animating)
    }
}
