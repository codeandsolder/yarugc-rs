// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Executor-independent lifetime and routing for asynchronous view tasks.

use core::marker::PhantomData;

use anymore::AnyDebug;

use crate::{MessageCtx, MessageResult, Mut, NoElement, View, ViewMarker, ViewPathTracker};

/// Cancellation of an executor-owned task.
///
/// Implementations choose whether to abort immediately or request cooperative
/// shutdown. The retained registration is retired before cancellation begins.
pub trait CancelTask {
    /// Cancel or request shutdown of the task.
    fn cancel(self);
}

/// Owns a task until its view is removed or its retained state is dropped.
///
/// Completion alone does not invalidate a route: a task may have queued its
/// final message before completing.
#[derive(Debug)]
pub struct TaskLifetime<C: CancelTask>(Option<C>);

impl<C: CancelTask> Default for TaskLifetime<C> {
    fn default() -> Self {
        Self(None)
    }
}

impl<C: CancelTask> TaskLifetime<C> {
    /// Retain the cancellation handle for a started task.
    #[must_use = "Retain the task registration until teardown."]
    pub const fn new(handle: C) -> Self {
        Self(Some(handle))
    }

    /// Whether this view still owns the task registration.
    #[must_use = "Check whether the task registration is live."]
    pub const fn is_active(&self) -> bool {
        self.0.is_some()
    }

    /// Retire the registration and cancel at most once.
    pub fn cancel(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.cancel();
        }
    }

    /// Deliver a typed message only while the registration remains active.
    pub fn dispatch<State, Action, M: AnyDebug>(
        &self,
        message: &mut MessageCtx,
        app_state: &mut State,
        on_event: impl FnOnce(&mut State, M) -> Action,
    ) -> MessageResult<Action> {
        if !self.is_active() {
            return MessageResult::Stale;
        }
        message
            .take_message::<M>()
            .map_or(MessageResult::Stale, |message| {
                MessageResult::Action(on_event(app_state, *message))
            })
    }
}

impl<C: CancelTask> Drop for TaskLifetime<C> {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A retained task started once by an executor-specific initializer.
#[must_use = "Mount the task view to start it."]
pub struct TaskView<Start, H, M> {
    start: Start,
    on_event: H,
    message: PhantomData<fn(M)>,
}

crate::impl_view_debug!(TaskView<Start, H, M> {
    types { start_type: Start, on_event_type: H, message_type: M }
    fields { }
});

/// Construct an asynchronous view using the host's executor and cancellation handle.
///
/// Hosts are responsible for creating the task's message proxy and spawning its
/// future; the retained view owns cancellation and typed message delivery.
pub const fn task_view<Start, H, M>(start: Start, on_event: H) -> TaskView<Start, H, M> {
    TaskView {
        start,
        on_event,
        message: PhantomData,
    }
}

impl<Start, H, M> ViewMarker for TaskView<Start, H, M> {}

impl<State, Action, Context, Start, H, M, C> View<State, Action, Context> for TaskView<Start, H, M>
where
    State: 'static,
    Context: ViewPathTracker,
    Start: Fn(&mut Context, &mut State) -> TaskLifetime<C> + 'static,
    H: Fn(&mut State, M) -> Action + 'static,
    M: AnyDebug,
    C: CancelTask,
{
    type Element = NoElement;
    type ViewState = TaskLifetime<C>;

    fn build(&self, ctx: &mut Context, state: &mut State) -> (Self::Element, Self::ViewState) {
        (NoElement, (self.start)(ctx, state))
    }

    fn rebuild(
        &self,
        _: &Self,
        _: &mut Self::ViewState,
        _: &mut Context,
        (): Mut<'_, Self::Element>,
        _: &mut State,
    ) {
    }

    fn teardown(&self, state: &mut Self::ViewState, _: &mut Context, (): Mut<'_, Self::Element>) {
        state.cancel();
    }

    fn message(
        &self,
        state: &mut Self::ViewState,
        message: &mut MessageCtx,
        (): Mut<'_, Self::Element>,
        app_state: &mut State,
    ) -> MessageResult<Action> {
        state.dispatch(message, app_state, &self.on_event)
    }
}

#[cfg(test)]
mod tests {
    use alloc::rc::Rc;
    use core::cell::Cell;

    use super::*;
    use crate::{DynMessage, Environment, ViewId, docs::Fake};

    struct Cancellation(Rc<Cell<usize>>);

    impl CancelTask for Cancellation {
        fn cancel(self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn task_rebuild_retains_registration_and_teardown_rejects_queued_messages() {
        let cancelled = Rc::new(Cell::new(0));
        let starts = Rc::new(Cell::new(0));
        let make = |increment| {
            let starts = starts.clone();
            let cancelled = cancelled.clone();
            task_view(
                move |_: &mut Fake, _: &mut i32| {
                    starts.set(starts.get() + 1);
                    TaskLifetime::new(Cancellation(cancelled.clone()))
                },
                move |state: &mut i32, message: i32| {
                    *state += message * increment;
                    *state
                },
            )
        };
        let old = make(1);
        let new = make(2);
        let mut ctx = Fake::default();
        let mut app = 0;
        let (NoElement, mut state) = old.build(&mut ctx, &mut app);
        new.rebuild(&old, &mut state, &mut ctx, (), &mut app);
        assert_eq!(starts.get(), 1, "rebuild must not restart retained task");
        let message = |path| MessageCtx::new(Environment::default(), path, DynMessage::new(3_i32));
        assert!(
            matches!(
                new.message(
                    &mut state,
                    &mut message(alloc::vec![ViewId::new(0)]),
                    (),
                    &mut app
                ),
                MessageResult::Stale
            ),
            "a message with unconsumed path cannot reach the callback"
        );
        assert!(
            matches!(
                new.message(&mut state, &mut message(alloc::vec![]), (), &mut app),
                MessageResult::Action(6)
            ),
            "retained task uses current callback"
        );
        new.teardown(&mut state, &mut ctx, ());
        assert!(
            matches!(
                new.message(&mut state, &mut message(alloc::vec![]), (), &mut app),
                MessageResult::Stale
            ),
            "queued messages cannot reach a retired task"
        );
        drop(state);
        assert_eq!(app, 6, "retired messages cannot mutate app state");
        assert_eq!(cancelled.get(), 1, "teardown and drop cancel exactly once");
        let (NoElement, state) = new.build(&mut ctx, &mut app);
        drop(state);
        assert_eq!(cancelled.get(), 2, "drop without teardown cancels");
    }
}
