// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Browser platform ownership: animation frames, capture, focus and loss.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::{Rc, Weak},
};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;
use web_sys::{EventTarget, HtmlCanvasElement, KeyboardEvent, PointerEvent, WheelEvent, Window};
use yarugc::inspection::InspectionOutput;

use super::{
    CanvasEvent,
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
    // Physical capture leases only; logical contact lifetime belongs to BrowserInput.
    contacts: HashSet<i32>,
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
                    contacts: HashSet::new(),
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

    pub(super) fn gpu_mut<T>(
        &self,
        action: impl FnOnce(&mut InspectionViewport) -> Result<T, JsValue>,
    ) -> Result<T, JsValue> {
        let mut state = self.state.borrow_mut();
        if let Some(viewport) = state.viewport.as_mut() {
            action(viewport)
        } else {
            Err(error(
                state
                    .failure
                    .as_deref()
                    .unwrap_or("inspection GPU not initialized"),
            ))
        }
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
        self.release_contacts();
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
                    runtime.pointer(name, event.unchecked_ref());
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

    fn draw(&self) {
        let output = self.output();
        let [width, height] = output.extent;
        let resized = self.canvas.width() != width || self.canvas.height() != height;
        if self.canvas.width() != width {
            self.canvas.set_width(width);
        }
        if self.canvas.height() != height {
            self.canvas.set_height(height);
        }
        let (events, again, modal_changed) = self.render(output);
        if resized || modal_changed {
            self.release_contacts();
        }
        for event in events {
            self.emit(event);
        }
        if again || modal_changed {
            self.schedule();
        }
    }

    fn render(&self, output: InspectionOutput) -> (Vec<CanvasEvent>, bool, bool) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let mut events = Vec::new();
        let mut again = false;
        let was_modal = state.modal();
        let was_dragging = state.controls.dragging();
        let [width, height] = output.extent;
        if let Some(viewport) = &mut state.viewport {
            let rendered = viewport
                .render(&mut state.controls, width, height, output.scale)
                .and_then(|again| {
                    if let Some(snapshot) = viewport.take_settings_update()? {
                        events.push(CanvasEvent::Settings(snapshot));
                    }
                    Ok(again)
                });
            match rendered {
                Ok(retry) => {
                    again = retry;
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
        } else {
            state.controls.sync_extent(output.extent);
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
        (events, again, modal_changed)
    }

    fn release_contacts(&self) {
        let contacts = std::mem::take(&mut self.state.borrow_mut().contacts);
        for id in contacts {
            if self.canvas.has_pointer_capture(id) {
                let _ = self.canvas.release_pointer_capture(id);
            }
        }
    }

    pub(super) fn set_settings_open(&self, open: bool) -> Result<(), JsValue> {
        let (changed, was_dragging) = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            let was_modal = state.modal();
            let was_dragging = state.controls.dragging();
            let viewport = state.viewport.as_mut().ok_or_else(|| {
                error(
                    state
                        .failure
                        .as_deref()
                        .unwrap_or("inspection GPU unavailable"),
                )
            })?;
            viewport.set_settings_open(&mut state.controls, open);
            (was_modal != viewport.settings_open(), was_dragging)
        };
        if changed {
            self.release_contacts();
            if was_dragging {
                self.emit(CanvasEvent::Dragging(false));
            }
            self.emit(CanvasEvent::Modal(open));
            let still_open = self.state.borrow().modal();
            if open && still_open {
                dom::focus(&self.canvas)?;
            }
        }
        self.invalidate()
    }

    fn pointer(self: &Rc<Self>, name: &str, event: &PointerEvent) {
        let id = event.pointer_id();
        if name == "pointerdown" {
            if let Err(cause) = dom::focus(&self.canvas) {
                self.emit(CanvasEvent::DrawError(message(&cause)));
            }
            // An inactive/synthetic contact cannot be captured. It still
            // receives the ordinary typed event path on the canvas itself.
            let _ = self.canvas.set_pointer_capture(id);
        }
        let (pick, dragging) = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            match name {
                "pointerdown" => {
                    state.contacts.insert(id);
                }
                "pointerup" | "pointercancel" | "lostpointercapture" => {
                    state.contacts.remove(&id);
                }
                _ => {}
            }
            let before = state.controls.dragging();
            let pick = if let Some(viewport) = &mut state.viewport {
                viewport.pointer_pick(&mut state.controls, event)
            } else {
                state.controls.pointer(event);
                Ok(None)
            };
            let dragging = state.controls.dragging();
            (pick, (before != dragging).then_some(dragging))
        };
        if let Some(dragging) = dragging {
            self.emit(CanvasEvent::Dragging(dragging));
        }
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
        {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            if let Some(viewport) = &mut state.viewport {
                viewport.wheel(&mut state.controls, event);
            } else {
                state.controls.wheel(event);
            }
        }
        self.schedule();
    }

    fn keyboard(&self, event: &KeyboardEvent) {
        let (was_modal, modal, action) = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            let Some(viewport) = &mut state.viewport else {
                return;
            };
            let was_modal = viewport.settings_open();
            if !was_modal
                && self
                    .canvas
                    .owner_document()
                    .and_then(|doc| doc.active_element())
                    .as_ref()
                    != Some(self.canvas.as_ref())
            {
                return;
            }
            let action = viewport.keyboard(&mut state.controls, event);
            (was_modal, viewport.settings_open(), action)
        };
        if was_modal || action.is_some() {
            if !event.is_composing() {
                event.prevent_default();
            }
            event.stop_propagation();
        }
        if was_modal != modal {
            self.release_contacts();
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
        let was_dragging = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            let was_dragging = state.controls.dragging();
            if let Some(viewport) = &mut state.viewport {
                viewport.focus(&mut state.controls, focused);
            } else {
                state.controls.focus(focused);
            }
            was_dragging
        };
        if !focused {
            self.release_contacts();
            if was_dragging {
                self.emit(CanvasEvent::Dragging(false));
            }
        }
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
        for id in self.state.get_mut().contacts.drain() {
            if self.canvas.has_pointer_capture(id) {
                let _ = self.canvas.release_pointer_capture(id);
            }
        }
    }
}

fn message(cause: &JsValue) -> String {
    cause.as_string().unwrap_or_else(|| format!("{cause:?}"))
}
