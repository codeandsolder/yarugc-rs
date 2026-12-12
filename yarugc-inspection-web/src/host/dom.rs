// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Owned browser event subscriptions and physical canvas geometry.

use num_traits::ToPrimitive;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{
    AddEventListenerOptions, Event, EventTarget, HtmlCanvasElement, ResizeObserver, Window,
};

use yarugc::inspection::InspectionOutput;

pub(super) struct Listener {
    target: EventTarget,
    name: &'static str,
    capture: bool,
    callback: Closure<dyn FnMut(Event)>,
}

impl Listener {
    pub(super) fn new(
        target: &EventTarget,
        name: &'static str,
        capture: bool,
        handler: impl FnMut(Event) + 'static,
    ) -> Result<Self, JsValue> {
        let callback = Closure::new(handler);
        let options = AddEventListenerOptions::new();
        options.set_capture(capture);
        // Wheel and keyboard callbacks may prevent platform defaults.
        options.set_passive(false);
        target.add_event_listener_with_callback_and_add_event_listener_options(
            name,
            callback.as_ref().unchecked_ref(),
            &options,
        )?;
        Ok(Self {
            target: target.clone(),
            name,
            capture,
            callback,
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Err(cause) = self.target.remove_event_listener_with_callback_and_bool(
            self.name,
            self.callback.as_ref().unchecked_ref(),
            self.capture,
        ) {
            web_sys::console::error_1(&cause);
        }
    }
}

pub(super) struct ResizeSubscription {
    observer: ResizeObserver,
    _callback: Closure<dyn FnMut()>,
}

impl ResizeSubscription {
    pub(super) fn new(
        canvas: &HtmlCanvasElement,
        handler: impl FnMut() + 'static,
    ) -> Result<Self, JsValue> {
        let callback = Closure::new(handler);
        let observer = ResizeObserver::new(callback.as_ref().unchecked_ref())?;
        observer.observe(canvas);
        Ok(Self {
            observer,
            _callback: callback,
        })
    }
}

impl Drop for ResizeSubscription {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

pub(super) fn output(canvas: &HtmlCanvasElement, window: &Window) -> InspectionOutput {
    let rect = canvas.get_bounding_client_rect();
    let ratio = window.device_pixel_ratio();
    let scale = if ratio.is_finite() && ratio > 0. {
        ratio.min(2.)
    } else {
        1.
    };
    let extent = [rect.width(), rect.height()].map(|size| {
        if size.is_finite() && size > 0. {
            (size * scale)
                .round()
                .max(1.)
                .min(f64::from(u32::MAX))
                .to_u32()
                .unwrap_or(u32::MAX)
        } else {
            0
        }
    });
    InspectionOutput { extent, scale }
}

pub(super) fn focus(canvas: &HtmlCanvasElement) -> Result<(), JsValue> {
    let options = web_sys::FocusOptions::new();
    options.set_prevent_scroll(true);
    canvas.focus_with_options(&options)
}
