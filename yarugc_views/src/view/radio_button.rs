// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use crate::core::{MessageCtx, MessageResult, Mut, View, ViewMarker};
use crate::{Pod, ViewCtx};

use yarugc_widgets::core::ArcStr;
use yarugc_widgets::widgets::{self, RadioButtonSelected};

/// An element which can be in checked and unchecked state.
///
/// # Example
/// ```ignore
/// use yarugc_app::view::{flex_row, radio_button};
///
/// #[derive(Debug, PartialEq, Eq)]
/// enum Fruit {
///     Banana,
///     Apple,
///     Lime,
/// }
///
/// struct State {
///     fruit: Fruit,
/// }
///
/// // ...
///
/// flex_row((
///     radio_button("Banana", app_state.fruit == Fruit::Banana, |app_state: &mut State| {
///         app_state.fruit = Fruit::Banana;
///     }),
///     radio_button("Apple", app_state.fruit == Fruit::Apple, |app_state: &mut State| {
///         app_state.fruit = Fruit::Apple;
///     }),
///     radio_button("Lime", app_state.fruit == Fruit::Lime, |app_state: &mut State| {
///         app_state.fruit = Fruit::Lime;
///     }),
/// ))
/// ```
pub fn radio_button<F, State, Action>(
    label: impl Into<ArcStr>,
    checked: bool,
    callback: F,
) -> RadioButton<F>
where
    F: Fn(&mut State) -> Action + Send + 'static,
{
    RadioButton {
        label: label.into(),
        callback,
        checked,
        disabled: false,
    }
}

/// The [`View`] created by [`radio_button`] from a `label`, a bool value and a callback.
///
/// See `radio_button` documentation for more context.
#[must_use = "View values do nothing until mounted in a view tree."]
pub struct RadioButton<F> {
    label: ArcStr,
    checked: bool,
    callback: F,
    disabled: bool,
}

impl<F> std::fmt::Debug for RadioButton<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RadioButton")
            .field("label_bytes", &self.label.len())
            .field("callback_type", &std::any::type_name::<F>())
            .field("checked", &self.checked)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

impl<F> RadioButton<F> {
    /// Set the disabled state of the widget.
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl<F> ViewMarker for RadioButton<F> {}
impl<F, State, Action> View<State, Action, ViewCtx> for RadioButton<F>
where
    State: 'static,
    Action: 'static,
    F: Fn(&mut State) -> Action + Send + Sync + 'static,
{
    type Element = Pod<widgets::RadioButton>;
    type ViewState = ();

    fn build(&self, ctx: &mut ViewCtx, _: &mut State) -> (Self::Element, Self::ViewState) {
        let element = ctx.with_action_widget({
            let mut pod = Pod::new(widgets::RadioButton::new(self.checked, self.label.clone()));
            pod.new_widget.options.disabled = self.disabled;
            pod
        });
        (element, ())
    }

    fn rebuild(
        &self,
        prev: &Self,
        (): &mut Self::ViewState,
        _ctx: &mut ViewCtx,
        mut element: Mut<'_, Self::Element>,
        _: &mut State,
    ) {
        if prev.disabled != self.disabled {
            element.ctx.set_disabled(self.disabled);
        }
        if prev.label != self.label {
            widgets::RadioButton::set_text(&mut element, self.label.clone());
        }
        if element.widget.is_checked() != self.checked {
            widgets::RadioButton::set_checked(&mut element, self.checked);
        }
    }

    fn teardown(
        &self,
        (): &mut Self::ViewState,
        ctx: &mut ViewCtx,
        element: Mut<'_, Self::Element>,
    ) {
        ctx.teardown_action_source(element.ctx.widget_id());
    }

    fn message(
        &self,
        (): &mut Self::ViewState,
        message: &mut MessageCtx,
        element: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) -> MessageResult<Action> {
        if !message.remaining_path().is_empty() {
            return MessageResult::Stale;
        }
        if element.ctx.is_disabled() || element.ctx.is_stashed() {
            return MessageResult::Stale;
        }
        if message.take_message::<RadioButtonSelected>().is_some() {
            MessageResult::Action((self.callback)(app_state))
        } else {
            tracing::error!("Wrong message type in RadioButton::message, got {message:?}.");
            MessageResult::Stale
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{DynMessage, Environment, ViewId};
    use crate::test_support::{render_root, view_context};

    #[test]
    fn leaf_actions_require_a_fully_consumed_route() {
        let view = radio_button("choice", false, |count: &mut usize| *count += 1);
        let mut count = 0;
        let (pod, ()) = view.build(&mut view_context(), &mut count);
        let (mut root, _receive) = render_root(pod.new_widget, (100, 30));
        root.edit_base_layer(|mut element: yarugc_widgets::core::WidgetMut<'_, widgets::RadioButton>| {
            let mut invalid = MessageCtx::new(
                Environment::default(), vec![ViewId::new(1)], DynMessage::new(RadioButtonSelected)
            );
            let result = view.message(&mut (), &mut invalid, element.reborrow_mut(), &mut count);
            assert!(matches!(result, MessageResult::Stale), "leaf must reject a path intended for a child");
            assert_eq!(count, 0, "malformed route cannot invoke the callback");
            let mut valid = MessageCtx::new(Environment::default(), Vec::new(), DynMessage::new(RadioButtonSelected));
            let result = view.message(&mut (), &mut valid, element, &mut count);
            assert!(matches!(result, MessageResult::Action(())), "fully routed selection is still delivered");
            assert_eq!(count, 1, "valid selection invokes the callback once");
        }).unwrap();
    }
}
