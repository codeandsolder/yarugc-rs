// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use crate::core::{ProxyError, RawProxy, SendMessage, ViewId};

#[derive(Debug)]
pub(crate) struct ClosedProxy;

impl RawProxy for ClosedProxy {
    fn send_message(&self, _: Arc<[ViewId]>, message: SendMessage) -> Result<(), ProxyError> {
        Err(ProxyError::DriverFinished(message))
    }

    fn dyn_debug(&self) -> &dyn std::fmt::Debug {
        self
    }
}

pub(crate) fn view_context() -> crate::ViewCtx {
    crate::ViewCtx::new(Arc::new(ClosedProxy))
}

pub(crate) fn render_root(
    widget: yarugc_widgets::core::NewWidget<impl yarugc_widgets::core::Widget + ?Sized>,
    size: (u32, u32),
) -> (
    yarugc_widgets::app::RenderRoot,
    std::sync::mpsc::Receiver<yarugc_widgets::app::RenderRootSignal>,
) {
    use yarugc_widgets::app::{RenderDiagnostics, RenderRoot, RenderRootOptions, WindowSizePolicy};
    let (send, receive) = std::sync::mpsc::channel();
    let root = RenderRoot::new(
        widget,
        move |signal| {
            let _ = send.send(signal);
        },
        RenderRootOptions {
            default_properties: Arc::new(yarugc_widgets::theme::default_property_set()),
            diagnostics: RenderDiagnostics::default(),
            font_context: yarugc_widgets::app::empty_font_context(),
            size_policy: WindowSizePolicy::User,
            size: size.into(),
            scale_factor: 1.0,
        },
    );
    (root, receive)
}

#[test]
fn view_diagnostics_support_opaque_app_state_and_callbacks() {
    struct AppState {
        value: bool,
    }

    let view = crate::view::checkbox("Toggle", false, |state: &mut AppState, value| {
        state.value = value;
    });
    let debug = format!("{view:?}");
    assert!(debug.contains("checked: false"), "show view configuration");
    assert!(
        debug.contains("callback_type:"),
        "identify opaque callbacks"
    );
    let button = crate::view::button(crate::view::label("Toggle"), |state: &mut AppState| {
        state.value = !state.value;
    });
    assert!(
        format!("{button:?}").contains("child_type:"),
        "identify opaque children"
    );

    let text = crate::view::text_input("sample text".to_owned(), |_: &mut AppState, _: String| {});
    let debug = format!("{text:?}");
    assert!(
        debug.contains("contents_bytes: 11"),
        "show editable text size"
    );
    assert!(
        !debug.contains("sample text"),
        "do not dump editable content"
    );
}

#[test]
fn view_context_debug_reports_routing_and_change_counts() {
    let mut ctx = view_context();
    let widget =
        yarugc_widgets::core::NewWidget::new(yarugc_widgets::widgets::SizedBox::empty()).id();
    ctx.record_action_source(widget);
    ctx.mark_transform_changed(widget);
    let debug = format!("{ctx:?}");
    assert!(
        debug.contains("action_sources: 1"),
        "show registered action routes"
    );
    assert!(
        debug.contains("changed_transforms: 1"),
        "show pending transform changes"
    );
}

#[test]
fn transformed_state_has_a_nameable_lifecycle_type() {
    use crate::core::View;

    let view = crate::view::transformed::<_, (), ()>(crate::view::label("child"));
    let (_, state): (_, crate::view::TransformedState<()>) =
        view.build(&mut view_context(), &mut ());
    assert!(
        format!("{state:?}").contains("previous_transform:"),
        "named retained state exposes transform diagnostics"
    );
}
