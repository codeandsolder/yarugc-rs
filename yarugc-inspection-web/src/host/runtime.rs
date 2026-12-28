// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Browser platform ownership: animation frames, capture, focus and loss.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{js_sys::Promise, spawn_local};
use web_sys::{EventTarget, HtmlCanvasElement, KeyboardEvent, PointerEvent, WheelEvent, Window};
use yarugc::inspection::InspectionOutput;

use super::{
    CanvasEvent,
    capture::CaptureOutcome,
    dom::{self, Listener, ResizeSubscription},
};
use crate::{
    InspectionControls, InspectionViewport,
    browser::{BrowserPick, error},
    create_viewport,
};

pub(super) struct State {
    pub(super) controls: InspectionControls,
    pub(super) viewport: Option<InspectionViewport>,
    pub(super) failure: Option<String>,
    pub(super) settings_snapshot: Option<String>,
    draw_failed: bool,
    last_projection: Option<f64>,
}

impl State {
    pub(super) fn modal(&self) -> bool {
        self.viewport
            .as_ref()
            .is_some_and(InspectionViewport::settings_open)
    }
}

struct FrameResult {
    events: Vec<CanvasEvent>,
    again: bool,
    modal_changed: bool,
    captured: CaptureOutcome,
}

pub(super) struct Runtime {
    canvas: HtmlCanvasElement,
    window: Window,
    pub(super) state: RefCell<State>,
    callback: Box<dyn Fn(CanvasEvent)>,
    frame_id: Cell<Option<i32>>,
    frame: Closure<dyn FnMut(f64)>,
    listeners: RefCell<Vec<Listener>>,
    resize: RefCell<Option<ResizeSubscription>>,
}

impl Runtime {
    pub(super) fn attach(
        canvas: HtmlCanvasElement,
        panels: u32,
        saved_settings: Option<String>,
        callback: Box<dyn Fn(CanvasEvent)>,
    ) -> Result<Rc<Self>, JsValue> {
        let window = canvas
            .owner_document()
            .and_then(|doc| doc.default_view())
            .ok_or_else(|| error("canvas document has no window"))?;
        if !canvas.has_attribute("tabindex") {
            canvas.set_tab_index(0);
        }
        let controls = InspectionControls::new(canvas.clone(), panels)?;
        let runtime = Rc::new_cyclic(|weak: &Weak<Self>| {
            let weak = weak.clone();
            Self {
                canvas,
                window,
                state: RefCell::new(State {
                    controls,
                    viewport: None,
                    failure: None,
                    settings_snapshot: None,
                    draw_failed: false,
                    last_projection: None,
                }),
                callback,
                frame_id: Cell::new(None),
                frame: Closure::new(move |_: f64| {
                    if let Some(runtime) = weak.upgrade() {
                        runtime.frame_id.set(None);
                        runtime.draw();
                    }
                }),
                listeners: RefCell::new(Vec::new()),
                resize: RefCell::new(None),
            }
        });
        runtime.subscribe()?;
        runtime.invalidate()?;
        let weak = Rc::downgrade(&runtime);
        let canvas = runtime.canvas.clone();
        spawn_local(async move {
            let result = create_viewport(canvas, panels, saved_settings).await;
            if let Some(runtime) = weak.upgrade() {
                runtime.initialized(result);
            }
        });
        Ok(runtime)
    }

    /// Observe interaction changes from programmatic operations as well as
    /// DOM input, emitting only after releasing the mutable host state.
    pub(super) fn mutate_input<T>(&self, action: impl FnOnce(&mut State) -> T) -> T {
        let (result, dragging) = {
            let mut state = self.state.borrow_mut();
            let before = state.controls.dragging();
            let result = action(&mut state);
            let after = state.controls.dragging();
            (result, (before != after).then_some(after))
        };
        if let Some(dragging) = dragging {
            self.emit(CanvasEvent::Dragging(dragging));
        }
        result
    }

    pub(super) fn gpu_mut<T>(
        &self,
        action: impl FnOnce(&mut InspectionViewport, &mut InspectionControls) -> Result<T, JsValue>,
    ) -> Result<T, JsValue> {
        self.mutate_input(|state| {
            if let Some(viewport) = state.viewport.as_mut() {
                action(viewport, &mut state.controls)
            } else {
                Err(error(
                    state
                        .failure
                        .as_deref()
                        .unwrap_or("inspection GPU not initialized"),
                ))
            }
        })
    }

    fn emit(&self, event: CanvasEvent) {
        (self.callback)(event);
    }

    fn initialized(self: &Rc<Self>, result: Result<InspectionViewport, JsValue>) {
        let mut viewport = match result {
            Ok(viewport) => viewport,
            Err(cause) => {
                self.unavailable(message(&cause));
                return;
            }
        };
        let receiver = match viewport.take_failure() {
            Ok(receiver) => receiver,
            Err(cause) => {
                self.unavailable(message(&cause));
                return;
            }
        };
        self.state.borrow_mut().viewport = Some(viewport);
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            let outcome = receiver.await;
            if let Some(runtime) = weak.upgrade() {
                runtime.unavailable(outcome.unwrap_or_else(|cause| cause.to_string()));
            }
        });
        self.emit(CanvasEvent::Ready);
        self.schedule();
    }

    fn unavailable(&self, diagnostic: String) {
        let (was_modal, was_dragging) = {
            let mut state = self.state.borrow_mut();
            if state.failure.is_some() {
                return;
            }
            let was_modal = state.modal();
            let was_dragging = state.controls.dragging();
            state.failure = Some(diagnostic.clone());
            state.viewport = None;
            state.draw_failed = false;
            state.controls.focus(false);
            (was_modal, was_dragging)
        };
        if was_modal {
            self.emit(CanvasEvent::Modal(false));
        }
        if was_dragging {
            self.emit(CanvasEvent::Dragging(false));
        }
        self.emit(CanvasEvent::Unavailable(diagnostic));
        self.schedule();
    }

    fn subscribe(self: &Rc<Self>) -> Result<(), JsValue> {
        let mut listeners = self.listeners.borrow_mut();
        let canvas: &EventTarget = self.canvas.as_ref();
        for name in [
            "pointerdown",
            "pointermove",
            "pointerenter",
            "pointerleave",
            "pointerup",
            "pointercancel",
            "lostpointercapture",
        ] {
            let weak = Rc::downgrade(self);
            listeners.push(Listener::new(canvas, name, false, move |event| {
                if let Some(runtime) = weak.upgrade() {
                    // The event class is known from the registered DOM event;
                    // avoid realm-specific instanceof checks for iframe events.
                    runtime.pointer(event.unchecked_ref());
                }
            })?);
        }
        let weak = Rc::downgrade(self);
        listeners.push(Listener::new(canvas, "wheel", false, move |event| {
            if let Some(runtime) = weak.upgrade() {
                runtime.wheel(event.unchecked_ref());
            }
        })?);
        listeners.push(Listener::new(canvas, "contextmenu", false, |event| {
            event.prevent_default();
        })?);
        let window: &EventTarget = self.window.as_ref();
        for name in ["keydown", "keyup"] {
            let weak = Rc::downgrade(self);
            listeners.push(Listener::new(window, name, true, move |event| {
                if let Some(runtime) = weak.upgrade() {
                    runtime.keyboard(event.unchecked_ref());
                }
            })?);
        }
        for (name, focused) in [("focus", true), ("blur", false)] {
            let weak = Rc::downgrade(self);
            listeners.push(Listener::new(window, name, false, move |_| {
                if let Some(runtime) = weak.upgrade() {
                    runtime.focus(focused);
                }
            })?);
        }
        let weak = Rc::downgrade(self);
        *self.resize.borrow_mut() = Some(ResizeSubscription::new(&self.canvas, move || {
            if let Some(runtime) = weak.upgrade() {
                runtime.schedule();
            }
        })?);
        Ok(())
    }

    pub(super) fn output(&self) -> InspectionOutput {
        dom::output(&self.canvas, &self.window)
    }

    pub(super) fn invalidate(&self) -> Result<(), JsValue> {
        if self.frame_id.get().is_none() {
            let id = self
                .window
                .request_animation_frame(self.frame.as_ref().unchecked_ref())?;
            self.frame_id.set(Some(id));
        }
        Ok(())
    }

    fn schedule(&self) {
        if let Err(cause) = self.invalidate() {
            self.emit(CanvasEvent::DrawError(message(&cause)));
        }
    }

    fn render_frame(&self, capture: bool) -> FrameResult {
        let output = self.output();
        let [width, height] = output.extent;
        if self.canvas.width() != width {
            self.canvas.set_width(width);
        }
        if self.canvas.height() != height {
            self.canvas.set_height(height);
        }
        self.render(output, capture)
    }

    fn draw(&self) {
        let frame = self.render_frame(false);
        self.complete_frame(frame);
    }

    pub(super) fn capture_frame(&self) -> Result<Promise, JsValue> {
        // Encode the capture and actual surface presentation together.
        // No canvas drawing buffer is read after it has been retired.
        let mut frame = self.render_frame(true);
        let capture = frame
            .captured
            .take()
            .ok_or_else(|| error("No inspection frame could be presented for capture"))
            .and_then(std::convert::identity)
            .and_then(|captured| {
                let document = self
                    .canvas
                    .owner_document()
                    .ok_or_else(|| error("canvas document unavailable"))?;
                Ok(captured.png(document))
            });
        self.complete_frame(frame);
        capture
    }

    fn complete_frame(&self, frame: FrameResult) {
        for event in frame.events {
            self.emit(event);
        }
        if frame.again || frame.modal_changed {
            self.schedule();
        }
    }

    fn render(&self, output: InspectionOutput, capture: bool) -> FrameResult {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let mut events = Vec::new();
        let mut again = false;
        let mut captured = None;
        let was_modal = state.modal();
        let was_dragging = state.controls.dragging();
        let [width, height] = output.extent;
        // Retire changed coordinate spaces even if GPU preparation fails.
        state.controls.sync_extent(output.extent);
        if let Some(viewport) = &mut state.viewport {
            let rendered = viewport
                .render_with_capture(&mut state.controls, width, height, output.scale, capture)
                .and_then(|outcome| Ok((outcome, viewport.take_settings_update()?)));
            match rendered {
                Ok(((retry, drawn), settings)) => {
                    if let Some(snapshot) = settings {
                        state.settings_snapshot = Some(snapshot.clone());
                        events.push(CanvasEvent::Settings(snapshot));
                    }
                    again = retry;
                    captured = drawn;
                    if state.draw_failed {
                        events.push(CanvasEvent::Restored);
                    }
                    state.draw_failed = false;
                }
                Err(cause) => {
                    state.draw_failed = true;
                    events.push(CanvasEvent::DrawError(message(&cause)));
                }
            }
        }
        let modal_changed = was_modal != state.modal();
        if modal_changed {
            events.push(CanvasEvent::Modal(state.modal()));
        }
        if was_dragging != state.controls.dragging() {
            events.push(CanvasEvent::Dragging(state.controls.dragging()));
        }
        let projection = state.controls.projected_extent(width, height);
        if projection.map(f64::to_bits) != state.last_projection.map(f64::to_bits) {
            state.last_projection = projection;
            events.push(CanvasEvent::Projection(projection));
        }
        FrameResult {
            events,
            again,
            modal_changed,
            captured,
        }
    }

    pub(super) fn set_settings_open(&self, open: bool) -> Result<(), JsValue> {
        let changed = self.mutate_input(|state| {
            let was_modal = state.modal();
            let viewport = state.viewport.as_mut().ok_or_else(|| {
                error(
                    state
                        .failure
                        .as_deref()
                        .unwrap_or("inspection GPU unavailable"),
                )
            })?;
            viewport.set_settings_open(&mut state.controls, open);
            Ok::<_, JsValue>(was_modal != viewport.settings_open())
        })?;
        if changed {
            self.emit(CanvasEvent::Modal(open));
            let still_open = self.state.borrow().modal();
            if open && still_open {
                dom::focus(&self.canvas)?;
            }
        }
        self.invalidate()
    }

    fn pointer(self: &Rc<Self>, event: &PointerEvent) {
        if event.type_() == "pointerdown"
            && let Err(cause) = dom::focus(&self.canvas)
        {
            self.emit(CanvasEvent::DrawError(message(&cause)));
        }
        let pick = self.mutate_input(|state| {
            if let Some(viewport) = &mut state.viewport {
                viewport.pointer_pick(&mut state.controls, event)
            } else {
                state.controls.pointer(event);
                Ok(None)
            }
        });
        match pick {
            Ok(Some(pick)) => self.read_pick(pick),
            Ok(None) => {}
            Err(cause) => self.emit(CanvasEvent::DrawError(message(&cause))),
        }
        self.schedule();
    }

    fn read_pick(self: &Rc<Self>, pick: BrowserPick) {
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            let outcome = pick.read().await;
            if let Some(runtime) = weak.upgrade() {
                let ready = runtime.state.borrow().viewport.is_some();
                if !ready {
                    return;
                }
                match outcome {
                    Ok(Some(hit)) => runtime.emit(CanvasEvent::Pick(hit)),
                    Ok(None) => {}
                    Err(cause) => runtime.emit(CanvasEvent::DrawError(message(&cause))),
                }
            }
        });
    }

    fn wheel(&self, event: &WheelEvent) {
        event.prevent_default();
        self.mutate_input(|state| {
            if let Some(viewport) = &mut state.viewport {
                viewport.wheel(&mut state.controls, event);
            } else {
                state.controls.wheel(event);
            }
        });
        self.schedule();
    }

    fn keyboard(&self, event: &KeyboardEvent) {
        let Some((was_modal, modal, action)) = self.mutate_input(|state| {
            let viewport = state.viewport.as_mut()?;
            let was_modal = viewport.settings_open();
            if !was_modal
                && self
                    .canvas
                    .owner_document()
                    .and_then(|doc| doc.active_element())
                    .as_ref()
                    != Some(self.canvas.as_ref())
            {
                return None;
            }
            let action = viewport.keyboard(&mut state.controls, event);
            Some((was_modal, viewport.settings_open(), action))
        }) else {
            return;
        };
        if was_modal || action.is_some() {
            if !event.is_composing() {
                event.prevent_default();
            }
            event.stop_propagation();
        }
        if was_modal != modal {
            self.emit(CanvasEvent::Modal(modal));
        }
        if let Some(action) = action {
            self.emit(CanvasEvent::Action(action));
        }
        if was_modal {
            self.schedule();
        }
    }

    fn focus(&self, focused: bool) {
        self.mutate_input(|state| {
            if let Some(viewport) = &mut state.viewport {
                viewport.focus(&mut state.controls, focused);
            } else {
                state.controls.focus(focused);
            }
        });
        self.schedule();
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(id) = self.frame_id.take() {
            let _ = self.window.cancel_animation_frame(id);
        }
        drop(self.resize.get_mut().take());
        self.listeners.get_mut().clear();
        // Retire the input stream only after unregistering platform callbacks.
        self.state.get_mut().controls.reset();
    }
}

fn message(cause: &JsValue) -> String {
    cause.as_string().unwrap_or_else(|| format!("{cause:?}"))
}
