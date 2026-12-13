// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! DOM event translation for HTML/SVG elements and host-owned canvases,
//! using the same input types as native windows. The host still owns listeners, pointer capture, focus and
//! `preventDefault` policy.

use std::collections::BTreeMap;

use dpi::{PhysicalPosition, PhysicalSize};
use num_traits::ToPrimitive;
use ui_events::{
    ScrollDelta,
    keyboard::{Code, Key, KeyState, KeyboardEvent, Location, Modifiers, NamedKey},
    pointer::{
        PointerButton, PointerButtonEvent, PointerButtons, PointerEvent, PointerId, PointerInfo,
        PointerOrientation, PointerScrollEvent, PointerState, PointerType, PointerUpdate,
        TapCounter,
    },
};
use web_sys::js_sys::{Array, Function, Reflect};
use web_sys::wasm_bindgen::{JsCast, JsValue};

const MOUSE: PointerInfo = PointerInfo {
    pointer_id: Some(PointerId::PRIMARY),
    pointer_type: PointerType::Mouse,
    persistent_device_id: None,
};

fn modifiers(get: impl Fn(&str) -> bool) -> Modifiers {
    [
        ("Alt", Modifiers::ALT),
        ("AltGraph", Modifiers::ALT_GRAPH),
        ("CapsLock", Modifiers::CAPS_LOCK),
        ("Control", Modifiers::CONTROL),
        ("Fn", Modifiers::FN),
        ("FnLock", Modifiers::FN_LOCK),
        ("Meta", Modifiers::META),
        ("NumLock", Modifiers::NUM_LOCK),
        ("ScrollLock", Modifiers::SCROLL_LOCK),
        ("Shift", Modifiers::SHIFT),
        ("Symbol", Modifiers::SYMBOL),
        ("SymbolLock", Modifiers::SYMBOL_LOCK),
    ]
    .into_iter()
    .filter_map(|(name, flag)| get(name).then_some(flag))
    .fold(Modifiers::empty(), |flags, flag| flags | flag)
}

/// Translate a DOM key press or release, retaining physical location, repeat,
/// composition state and platform modifiers.
#[must_use = "Dispatch the translated keyboard event."]
pub fn keyboard(event: &web_sys::KeyboardEvent) -> Option<KeyboardEvent> {
    Some(KeyboardEvent {
        state: match event.type_().as_str() {
            "keydown" => KeyState::Down,
            "keyup" => KeyState::Up,
            _ => return None,
        },
        code: event.code().parse().unwrap_or(Code::Unidentified),
        key: event
            .key()
            .parse()
            .unwrap_or(Key::Named(NamedKey::Unidentified)),
        location: match event.location() {
            1 => Location::Left,
            2 => Location::Right,
            3 => Location::Numpad,
            _ => Location::Standard,
        },
        modifiers: modifiers(|name| event.get_modifier_state(name)),
        repeat: event.repeat(),
        is_composing: event.is_composing(),
    })
}

const BUTTONS: [PointerButton; 6] = [
    PointerButton::Primary,
    PointerButton::Auxiliary,
    PointerButton::Secondary,
    PointerButton::X1,
    PointerButton::X2,
    PointerButton::PenEraser,
];

fn button(event: &web_sys::MouseEvent) -> Option<PointerButton> {
    BUTTONS.get(usize::try_from(event.button()).ok()?).copied()
}

fn buttons(mask: u16) -> PointerButtons {
    // DOM button numbers (button) and masks (buttons) have different order
    // for the secondary and auxiliary buttons; the mask matches ui-events.
    [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Auxiliary,
        PointerButton::X1,
        PointerButton::X2,
        PointerButton::PenEraser,
    ]
    .into_iter()
    .enumerate()
    .filter(|(index, _)| mask & (1 << index) != 0)
    .fold(PointerButtons::new(), |mut buttons, (_, button)| {
        buttons.insert(button);
        buttons
    })
}

fn pointer_info(event: &web_sys::PointerEvent) -> PointerInfo {
    let pointer_type = match event.pointer_type().as_str() {
        "mouse" => PointerType::Mouse,
        "pen" => PointerType::Pen,
        "touch" => PointerType::Touch,
        _ => PointerType::Unknown,
    };
    if pointer_type == PointerType::Mouse && event.is_primary() {
        return MOUSE;
    }
    // DOM isPrimary is per device type, not globally unique. Reserve the
    // core's primary mouse identity for the mouse/wheel and namespace all
    // other DOM IDs, including zero and negative synthetic IDs.
    let id = u64::from(u32::from_ne_bytes(event.pointer_id().to_ne_bytes())) + 2;
    PointerInfo {
        pointer_id: PointerId::new(id),
        persistent_device_id: None,
        pointer_type,
    }
}

// Stable web-sys bindings expose several fractional DOM attributes as integers.
// Read those attributes directly without truncating CSS coordinates.
fn number(event: &JsValue, name: &str) -> Option<f64> {
    Reflect::get(event, &JsValue::from_str(name))
        .ok()?
        .as_f64()
        .filter(|value| value.is_finite())
}

#[derive(Clone, Copy)]
struct Coordinates {
    origin: [f64; 2],
    scale: [f64; 2],
}

impl Coordinates {
    fn new(canvas: &web_sys::HtmlCanvasElement) -> Option<Self> {
        let rect = canvas.get_bounding_client_rect();
        let scale = [
            f64::from(canvas.width()) / rect.width(),
            f64::from(canvas.height()) / rect.height(),
        ];
        let origin = [rect.left(), rect.top()];
        (scale.into_iter().all(|v| v.is_finite() && v > 0.0)
            && origin.into_iter().all(f64::is_finite))
        .then_some(Self { origin, scale })
    }

    fn mouse_state(self, event: &web_sys::MouseEvent) -> Option<PointerState> {
        let x = (number(event.as_ref(), "clientX")? - self.origin[0]) * self.scale[0];
        let y = (number(event.as_ref(), "clientY")? - self.origin[1]) * self.scale[1];
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let buttons = buttons(event.buttons());
        Some(PointerState {
            time: (event.time_stamp() * 1_000_000.0)
                .to_u64()
                .unwrap_or_default(),
            position: PhysicalPosition::new(x, y),
            buttons,
            modifiers: modifiers(|name| event.get_modifier_state(name)),
            scale_factor: self.scale[0],
            pressure: if buttons.is_empty() { 0.0 } else { 0.5 },
            ..Default::default()
        })
    }

    fn pointer_state(self, event: &web_sys::PointerEvent) -> Option<PointerState> {
        let mut state = self.mouse_state(event)?;
        state.contact_geometry = PhysicalSize::new(
            number(event.as_ref(), "width").unwrap_or(1.0).max(0.0) * self.scale[0],
            number(event.as_ref(), "height").unwrap_or(1.0).max(0.0) * self.scale[1],
        );
        state.pressure = event.pressure();
        state.tangential_pressure = event.tangential_pressure();
        let tilt_x = f64::from(event.tilt_x()).to_radians().tan();
        let tilt_y = f64::from(event.tilt_y()).to_radians().tan();
        let altitude = number(event.as_ref(), "altitudeAngle")
            .unwrap_or_else(|| 1.0_f64.atan2(tilt_x.hypot(tilt_y)));
        let azimuth = number(event.as_ref(), "azimuthAngle")
            .unwrap_or_else(|| tilt_y.atan2(tilt_x).rem_euclid(std::f64::consts::TAU));
        state.orientation = PointerOrientation {
            altitude: altitude.to_f32()?,
            azimuth: azimuth.to_f32()?,
        };
        Some(state)
    }

    fn samples(self, event: &web_sys::PointerEvent, method: &str) -> Vec<PointerState> {
        // Coalescing and prediction are optional browser capabilities.
        let Some(samples) = Reflect::get(event.as_ref(), &JsValue::from_str(method))
            .ok()
            .and_then(|method| method.dyn_into::<Function>().ok())
            .and_then(|method| method.call0(event.as_ref()).ok())
            .and_then(|value| value.dyn_into::<Array>().ok())
        else {
            return Vec::new();
        };
        samples
            .iter()
            .filter_map(|sample| sample.dyn_into::<web_sys::PointerEvent>().ok())
            .filter_map(|sample| self.pointer_state(&sample))
            .collect()
    }
}

/// A browser input stream with element-owned physical capture leases.
///
/// Coordinate conversion and logical contact retirement are shared with
/// [`BrowserInput`]. Capture is acquired only for an accepted new contact, and
/// every logical retirement releases its physical lease. Hosts still decide
/// when to retire input and where to dispatch the resulting cancellations.
#[derive(Debug)]
pub struct CapturedBrowserInput {
    target: PointerTarget,
    input: BrowserInput,
}

#[derive(Debug)]
enum PointerTarget {
    Canvas(web_sys::HtmlCanvasElement),
    Viewport(web_sys::Element),
}

impl PointerTarget {
    fn element(&self) -> &web_sys::Element {
        match self {
            Self::Canvas(canvas) => canvas.as_ref(),
            Self::Viewport(element) => element,
        }
    }

    fn release(&self, id: i32) {
        let element = self.element();
        if element.has_pointer_capture(id) {
            let _ = element.release_pointer_capture(id);
        }
    }
}

impl CapturedBrowserInput {
    /// Translate canvas events into its actual framebuffer coordinate space.
    #[must_use = "Use this input stream for the canvas."]
    pub fn for_canvas(canvas: web_sys::HtmlCanvasElement) -> Self {
        Self {
            target: PointerTarget::Canvas(canvas),
            input: BrowserInput::default(),
        }
    }

    /// Translate HTML or SVG events into viewport CSS pixels.
    #[must_use = "Use this input stream for the element."]
    pub fn for_viewport(element: web_sys::Element) -> Self {
        Self {
            target: PointerTarget::Viewport(element),
            input: BrowserInput::default(),
        }
    }

    /// Translate an original pointer event and synchronize capture with its
    /// accepted logical lifetime. Synthetic or inactive pointers may not be
    /// physically capturable, but their typed event stream remains valid.
    #[must_use = "Dispatch the translated event."]
    pub fn pointer(&mut self, event: &web_sys::PointerEvent) -> Option<PointerEvent> {
        let id = event.pointer_id();
        let was_active = self.input.active.contains_key(&id);
        let translated = match &self.target {
            PointerTarget::Canvas(canvas) => self.input.pointer(canvas, event),
            PointerTarget::Viewport(_) => self.input.viewport_pointer(event),
        };
        match (was_active, self.input.active.contains_key(&id)) {
            (false, true) => {
                let _ = self.target.element().set_pointer_capture(id);
            }
            (true, false) => self.target.release(id),
            _ => {}
        }
        translated
    }

    /// Release all physical leases, clear tap history and return stable contact
    /// identities for cancellation by the surviving host or view.
    #[must_use = "Cancel the returned contacts in the surviving view."]
    pub fn retire_contacts(&mut self) -> Vec<PointerInfo> {
        self.input
            .take_contacts()
            .into_iter()
            .map(|(id, contact)| {
                self.target.release(id);
                contact
            })
            .collect()
    }
}

impl Drop for CapturedBrowserInput {
    fn drop(&mut self) {
        let _ = self.retire_contacts();
    }
}

/// Translates the browser's real pointer stream, including per-contact
/// cancellation, button chords, and click counts for retained text widgets.
#[derive(Debug, Default)]
pub struct BrowserInput {
    taps: TapCounter,
    active: BTreeMap<i32, PointerInfo>,
}

impl BrowserInput {
    /// Clear interaction history when the host loses focus or closes a modal.
    pub fn reset(&mut self) {
        let _ = self.take_contacts();
    }

    fn take_contacts(&mut self) -> BTreeMap<i32, PointerInfo> {
        self.taps.reset();
        std::mem::take(&mut self.active)
    }

    fn cancel(&mut self, id: i32) -> Option<PointerEvent> {
        let pointer = self.active.remove(&id)?;
        Some(
            self.taps
                .attach_count(PointerEvent::Cancel(pointer), [1.0; 2], None),
        )
    }

    /// Convert a DOM pointer event to the host's framebuffer coordinates.
    /// The canvas must be axis-aligned and have no CSS border or padding.
    /// Cancel/leave retain their identity even for a hidden or zero-sized canvas.
    /// The adapter owns the logical contact lifetime: a normal implicit loss of
    /// capture after release is not a cancellation, and a release or chord
    /// transition without a preceding press cannot resurrect a retired contact.
    /// Hosts still own physical DOM capture and must reset on focus/modal loss.
    #[must_use = "Dispatch the translated pointer event."]
    pub fn pointer(
        &mut self,
        canvas: &web_sys::HtmlCanvasElement,
        event: &web_sys::PointerEvent,
    ) -> Option<PointerEvent> {
        self.translate(event, || Coordinates::new(canvas))
    }

    /// Convert a DOM pointer event for an HTML/SVG view, in viewport CSS
    /// pixels at unit scale. No framebuffer or GPU is involved. Consumers
    /// use the ordinary logical position accessor on the resulting state.
    #[must_use = "Dispatch the translated pointer event."]
    pub fn viewport_pointer(&mut self, event: &web_sys::PointerEvent) -> Option<PointerEvent> {
        self.translate(event, || {
            Some(Coordinates {
                origin: [0.0; 2],
                scale: [1.0; 2],
            })
        })
    }

    fn translate(
        &mut self,
        event: &web_sys::PointerEvent,
        coordinates: impl FnOnce() -> Option<Coordinates>,
    ) -> Option<PointerEvent> {
        let id = event.pointer_id();
        let active = self.active.get(&id).copied();
        let pointer = active.unwrap_or_else(|| pointer_info(event));
        let kind = event.type_();
        match kind.as_str() {
            "pointercancel" | "lostpointercapture" => {
                return self.cancel(id);
            }
            "pointerenter" => return Some(PointerEvent::Enter(pointer)),
            "pointerleave" => {
                return Some(
                    self.taps
                        .attach_count(PointerEvent::Leave(pointer), [1.0; 2], None),
                );
            }
            _ => {}
        }
        if (kind == "pointerdown" && active.is_some()) || (kind == "pointerup" && active.is_none())
        {
            return None;
        }
        let Some((coords, state)) = coordinates()
            .and_then(|coords| coords.pointer_state(event).map(|state| (coords, state)))
        else {
            // A contact cannot continue when its coordinate space is unavailable.
            return self.cancel(id);
        };
        let changed = button(event);
        // Pointer Events reports chord transitions as pointermove, not an
        // additional pointerdown/up. Such edges belong only to an active contact.
        let chord = kind == "pointermove" && changed.is_some();
        if chord && active.is_none() {
            return None;
        }
        let down = kind == "pointerdown"
            || (chord && changed.is_some_and(|button| state.buttons.contains(button)));
        let up = kind == "pointerup" || (chord && !down);
        let translated = if down || up {
            let Some(changed) = changed else {
                // A terminal edge whose button cannot be represented must
                // still retire an active contact instead of stranding capture.
                return self.cancel(id);
            };
            if kind == "pointerdown" {
                self.active.insert(id, pointer);
            } else if kind == "pointerup" || (up && state.buttons.is_empty()) {
                self.active.remove(&id);
            }
            let edge = PointerButtonEvent {
                button: Some(changed),
                pointer,
                state,
            };
            if down {
                PointerEvent::Down(edge)
            } else {
                PointerEvent::Up(edge)
            }
        } else if kind == "pointermove" {
            PointerEvent::Move(PointerUpdate {
                pointer,
                current: state,
                coalesced: coords.samples(event, "getCoalescedEvents"),
                predicted: coords.samples(event, "getPredictedEvents"),
            })
        } else {
            return None;
        };
        Some(
            self.taps
                .attach_count(translated, coords.scale, Some(event.is_primary())),
        )
    }

    /// Translate wheel events without flattening line and page units into pixels.
    #[must_use = "Dispatch the translated scroll event."]
    pub fn wheel(
        canvas: &web_sys::HtmlCanvasElement,
        event: &web_sys::WheelEvent,
    ) -> Option<PointerEvent> {
        let coords = Coordinates::new(canvas)?;
        // Retained widgets consume movement of content, opposite to DOM wheel
        // navigation. Match the native input reducer's scroll convention.
        let mode = event.delta_mode();
        let x = -event.delta_x();
        let y = -event.delta_y();
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let delta = match mode {
            0 => ScrollDelta::PixelDelta(PhysicalPosition::new(
                x * coords.scale[0],
                y * coords.scale[1],
            )),
            1 => ScrollDelta::LineDelta(x.to_f32()?, y.to_f32()?),
            2 => ScrollDelta::PageDelta(x.to_f32()?, y.to_f32()?),
            _ => return None,
        };
        Some(PointerEvent::Scroll(PointerScrollEvent {
            pointer: MOUSE,
            state: coords.mouse_state(event)?,
            delta,
        }))
    }
}
