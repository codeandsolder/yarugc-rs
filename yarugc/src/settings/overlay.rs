// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! A modal settings overlay shared by native and browser hosts.

use num_traits::ToPrimitive;
use std::sync::Arc;

use yarugc_imaging::texture_render::{Backend, Renderer};
use yarugc_ui_core::app::{RenderDiagnostics, RenderRootOptions, WindowSizePolicy};
use yarugc_ui_core::core::{
    Handled, PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo,
    PointerScrollEvent, PointerState, PointerType, PointerUpdate, ScrollDelta, TextEvent,
    WindowEvent, keyboard::KeyboardEvent,
};
use yarugc_ui_core::dpi::{PhysicalPosition, PhysicalSize};
use yarugc_ui_core::kurbo::Rect;
use yarugc_ui_core::parley::FontContext;

use super::{Settings, SettingsEditor, SettingsTheme, SettingsWindow};
use crate::{Composition, Compositor, InputRouter, Layer, PlacedWindow, Placement, Refresh};

// A finite positive scale can still overflow when multiplied by the
// preferred logical size. Clamp the rounded extent to the physical target.
fn overlay_extent(viewport: [u32; 2], scale: f64) -> [u32; 2] {
    std::array::from_fn(|i| {
        let limit = viewport[i].max(1);
        (f64::from([600, 680][i]) * scale)
            .round()
            .to_u32()
            .unwrap_or(u32::MAX)
            .clamp(1, limit)
    })
}

const POINTER: PointerInfo = PointerInfo {
    pointer_id: Some(PointerId::PRIMARY),
    persistent_device_id: None,
    pointer_type: PointerType::Mouse,
};

/// Shared modal input and cached rendering for settings. The host still owns
/// device lifetime, actual settings application and the presentation loop.
pub struct SettingsOverlay {
    window: SettingsWindow,
    open: bool,
    compositor: Compositor,
    rasterizer: Renderer,
    composition: Option<Composition>,
    router: InputRouter,
    pointer: PointerState,
    extent: [u32; 2],
    viewport: [u32; 2],
    origin: [f64; 2],
    scale: f64,
}

impl std::fmt::Debug for SettingsOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsOverlay")
            .field("window", &self.window)
            .field("extent", &self.extent)
            .finish_non_exhaustive()
    }
}

impl SettingsOverlay {
    /// Create an overlay on the existing device, using host fonts and raster backend.
    ///
    /// # Errors
    /// The chosen backend must be enabled.
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        backend: Backend,
        editor: SettingsEditor,
        theme: SettingsTheme,
        fonts: FontContext,
    ) -> Result<Self, yarugc_imaging::texture_render::Error> {
        let window = SettingsWindow::new(
            editor,
            theme,
            RenderRootOptions {
                default_properties: Arc::new(yarugc_widgets::theme::default_property_set()),
                font_context: fonts,
                diagnostics: RenderDiagnostics::default(),
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(1, 1),
                scale_factor: 1.0,
            },
            |_| {},
        );
        Ok(Self {
            window,
            open: false,
            compositor: Compositor::new(device, format),
            rasterizer: Renderer::new(backend)?,
            composition: None,
            router: InputRouter::default(),
            pointer: PointerState::default(),
            extent: [1, 1],
            viewport: [1, 1],
            origin: [0.0; 2],
            scale: 1.0,
        })
    }

    /// Access the editor and transactional application API.
    pub const fn window(&mut self) -> &mut SettingsWindow {
        &mut self.window
    }

    /// Current accepted settings, available while the modal is closed.
    pub const fn applied(&self) -> &Settings {
        self.window.editor().applied()
    }

    /// Whether the modal owns host input and should be composited.
    #[must_use = "Route modal input and presentation according to visibility."]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Show or hide the modal, transferring focus and cancelling held input.
    pub fn set_open(&mut self, open: bool) {
        if self.open == open {
            return;
        }
        self.open = open;
        if open {
            self.focus();
        } else {
            self.cancel();
        }
    }

    /// Forward host focus changes without changing modal visibility.
    pub fn host_focus(&mut self, focused: bool) {
        if self.open {
            if focused {
                self.focus();
            } else {
                self.cancel();
            }
        }
    }

    /// Route a translated keyboard event while the modal owns input.
    /// Escape cancels an active shortcut capture before it can close the modal.
    pub fn keyboard(&mut self, event: KeyboardEvent) {
        if !self.open {
            return;
        }
        self.window.modal_keyboard(event);
        self.consume_close_request();
    }

    /// Apply a pending settings snapshot and consume any close request.
    /// The callback owns actual GPU reconfiguration and persistence.
    pub fn apply_pending(&mut self, apply: impl FnOnce(&Settings) -> Result<(), String>) {
        self.window.apply_pending(apply);
        self.consume_close_request();
    }

    fn consume_close_request(&mut self) {
        if self.window.take_close_request() {
            self.set_open(false);
        }
    }

    /// Update geometry in physical pixels and maintain a centered, DPI-aware panel.
    pub fn resize(&mut self, viewport: [u32; 2], scale: f64) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if viewport == self.viewport && scale.to_bits() == self.scale.to_bits() {
            return;
        }
        let extent = overlay_extent(viewport, scale);
        self.origin =
            std::array::from_fn(|i| f64::from(viewport[i].saturating_sub(extent[i])) * 0.5);
        let root = self.window.window().root();
        if self.scale.to_bits() != scale.to_bits() {
            root.handle_window_event(WindowEvent::Rescale(scale));
        }
        if self.extent != extent {
            root.handle_window_event(WindowEvent::Resize(PhysicalSize::new(extent[0], extent[1])));
        }
        self.viewport = viewport;
        self.extent = extent;
        self.scale = scale;
        self.pointer.scale_factor = scale;
        self.composition = None;
    }

    fn placement(&self) -> Placement {
        Placement::rect(Rect::new(
            self.origin[0],
            self.origin[1],
            self.origin[0] + f64::from(self.extent[0]),
            self.origin[1] + f64::from(self.extent[1]),
        ))
    }

    fn dispatch(&mut self, event: PointerEvent) {
        let placement = self.placement();
        self.router.pointer(
            &mut [PlacedWindow {
                root: self.window.window().root(),
                placement: &placement,
            }],
            event,
        );
        self.window.sync_actions();
    }

    /// Deliver a platform-translated pointer event, retaining its original
    /// device identity, click count, modifier state and touch geometry.
    pub fn pointer_event(&mut self, event: PointerEvent) {
        if self.open {
            self.dispatch(event);
        }
    }

    /// Move the pointer in physical host coordinates.
    pub fn cursor(&mut self, x: f64, y: f64) {
        if !self.open {
            return;
        }
        self.pointer.position = PhysicalPosition::new(x, y);
        self.dispatch(PointerEvent::Move(PointerUpdate {
            pointer: POINTER,
            current: self.pointer.clone(),
            coalesced: Vec::new(),
            predicted: Vec::new(),
        }));
    }

    /// Deliver primary-button presses and releases.
    pub fn click(&mut self, pressed: bool) {
        if !self.open {
            return;
        }
        if pressed {
            self.pointer.buttons.insert(PointerButton::Primary);
            self.pointer.count = 1;
            self.pointer.pressure = 0.5;
        } else {
            self.pointer.buttons.remove(PointerButton::Primary);
            self.pointer.pressure = 0.0;
        }
        let event = PointerButtonEvent {
            pointer: POINTER,
            button: Some(PointerButton::Primary),
            state: self.pointer.clone(),
        };
        self.dispatch(if pressed {
            PointerEvent::Down(event)
        } else {
            PointerEvent::Up(event)
        });
    }

    /// Scroll the settings panel with the platform's scroll units.
    pub fn scroll(&mut self, delta: ScrollDelta) {
        if !self.open {
            return;
        }
        self.dispatch(PointerEvent::Scroll(PointerScrollEvent {
            pointer: POINTER,
            delta,
            state: self.pointer.clone(),
        }));
    }

    /// Capture shortcuts before normal focused-widget keyboard handling.
    fn text(&mut self, event: &TextEvent) -> Handled {
        let captured = self.window.capture_text(event);
        if captured.is_handled() {
            return captured;
        }
        let result = self.window.window().root().handle_text_event(event);
        self.window.sync_actions();
        result
    }

    /// Cancel all held pointer contacts without clearing keyboard focus.
    pub fn cancel_pointers(&mut self) {
        if self.open {
            self.reset_pointers();
        }
    }

    fn reset_pointers(&mut self) {
        self.dispatch(PointerEvent::Cancel(PointerInfo {
            pointer_id: None,
            ..POINTER
        }));
        self.pointer.buttons = yarugc_ui_core::core::pointer::PointerButtons::default();
        self.pointer.pressure = 0.0;
    }

    /// Reset capture when closing the modal or losing host focus.
    fn cancel(&mut self) {
        self.reset_pointers();
        self.text(&TextEvent::WindowFocusChange(false));
        let placement = self.placement();
        self.router.focus(
            &mut [PlacedWindow {
                root: self.window.window().root(),
                placement: &placement,
            }],
            None,
        );
    }

    /// Restore keyboard focus when opening the modal.
    fn focus(&mut self) {
        let placement = self.placement();
        let root = self.window.window().root();
        let id = root.root_id();
        self.router.focus(
            &mut [PlacedWindow {
                root,
                placement: &placement,
            }],
            Some(id),
        );
    }

    /// Composite at native resolution after the scene has been presented.
    ///
    /// # Errors
    /// Returns an error if retained UI rendering or composition fails.
    pub fn draw(
        &mut self,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if !self.open {
            return Ok(());
        }
        let window = self.window.window();
        let refresh = window.refresh(
            &self.compositor,
            &mut self.rasterizer,
            adapter,
            device,
            queue,
        )?;
        if matches!(
            refresh,
            Refresh::Painted {
                reallocated: true,
                ..
            }
        ) {
            self.composition = None;
        }
        if self.composition.is_none()
            && let Some(surface) = window.surface()
        {
            self.composition = Some(
                self.compositor
                    .prepare(self.viewport, &[Layer::at(surface, self.origin)])?,
            );
        }
        if let Some(composition) = &self.composition {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("settings overlay"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.compositor.draw(&mut pass, composition)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::overlay_extent;

    #[test]
    fn overlay_dimensions_round_and_clamp_before_allocation() {
        for (viewport, scale, expected) in [
            ([1024, 960], 1.25, [750, 850]),
            ([1024, 960], 1.001, [601, 681]),
            ([100, 800], 1.25, [100, 800]),
            ([0, 0], 1.0, [1, 1]),
            ([1024, 960], f64::from_bits(1), [1, 1]),
            ([u32::MAX, u32::MAX], f64::MAX, [u32::MAX, u32::MAX]),
        ] {
            assert_eq!(
                overlay_extent(viewport, scale),
                expected,
                "viewport {viewport:?}, scale {scale}"
            );
        }
    }
}
