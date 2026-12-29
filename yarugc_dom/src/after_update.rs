// Copyright 2023 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::marker::PhantomData;

use crate::core::{MessageCtx, MessageResult, Mut, View, ViewMarker};
use crate::{DomNode, DomView, PodFlags, ViewCtx};

trait Hook<State, N: DomNode> {
    fn after_update(
        &self,
        _building: bool,
        _state: &mut State,
        _node: &N,
        _props: &mut N::Props,
        _flags: &mut PodFlags,
    ) {
    }

    fn before_teardown(&self, _node: &N) {}
}

struct After<F, const BUILD: bool>(F);

impl<State, N: DomNode, F: Fn(&mut State, &N), const BUILD: bool> Hook<State, N>
    for After<F, BUILD>
{
    fn after_update(
        &self,
        building: bool,
        state: &mut State,
        node: &N,
        props: &mut N::Props,
        flags: &mut PodFlags,
    ) {
        if BUILD == building {
            node.apply_props(props, flags);
            (self.0)(state, node);
        }
    }
}

struct Before<F>(F);

impl<State, N: DomNode, F: Fn(&N)> Hook<State, N> for Before<F> {
    fn before_teardown(&self, node: &N) {
        (self.0)(node);
    }
}

struct Lifecycle<State, Action, E, H> {
    element: E,
    hook: H,
    phantom: PhantomData<fn() -> (State, Action)>,
}

crate::core::impl_view_debug!(Lifecycle<State, Action, E, H> {
    types { element_type: E, hook_type: H }
    fields { }
});

impl<State, Action, E, H> Lifecycle<State, Action, E, H> {
    const fn new(element: E, hook: H) -> Self {
        Self {
            element,
            hook,
            phantom: PhantomData,
        }
    }
}

/// Invokes the callback after the inner DOM node was created, with its
/// currently accumulated properties applied.
///
/// Outer modifiers may still add
/// more properties, and the node need not yet be attached to the document.
///
/// Direct DOM access is an escape hatch for operations not supported by the
/// retained view model, for example integration with JavaScript libraries.
pub fn after_build<State, Action, E, F>(
    element: E,
    callback: F,
) -> impl DomView<State, Action, DomNode = E::DomNode>
where
    State: 'static,
    Action: 'static,
    E: DomView<State, Action> + 'static,
    F: Fn(&mut State, &E::DomNode) + 'static,
{
    Lifecycle::new(element, After::<_, true>(callback))
}

/// Invokes the callback after the inner DOM node was rebuilt and its
/// currently accumulated properties applied. Memoization can skip rebuilds.
///
/// Direct DOM access is an escape hatch for operations not supported by the
/// retained view model.
pub fn after_rebuild<State, Action, E, F>(
    element: E,
    callback: F,
) -> impl DomView<State, Action, DomNode = E::DomNode>
where
    State: 'static,
    Action: 'static,
    E: DomView<State, Action> + 'static,
    F: Fn(&mut State, &E::DomNode) + 'static,
{
    Lifecycle::new(element, After::<_, false>(callback))
}

/// Invokes the callback before tearing down the inner DOM view, providing
/// access to its last retained DOM node.
///
/// Direct DOM access is an escape hatch for operations not supported by the
/// retained view model.
pub fn before_teardown<State, Action, E, F>(
    element: E,
    callback: F,
) -> impl DomView<State, Action, DomNode = E::DomNode>
where
    State: 'static,
    Action: 'static,
    E: DomView<State, Action> + 'static,
    F: Fn(&E::DomNode) + 'static,
{
    Lifecycle::new(element, Before(callback))
}

impl<State, Action, E, H> ViewMarker for Lifecycle<State, Action, E, H> {}

impl<State, Action, V, H> View<State, Action, ViewCtx> for Lifecycle<State, Action, V, H>
where
    State: 'static,
    Action: 'static,
    V: DomView<State, Action> + 'static,
    H: Hook<State, V::DomNode> + 'static,
{
    type Element = V::Element;
    type ViewState = V::ViewState;

    fn build(&self, ctx: &mut ViewCtx, app_state: &mut State) -> (Self::Element, Self::ViewState) {
        let (mut element, view_state) = self.element.build(ctx, app_state);
        self.hook.after_update(
            true,
            app_state,
            &element.node,
            &mut element.props,
            &mut element.flags,
        );
        (element, view_state)
    }

    fn rebuild(
        &self,
        prev: &Self,
        view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        mut element: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) {
        self.element.rebuild(
            &prev.element,
            view_state,
            ctx,
            element.reborrow_mut(),
            app_state,
        );
        self.hook
            .after_update(false, app_state, element.node, element.props, element.flags);
    }

    fn teardown(
        &self,
        view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        element: Mut<'_, Self::Element>,
    ) {
        self.hook.before_teardown(element.node);
        self.element.teardown(view_state, ctx, element);
    }

    fn message(
        &self,
        view_state: &mut Self::ViewState,
        message: &mut MessageCtx,
        element: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) -> MessageResult<Action> {
        self.element
            .message(view_state, message, element, app_state)
    }
}
