// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;

use futures_channel::oneshot;
use futures_util::FutureExt;
use wasm_bindgen_futures::spawn_local;

use crate::ViewCtx;
use crate::context::MessageThunk;
use crate::core::anymore::AnyDebug;
use crate::core::{CancelTask, NoElement, View, task_view};

/// Spawn an async task to update state asynchronously
///
/// The `init_future` function is given a [`TaskProxy`] and a [`ShutdownSignal`].
/// The `TaskProxy` can be used to send a message to `on_event`, which can then update
/// the app's state.
/// The `ShutdownSignal` can be used to detect whether the view has disappeared and
/// a shutdown request has been made. This task uses cooperative shutdown so the future
/// can perform asynchronous cleanup. Messages are rejected once the state is removed.
///
/// Rebuilding the view does not restart this task. To avoid stale captured
/// data, `task` requires a zero-sized initializer. Use [`task_raw`] when
/// retaining captured data from the original build is intentional.
pub fn task<M, F, H, State, Action, Fut>(
    init_future: F,
    on_event: H,
) -> impl View<State, Action, ViewCtx, Element = NoElement, ViewState = TaskState> + std::fmt::Debug
where
    F: Fn(TaskProxy, ShutdownSignal) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
    H: Fn(&mut State, M) -> Action + 'static,
    M: AnyDebug,
    State: 'static,
    Action: 'static,
{
    const {
        assert!(
            size_of::<F>() == 0,
            "`task` will not be ran again when its captured variables are updated.\n\
            To ignore this warning, use `task_raw`."
        );
    };
    task_raw(init_future, on_event)
}

/// Spawn a future.
///
/// This is [`task`] without the capturing rules.
/// See `task` for full documentation.
pub fn task_raw<M, F, H, State, Action, Fut>(
    init_future: F,
    on_event: H,
) -> impl View<State, Action, ViewCtx, Element = NoElement, ViewState = TaskState> + std::fmt::Debug
where
    F: Fn(TaskProxy, ShutdownSignal) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
    H: Fn(&mut State, M) -> Action + 'static,
    M: AnyDebug,
    State: 'static,
    Action: 'static,
{
    task_view(
        move |ctx: &mut ViewCtx, _: &mut State| {
            let (shutdown_signal, abort_handle) = ShutdownSignal::new();
            let active = Rc::new(Cell::new(true));
            let proxy = TaskProxy {
                thunk: Rc::new(ctx.message_thunk()),
                active: Rc::clone(&active),
            };
            spawn_local(init_future(proxy, shutdown_signal));
            TaskState::new(BrowserTask {
                abort_handle,
                active,
            })
        },
        on_event,
    )
}

struct AbortHandle {
    abort_tx: oneshot::Sender<()>,
}

impl AbortHandle {
    fn abort(self) {
        let _ = self.abort_tx.send(());
    }
}

/// Cooperative shutdown signal sent when the associated task view is removed.
pub struct ShutdownSignal {
    shutdown_rx: oneshot::Receiver<()>,
}

impl std::fmt::Debug for ShutdownSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShutdownSignal")
            .field("receiver", &self.shutdown_rx)
            .finish_non_exhaustive()
    }
}

impl ShutdownSignal {
    fn new() -> (Self, AbortHandle) {
        let (abort_tx, shutdown_rx) = oneshot::channel();
        (Self { shutdown_rx }, AbortHandle { abort_tx })
    }

    /// Detect whether the view has disappeared and
    /// a shutdown request has been made.
    pub fn should_shutdown(&mut self) -> bool {
        match self.shutdown_rx.try_recv() {
            Ok(Some(())) | Err(oneshot::Canceled) => true,
            Ok(None) => false,
        }
    }

    /// Transform the signal into a future
    /// that resolves if a shutdown request has been made.
    pub fn into_future(self) -> impl Future<Output = ()> {
        self.shutdown_rx.map(|_| ())
    }
}

/// Cancellation handle for a cooperative browser task.
pub struct BrowserTask {
    abort_handle: AbortHandle,
    active: Rc<Cell<bool>>,
}

impl std::fmt::Debug for BrowserTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserTask")
            .field("active", &self.active.get())
            .finish_non_exhaustive()
    }
}

impl CancelTask for BrowserTask {
    fn cancel(self) {
        self.active.set(false);
        self.abort_handle.abort();
    }
}

/// Retained registration for a browser task.
pub type TaskState = crate::core::TaskLifetime<BrowserTask>;

/// Message sender associated with a live task registration.
pub struct TaskProxy {
    thunk: Rc<MessageThunk>,
    active: Rc<Cell<bool>>,
}

impl std::fmt::Debug for TaskProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskProxy")
            .field("thunk", &self.thunk)
            .field("active", &self.active.get())
            .finish_non_exhaustive()
    }
}

impl TaskProxy {
    /// Queue a task message for delivery on the browser event loop. Messages from a removed task are ignored.
    pub fn send_message<M>(&self, message: M)
    where
        M: AnyDebug,
    {
        if !self.active.get() {
            return;
        }
        let thunk = Rc::clone(&self.thunk);
        let active = Rc::clone(&self.active);
        spawn_local(async move {
            if active.get() {
                thunk.push_message(message);
            }
        });
    }
}
