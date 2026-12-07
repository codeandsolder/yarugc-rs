// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::marker::PhantomData;

use yarugc_widgets::core::{ArcStr, MutateCtx};
use yarugc_widgets::imaging::record::Scene;
use yarugc_widgets::kurbo::Size;
use yarugc_widgets::widgets::{self, CanvasAction};
pub use yarugc_widgets::widgets::CanvasInput;

use crate::core::{MessageCtx, MessageResult, Mut, View, ViewMarker};
use crate::{Pod, ViewCtx};

/// Access an `imaging` recording [`Scene`] within a canvas that fills its parent.
///
/// # Example
///
/// ```
/// # use yarugc_views as yarugc_app;
/// use yarugc_app::{view::canvas, yarugc_widgets::{palette, kurbo::{Rect, Size}, imaging::{Painter, record::Scene}}};
/// # use yarugc_app::WidgetView;
///
/// # fn fill_canvas<State: 'static>() -> impl WidgetView<State> {
/// let my_canvas = canvas(|_state: &mut State, _ctx, scene: &mut Scene, size: Size| {
///     let mut painter = Painter::new(scene);
///     // Drawing a simple rectangle that fills the canvas.
///     painter
///         .fill(Rect::new(0.0, 0.0, size.width, size.height), palette::css::AQUA)
///         .draw();
/// });
/// # my_canvas
/// # }
/// ```
pub fn canvas<State, F>(draw: F) -> Canvas<State, F>
where
    State: 'static,
    F: Fn(&mut State, &mut MutateCtx<'_>, &mut Scene, Size) + Send + Sync + 'static,
{
    Canvas {
        draw,
        alt_text: Option::default(),
        on_input: None,
        phantom: PhantomData,
    }
}

type InputHandler<State> = Box<dyn Fn(&mut State, CanvasInput) + Send + Sync>;

/// The [`View`] created by [`canvas`].
#[must_use = "View values do nothing until mounted in a view tree."]
pub struct Canvas<State, F> {
    draw: F,
    alt_text: Option<ArcStr>,
    on_input: Option<InputHandler<State>>,
    phantom: PhantomData<fn() -> State>,
}

impl<State, F> std::fmt::Debug for Canvas<State, F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Canvas")
            .field("draw_type", &std::any::type_name::<F>())
            .field("has_alt_text", &self.alt_text.is_some())
            .finish_non_exhaustive()
    }
}

impl<State, F> Canvas<State, F> {
    /// Handles click, drag and scroll gestures and requests a view rebuild.
    pub fn on_input(mut self, handler: impl Fn(&mut State, CanvasInput) + Send + Sync + 'static) -> Self {
        self.on_input = Some(Box::new(handler));
        self
    }

    /// Sets alt text for the contents of the canvas.
    ///
    /// Users are strongly encouraged to provide alt text for accessibility tools
    /// to use.
    pub fn alt_text(mut self, alt_text: impl Into<ArcStr>) -> Self {
        self.alt_text = Some(alt_text.into());
        self
    }
}

impl<State, F> ViewMarker for Canvas<State, F> {}

impl<State, Action, F> View<State, Action, ViewCtx> for Canvas<State, F>
where
    State: 'static,
    F: Fn(&mut State, &mut MutateCtx<'_>, &mut Scene, Size) + Send + Sync + 'static,
{
    type Element = Pod<widgets::Canvas>;
    type ViewState = ();

    fn build(&self, ctx: &mut ViewCtx, _: &mut State) -> (Self::Element, Self::ViewState) {
        (
            ctx.with_action_widget({
                let widget = self
                    .alt_text
                    .as_ref()
                    .map_or_else(widgets::Canvas::default, |alt_text| {
                        widgets::Canvas::default().with_alt_text(alt_text.clone())
                    });
                Pod::new(widget.interactive(self.on_input.is_some()))
            }),
            (),
        )
    }

    fn rebuild(
        &self,
        prev: &Self,
        (): &mut Self::ViewState,
        _ctx: &mut ViewCtx,
        mut element: Mut<'_, Self::Element>,
        state: &mut State,
    ) {
        if self.on_input.is_some() != prev.on_input.is_some() {
            widgets::Canvas::set_interactive(&mut element, self.on_input.is_some());
        }
        widgets::Canvas::update_scene(&mut element, |ctx, scene, size| {
            (self.draw)(state, ctx, scene, size);
        });
        if self.alt_text != prev.alt_text {
            widgets::Canvas::set_alt_text(&mut element, self.alt_text.clone());
        }
    }

    fn teardown(&self, (): &mut Self::ViewState, _: &mut ViewCtx, _: Mut<'_, Self::Element>) {}

    fn message(
        &self,
        (): &mut Self::ViewState,
        message: &mut MessageCtx,
        _element: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) -> MessageResult<Action> {
        if !message.remaining_path().is_empty() {
            return MessageResult::Stale;
        }
        match message.take_message::<CanvasAction>().map(|action| *action) {
            Some(CanvasAction::Resized(_)) => MessageResult::RequestRebuild,
            Some(CanvasAction::Input(input)) => {
                if let Some(handler) = &self.on_input {
                    handler(app_state, input);
                    MessageResult::RequestRebuild
                } else {
                    MessageResult::Stale
                }
            }
            None => {
                tracing::error!("Wrong message type in Canvas::message, got {message:?}.");
                MessageResult::Stale
            }
        }
    }
}
