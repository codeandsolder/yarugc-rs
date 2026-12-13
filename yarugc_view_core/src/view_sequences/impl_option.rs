// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use crate::{
    AppendVec, Count, ElementSplice, MessageCtx, MessageResult, OptionalRoute, ViewElement,
    ViewPathTracker, ViewSequence,
};

/// The implementation for an `Option` of a `ViewSequence`.
///
/// Will mark messages which were sent to a `Some` value if a `None` has since
/// occurred as stale.
impl<State, Action, Context, Element, Seq> ViewSequence<State, Action, Context, Element>
    for Option<Seq>
where
    State: 'static,
    Seq: ViewSequence<State, Action, Context, Element>,
    Context: ViewPathTracker,
    Element: ViewElement,
{
    // We hide all the items in these implementation so that the top-level
    // comment is always shown. This lets us explain the caveats.
    #[doc(hidden)]
    type SeqState = OptionalRoute<Seq::SeqState>;

    #[doc(hidden)]
    const ELEMENTS_COUNT: Count = const {
        match Seq::ELEMENTS_COUNT {
            // This sequence has zero or one children,
            // which is best explained as "Many".
            Count::One | Count::Many => Count::Many,
            Count::Unknown => Count::Unknown,
            Count::Zero => Count::Zero,
        }
    };

    #[doc(hidden)]
    fn seq_build(
        &self,
        ctx: &mut Context,
        elements: &mut AppendVec<Element>,
        app_state: &mut State,
    ) -> Self::SeqState {
        let mut slot = OptionalRoute::empty();
        if let Some(seq) = self {
            slot.mount(ctx, |ctx| ((), seq.seq_build(ctx, elements, app_state)));
        }
        slot
    }

    #[doc(hidden)]
    fn seq_rebuild(
        &self,
        prev: &Self,
        seq_state: &mut Self::SeqState,
        ctx: &mut Context,
        elements: &mut impl ElementSplice<Element>,
        app_state: &mut State,
    ) {
        assert_eq!(
            prev.is_some(),
            seq_state.is_mounted(),
            "Inconsistent ViewSequence state. Perhaps the parent is mixing up children"
        );
        match (self, prev) {
            (None, None) => {}
            (Some(seq), Some(prev)) => {
                assert!(
                    seq_state.update(ctx, |ctx, state| {
                        seq.seq_rebuild(prev, state, ctx, elements, app_state);
                    }),
                    "Optional sequence must retain its mounted state during rebuild"
                );
            }
            (Some(seq), None) => {
                seq_state.mount(ctx, |ctx| {
                    (
                        (),
                        elements.with_scratch(|elements| seq.seq_build(ctx, elements, app_state)),
                    )
                });
            }
            (None, Some(prev)) => {
                seq_state.retire(ctx, |ctx, state| {
                    prev.seq_teardown(state, ctx, elements);
                });
            }
        }
    }

    #[doc(hidden)]
    fn seq_teardown(
        &self,
        seq_state: &mut Self::SeqState,
        ctx: &mut Context,
        elements: &mut impl ElementSplice<Element>,
    ) {
        assert_eq!(
            self.is_some(),
            seq_state.is_mounted(),
            "Inconsistent ViewSequence state. Perhaps the parent is mixing up children"
        );
        if let Some(seq) = self {
            seq_state.retire(ctx, |ctx, state| {
                seq.seq_teardown(state, ctx, elements);
            });
        }
    }

    #[doc(hidden)]
    fn seq_message(
        &self,
        seq_state: &mut Self::SeqState,
        message: &mut MessageCtx,
        elements: &mut impl ElementSplice<Element>,
        app_state: &mut State,
    ) -> MessageResult<Action> {
        if let Some(state) = seq_state.route(message)
            && let Some(seq) = self
        {
            seq.seq_message(state, message, elements, app_state)
        } else {
            MessageResult::Stale
        }
    }
}
