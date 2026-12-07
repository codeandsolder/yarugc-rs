// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::app::RenderRoot;
use yarugc_widgets::widgets::Passthrough;

use crate::core::{MessageCtx, Mut, View, ViewElement, ViewMarker};
use crate::{AnyWidgetView, Pod, ViewCtx, WidgetView};

/// A view representing a Masonry [`RenderRoot`].
pub struct WidgetRoot<State: 'static> {
    /// The view generating the `RenderRoot`'s contents.
    pub(crate) root_widget_view: Box<AnyWidgetView<State, ()>>,
}

impl<State: 'static> std::fmt::Debug for WidgetRoot<State> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidgetRoot")
            .field("state_type", &std::any::type_name::<State>())
            .finish_non_exhaustive()
    }
}

type WidgetRootState = <Box<AnyWidgetView<(), ()>> as View<(), (), ViewCtx>>::ViewState;

/// A wrapper type around [`Passthrough`] for implementing [`ViewElement`].
#[derive(Debug)]
pub struct InitialRootWidget(pub Pod<Passthrough>);

impl ViewElement for InitialRootWidget {
    type Mut<'a> = &'a mut RenderRoot;
}

impl<State: 'static> WidgetRoot<State> {
    /// Create the view from the [`WidgetView`] representing its root widget.
    pub fn new(root_view: impl WidgetView<State>) -> Self {
        Self {
            root_widget_view: root_view.boxed(),
        }
    }
}

impl<State> ViewMarker for WidgetRoot<State> where State: 'static {}
impl<State> View<State, (), ViewCtx> for WidgetRoot<State> {
    type Element = InitialRootWidget;

    type ViewState = WidgetRootState;

    fn build(&self, ctx: &mut ViewCtx, app_state: &mut State) -> (Self::Element, Self::ViewState) {
        let (root_widget, view_state) = self.root_widget_view.build(ctx, app_state);
        (InitialRootWidget(root_widget), view_state)
    }

    fn rebuild(
        &self,
        prev: &Self,
        root_widget_view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        render_root: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) {
        let mut root_id = None;
        let _ = render_root.edit_content_root(
            |mut root: yarugc_widgets::core::WidgetMut<'_, Passthrough>| {
                ctx.reset_changed_props();
                ctx.reset_changed_transforms();
                self.root_widget_view.rebuild(
                    &prev.root_widget_view,
                    root_widget_view_state,
                    ctx,
                    root.reborrow_mut(),
                    app_state,
                );
                root_id = Some(root.widget.inner_id());
            },
        );
        render_root.set_focus_fallback(root_id);
        if cfg!(debug_assertions) && !render_root.needs_rewrite_passes() {
            tracing::debug!("Widget tree didn't change as result of rebuild");
        }
    }

    fn teardown(
        &self,
        view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        render_root: Mut<'_, Self::Element>,
    ) {
        let _ = render_root.edit_content_root(|root| {
            self.root_widget_view.teardown(view_state, ctx, root);
        });
    }

    fn message(
        &self,
        view_state: &mut Self::ViewState,
        message: &mut MessageCtx,
        render_root: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) -> yarugc_view_core::MessageResult<()> {
        render_root
            .edit_content_root(|root| {
                self.root_widget_view
                    .message(view_state, message, root, app_state)
            })
            .unwrap_or(yarugc_view_core::MessageResult::Stale)
    }
}
