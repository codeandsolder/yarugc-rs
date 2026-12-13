// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::cell::Cell;

use yarugc_view_core::{DynMessage, MessageCtx, MessageResult, View, ViewMarker, frozen, memoize};

use crate::common::*;

fn memoized(id: u32) -> impl View<(), Action, TestCtx, Element = TestElement> {
    memoize(id, |id| OperationView::<0>(*id))
}

#[test]
fn memoize_rebuilds_only_for_changed_data() {
    let first = memoized(1);
    let mut ctx = TestCtx::default();
    let (mut element, mut state) = first.build(&mut ctx, &mut ());
    let same = memoized(1);
    same.rebuild(&first, &mut state, &mut ctx, &mut element, &mut ());
    assert_eq!(element.operations, [Operation::Build(1)]);
    let changed = memoized(2);
    changed.rebuild(&same, &mut state, &mut ctx, &mut element, &mut ());
    assert_eq!(
        element.operations,
        [Operation::Build(1), Operation::Rebuild { from: 1, to: 2 }]
    );
    ctx.assert_empty();
}

struct RebuildView(OperationView<0>);

impl ViewMarker for RebuildView {}
impl View<(), Action, TestCtx> for RebuildView {
    type Element = TestElement;
    type ViewState = ();

    fn build(&self, ctx: &mut TestCtx, app: &mut ()) -> (TestElement, ()) {
        self.0.build(ctx, app)
    }

    fn rebuild(
        &self,
        prev: &Self,
        state: &mut (),
        ctx: &mut TestCtx,
        element: &mut TestElement,
        app: &mut (),
    ) {
        self.0.rebuild(&prev.0, state, ctx, element, app);
    }

    fn teardown(&self, state: &mut (), ctx: &mut TestCtx, element: &mut TestElement) {
        self.0.teardown(state, ctx, element);
    }

    fn message(
        &self,
        (): &mut (),
        _: &mut MessageCtx,
        _: &mut TestElement,
        (): &mut (),
    ) -> MessageResult<Action> {
        MessageResult::RequestRebuild
    }
}

#[test]
fn frozen_rebuilds_with_regenerated_view_after_child_request() {
    thread_local! {
        static NEXT: Cell<u32> = const { Cell::new(0) };
    }
    let view = frozen(|| {
        let id = NEXT.with(|next| {
            let id = next.get();
            next.set(id + 1);
            id
        });
        RebuildView(OperationView(id))
    });
    let mut ctx = TestCtx::default();
    let (mut element, mut state) = view.build(&mut ctx, &mut ());
    view.rebuild(&view, &mut state, &mut ctx, &mut element, &mut ());
    assert_eq!(element.operations, [Operation::Build(0)]);
    ctx.with_message_context(Vec::new(), DynMessage::new(()), |message| {
        assert!(matches!(
            view.message(&mut state, message, &mut element, &mut ()),
            MessageResult::RequestRebuild
        ));
    });
    view.rebuild(&view, &mut state, &mut ctx, &mut element, &mut ());
    view.rebuild(&view, &mut state, &mut ctx, &mut element, &mut ());
    view.teardown(&mut state, &mut ctx, &mut element);
    assert_eq!(
        element.operations,
        [
            Operation::Build(0),
            Operation::Rebuild { from: 0, to: 1 },
            Operation::Teardown(1),
        ]
    );
    ctx.assert_empty();
}
