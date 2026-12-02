// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::marker::PhantomData;

use masonry::core::{CollectionWidget, FromDynWidget, Widget, WidgetMut};
use masonry::widgets;

use crate::core::{
    AppendVec, ElementSplice, MessageCtx, MessageResult, Mut, SuperElement, View, ViewElement,
    ViewMarker, ViewSequence,
};
use crate::{Pod, ViewCtx};

/// An `IndexedStack` displays one of several children elements at a time.
///
/// This is useful for switching between multiple views while keeping
/// state loaded, such as in a tab stack.
///
/// The indexed stack acts as a simple container around the active child.
/// If there is no active child, it acts like a leaf node, and takes up
/// the minimum space.
///
/// # Example
/// ```
/// # use xilem_masonry as xilem;
/// use xilem::view::{
///     text_button, flex_col, indexed_stack, label
/// };
///
/// #[derive(Default)]
/// struct State {
///     tab: usize,
/// }
///
/// let mut state = State::default();
///
/// indexed_stack::<State, _, _>(
///     (   
///         flex_col((
///             label("Tab A"),
///             text_button("Move to tab B", |state: &mut State| state.tab = 1)
///         )),
///         flex_col((
///             label("Tab B"),
///             text_button("Move to tab A", |state: &mut State| state.tab = 0)
///         )),
///     ),
/// )
/// .active(state.tab);
/// ```
pub fn indexed_stack<State: 'static, Action, Seq: IndexedStackSequence<State, Action>>(
    sequence: Seq,
) -> IndexedStack<Seq, State, Action> {
    IndexedStack {
        sequence,
        active_child: 0,
        phantom: PhantomData,
    }
}

/// The [`View`] created by [`indexed_stack`] from a sequence.
///
/// See `indexed_stack` documentation for more context.
#[must_use = "View values do nothing unless provided to Xilem."]
pub struct IndexedStack<Seq, State, Action = ()> {
    sequence: Seq,
    active_child: usize,

    /// Used to associate the State and Action in the call to `.indexed_stack()` with the State and Action
    /// used in the View implementation, to allow inference to flow backwards, allowing State and
    /// Action to be inferred properly.
    phantom: PhantomData<fn() -> (State, Action)>,
}

impl<Seq, State, Action> std::fmt::Debug for IndexedStack<Seq, State, Action> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexedStack")
            .field("sequence_type", &std::any::type_name::<Seq>())
            .field("active_child", &self.active_child)
            .finish_non_exhaustive()
    }
}

impl<Seq, State, Action> IndexedStack<Seq, State, Action> {
    /// Set the active item for this stack.
    /// Out-of-range indices select the last child, or zero for an empty stack.
    #[track_caller]
    pub const fn active(mut self, active: usize) -> Self {
        self.active_child = active;
        self
    }
}

impl<Seq, State, Action> ViewMarker for IndexedStack<Seq, State, Action> {}

impl<State, Action, Seq> View<State, Action, ViewCtx> for IndexedStack<Seq, State, Action>
where
    State: 'static,
    Action: 'static,
    Seq: IndexedStackSequence<State, Action>,
{
    type Element = Pod<widgets::IndexedStack>;

    type ViewState = super::CollectionState<Seq::SeqState, IndexedStackElement>;

    fn build(&self, ctx: &mut ViewCtx, app_state: &mut State) -> (Self::Element, Self::ViewState) {
        let mut elements = AppendVec::default();
        let mut widget = widgets::IndexedStack::new();
        let seq_state = self.sequence.seq_build(ctx, &mut elements, app_state);
        for element in elements.drain() {
            widget = widget.with(element.child.new_widget);
        }
        widget = widget.with_active_child(self.active_child);
        let pod = Pod::new(widget);
        (
            pod,
            super::CollectionState {
                seq_state,
                scratch: elements,
            },
        )
    }

    fn rebuild(
        &self,
        prev: &Self,
        view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        mut element: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) {
        {
            view_state.rebuild(
                &self.sequence,
                &prev.sequence,
                ctx,
                element.reborrow_mut(),
                app_state,
            );
        }

        // set the active child after updating the sequence to
        // ensure the index remains consistent with the children list
        let active = self
            .active_child
            .min(element.widget.len().saturating_sub(1));
        if active != element.widget.active_child() {
            super::collection_succeeded(widgets::IndexedStack::set_active_child(
                &mut element,
                active,
            ));
        }
    }

    collection_lifecycle!();
}

// Used to become a reference form for editing. It's provided to rebuild and teardown.
impl_indexed_element!(IndexedStackElement, IndexedStackElementMut);

impl<W: Widget + FromDynWidget + ?Sized> SuperElement<Pod<W>, ViewCtx> for IndexedStackElement {
    fn upcast(_: &mut ViewCtx, child: Pod<W>) -> Self {
        Self {
            child: child.erased(),
        }
    }

    fn with_downcast_val<R>(
        mut this: Mut<'_, Self>,
        f: impl FnOnce(Mut<'_, Pod<W>>) -> R,
    ) -> (Mut<'_, Self>, Option<R>) {
        let ret = { widgets::IndexedStack::get_mut(&mut this.parent, this.idx).map(f) };

        (this, ret)
    }
}

// Used for building and rebuilding the ViewSequence
impl ElementSplice<IndexedStackElement> for IndexedStackSplice<'_, '_> {
    collection_splice_insert!(IndexedStack, IndexedStackElement, child, element => ());

    collection_splice_cursor!(IndexedStack, IndexedStackElement, IndexedStackElementMut);
}

/// `IndexedStackSequence` is what allows an input to the indexed stack that contains all the stack elements.
pub trait IndexedStackSequence<State: 'static, Action = ()>:
    ViewSequence<State, Action, ViewCtx, IndexedStackElement>
{
}

impl<Seq, State, Action> IndexedStackSequence<State, Action> for Seq
where
    Seq: ViewSequence<State, Action, ViewCtx, IndexedStackElement>,
    State: 'static,
{
}
/// A child widget within a [`IndexedStack`] view.
#[derive(Debug)]
pub struct IndexedStackElement {
    /// The child widget.
    child: Pod<dyn Widget>,
}

/// A mutable reference to a [`IndexedStackElement`], used internally by Xilem traits.
#[derive(Debug)]
pub struct IndexedStackElementMut<'w> {
    parent: WidgetMut<'w, widgets::IndexedStack>,
    idx: usize,
}

// Used for manipulating the ViewSequence.
type IndexedStackSplice<'w, 's> =
    super::CollectionSplice<'w, 's, widgets::IndexedStack, IndexedStackElement>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{render_root, view_context};
    use crate::view::label;

    #[test]
    fn selection_clamps_identically_on_build_and_rebuild() {
        let make = |count| {
            indexed_stack::<(), (), _>(
                (0..count)
                    .map(|n: usize| label(n.to_string()))
                    .collect::<Vec<_>>(),
            )
            .active(usize::MAX)
        };
        let mut ctx = view_context();
        let original = make(4);
        let (pod, mut state) = original.build(&mut ctx, &mut ());
        let id = pod.new_widget.id();
        let (mut root, _) = render_root(pod.new_widget, (100, 100));
        let current = |root: &masonry::app::RenderRoot| {
            root.get_widget(id)
                .unwrap()
                .downcast::<widgets::IndexedStack>()
                .unwrap()
                .active_child()
        };
        assert_eq!(current(&root), 3, "initial active index is preserved");
        let smaller = make(2);
        root.edit_base_layer(|element| {
            smaller.rebuild(&original, &mut state, &mut ctx, element, &mut ());
        })
        .unwrap();
        assert_eq!(current(&root), 1, "shrinking clamps the active index to the last child");
        let empty = make(0);
        root.edit_base_layer(|element| {
            empty.rebuild(&smaller, &mut state, &mut ctx, element, &mut ());
        })
        .unwrap();
        assert_eq!(current(&root), 0, "empty stack resets its active index");
        let grown = make(3);
        root.edit_base_layer(|element| {
            grown.rebuild(&empty, &mut state, &mut ctx, element, &mut ());
        })
        .unwrap();
        assert_eq!(current(&root), 2, "regrowth restores a valid requested active index");
    }
}
