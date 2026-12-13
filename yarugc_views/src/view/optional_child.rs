// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::core::{FromDynWidget, NewWidget, Widget, WidgetMut};
use yarugc_widgets::widgets;

use crate::core::{MessageCtx, MessageResult, OptionalRoute};
use crate::{ViewCtx, WidgetView};

/// State for a dynamically present child, including its incarnation in the routing path.
pub struct OptionalChildState<T>(OptionalRoute<T>);

impl<T> std::fmt::Debug for OptionalChildState<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

pub(super) trait OptionalChildParent: Widget + FromDynWidget {
    fn get<'a, W: Widget + FromDynWidget + ?Sized>(
        element: &'a mut WidgetMut<'_, Self>,
    ) -> Option<WidgetMut<'a, W>>;
    fn set(element: &mut WidgetMut<'_, Self>, child: NewWidget<dyn Widget>);
    fn clear(element: &mut WidgetMut<'_, Self>);
}

macro_rules! impl_optional_parent {
    ($parent:ty, $get:ident, $set:ident, $clear:ident) => {
        impl OptionalChildParent for $parent {
            fn get<'a, W: Widget + FromDynWidget + ?Sized>(
                element: &'a mut WidgetMut<'_, Self>,
            ) -> Option<WidgetMut<'a, W>> {
                Self::$get(element)
            }

            fn set(element: &mut WidgetMut<'_, Self>, child: NewWidget<dyn Widget>) {
                Self::$set(element, child);
            }

            fn clear(element: &mut WidgetMut<'_, Self>) {
                Self::$clear(element);
            }
        }
    };
}

impl_optional_parent!(widgets::Badged, badge_mut, set_badge, clear_badge);
impl_optional_parent!(widgets::Divider, content_mut, set_content, clear_content);

impl<T> OptionalChildState<T> {
    pub(super) fn build<State: 'static, Action, V: WidgetView<State, Action, ViewState = T>>(
        view: Option<&V>,
        ctx: &mut ViewCtx,
        app_state: &mut State,
    ) -> (Option<NewWidget<dyn Widget>>, Self) {
        let mut this = Self(OptionalRoute::empty());
        let child = view.map(|view| this.build_child(view, ctx, app_state));
        (child, this)
    }

    fn build_child<State: 'static, Action, V: WidgetView<State, Action, ViewState = T>>(
        &mut self,
        view: &V,
        ctx: &mut ViewCtx,
        app_state: &mut State,
    ) -> NewWidget<dyn Widget> {
        self.0.mount(ctx, |ctx| {
            let (child, state) = view.build(ctx, app_state);
            (child.new_widget.erased(), state)
        })
    }

    pub(super) fn rebuild<State: 'static, Action, V, P>(
        &mut self,
        view: Option<&V>,
        prev: Option<&V>,
        ctx: &mut ViewCtx,
        element: &mut WidgetMut<'_, P>,
        app_state: &mut State,
    ) where
        V: WidgetView<State, Action, ViewState = T>,
        P: OptionalChildParent,
    {
        if let (Some(view), Some(prev)) = (view, prev)
            && let Some(child) = P::get(element)
            && self.0.update(ctx, |ctx, state| {
                view.rebuild(prev, state, ctx, child, app_state);
            })
        {
            return;
        }

        if self.0.is_mounted() {
            self.teardown(prev, ctx, element);
            P::clear(element);
        }
        if let Some(view) = view {
            let child = self.build_child(view, ctx, app_state);
            P::set(element, child);
        }
    }

    pub(super) fn teardown<State: 'static, Action, V, P>(
        &mut self,
        view: Option<&V>,
        ctx: &mut ViewCtx,
        element: &mut WidgetMut<'_, P>,
    ) where
        V: WidgetView<State, Action, ViewState = T>,
        P: OptionalChildParent,
    {
        self.0.retire(ctx, |ctx, state| {
            if let (Some(view), Some(child)) = (view, P::get(element)) {
                view.teardown(state, ctx, child);
            } else {
                ctx.remove_action_sources_under_current_path();
            }
        });
    }

    pub(super) fn message<State: 'static, Action, V, P>(
        &mut self,
        view: Option<&V>,
        message: &mut MessageCtx,
        element: &mut WidgetMut<'_, P>,
        app_state: &mut State,
    ) -> MessageResult<Action>
    where
        V: WidgetView<State, Action, ViewState = T>,
        P: OptionalChildParent,
    {
        let Some(state) = self.0.route(message) else {
            return MessageResult::Stale;
        };
        let (Some(view), Some(child)) = (view, P::get(element)) else {
            return MessageResult::Stale;
        };
        view.message(state, message, child, app_state)
    }
}

#[cfg(test)]
mod tests {
    use yarugc_widgets::kurbo::Axis;
    use yarugc_widgets::widgets::{ButtonPress, Divider};

    use crate::core::{DynMessage, Environment};
    use crate::test_support::{render_root, view_context};
    use crate::view::{button, spinner};

    use super::*;

    #[test]
    fn replacing_optional_child_rejects_old_messages_and_cleans_routing() {
        let mut ctx = view_context();
        let view = button(spinner(), |count: &mut usize| *count += 1);
        let mut count = 0;
        let (child, mut state) = OptionalChildState::build(Some(&view), &mut ctx, &mut count);
        let child = child.unwrap();
        let old_id = child.id();
        let old_path = ctx.get_id_path(old_id).unwrap().clone();
        let (mut root, _receive) = render_root(
            NewWidget::new(Divider::new(Axis::Horizontal).content(child)),
            (100, 100),
        );
        let send = |path| {
            MessageCtx::new(
                Environment::default(),
                path,
                DynMessage::new(ButtonPress { button: None }),
            )
        };

        root.edit_base_layer(|mut element: WidgetMut<'_, Divider>| {
            state.rebuild(None, Some(&view), &mut ctx, &mut element, &mut count);
        })
        .unwrap();
        assert!(
            ctx.get_id_path(old_id).is_none(),
            "removed child must not retain its action route"
        );
        root.edit_base_layer(|mut element: WidgetMut<'_, Divider>| {
            state.rebuild(Some(&view), None, &mut ctx, &mut element, &mut count);
        })
        .unwrap();

        let new_id = root
            .edit_base_layer(|mut element: WidgetMut<'_, Divider>| {
                Divider::content_mut::<dyn Widget>(&mut element)
                    .unwrap()
                    .ctx
                    .widget_id()
            })
            .unwrap();
        let new_path = ctx.get_id_path(new_id).unwrap().clone();
        assert_ne!(
            old_path, new_path,
            "recreated child must have a new routing generation"
        );

        root.edit_base_layer(|mut element: WidgetMut<'_, Divider>| {
            assert!(
                matches!(
                    state.message(Some(&view), &mut send(old_path), &mut element, &mut count),
                    MessageResult::Stale
                ),
                "an old asynchronous message must not reach the new child"
            );
            assert_eq!(
                count, 0,
                "old generation must not invoke the current child callback"
            );
            assert!(
                matches!(
                    state.message(Some(&view), &mut send(new_path), &mut element, &mut count),
                    MessageResult::Action(())
                ),
                "the current generation must still receive actions"
            );
            assert_eq!(
                count, 1,
                "current generation invokes the callback exactly once"
            );
        })
        .unwrap();
    }
}
