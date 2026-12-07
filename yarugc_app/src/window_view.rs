// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use yarugc_widgets::{core::DefaultProperties, theme::BACKGROUND_COLOR, util::debug_panic};
use yarugc_winit::app::{NewWindow, Window, WindowId};

use crate::core::{MessageCtx, Mut, View, ViewElement, ViewMarker};
use crate::{
    AnyWidgetView, Color, InitialRootWidget, ViewCtx, WidgetRoot, WidgetView, WindowOptions,
};

/// A view representing a window.
#[must_use = "Return the window view from the app logic."]
pub struct WindowView<State: 'static> {
    pub(crate) id: WindowId,
    pub(crate) options: WindowOptions<State>,
    pub(crate) widget_root: WidgetRoot<State>,
    /// The base color of the window.
    pub(crate) base_color: Option<Color>,
    /// Tree-wide default properties, applied on `Arc` identity change.
    pub(crate) default_properties: Option<Arc<DefaultProperties>>,
}

impl<State> std::fmt::Debug for WindowView<State> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowView")
            .field("id", &self.id)
            .field("options", &self.options)
            .field("base_color", &self.base_color)
            .field("has_default_properties", &self.default_properties.is_some())
            .finish_non_exhaustive()
    }
}

pub(crate) type WindowViewState = <Box<AnyWidgetView<(), ()>> as View<(), (), ViewCtx>>::ViewState;

/// A view representing a window.
///
/// `id` can be created using the [`WindowId::next()`] method and _must_ be the
/// same each frame for the same window. Usually it should be stored in app
/// state somewhere.
///
/// `title` initializes [`WindowOptions`].
pub fn window<V: WidgetView<State>, State: 'static>(
    id: WindowId,
    title: impl Into<String>,
    root_view: V,
) -> WindowView<State> {
    WindowView {
        id,
        options: WindowOptions::new(title),
        widget_root: WidgetRoot::new(root_view),
        base_color: None,
        default_properties: None,
    }
}

impl<State> WindowView<State> {
    /// Modify window options in-place.
    pub fn with_options(
        mut self,
        f: impl FnOnce(WindowOptions<State>) -> WindowOptions<State>,
    ) -> Self {
        self.options = f(self.options);
        self
    }

    /// Set base color of the window.
    ///
    /// This is [`yarugc_widgets::theme::BACKGROUND_COLOR`] by default.
    pub const fn with_base_color(mut self, color: Color) -> Self {
        self.base_color = Some(color);
        self
    }

    /// Set tree-wide default properties for runtime theme swaps.
    ///
    /// Applied on `Arc` identity change; cache the value so a new identity
    /// only appears when the theme actually changes.
    pub fn with_default_properties(mut self, default_properties: Arc<DefaultProperties>) -> Self {
        self.default_properties = Some(default_properties);
        self
    }
}

/// A newtype wrapper around [`NewWindow`] for implementing [`ViewElement`].
#[derive(Debug)]
pub struct PodWindow(pub NewWindow);

impl ViewElement for PodWindow {
    type Mut<'a> = &'a mut Window;
}

impl<State> ViewMarker for WindowView<State> where State: 'static {}

// TODO: Reconsider how this works.
// There are *reasonable* arguments for making this be `View<()>`, i.e. the root state is just another local.
impl<State> View<State, (), ViewCtx> for WindowView<State> {
    type Element = PodWindow;

    type ViewState = WindowViewState;

    fn build(&self, ctx: &mut ViewCtx, app_state: &mut State) -> (Self::Element, Self::ViewState) {
        let (InitialRootWidget(root_widget), view_state) = self.widget_root.build(ctx, app_state);
        let initial_attributes = self.options.build_initial_attrs();
        let base_color = self.base_color.unwrap_or_else(|| {
            debug_panic!("base_color should be set already in `ViewDriver::build_window`");
            BACKGROUND_COLOR
        });
        let mut window =
            NewWindow::new_with_id(self.id, initial_attributes, root_widget.new_widget.erased())
                .with_base_color(base_color)
                .with_decoration_mode(self.options.initial.decoration_mode)
                .with_diagnostics(self.options.diagnostics);
        if let Some(properties) = &self.default_properties {
            window = window.with_default_properties(properties.clone());
        }
        (PodWindow(window), view_state)
    }

    fn rebuild(
        &self,
        prev: &Self,
        root_widget_view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        window: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) {
        self.options.rebuild(&prev.options, window);
        if self.base_color != prev.base_color
            && let Some(base_color) = self.base_color
        {
            window.set_base_color(base_color);
        }

        let properties_changed = match (&prev.default_properties, &self.default_properties) {
            (Some(previous), Some(current)) => !Arc::ptr_eq(previous, current),
            (None, None) => false,
            _ => true,
        };
        if properties_changed {
            window.set_default_properties(self.default_properties.clone());
        }

        self.widget_root.rebuild(
            &prev.widget_root,
            root_widget_view_state,
            ctx,
            window.render_root(),
            app_state,
        );
    }

    fn teardown(
        &self,
        view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        window: Mut<'_, Self::Element>,
    ) {
        self.widget_root
            .teardown(view_state, ctx, window.render_root());
    }

    fn message(
        &self,
        view_state: &mut Self::ViewState,
        message: &mut MessageCtx,
        window: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) -> yarugc_view_core::MessageResult<()> {
        self.widget_root
            .message(view_state, message, window.render_root(), app_state)
    }
}

impl<State> WindowView<State>
where
    State: 'static,
{
    pub(crate) fn on_close(&self, state: &mut State) {
        if let Some(on_close) = &self.options.callbacks.on_close {
            on_close(state);
        }
    }
}
