// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use yarugc::{InputRouter, PlacedWindow, Placement};
use yarugc_ui_core::app::{
    RenderDiagnostics, RenderRoot, RenderRootOptions, RenderRootSignal, WindowSizePolicy,
};
use yarugc_ui_core::core::keyboard::Key;
use yarugc_ui_core::core::{
    PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo, PointerState,
    PointerType, PointerUpdate, TextEvent, Widget,
};
use yarugc_ui_core::dpi::{PhysicalPosition, PhysicalSize};
use yarugc_ui_core::kurbo::{Affine, Rect};
use yarugc_ui_core::properties::Dimensions;
use yarugc_widgets::widgets::{Button, SizedBox};

const MOUSE: PointerInfo = PointerInfo {
    pointer_id: Some(PointerId::PRIMARY),
    persistent_device_id: None,
    pointer_type: PointerType::Mouse,
};

fn button_root() -> (RenderRoot, Rc<Cell<u32>>) {
    let actions = Rc::new(Cell::new(0));
    let sink = Rc::clone(&actions);
    let root = RenderRoot::new(
        Button::new(SizedBox::empty().prepare())
            .prepare()
            .with_props(Dimensions::STRETCH),
        move |signal| {
            if matches!(signal, RenderRootSignal::Action(..)) {
                sink.set(sink.get() + 1);
            }
        },
        RenderRootOptions {
            default_properties: Arc::new(yarugc_widgets::theme::default_property_set()),
            diagnostics: RenderDiagnostics::default(),
            font_context: yarugc_ui_core::app::empty_font_context(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(128, 128),
            scale_factor: 2.0,
        },
    );
    (root, actions)
}

fn press(pointer: PointerInfo, point: [f64; 2], down: bool) -> PointerEvent {
    let mut state = PointerState {
        position: PhysicalPosition::new(point[0], point[1]),
        ..PointerState::default()
    };
    if down {
        state.buttons.insert(PointerButton::Primary);
    }
    let event = PointerButtonEvent {
        button: Some(PointerButton::Primary),
        pointer,
        state,
    };
    if down {
        PointerEvent::Down(event)
    } else {
        PointerEvent::Up(event)
    }
}

fn movement(point: [f64; 2]) -> PointerEvent {
    PointerEvent::Move(PointerUpdate {
        pointer: MOUSE,
        current: PointerState {
            position: PhysicalPosition::new(point[0], point[1]),
            ..PointerState::default()
        },
        coalesced: Vec::new(),
        predicted: Vec::new(),
    })
}

pub(super) fn exercise_input() {
    let (mut back, back_actions) = button_root();
    let (mut front, front_actions) = button_root();
    let back_id = back.root_id();
    let front_id = front.root_id();
    let back_placement = Placement::rect(Rect::new(100.0, 100.0, 228.0, 228.0));
    // Reflected/rotated transform, translated to the front of the back window.
    let front_placement =
        Placement::from_transform(Affine::new([0.0, -128.0, -128.0, 0.0, 292.0, 228.0]))
            .clipped(Rect::new(164.0, 100.0, 260.0, 228.0));
    let mut windows = [
        PlacedWindow {
            root: &mut back,
            placement: &back_placement,
        },
        PlacedWindow {
            root: &mut front,
            placement: &front_placement,
        },
    ];
    let mut router = InputRouter::default();
    let dispatch = router.pointer(&mut windows, press(MOUSE, [190.0, 160.0], true));
    assert_eq!(
        dispatch.target,
        Some(front_id),
        "topmost clipped root owns the press"
    );
    assert!(dispatch.consumed(), "a UI hit cannot reach the scene");
    assert_eq!(
        router.focused(),
        Some(front_id),
        "frontmost visible root receives focus"
    );
    assert!(
        windows[1].root.captures_pointer(&MOUSE),
        "front button owns capture"
    );
    assert!(
        windows[0].root.pointer_capture_target().is_none(),
        "occluded root does not receive press"
    );
    router.pointer(&mut windows, press(MOUSE, [190.0, 160.0], false));
    assert_eq!(front_actions.get(), 1, "transformed front button activates");
    // Press in the back-only area, release over the front. Capture still sees
    // the release, but the obscured back widget must not activate.
    router.pointer(&mut windows, press(MOUSE, [120.0, 160.0], true));
    assert_eq!(
        router.focused(),
        Some(back_id),
        "focus transfers to back root"
    );
    assert!(
        windows[0].root.captures_pointer(&MOUSE),
        "back owns the new capture"
    );
    router.pointer(&mut windows, movement([190.0, 160.0]));
    router.pointer(&mut windows, press(MOUSE, [190.0, 160.0], false));
    assert_eq!(
        back_actions.get(),
        0,
        "release through an occluder is not a click"
    );
    assert!(
        windows[0].root.pointer_capture_target().is_none(),
        "release ends capture outside visible region"
    );
    // The front window extends to x=292 but its clip ends at x=260.
    router.pointer(&mut windows, press(MOUSE, [240.0, 160.0], true));
    let dispatch = router.pointer(&mut windows, press(MOUSE, [275.0, 160.0], false));
    assert_eq!(
        dispatch.target,
        Some(front_id),
        "capture owns the release outside its visible clip"
    );
    assert!(
        dispatch.consumed(),
        "captured release cannot reach the scene"
    );
    assert_eq!(
        front_actions.get(),
        1,
        "release in clipped-out content is not a click"
    );
    assert!(
        windows[1].root.pointer_capture_target().is_none(),
        "clip does not swallow release"
    );
    verify_unknown_edge(&mut router, &mut windows, front_id);
    verify_contact_and_focus(&mut router, &mut windows, &front_actions, &back_actions);
    verify_independent_contacts(&mut router, &mut windows, &front_actions, &back_actions);
}

fn verify_unknown_edge(
    router: &mut InputRouter,
    windows: &mut [PlacedWindow<'_>],
    front_id: yarugc_ui_core::core::WidgetId,
) {
    let dispatch = router.pointer(windows, movement([400.0, 400.0]));
    assert_eq!(dispatch.target, None, "outside motion has no UI owner");
    let mut unknown = press(MOUSE, [190.0, 160.0], true);
    if let PointerEvent::Down(event) = &mut unknown {
        event.button = None;
    }
    let dispatch = router.pointer(windows, unknown);
    assert_eq!(
        dispatch.target,
        Some(front_id),
        "unknown edge remains occluded"
    );
    assert!(dispatch.consumed(), "unknown edge cannot click through");
    assert!(
        !dispatch.handled.is_handled(),
        "unknown edge is not dispatched as a primary click"
    );
    assert!(
        windows[1].root.pointer_capture_target().is_none(),
        "unknown edge does not acquire capture"
    );
}

fn verify_contact_and_focus(
    router: &mut InputRouter,
    windows: &mut [PlacedWindow<'_>],
    front_actions: &Cell<u32>,
    back_actions: &Cell<u32>,
) {
    // Another contact cannot release the first contact's capture.
    let other = PointerInfo {
        pointer_id: PointerId::new(7),
        pointer_type: PointerType::Touch,
        ..MOUSE
    };
    router.pointer(windows, press(MOUSE, [190.0, 160.0], true));
    router.pointer(windows, press(other, [190.0, 160.0], false));
    assert!(
        windows[1].root.captures_pointer(&MOUSE),
        "unrelated contact cannot release capture"
    );
    let dispatch = router.pointer(windows, PointerEvent::Cancel(MOUSE));
    assert!(
        dispatch.consumed(),
        "captured contact cancellation belongs to its UI root"
    );
    assert!(
        windows[1].root.pointer_capture_target().is_none(),
        "cancel reaches captured root"
    );
    router.text(windows, &TextEvent::key_down(Key::Character(" ".into())));
    router.text(windows, &TextEvent::key_up(Key::Character(" ".into())));
    assert_eq!(
        front_actions.get(),
        2,
        "keyboard activation reaches focused root only"
    );
    assert_eq!(back_actions.get(), 0, "keyboard is never broadcast");
    router.text(windows, &TextEvent::WindowFocusChange(false));
    assert_eq!(router.focused(), None, "host blur clears routed focus");
    assert!(!windows[1].root.window_focused(), "host blur reaches root");
}

fn verify_independent_contacts(
    router: &mut InputRouter,
    windows: &mut [PlacedWindow<'_>],
    front_actions: &Cell<u32>,
    back_actions: &Cell<u32>,
) {
    let other = PointerInfo {
        pointer_id: PointerId::new(8),
        pointer_type: PointerType::Touch,
        ..MOUSE
    };
    let front_id = windows[1].root.root_id();
    let back_id = windows[0].root.root_id();
    let front_before = front_actions.get();
    let back_before = back_actions.get();
    router.pointer(windows, press(MOUSE, [190.0, 160.0], true));
    let outside = router.pointer(windows, press(other, [400.0, 400.0], true));
    assert!(
        !outside.consumed(),
        "outside contact belongs to the host scene"
    );
    assert_eq!(
        router.focused(),
        Some(front_id),
        "outside contact does not blur active capture"
    );
    router.pointer(windows, press(other, [400.0, 400.0], false));
    router.pointer(windows, press(other, [120.0, 160.0], true));
    assert_eq!(
        router.focused(),
        Some(front_id),
        "independent contact cannot cancel capture through focus transfer"
    );
    assert!(
        windows[1].root.captures_pointer(&MOUSE),
        "original capture survives independent press"
    );
    assert!(
        windows[0].root.captures_pointer(&other),
        "independent root captures its own contact"
    );
    router.pointer(windows, press(other, [120.0, 160.0], false));
    router.pointer(windows, press(MOUSE, [190.0, 160.0], false));
    assert_eq!(
        front_actions.get(),
        front_before + 1,
        "original interaction completes"
    );
    assert_eq!(
        back_actions.get(),
        back_before + 1,
        "independent interaction completes"
    );
    router.pointer(windows, press(other, [120.0, 160.0], true));
    assert_eq!(
        router.focused(),
        Some(back_id),
        "focus transfers after captures finish"
    );
    router.pointer(windows, press(MOUSE, [190.0, 160.0], true));
    assert!(
        windows[1].root.captures_pointer(&MOUSE),
        "unfocused root can hold an independent capture"
    );
    router.text(windows, &TextEvent::WindowFocusChange(false));
    assert!(
        windows[0].root.pointer_capture_target().is_none(),
        "explicit host blur still cancels capture"
    );
    assert!(
        windows[1].root.pointer_capture_target().is_none(),
        "host blur cancels independent capture in an unfocused root too"
    );
}
