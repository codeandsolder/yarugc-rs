// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::marker::PhantomData;

use yarugc_widgets::core::ArcStr;
use yarugc_widgets::widgets;

use crate::core::{MessageCtx, MessageResult, Mut, View, ViewMarker};
use crate::{Pod, ViewCtx, WidgetView};

/// A non-interactive badge (pill) widget that hosts a single child.
pub fn badge<State, Action, V>(child: V) -> Badge<V, State, Action>
where
    State: 'static,
    Action: 'static,
    V: WidgetView<State, Action>,
{
    Badge {
        child,
        phantom: PhantomData,
    }
}

/// A badge containing a styled text label.
pub fn badge_text(text: impl Into<ArcStr>) -> BadgeText {
    BadgeText {
        label: widgets::BadgeLabel::Text(text.into()),
    }
}

/// A badge displaying a numeric count using an explicit overflow policy.
#[must_use = "Use the returned view."]
pub const fn badge_count(count: u32, overflow: widgets::BadgeCountOverflow) -> BadgeText {
    BadgeText {
        label: widgets::BadgeLabel::count(count, overflow),
    }
}

/// Like [`badge_count`], but returns `None` if `count == 0`.
#[must_use = "Use the returned value."]
pub const fn badge_count_nonzero(
    count: u32,
    overflow: widgets::BadgeCountOverflow,
) -> Option<BadgeText> {
    if count == 0 {
        None
    } else {
        Some(badge_count(count, overflow))
    }
}

/// The [`View`] created by [`badge`].
#[must_use = "View values do nothing until mounted in a view tree."]
pub struct Badge<V, State, Action = ()> {
    child: V,
    phantom: PhantomData<fn() -> (State, Action)>,
}

crate::core::impl_view_debug!(Badge<V, State, Action> {
    types { child_type: V }
    fields {  }
});

impl<V, State, Action> ViewMarker for Badge<V, State, Action> {}
impl<V, State, Action> View<State, Action, ViewCtx> for Badge<V, State, Action>
where
    State: 'static,
    Action: 'static,
    V: WidgetView<State, Action>,
{
    type Element = Pod<widgets::Badge>;
    type ViewState = V::ViewState;

    fn build(&self, ctx: &mut ViewCtx, app_state: &mut State) -> (Self::Element, Self::ViewState) {
        let (child, child_state) = self.child.build(ctx, app_state);
        (Pod::new(widgets::Badge::new(child.new_widget)), child_state)
    }

    single_child_view_lifecycle!(Badge, child, rebuild);
}

/// The [`View`] created by [`badge_text`] and [`badge_count`].
#[must_use = "View values do nothing until mounted in a view tree."]
#[derive(Debug)]
pub struct BadgeText {
    label: widgets::BadgeLabel,
}

impl ViewMarker for BadgeText {}
impl<State: 'static, Action> View<State, Action, ViewCtx> for BadgeText {
    type Element = Pod<widgets::Badge>;
    type ViewState = ();

    fn build(&self, _ctx: &mut ViewCtx, _: &mut State) -> (Self::Element, Self::ViewState) {
        (Pod::new(widgets::Badge::with_text(self.label.text())), ())
    }

    fn rebuild(
        &self,
        prev: &Self,
        (): &mut Self::ViewState,
        _ctx: &mut ViewCtx,
        mut element: Mut<'_, Self::Element>,
        _: &mut State,
    ) {
        if prev.label != self.label {
            let Some(mut label) = widgets::Badge::child_mut::<widgets::Label>(&mut element) else {
                return;
            };
            widgets::Label::set_text(&mut label, self.label.text());
        }
    }

    fn teardown(
        &self,
        (): &mut Self::ViewState,
        _ctx: &mut ViewCtx,
        _element: Mut<'_, Self::Element>,
    ) {
    }

    fn message(
        &self,
        (): &mut Self::ViewState,
        message: &mut MessageCtx,
        _element: Mut<'_, Self::Element>,
        _app_state: &mut State,
    ) -> MessageResult<Action> {
        tracing::error!(
            ?message,
            "Message arrived in BadgeText::message, but BadgeText doesn't consume any messages, this is a bug"
        );
        MessageResult::Stale
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{render_root, view_context};
    use widgets::BadgeCountOverflow;

    #[test]
    fn badge_text_and_count_share_retained_label() {
        let mut ctx = view_context();
        let initial = badge_count(100, BadgeCountOverflow::default());
        let (pod, mut state) =
            <BadgeText as View<(), (), ViewCtx>>::build(&initial, &mut ctx, &mut ());
        let id = pod.new_widget.id();
        let (mut root, _) = render_root(pod.new_widget, (120, 60));
        let current = |root: &yarugc_widgets::app::RenderRoot| {
            let badge = root.get_widget(id).unwrap();
            let children = badge.children();
            let child = children[0].downcast::<widgets::Label>().unwrap();
            (child.id(), child.text().clone())
        };
        let (label_id, original_text) = current(&root);
        assert_eq!(original_text.as_ref(), "99+", "initial overflow");
        let mut previous = initial;
        for (updated, expected) in [
            (badge_count(101, BadgeCountOverflow::default()), "99+"),
            (badge_count(101, BadgeCountOverflow::Exact), "101"),
            (badge_count(2, BadgeCountOverflow::default()), "2"),
            (badge_text("New"), "New"),
        ] {
            root.edit_base_layer(|element| {
                <BadgeText as View<(), (), ViewCtx>>::rebuild(
                    &updated,
                    &previous,
                    &mut state,
                    &mut ctx,
                    element,
                    &mut (),
                );
            })
            .unwrap();
            let (current_id, text) = current(&root);
            assert_eq!(current_id, label_id, "updates retain the original label");
            assert_eq!(text.as_ref(), expected, "visible text");
            if expected == "99+" {
                assert!(
                    std::sync::Arc::ptr_eq(&original_text, &text),
                    "unchanged capped count retains text allocation"
                );
            }
            previous = updated;
        }
        assert!(
            badge_count_nonzero(0, BadgeCountOverflow::Exact).is_none(),
            "zero count is hidden"
        );
    }
}
