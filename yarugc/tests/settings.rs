// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Settings controls exercise the real retained widget action routing.
#![cfg(feature = "settings")]

use std::sync::Arc;

use yarugc::settings::{Binding, Settings, SettingsEditor, SettingsTheme, SettingsWindow};
use yarugc_engine::graphics::{GraphicsCapabilities, Reconstruction};
use yarugc_ui_core::app::{RenderDiagnostics, RenderRootOptions, WindowSizePolicy};
use yarugc_ui_core::core::{Widget, WidgetId, WidgetRef};
use yarugc_ui_core::dpi::PhysicalSize;
use yarugc_widgets::accesskit::{Action, ActionRequest, TreeId};
use yarugc_widgets::widgets::{Button, Label, RadioButton};

fn button(widget: WidgetRef<'_, dyn Widget>, caption: &str) -> Option<WidgetId> {
    let children = widget.children();
    if (widget.downcast::<Button>().is_some() || widget.downcast::<RadioButton>().is_some())
        && children.iter().any(|child| {
            child
                .downcast::<Label>()
                .is_some_and(|label| label.text().as_ref() == caption)
        })
    {
        return Some(widget.id());
    }
    children
        .into_iter()
        .find_map(|child| button(child, caption))
}

fn layout_button(
    root: &mut yarugc_ui_core::app::RenderRoot,
    caption: &str,
) -> Result<WidgetId, String> {
    let _ = root.redraw();
    button(
        root.get_content_root().ok_or("content root missing")?,
        caption,
    )
    .ok_or_else(|| format!("button not found: {caption}"))
}

fn click(window: &mut SettingsWindow, caption: &str) -> Result<(), String> {
    let root = window.window().root();
    let id = layout_button(root, caption)?;
    root.handle_access_event(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: id.into(),
        data: None,
    });
    window.sync_actions();
    Ok(())
}

fn editor() -> SettingsEditor {
    let defaults = Settings {
        bindings: vec![Binding {
            id: "jump".into(),
            label: "Jump".into(),
            shortcut: None,
        }],
        ..Settings::default()
    };
    let capabilities = GraphicsCapabilities {
        reconstruction: vec![Reconstruction::Native, Reconstruction::Supersample],
        samples: vec![1, 4],
        unsynchronized: true,
    };
    SettingsEditor::new(defaults.clone(), defaults, capabilities)
}

#[path = "../../yarugc_ui_testing/resources/fonts/context.rs"]
mod font_fixture;
use font_fixture::test_font_context as fonts;

#[test]
fn widget_actions_stage_and_apply_settings() -> Result<(), String> {
    let mut window = SettingsWindow::new(
        editor(),
        SettingsTheme::default(),
        RenderRootOptions {
            default_properties: Arc::new(yarugc_widgets::theme::default_property_set()),
            diagnostics: RenderDiagnostics::default(),
            font_context: fonts(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(720, 640),
            scale_factor: 1.0,
        },
        |_| {},
    );
    click(&mut window, "SSAA")?;
    assert_eq!(
        window.editor().draft().graphics.reconstruction,
        Reconstruction::Supersample
    );
    assert_eq!(
        window.editor().applied().graphics.reconstruction,
        Reconstruction::Native
    );
    click(&mut window, "Apply")?;
    window.apply_pending(|_| Err("simulated failure".into()));
    assert!(window.editor().dirty());
    click(&mut window, "Apply")?;
    window.apply_pending(|_| Ok(()));
    assert!(!window.editor().dirty());
    click(&mut window, "Key bindings")?;
    click(&mut window, "Unbound")?;
    click(&mut window, "Graphics")?;
    click(&mut window, "Restore defaults")?;
    assert_eq!(
        window.editor().draft().graphics.reconstruction,
        Reconstruction::Native
    );
    click(&mut window, "Revert")?;
    assert!(!window.editor().dirty());
    Ok(())
}

#[test]
fn modal_keyboard_capture_precedes_dismissal() -> Result<(), String> {
    use yarugc_ui_core::core::{
        TextEvent,
        keyboard::{Code, KeyState, KeyboardEvent},
    };

    let mut window = SettingsWindow::new(
        editor(),
        SettingsTheme::default(),
        RenderRootOptions {
            default_properties: Arc::new(yarugc_widgets::theme::default_property_set()),
            diagnostics: RenderDiagnostics::default(),
            font_context: fonts(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(720, 640),
            scale_factor: 1.0,
        },
        |_| {},
    );
    window
        .window()
        .root()
        .handle_text_event(&TextEvent::WindowFocusChange(true));
    click(&mut window, "Key bindings")?;
    click(&mut window, "Unbound")?;
    assert!(window.editor().capturing());
    for (state, repeat, is_composing) in [
        (KeyState::Down, false, false),
        (KeyState::Down, true, false),
        (KeyState::Up, false, false),
        (KeyState::Down, false, true),
    ] {
        window.modal_keyboard(KeyboardEvent {
            code: Code::Escape,
            state,
            repeat,
            is_composing,
            ..KeyboardEvent::default()
        });
        assert!(!window.take_close_request());
    }
    assert!(!window.editor().capturing());
    assert!(window.editor().draft().bindings[0].shortcut.is_none());
    window.modal_keyboard(KeyboardEvent {
        code: Code::Escape,
        state: KeyState::Down,
        ..KeyboardEvent::default()
    });
    assert!(window.take_close_request());
    assert!(!window.take_close_request());
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn overlay_position(
    overlay: &mut yarugc::settings::SettingsOverlay,
    caption: &str,
    origin: [f64; 2],
    scale: f64,
) -> Result<yarugc_ui_core::dpi::PhysicalPosition<f64>, String> {
    let root = overlay.window().window().root();
    let id = layout_button(root, caption)?;
    let position = root
        .get_widget(id)
        .ok_or_else(|| format!("button {caption} disappeared"))?
        .ctx()
        .bounding_box()
        .center();
    Ok(yarugc_ui_core::dpi::PhysicalPosition::new(
        position.x.mul_add(scale, origin[0]),
        position.y.mul_add(scale, origin[1]),
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn overlay_press(
    overlay: &mut yarugc::settings::SettingsOverlay,
    pointer: yarugc_ui_core::core::PointerInfo,
    position: yarugc_ui_core::dpi::PhysicalPosition<f64>,
    pressed: bool,
) {
    use yarugc_ui_core::core::{PointerButton, PointerButtonEvent, PointerEvent, PointerState};
    let event = PointerButtonEvent {
        pointer,
        button: Some(PointerButton::Primary),
        state: PointerState {
            position,
            buttons: if pressed {
                PointerButton::Primary.into()
            } else {
                yarugc_ui_core::core::pointer::PointerButtons::new()
            },
            pressure: if pressed { 0.5 } else { 0.0 },
            count: 1,
            scale_factor: 1.25,
            ..Default::default()
        },
    };
    overlay.pointer_event(if pressed {
        PointerEvent::Down(event)
    } else {
        PointerEvent::Up(event)
    });
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
#[ignore = "requires a working wgpu adapter"]
fn modal_overlay_routes_fractional_dpi_and_restores_focus() -> Result<(), String> {
    use yarugc::{AlphaMode, Compositor, settings::SettingsOverlay};
    use yarugc_imaging::texture_render::Backend;
    use yarugc_ui_core::core::{PointerId, PointerInfo, PointerType};

    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = Compositor::new(&device, format)
        .create_surface([1024, 960], AlphaMode::Premultiplied)
        .unwrap();
    let mut overlay = SettingsOverlay::new(
        &device,
        format,
        Backend::Vello,
        editor(),
        SettingsTheme::default(),
        fonts(),
    )
    .unwrap();
    let origin = [137.0, 55.0];
    let scale = 1.25;
    overlay.resize(target.size(), scale);
    overlay.set_open(true);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    overlay
        .draw(&adapter, &device, &queue, &mut encoder, target.view())
        .unwrap();
    let _ = yarugc::upload::submit_commands(&queue, [encoder.finish()])
        .map_err(|error| error.to_string())?;
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    let finger = PointerInfo {
        pointer_id: PointerId::new(9),
        persistent_device_id: None,
        pointer_type: PointerType::Touch,
    };
    exercise_overlay_graphics(&mut overlay, finger, origin, scale)?;
    exercise_overlay_keyboard(&mut overlay, finger, origin, scale)
}

#[cfg(not(target_arch = "wasm32"))]
fn exercise_overlay_graphics(
    overlay: &mut yarugc::settings::SettingsOverlay,
    finger: yarugc_ui_core::core::PointerInfo,
    origin: [f64; 2],
    scale: f64,
) -> Result<(), String> {
    use yarugc_ui_core::core::{PointerEvent, PointerId, PointerInfo};
    let other = PointerInfo {
        pointer_id: PointerId::new(10),
        ..finger
    };
    let mut position = overlay_position(overlay, "SSAA", origin, scale)?;
    overlay_press(overlay, finger, position, true);
    // An unrelated contact cannot cancel the captured interaction.
    overlay.pointer_event(PointerEvent::Cancel(other));
    assert!(
        overlay.window().window().root().captures_pointer(&finger),
        "unrelated cancel preserves the captured contact"
    );
    overlay.cancel_pointers();
    overlay_press(overlay, finger, position, false);
    assert_eq!(
        overlay.window().editor().draft().graphics.reconstruction,
        Reconstruction::Native,
        "cancelled press cannot change reconstruction"
    );
    assert!(
        overlay.window().window().root().window_focused(),
        "pointer cancellation preserves modal focus"
    );
    overlay_press(overlay, finger, position, true);
    overlay_press(overlay, finger, position, false);
    assert_eq!(
        overlay.window().editor().draft().graphics.reconstruction,
        Reconstruction::Supersample,
        "completed contact selects supersampling"
    );
    position = overlay_position(overlay, "Apply", origin, scale)?;
    overlay_press(overlay, finger, position, true);
    overlay_press(overlay, finger, position, false);
    overlay.apply_pending(|_| Ok(()));
    assert!(
        !overlay.window().editor().dirty(),
        "apply clears dirty draft"
    );

    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn verify_modal_focus(
    overlay: &mut yarugc::settings::SettingsOverlay,
    finger: yarugc_ui_core::core::PointerInfo,
) {
    overlay_press(
        overlay,
        finger,
        yarugc_ui_core::dpi::PhysicalPosition::new(0.0, 0.0),
        true,
    );
    overlay_press(
        overlay,
        finger,
        yarugc_ui_core::dpi::PhysicalPosition::new(0.0, 0.0),
        false,
    );
    assert!(
        overlay.window().window().root().window_focused(),
        "a press outside the modal does not transfer keyboard focus to the scene"
    );
    assert!(
        overlay.window().editor().capturing(),
        "a press outside the modal preserves shortcut capture"
    );
    overlay.host_focus(false);
    assert!(
        !overlay.window().editor().capturing(),
        "focus loss cancels shortcut capture"
    );
    assert!(
        !overlay.window().window().root().window_focused(),
        "focus loss unfocuses retained root"
    );
    overlay.host_focus(true);
    assert!(
        overlay.window().window().root().window_focused(),
        "host focus restores modal root"
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn exercise_overlay_keyboard(
    overlay: &mut yarugc::settings::SettingsOverlay,
    finger: yarugc_ui_core::core::PointerInfo,
    origin: [f64; 2],
    scale: f64,
) -> Result<(), String> {
    use yarugc_ui_core::core::keyboard::{Code, KeyState, KeyboardEvent};
    let mut position = overlay_position(overlay, "Key bindings", origin, scale)?;
    overlay_press(overlay, finger, position, true);
    overlay_press(overlay, finger, position, false);
    position = overlay_position(overlay, "Unbound", origin, scale)?;
    overlay_press(overlay, finger, position, true);
    overlay_press(overlay, finger, position, false);
    assert!(
        overlay.window().editor().capturing(),
        "unbound row enters shortcut capture"
    );
    verify_modal_focus(overlay, finger);
    position = overlay_position(overlay, "Unbound", origin, scale)?;
    overlay_press(overlay, finger, position, true);
    overlay_press(overlay, finger, position, false);
    assert!(
        overlay.window().editor().capturing(),
        "capture can restart after focus loss"
    );
    for state in [KeyState::Down, KeyState::Up] {
        overlay.keyboard(KeyboardEvent {
            code: Code::Escape,
            state,
            ..KeyboardEvent::default()
        });
    }
    assert!(
        overlay.is_open(),
        "escape cancels capture rather than closing modal"
    );
    assert!(
        !overlay.window().editor().capturing(),
        "escape ends shortcut capture"
    );
    position = overlay_position(overlay, "Unbound", origin, scale)?;
    overlay_press(overlay, finger, position, true);
    overlay_press(overlay, finger, position, false);
    assert!(
        overlay.window().editor().capturing(),
        "capture restarts after escape"
    );
    for state in [KeyState::Down, KeyState::Up] {
        overlay.keyboard(KeyboardEvent {
            code: Code::KeyX,
            state,
            ..KeyboardEvent::default()
        });
    }
    assert_eq!(
        overlay.window().editor().draft().bindings[0]
            .shortcut
            .map(yarugc::settings::Shortcut::code),
        Some(Code::KeyX),
        "completed capture binds physical X key"
    );
    overlay.keyboard(KeyboardEvent {
        code: Code::Escape,
        state: KeyState::Down,
        repeat: true,
        ..KeyboardEvent::default()
    });
    assert!(overlay.is_open(), "repeated escape cannot close modal");
    overlay.keyboard(KeyboardEvent {
        code: Code::Escape,
        state: KeyState::Down,
        ..KeyboardEvent::default()
    });
    assert!(!overlay.is_open(), "fresh escape closes modal");
    assert!(
        !overlay.window().window().root().window_focused(),
        "closing modal clears root focus"
    );
    overlay.host_focus(true);
    assert!(
        !overlay.window().window().root().window_focused(),
        "host focus cannot focus a closed modal"
    );
    // Closed modal cannot receive pointer actions, even when the host still
    // forwards events; reopening preserves the draft but not held contacts.
    overlay_press(overlay, finger, position, true);
    overlay.set_open(true);
    overlay_press(overlay, finger, position, false);
    assert!(overlay.is_open(), "closed modal ignores held contact");
    position = overlay_position(overlay, "Close", origin, scale)?;
    overlay_press(overlay, finger, position, true);
    overlay_press(overlay, finger, position, false);
    overlay.apply_pending(|_| Ok(()));
    assert!(!overlay.is_open(), "close button closes modal");
    Ok(())
}

// The native host uses exactly the same session API as the browser host.
// Keep this in the settings GPU suite so CI exercises actual modal composition.
#[cfg(all(feature = "inspection", not(target_arch = "wasm32")))]
mod inspection_session {
    use super::{click, editor, fonts, overlay_position};
    use std::num::NonZeroU32;
    use yarugc::{
        AlphaMode, Compositor, Surface,
        imaging::texture_render::Backend,
        inspection::{InspectionNavigation, InspectionOutput, InspectionSession, NavigationEffect},
        settings::{Code, SettingsOverlay, SettingsTheme},
        ui::{
            core::{
                PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo,
                PointerScrollEvent, PointerState, PointerType, ScrollDelta,
                keyboard::{KeyState, KeyboardEvent},
            },
            dpi::PhysicalPosition,
        },
    };
    use yarugc_engine::{
        gpu_work::{GpuContext, Recording},
        graphics::{GraphicsSettings, Reconstruction},
        inspection::{
            Camera, ComparisonLayout, ComparisonScene, ComparisonStyle, InspectionHit, Orientation,
            PanelSelection, PendingComparisonPick, PickOutcome,
        },
    };

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    const OUTPUT: InspectionOutput = InspectionOutput {
        extent: [1024, 960],
        scale: 1.25,
    };
    const TRIANGLE: [f32; 18] = [
        -0.85, 0., -0.55, 0., 1., 0., -0.15, 0., -0.55, 0., 1., 0., -0.5, 0., 0.55, 0., 1., 0.,
    ];
    const PIXEL: [f64; 2] = [272., 576.];

    struct Probe {
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        target: Surface,
        session: InspectionSession,
        navigation: InspectionNavigation,
        ssaa: PhysicalPosition<f64>,
        apply: PhysicalPosition<f64>,
    }

    impl Probe {
        fn new() -> Result<Self> {
            let instance = wgpu::Instance::default();
            let adapter = pollster::block_on(
                instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
            )?;
            let (device, queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
            let format = wgpu::TextureFormat::Rgba8Unorm;
            let target = Compositor::new(&device, format)
                .create_surface(OUTPUT.extent, AlphaMode::Premultiplied)
                .ok_or("invalid inspection test target")?;
            let layout = ComparisonLayout::new(OUTPUT.extent, 1, PanelSelection::All)?;
            let scene = ComparisonScene::new(
                &device,
                format,
                GraphicsSettings::default(),
                layout,
                ComparisonStyle::default(),
            )?;
            let mut overlay = SettingsOverlay::new(
                &device,
                format,
                Backend::Vello,
                editor(),
                SettingsTheme::default(),
                fonts(),
            )?;
            overlay.resize(OUTPUT.extent, OUTPUT.scale);
            let origin = [137., 55.];
            let ssaa = overlay_position(&mut overlay, "SSAA", origin, OUTPUT.scale)?;
            // Read the real retained layout in the staged state; the controls
            // below SSAA may move when its scale options become visible.
            click(overlay.window(), "SSAA")?;
            let apply = overlay_position(&mut overlay, "Apply", origin, OUTPUT.scale)?;
            click(overlay.window(), "Revert")?;
            let mut session = InspectionSession::new(scene, overlay)?;
            let mut navigation = InspectionNavigation::new(NonZeroU32::MIN);
            session.set_mesh(&device, &mut navigation, 0, &TRIANGLE, &[31], 64)?;
            navigation.set_camera(Camera {
                yaw: 0.,
                pitch: 0.,
                zoom: 1.,
                ..Camera::default()
            })?;
            Ok(Self {
                adapter,
                device,
                queue,
                target,
                session,
                navigation,
                ssaa,
                apply,
            })
        }

        fn recording(&self) -> Recording {
            Recording::new(
                self.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
            )
        }

        fn present(&mut self, output: InspectionOutput) -> Result<()> {
            assert!(
                self.session
                    .prepare(&self.device, &mut self.navigation, output)?,
                "valid host geometry must prepare"
            );
            let mut recording = self.recording();
            let frame = self.session.encode(
                &self.adapter,
                GpuContext {
                    device: &self.device,
                    queue: &self.queue,
                },
                &self.navigation,
                &mut recording,
                self.target.view(),
            )?;
            let _ = recording.submit(&self.queue)?;
            assert!(
                !frame.mark_presented()?,
                "native and supersampled modes do not settle"
            );
            Ok(())
        }

        fn pointer(&mut self, point: [f64; 2], pressed: bool) -> NavigationEffect {
            let event = PointerButtonEvent {
                pointer: PointerInfo {
                    pointer_id: Some(PointerId::PRIMARY),
                    pointer_type: PointerType::Mouse,
                    persistent_device_id: None,
                },
                button: Some(PointerButton::Primary),
                state: PointerState {
                    position: PhysicalPosition::new(point[0], point[1]),
                    scale_factor: OUTPUT.scale,
                    count: 1,
                    buttons: if pressed {
                        PointerButton::Primary.into()
                    } else {
                        yarugc_ui_core::core::pointer::PointerButtons::new()
                    },
                    ..PointerState::default()
                },
            };
            self.session.pointer(
                &mut self.navigation,
                OUTPUT.extent,
                if pressed {
                    PointerEvent::Down(event)
                } else {
                    PointerEvent::Up(event)
                },
            )
        }

        fn scroll(&mut self, point: [f64; 2], delta: f64) -> NavigationEffect {
            self.session.pointer(
                &mut self.navigation,
                OUTPUT.extent,
                PointerEvent::Scroll(PointerScrollEvent {
                    pointer: PointerInfo {
                        pointer_id: Some(PointerId::PRIMARY),
                        pointer_type: PointerType::Mouse,
                        persistent_device_id: None,
                    },
                    state: PointerState {
                        position: PhysicalPosition::new(point[0], point[1]),
                        scale_factor: OUTPUT.scale,
                        ..PointerState::default()
                    },
                    delta: ScrollDelta::PixelDelta(PhysicalPosition::new(0., delta)),
                }),
            )
        }

        fn click(&mut self, point: [f64; 2]) -> NavigationEffect {
            let _ = self.pointer(point, true);
            self.pointer(point, false)
        }

        fn pick(&mut self, point: [f64; 2]) -> Result<Option<PendingComparisonPick>> {
            self.session.request_pick(
                GpuContext {
                    device: &self.device,
                    queue: &self.queue,
                },
                point,
            )
        }

        fn finish(&self, mut pending: PendingComparisonPick) -> Result<PickOutcome> {
            self.device.poll(wgpu::PollType::wait_indefinitely())?;
            pending
                .try_take()?
                .ok_or_else(|| "GPU pick did not complete".into())
        }
    }

    #[test]
    #[ignore = "requires a working wgpu adapter"]
    fn native_session_publication_modal_routing_and_settings() -> Result<()> {
        let mut probe = Probe::new()?;
        exercise_publication(&mut probe)?;
        exercise_modal_settings(&mut probe)?;
        exercise_mesh_replacement(&mut probe)?;
        exercise_navigation_during_replacement(&mut probe)?;
        exercise_resize_and_orientation(&mut probe)
    }

    fn exercise_mesh_replacement(probe: &mut Probe) -> Result<()> {
        let _ = probe.pointer(PIXEL, true);
        assert!(
            probe.navigation.dragging(),
            "visible model owns a pressed contact"
        );
        let revision = probe.navigation.input_revision();
        assert!(
            probe
                .session
                .set_mesh(&probe.device, &mut probe.navigation, 0, &TRIANGLE, &[], 64)
                .is_err(),
            "invalid replacement is rejected transactionally"
        );
        assert_eq!(
            probe.navigation.input_revision(),
            revision,
            "rejected replacement preserves input ownership"
        );
        assert_eq!(
            probe.pointer(PIXEL, false),
            NavigationEffect::Pick(PIXEL),
            "rejected replacement preserves the gesture"
        );
        let _ = probe.pointer(PIXEL, true);
        let pending = probe.pick(PIXEL)?.ok_or("pending pick on original mesh")?;
        probe.session.set_mesh(
            &probe.device,
            &mut probe.navigation,
            0,
            &TRIANGLE,
            &[32],
            64,
        )?;
        assert_ne!(
            probe.navigation.input_revision(),
            revision,
            "successful replacement retires host contacts"
        );
        assert!(
            !probe.navigation.dragging(),
            "successful replacement cancels capture immediately"
        );
        assert_eq!(
            probe.finish(pending)?,
            PickOutcome::Superseded,
            "mesh replacement supersedes original picks"
        );
        // Even if the replacement has been presented before release, the
        // old contact cannot select a group in the new model.
        probe.present(OUTPUT)?;
        assert!(
            !probe.navigation.dragging(),
            "replacement frame cancels captured gesture"
        );
        assert_eq!(
            probe.pointer(PIXEL, false),
            NavigationEffect::None,
            "original release cannot select replacement geometry"
        );
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::Pick(PIXEL),
            "a new gesture can select the replacement"
        );
        let pending = probe.pick(PIXEL)?.ok_or("replacement geometry pick")?;
        assert_eq!(
            probe.finish(pending)?,
            PickOutcome::Hit(InspectionHit { slot: 0, group: 32 }),
            "new gesture resolves the new group"
        );
        Ok(())
    }

    fn exercise_navigation_during_replacement(probe: &mut Probe) -> Result<()> {
        let initial = probe.navigation.camera();
        let _ = probe.pointer(PIXEL, true);
        let pending = probe.pick(PIXEL)?.ok_or("pending pick on original mesh")?;
        probe.session.set_mesh(
            &probe.device,
            &mut probe.navigation,
            0,
            &TRIANGLE,
            &[31],
            64,
        )?;
        assert_eq!(
            probe.scroll(PIXEL, 120.),
            NavigationEffect::Redraw,
            "scroll navigates while replacement is unpublished"
        );
        assert!(
            probe.navigation.camera().zoom > initial.zoom,
            "zoom increases before replacement presentation"
        );
        assert!(
            !probe.navigation.dragging(),
            "mesh replacement cancels drag capture"
        );
        assert_eq!(
            probe.pointer(PIXEL, false),
            NavigationEffect::None,
            "stale release cannot pick replacement"
        );
        assert!(
            probe.pick(PIXEL)?.is_none(),
            "unpublished mesh cannot be picked"
        );
        assert_eq!(
            probe.finish(pending)?,
            PickOutcome::Superseded,
            "pending original pick is superseded"
        );
        let zoomed = probe.navigation.camera();
        probe.session.set_mesh(
            &probe.device,
            &mut probe.navigation,
            0,
            &TRIANGLE,
            &[32],
            64,
        )?;
        assert_eq!(
            probe.scroll(PIXEL, 120.),
            NavigationEffect::Redraw,
            "scroll navigates across repeated replacements"
        );
        assert!(
            probe.navigation.camera().zoom > zoomed.zoom,
            "second unpublished replacement still accepts zoom"
        );
        assert_eq!(
            probe.scroll([-1., 0.], 120.),
            NavigationEffect::None,
            "outside viewport scroll is ignored"
        );
        let _ = probe.session.set_settings_open(&mut probe.navigation, true);
        let before = probe.navigation.camera();
        assert_eq!(
            probe.scroll(PIXEL, 120.),
            NavigationEffect::None,
            "unpresented modal blocks navigation"
        );
        assert_eq!(
            probe.navigation.camera(),
            before,
            "modal routing leaves camera unchanged"
        );
        let _ = probe
            .session
            .set_settings_open(&mut probe.navigation, false);
        assert_eq!(
            probe.scroll(PIXEL, 120.),
            NavigationEffect::None,
            "dismissed modal requires a new presentation"
        );
        probe.navigation.set_camera(initial)?;
        probe.present(OUTPUT)?;
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::Pick(PIXEL),
            "fresh presentation restores picking"
        );
        Ok(())
    }

    fn exercise_publication(probe: &mut Probe) -> Result<()> {
        assert_eq!(
            probe
                .session
                .take_settings_update()
                .map(|settings| settings.graphics),
            Some(GraphicsSettings::default()),
            "initial settings snapshot is published exactly once"
        );
        assert!(
            probe.session.take_settings_update().is_none(),
            "initial snapshot is consumed"
        );
        assert!(
            probe
                .session
                .prepare(&probe.device, &mut probe.navigation, OUTPUT)?,
            "valid geometry prepares"
        );
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::None,
            "prepared but undisplayed geometry cannot accept a click"
        );
        let mut recording = probe.recording();
        let frame = probe.session.encode(
            &probe.adapter,
            GpuContext {
                device: &probe.device,
                queue: &probe.queue,
            },
            &probe.navigation,
            &mut recording,
            probe.target.view(),
        )?;
        assert!(
            frame.mark_presented().is_err(),
            "an unsubmitted frame cannot publish input geometry"
        );
        drop(recording);
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::None,
            "abandoned recording must not enable picking"
        );

        probe.present(OUTPUT)?;
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::Pick(PIXEL),
            "displayed triangle is clickable"
        );
        let pending = probe.pick(PIXEL)?.ok_or("displayed triangle pick")?;
        assert_eq!(
            probe.finish(pending)?,
            PickOutcome::Hit(InspectionHit { slot: 0, group: 31 }),
            "native session picks the rendered triangle"
        );
        Ok(())
    }

    fn exercise_modal_settings(probe: &mut Probe) -> Result<()> {
        let pending = probe.pick(PIXEL)?.ok_or("pending geometry pick")?;
        assert!(
            probe.session.set_settings_open(&mut probe.navigation, true),
            "opening modal changes input owner"
        );
        assert_eq!(
            probe.finish(pending)?,
            PickOutcome::Superseded,
            "modal supersedes outstanding scene query"
        );
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::None,
            "undisplayed modal cannot receive clicks"
        );

        probe.present(OUTPUT)?;
        assert!(
            probe.pick(PIXEL)?.is_none(),
            "modal publication is not scene-pickable"
        );
        let camera = probe.navigation.camera();
        let ssaa = [probe.ssaa.x, probe.ssaa.y];
        let apply = [probe.apply.x, probe.apply.y];
        assert_eq!(
            probe.click(ssaa),
            NavigationEffect::Redraw,
            "settings consumes pointer events"
        );
        assert_eq!(
            probe.navigation.camera(),
            camera,
            "settings cannot orbit the model"
        );
        assert!(
            probe.session.take_settings_update().is_none(),
            "staging a choice does not publish settings"
        );
        let _ = probe.click(apply);
        probe.present(OUTPUT)?;
        assert_eq!(
            probe.session.graphics().reconstruction,
            Reconstruction::Supersample,
            "real modal Apply reconfigures comparison renderer"
        );
        assert_eq!(
            probe
                .session
                .take_settings_update()
                .map(|settings| settings.graphics.reconstruction),
            Some(Reconstruction::Supersample),
            "accepted settings are published"
        );

        let key = KeyboardEvent {
            code: Code::Escape,
            state: KeyState::Down,
            repeat: true,
            ..KeyboardEvent::default()
        };
        assert!(
            probe.session.keyboard(&mut probe.navigation, key).is_none(),
            "modal consumes repeat"
        );
        assert!(
            probe.session.settings_open(),
            "repeat Escape cannot close modal"
        );
        let key = KeyboardEvent {
            code: Code::Escape,
            state: KeyState::Down,
            ..KeyboardEvent::default()
        };
        assert!(
            probe.session.keyboard(&mut probe.navigation, key).is_none(),
            "dismissal does not leak a shortcut"
        );
        assert!(!probe.session.settings_open(), "fresh Escape closes modal");
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::None,
            "closing modal cannot click through before scene presentation"
        );
        probe.present(OUTPUT)?;
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::Pick(PIXEL),
            "scene input resumes after presentation"
        );
        Ok(())
    }

    fn exercise_resize_and_orientation(probe: &mut Probe) -> Result<()> {
        let _ = probe.pointer(PIXEL, true);
        assert!(
            probe.navigation.dragging(),
            "a displayed scene captures the initial press"
        );
        let resized = InspectionOutput {
            scale: 1.5,
            ..OUTPUT
        };
        assert!(
            probe
                .session
                .prepare(&probe.device, &mut probe.navigation, resized)?,
            "valid scale change prepares"
        );
        assert!(
            !probe.navigation.dragging(),
            "changing DPI cancels a held scene gesture"
        );
        assert_eq!(
            probe.pointer(PIXEL, false),
            NavigationEffect::None,
            "release after a scale change cannot pick stale geometry"
        );
        probe.present(resized)?;
        assert_eq!(
            probe.click(PIXEL),
            NavigationEffect::Pick(PIXEL),
            "the new geometry accepts input only after presentation"
        );
        let pending = probe.pick(PIXEL)?.ok_or("restored geometry pick")?;
        let orientation = Orientation::from_rows([[-1., 0., 0.], [0., -1., 0.], [0., 0., 1.]])?;
        probe
            .session
            .set_orientation(&mut probe.navigation, orientation)?;
        assert_eq!(
            probe.finish(pending)?,
            PickOutcome::Superseded,
            "model orientation change supersedes pick"
        );
        probe.navigation.fit();
        assert_eq!(
            probe.navigation.camera().orientation,
            orientation,
            "fit preserves shared model coordinate frame"
        );
        Ok(())
    }
}
