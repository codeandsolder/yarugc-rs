// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Settings controls exercise the real retained widget action routing.
#![cfg(feature = "settings")]

use std::sync::Arc;

use masonry::accesskit::{Action, ActionRequest, TreeId};
use masonry::widgets::{Button, Label, RadioButton};
use masonry_core::app::{RenderDiagnostics, RenderRootOptions, WindowSizePolicy};
use masonry_core::core::{Widget, WidgetId, WidgetRef};
use masonry_core::dpi::PhysicalSize;
use masonry_core::parley::fontique::{FallbackKey, Script};
use masonry_core::peniko::Blob;
use yarugc::settings::{
    Binding, GraphicsCapabilities, Reconstruction, Settings, SettingsEditor, SettingsTheme,
    SettingsWindow,
};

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

fn click(window: &mut SettingsWindow, caption: &str) {
    let root = window.window().root();
    let _ = root.redraw();
    let id = button(root.get_widget(root.content_root_id()).unwrap(), caption)
        .unwrap_or_else(|| panic!("button not found: {caption}"));
    root.handle_access_event(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: id.into(),
        data: None,
    });
    window.sync_actions();
}

#[test]
fn widget_actions_stage_and_apply_settings() {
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
    let mut font_context = masonry_core::app::empty_font_context();
    let font: &[u8] =
        include_bytes!("../../masonry_testing/resources/fonts/roboto/Roboto-Regular.ttf");
    let families = font_context
        .collection
        .register_fonts(Blob::new(Arc::new(font)), None);
    font_context.collection.append_fallbacks(
        FallbackKey::new(Script::from_bytes(*b"Latn"), None),
        families.iter().map(|(family, _)| *family),
    );
    let mut window = SettingsWindow::new(
        SettingsEditor::new(defaults.clone(), defaults, capabilities),
        SettingsTheme::default(),
        RenderRootOptions {
            default_properties: Arc::new(masonry::theme::default_property_set()),
            diagnostics: RenderDiagnostics::default(),
            font_context,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(720, 640),
            scale_factor: 1.0,
        },
        |_| {},
    );
    click(&mut window, "SSAA");
    assert_eq!(
        window.editor().draft().graphics.reconstruction,
        Reconstruction::Supersample
    );
    assert_eq!(
        window.editor().applied().graphics.reconstruction,
        Reconstruction::Native
    );
    click(&mut window, "Apply");
    window.apply_pending(|_| Err("simulated failure".into()));
    assert!(window.editor().dirty());
    click(&mut window, "Apply");
    window.apply_pending(|_| Ok(()));
    assert!(!window.editor().dirty());
    click(&mut window, "Key bindings");
    click(&mut window, "Unbound");
    click(&mut window, "Graphics");
    click(&mut window, "Restore defaults");
    assert_eq!(
        window.editor().draft().graphics.reconstruction,
        Reconstruction::Native
    );
    click(&mut window, "Revert");
    assert!(!window.editor().dirty());
}
