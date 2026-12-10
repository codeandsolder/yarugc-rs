// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! DOM event translation for host-owned canvases using the same input types as
//! native windows. The host still owns listeners, pointer capture, focus and
//! `preventDefault` policy.

use num_traits::ToPrimitive;
use web_sys::js_sys::{Array, Function, Reflect};
use web_sys::wasm_bindgen::{JsCast, JsValue};
use yarugc_ui_core::core::{
    PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo, PointerScrollEvent,
    PointerState, PointerType, PointerUpdate, ScrollDelta,
    keyboard::{Code, Key, KeyState, KeyboardEvent, Location, Modifiers},
    pointer::{PointerButtons, PointerOrientation},
};
use yarugc_ui_core::dpi::{LogicalPosition, PhysicalPosition, PhysicalSize};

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
        key: event.key().parse().unwrap_or(Key::Named(
            yarugc_ui_core::core::keyboard::NamedKey::Unidentified,
        )),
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
struct CanvasCoordinates {
    origin: [f64; 2],
    scale: [f64; 2],
}

impl CanvasCoordinates {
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

    fn logical_position(self, position: PhysicalPosition<f64>) -> LogicalPosition<f64> {
        LogicalPosition::new(position.x / self.scale[0], position.y / self.scale[1])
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
            count: u8::try_from(event.detail()).unwrap_or_default(),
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

#[derive(Debug)]
struct Tap {
    pointer: PointerInfo,
    primary: bool,
    button: Option<PointerButton>,
    position: LogicalPosition<f64>,
    up: Option<u64>,
    count: u8,
}

const TAP_INTERVAL_NS: u64 = 500_000_000;

fn tap_slop(pointer: PointerType) -> f64 {
    let pixels = match pointer {
        PointerType::Touch => 12.0,
        PointerType::Pen => 6.0,
        _ => 2.0,
    };
    pixels * std::f64::consts::SQRT_2
}

fn distance(first: LogicalPosition<f64>, second: LogicalPosition<f64>) -> f64 {
    (first.x - second.x).hypot(first.y - second.y)
}

/// Translates the browser's real pointer stream, including per-contact
/// cancellation, button chords, and click counts for retained text widgets.
#[derive(Debug, Default)]
pub struct BrowserInput {
    taps: Vec<Tap>,
}

impl BrowserInput {
    /// Clear interaction history when the host loses focus or closes a modal.
    pub fn reset(&mut self) {
        self.taps.clear();
    }

    fn down(&mut self, press: &mut PointerButtonEvent, primary: bool, coords: CanvasCoordinates) {
        let state = &mut press.state;
        let position = coords.logical_position(state.position);
        let slop = tap_slop(press.pointer.pointer_type);
        self.taps.retain(|tap| {
            tap.up
                .is_none_or(|up| state.time.saturating_sub(up) < TAP_INTERVAL_NS)
        });
        let previous = self.taps.iter().position(|tap| {
            tap.button == press.button
                && tap.pointer.pointer_type == press.pointer.pointer_type
                && (tap.pointer == press.pointer || (tap.primary && primary))
                && tap.up.is_some_and(|up| up <= state.time)
                && distance(tap.position, position) < slop
        });
        let count = previous.map_or(1, |index| {
            self.taps.swap_remove(index).count.saturating_add(1)
        });
        self.taps
            .retain(|tap| tap.pointer != press.pointer || tap.button != press.button);
        state.count = state.count.max(count);
        self.taps.push(Tap {
            pointer: press.pointer,
            primary,
            button: press.button,
            position,
            up: None,
            count: state.count,
        });
    }

    fn up(&mut self, release: &mut PointerButtonEvent, coords: CanvasCoordinates) {
        let Some(index) = self.taps.iter().position(|tap| {
            tap.pointer == release.pointer && tap.button == release.button && tap.up.is_none()
        }) else {
            return;
        };
        let tap = &mut self.taps[index];
        release.state.count = tap.count;
        let position = coords.logical_position(release.state.position);
        if distance(tap.position, position) < tap_slop(release.pointer.pointer_type) {
            tap.up = Some(release.state.time);
        } else {
            self.taps.swap_remove(index);
        }
    }

    fn cancel(&mut self, pointer: PointerInfo) -> PointerEvent {
        self.taps.retain(|tap| tap.pointer != pointer);
        PointerEvent::Cancel(pointer)
    }

    /// Convert a DOM pointer event to the host's framebuffer coordinates.
    /// The canvas must be axis-aligned and have no CSS border or padding.
    /// Cancel/leave retain their identity even for a hidden or zero-sized canvas.
    #[must_use = "Dispatch the translated pointer event."]
    pub fn pointer(
        &mut self,
        canvas: &web_sys::HtmlCanvasElement,
        event: &web_sys::PointerEvent,
    ) -> Option<PointerEvent> {
        let pointer = pointer_info(event);
        let kind = event.type_();
        match kind.as_str() {
            "pointercancel" | "lostpointercapture" => {
                return Some(self.cancel(pointer));
            }
            "pointerenter" => return Some(PointerEvent::Enter(pointer)),
            "pointerleave" => return Some(PointerEvent::Leave(pointer)),
            _ => {}
        }
        let Some((coords, mut state)) = CanvasCoordinates::new(canvas)
            .and_then(|coords| coords.pointer_state(event).map(|state| (coords, state)))
        else {
            // A hidden canvas cannot map the release position. Cancel the
            // contact instead of leaving capture stuck.
            return (kind == "pointerup" || (kind == "pointermove" && event.button() >= 0))
                .then(|| self.cancel(pointer));
        };
        let changed = button(event);
        // Pointer Events reports chord transitions as pointermove, not an
        // additional pointerdown/up. Deliver the actual button edge.
        let down = kind == "pointerdown"
            || (kind == "pointermove"
                && changed.is_some_and(|button| state.buttons.contains(button)));
        let up = kind == "pointerup" || (kind == "pointermove" && changed.is_some() && !down);
        if down || up {
            let mut edge = PointerButtonEvent {
                button: Some(changed?),
                pointer,
                state,
            };
            return Some(if down {
                self.down(&mut edge, event.is_primary(), coords);
                PointerEvent::Down(edge)
            } else {
                self.up(&mut edge, coords);
                PointerEvent::Up(edge)
            });
        }
        if kind != "pointermove" {
            return None;
        }
        if let Some(tap) = self
            .taps
            .iter()
            .find(|tap| tap.pointer == pointer && tap.up.is_none())
        {
            state.count = tap.count;
        }
        let mut coalesced = coords.samples(event, "getCoalescedEvents");
        let mut predicted = coords.samples(event, "getPredictedEvents");
        for sample in coalesced.iter_mut().chain(&mut predicted) {
            sample.count = state.count;
        }
        Some(PointerEvent::Move(PointerUpdate {
            pointer,
            current: state,
            coalesced,
            predicted,
        }))
    }

    /// Translate wheel events without flattening line and page units into pixels.
    #[must_use = "Dispatch the translated scroll event."]
    pub fn wheel(
        canvas: &web_sys::HtmlCanvasElement,
        event: &web_sys::WheelEvent,
    ) -> Option<PointerEvent> {
        let coords = CanvasCoordinates::new(canvas)?;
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
