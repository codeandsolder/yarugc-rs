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
use yarugc_ui_core::parley::fontique::{FallbackKey, Script};
use yarugc_ui_core::peniko::Blob;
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

fn fonts() -> yarugc_ui_core::parley::FontContext {
    let mut font_context = yarugc_ui_core::app::empty_font_context();
    let font: &[u8] =
        include_bytes!("../../yarugc_ui_testing/resources/fonts/roboto/Roboto-Regular.ttf");
    let families = font_context
        .collection
        .register_fonts(Blob::new(Arc::new(font)), None);
    font_context.collection.append_fallbacks(
        FallbackKey::new(Script::from_bytes(*b"Latn"), None),
        families.iter().map(|(family, _)| *family),
    );
    font_context
}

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
