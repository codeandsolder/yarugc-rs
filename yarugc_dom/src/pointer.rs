// Copyright 2023 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Interactivity with pointer events.

use std::marker::PhantomData;
use std::rc::Rc;

use ui_events::pointer::{PointerEvent, PointerInfo};
use wasm_bindgen::JsCast;
use yarugc_web_input::BrowserInput;

use crate::core::{MessageCtx, MessageResult, Mut, View, ViewId, ViewMarker, ViewPathTracker};
use crate::events::EventListener;
use crate::interfaces::Element;
use crate::{DomView, ViewCtx, context::MessageThunk};

// Use a distinctive number here, to be able to catch bugs.
// In case the generational-id view path in `View::Message` lead to a wrong view
/// This is a randomly generated 32 bit number - 305418260 in decimal.
const POINTER_VIEW_ID: ViewId = ViewId::new(0x1234_5014);

/// A view that translates DOM pointer input into shared [`PointerEvent`]s
///
/// See [`Element::pointer`] for more details how to use this view.
pub struct Pointer<V, T, A, F> {
    child: V,
    callback: F,
    phantom: PhantomData<fn() -> (T, A)>,
}

crate::core::impl_view_debug!(Pointer<V, T, A, F> {
    types { child_type: V, callback_type: F }
    fields {  }
});

/// Retained pointer registrations and active gestures for a pointer view.
pub struct PointerViewState<S> {
    listeners: Vec<EventListener>,
    registration: Rc<()>,
    element: web_sys::Element,
    thunk: MessageThunk,
    input: BrowserInput,
    child_state: S,
}

impl<S> std::fmt::Debug for PointerViewState<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PointerViewState")
            .field("child_state_type", &std::any::type_name::<S>())
            .field("has_listeners", &!self.listeners.is_empty())
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

impl<S> PointerViewState<S> {
    // Drain logical contacts first: synchronous lostpointercapture callbacks
    // caused by releasing leases must not cancel the same contact again.
    fn retire(&mut self) -> Vec<PointerInfo> {
        self.input
            .retire_contacts()
            .into_iter()
            .map(|(id, contact)| {
                if self.element.has_pointer_capture(id) {
                    let _ = self.element.release_pointer_capture(id);
                }
                contact
            })
            .collect()
    }
}

// Messages queued by a replaced DOM node cannot act on its successor.
// Replacement cancellation is instead owed to the surviving view.
#[derive(Debug)]
enum PointerDelivery {
    Dom(Rc<()>, web_sys::PointerEvent),
    Blur(Rc<()>),
    Retired(PointerInfo),
}

pub(crate) fn pointer<T: 'static, A, F: Fn(&mut T, PointerEvent), V: Element<T, A>>(
    child: V,
    callback: F,
) -> Pointer<V, T, A, F> {
    Pointer {
        child,
        callback,
        phantom: PhantomData,
    }
}

fn build_event_listeners(
    ctx: &ViewCtx,
    el: &web_sys::Element,
    registration: &Rc<()>,
) -> Vec<EventListener> {
    let mut listeners = [
        "pointerdown",
        "pointermove",
        "pointerup",
        "pointercancel",
        "lostpointercapture",
        "pointerenter",
        "pointerleave",
    ]
    .map(|name| {
        let registration = Rc::clone(registration);
        let thunk = ctx.message_thunk();
        EventListener::new(el.as_ref(), name.into(), false, false, move |event| {
            let Ok(event) = event.dyn_into::<web_sys::PointerEvent>() else {
                return;
            };
            event.prevent_default();
            event.stop_propagation();
            thunk.push_message(PointerDelivery::Dom(Rc::clone(&registration), event));
        })
    })
    .into_iter()
    .collect::<Vec<_>>();
    if let Some(window) = ctx.document().default_view() {
        let registration = Rc::clone(registration);
        let thunk = ctx.message_thunk();
        listeners.push(EventListener::new(
            window.as_ref(),
            "blur".into(),
            false,
            false,
            move |_| {
                thunk.push_message(PointerDelivery::Blur(Rc::clone(&registration)));
            },
        ));
    }
    listeners
}

impl<V, State, Action, Callback> ViewMarker for Pointer<V, State, Action, Callback> {}
impl<State, Action, Callback, V> View<State, Action, ViewCtx>
    for Pointer<V, State, Action, Callback>
where
    State: 'static,
    Action: 'static,
    Callback: Fn(&mut State, PointerEvent) -> Action + 'static,
    V: DomView<State, Action, DomNode: AsRef<web_sys::Element>>,
{
    type ViewState = PointerViewState<V::ViewState>;
    type Element = V::Element;

    fn build(&self, ctx: &mut ViewCtx, app_state: &mut State) -> (Self::Element, Self::ViewState) {
        ctx.with_id(POINTER_VIEW_ID, |ctx| {
            let (element, child_state) = self.child.build(ctx, app_state);
            let el = element.node.as_ref();

            let registration = Rc::new(());
            let listeners = build_event_listeners(ctx, el, &registration);
            let state = PointerViewState {
                listeners,
                registration,
                element: el.clone(),
                thunk: ctx.message_thunk(),
                input: BrowserInput::default(),
                child_state,
            };
            (element, state)
        })
    }

    fn rebuild(
        &self,
        prev: &Self,
        state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        mut el: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) {
        ctx.with_id(POINTER_VIEW_ID, |ctx| {
            self.child.rebuild(
                &prev.child,
                &mut state.child_state,
                ctx,
                el.reborrow_mut(),
                app_state,
            );

            if el.flags.was_created() {
                state.listeners.clear();
                let retired = state.retire();
                state.registration = Rc::new(());
                state.element = el.node.as_ref().clone();
                state.listeners = build_event_listeners(ctx, &state.element, &state.registration);
                for contact in retired {
                    state
                        .thunk
                        .enqueue_message(PointerDelivery::Retired(contact));
                }
            }
        });
    }

    fn teardown(
        &self,
        view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        element: Mut<'_, Self::Element>,
    ) {
        ctx.with_id(POINTER_VIEW_ID, |ctx| {
            view_state.listeners.clear();
            // The view is gone, so there is no surviving callback to notify.
            let _ = view_state.retire();
            self.child
                .teardown(&mut view_state.child_state, ctx, element);
        });
    }

    fn message(
        &self,
        view_state: &mut Self::ViewState,
        message: &mut MessageCtx,
        element: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) -> MessageResult<Action> {
        if message.take_first() != Some(POINTER_VIEW_ID) {
            return MessageResult::Stale;
        }
        if message.remaining_path().is_empty() {
            let Some(delivery) = message.take_message::<PointerDelivery>() else {
                return MessageResult::Stale;
            };
            let event = match *delivery {
                PointerDelivery::Dom(registration, event) => {
                    if !Rc::ptr_eq(&registration, &view_state.registration) {
                        return MessageResult::Stale;
                    }
                    let Some(translated) = view_state.input.viewport_pointer(&event) else {
                        return MessageResult::Stale;
                    };
                    // Capture only accepted logical presses, before invoking
                    // the callback that may replace this DOM node.
                    if event.type_() == "pointerdown"
                        && matches!(translated, PointerEvent::Down(_))
                        && let Err(error) =
                            view_state.element.set_pointer_capture(event.pointer_id())
                    {
                        web_sys::console::warn_1(&error);
                    }
                    translated
                }
                PointerDelivery::Blur(registration) => {
                    if !Rc::ptr_eq(&registration, &view_state.registration) {
                        return MessageResult::Stale;
                    }
                    let mut retired = view_state.retire().into_iter();
                    let Some(first) = retired.next() else {
                        return MessageResult::Stale;
                    };
                    for contact in retired {
                        view_state
                            .thunk
                            .enqueue_message(PointerDelivery::Retired(contact));
                    }
                    PointerEvent::Cancel(first)
                }
                PointerDelivery::Retired(contact) => PointerEvent::Cancel(contact),
            };
            MessageResult::Action((self.callback)(app_state, event))
        } else {
            self.child
                .message(&mut view_state.child_state, message, element, app_state)
        }
    }
}
