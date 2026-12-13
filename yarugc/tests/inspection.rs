// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Platform-independent navigation behavior through the retained pointer contract.

#![cfg(feature = "inspection")]

use std::num::NonZeroU32;
use yarugc::{
    inspection::{InspectionNavigation, NavigationEffect, NavigationError},
    ui::{
        core::{
            PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo,
            PointerScrollEvent, PointerState, PointerType, PointerUpdate, ScrollDelta,
            keyboard::Modifiers,
        },
        dpi::PhysicalPosition,
    },
};
use yarugc_engine::{
    inspection::{Camera, Orientation, PanelSelection},
    scene::Viewport,
};

const PRIMARY: PointerInfo = PointerInfo {
    pointer_id: Some(PointerId::PRIMARY),
    pointer_type: PointerType::Mouse,
    persistent_device_id: None,
};

fn nav() -> InspectionNavigation {
    InspectionNavigation::new(NonZeroU32::MIN.saturating_add(2))
}

fn state(point: [f64; 2], scale: f64, modifiers: Modifiers) -> PointerState {
    PointerState {
        position: PhysicalPosition::new(point[0], point[1]),
        scale_factor: scale,
        modifiers,
        ..PointerState::default()
    }
}

const fn edge(
    pointer: PointerInfo,
    state: PointerState,
    button: PointerButton,
    down: bool,
) -> PointerEvent {
    let edge = PointerButtonEvent {
        pointer,
        button: Some(button),
        state,
    };
    if down {
        PointerEvent::Down(edge)
    } else {
        PointerEvent::Up(edge)
    }
}

const fn motion(pointer: PointerInfo, state: PointerState) -> PointerEvent {
    PointerEvent::Move(PointerUpdate {
        pointer,
        current: state,
        coalesced: vec![],
        predicted: vec![],
    })
}

fn press(
    nav: &mut InspectionNavigation,
    point: [f64; 2],
    scale: f64,
    viewport: Viewport,
    modifiers: Modifiers,
) {
    let _ = nav.pointer(
        &edge(
            PRIMARY,
            state(point, scale, modifiers),
            PointerButton::Primary,
            true,
        ),
        Some(viewport),
    );
}

fn release(nav: &mut InspectionNavigation, point: [f64; 2], scale: f64) -> NavigationEffect {
    nav.pointer(
        &edge(
            PRIMARY,
            state(point, scale, Modifiers::empty()),
            PointerButton::Primary,
            false,
        ),
        None,
    )
}

fn close(a: f32, b: f32) {
    assert!((a - b).abs() <= 2e-6, "{a} != {b}");
}

#[test]
fn input_revision_distinguishes_global_retirement_from_contact_completion()
-> Result<(), Box<dyn std::error::Error>> {
    let mut nav = nav();
    let viewport = Viewport::horizontal_panel([300, 300], 3, 0)?;
    let revision = nav.input_revision();
    press(&mut nav, [20., 100.], 1., viewport, Modifiers::empty());
    let _ = release(&mut nav, [20., 100.], 1.);
    assert_eq!(
        nav.input_revision(),
        revision,
        "normal release preserves other contacts and tap history"
    );
    press(&mut nav, [20., 100.], 1., viewport, Modifiers::empty());
    let _ = nav.pointer(&PointerEvent::Cancel(PRIMARY), None);
    assert!(!nav.dragging());
    assert_eq!(
        nav.input_revision(),
        revision,
        "one cancelled contact does not retire other contacts"
    );
    nav.set_camera(nav.camera())?;
    assert_eq!(
        nav.input_revision(),
        revision,
        "unchanged camera preserves input and picks"
    );
    nav.set_selection(PanelSelection::Single(1))?;
    assert_ne!(
        nav.input_revision(),
        revision,
        "layout change retires even without a scene drag"
    );
    let revision = nav.input_revision();
    nav.set_wireframe(true);
    assert_eq!(
        nav.input_revision(),
        revision,
        "visual-only settings do not retire input"
    );
    nav.cancel();
    assert_ne!(
        nav.input_revision(),
        revision,
        "host blur retires modal contacts as well"
    );
    Ok(())
}

#[test]
fn clicks_do_not_orbit_and_drag_threshold_is_sticky() -> Result<(), Box<dyn std::error::Error>> {
    let mut nav = nav();
    let viewport = Viewport::horizontal_panel([257, 256], 3, 0)?;
    let camera = nav.camera();
    press(&mut nav, [20., 100.], 2., viewport, Modifiers::empty());
    assert!(nav.dragging(), "press starts gesture");
    assert_eq!(
        nav.pointer(
            &motion(PRIMARY, state([24., 104.], 2., Modifiers::empty())),
            None
        ),
        NavigationEffect::None,
        "motion below logical slop does not redraw"
    );
    assert_eq!(
        nav.camera(),
        camera,
        "subthreshold motion leaves camera unchanged"
    );
    assert_eq!(
        release(&mut nav, [25., 104.], 2.),
        NavigationEffect::Pick([25., 104.]),
        "release within slop requests exact pick"
    );
    assert!(!nav.dragging(), "release clears gesture");

    press(&mut nav, [20., 100.], 2., viewport, Modifiers::empty());
    assert_eq!(
        nav.pointer(
            &motion(PRIMARY, state([40., 100.], 2., Modifiers::empty())),
            None
        ),
        NavigationEffect::Redraw,
        "motion above slop orbits"
    );
    close(nav.camera().yaw, camera.yaw + 0.08);
    assert_eq!(
        nav.pointer(
            &motion(PRIMARY, state([20., 100.], 2., Modifiers::empty())),
            None
        ),
        NavigationEffect::Redraw,
        "returning to origin still orbits"
    );
    assert_eq!(
        release(&mut nav, [20., 100.], 2.),
        NavigationEffect::None,
        "completed drag cannot become click"
    );
    close(nav.camera().yaw, camera.yaw);

    // Touch/pointer release may be the only sample after the down.
    press(&mut nav, [20., 100.], 2., viewport, Modifiers::empty());
    assert_eq!(
        release(&mut nav, [40., 100.], 2.),
        NavigationEffect::Redraw,
        "release-only motion beyond slop orbits"
    );
    close(nav.camera().yaw, camera.yaw + 0.08);
    Ok(())
}

#[test]
fn coalesced_motion_matches_unbatched_navigation_and_predictions_preserve_clicks()
-> Result<(), Box<dyn std::error::Error>> {
    let mut batched = nav();
    let mut separate = nav();
    let viewport = Viewport::horizontal_panel([400, 300], 1, 0)?;
    let sample = |point, time| PointerState {
        time,
        ..state(point, 2.0, Modifiers::empty())
    };
    let start = [20., 100.];
    for navigation in [&mut batched, &mut separate] {
        let _ = navigation.pointer(
            &edge(PRIMARY, sample(start, 10), PointerButton::Primary, true),
            Some(viewport),
        );
    }
    let path = [
        sample([40., 100.], 11),
        sample([30., 104.], 12),
        sample(start, 13),
    ];
    let changed = batched.pointer(
        &PointerEvent::Move(PointerUpdate {
            pointer: PRIMARY,
            current: path[2].clone(),
            coalesced: path[..2].to_vec(),
            predicted: vec![sample([200., 100.], 14)],
        }),
        None,
    );
    assert_eq!(
        changed,
        NavigationEffect::Redraw,
        "actual excursion is a drag"
    );
    for sample in path {
        let _ = separate.pointer(&motion(PRIMARY, sample), None);
    }
    assert_eq!(
        batched.camera(),
        separate.camera(),
        "coalescing does not alter orbit"
    );
    assert_eq!(
        batched.pointer(
            &edge(PRIMARY, sample(start, 14), PointerButton::Primary, false),
            None
        ),
        NavigationEffect::None,
        "returning actual drag must not pick"
    );

    let camera = batched.camera();
    let _ = batched.pointer(
        &edge(PRIMARY, sample(start, 20), PointerButton::Primary, true),
        Some(viewport),
    );
    assert_eq!(
        batched.pointer(
            &PointerEvent::Move(PointerUpdate {
                pointer: PRIMARY,
                current: sample(start, 21),
                coalesced: vec![sample([200., 100.], 19)],
                predicted: vec![sample([200., 100.], 22)],
            }),
            None
        ),
        NavigationEffect::None,
        "predictions and pre-press samples are not actual drag movement"
    );
    assert_eq!(batched.camera(), camera);
    assert_eq!(
        batched.pointer(
            &edge(PRIMARY, sample(start, 22), PointerButton::Primary, false),
            None
        ),
        NavigationEffect::Pick(start)
    );
    Ok(())
}

#[test]
fn only_the_initiating_pointer_and_button_can_end_a_gesture()
-> Result<(), Box<dyn std::error::Error>> {
    let mut nav = nav();
    let viewport = Viewport::horizontal_panel([257, 256], 3, 0)?;
    let camera = nav.camera();
    let unknown = PointerButtonEvent {
        pointer: PRIMARY,
        button: None,
        state: state([20., 100.], 1., Modifiers::empty()),
    };
    let _ = nav.pointer(&PointerEvent::Down(unknown.clone()), Some(viewport));
    assert!(
        !nav.dragging(),
        "unrecognized button cannot start a primary gesture"
    );
    assert_eq!(
        nav.pointer(&PointerEvent::Up(unknown), None),
        NavigationEffect::None
    );
    press(&mut nav, [20., 100.], 1., viewport, Modifiers::empty());
    let other = PointerInfo {
        pointer_id: PointerId::new(9),
        pointer_type: PointerType::Touch,
        ..PRIMARY
    };
    let other_state = state([50., 120.], 1., Modifiers::empty());
    for event in [
        edge(other, other_state.clone(), PointerButton::Primary, true),
        motion(other, other_state.clone()),
        edge(other, other_state.clone(), PointerButton::Primary, false),
        PointerEvent::Cancel(other),
        edge(PRIMARY, other_state, PointerButton::Secondary, false),
    ] {
        assert_eq!(
            nav.pointer(&event, Some(viewport)),
            NavigationEffect::None,
            "unrelated contact or button cannot navigate"
        );
        assert!(nav.dragging(), "initiating contact retains gesture");
        assert_eq!(
            nav.camera(),
            camera,
            "unrelated events leave camera unchanged"
        );
    }
    assert_eq!(
        release(&mut nav, [20., 100.], 1.),
        NavigationEffect::Pick([20., 100.]),
        "original contact releases to pick"
    );
    press(&mut nav, [20., 100.], 1., viewport, Modifiers::empty());
    let _ = nav.pointer(
        &PointerEvent::Cancel(PointerInfo {
            pointer_id: None,
            ..PRIMARY
        }),
        None,
    );
    assert!(!nav.dragging(), "global cancel clears gesture");
    assert_eq!(
        release(&mut nav, [20., 100.], 1.),
        NavigationEffect::None,
        "release after cancel cannot pick"
    );
    Ok(())
}

#[test]
fn pan_uses_the_captured_exact_panel_dimensions() -> Result<(), Box<dyn std::error::Error>> {
    let mut nav = nav();
    let layout = nav.layout([257, 256]).ok_or("valid three-panel layout")?;
    let (_, first) = layout.panel_at([84., 80.]).ok_or("left seam pixel")?;
    let (_, second) = layout.panel_at([85., 80.]).ok_or("right seam pixel")?;
    press(&mut nav, [84., 80.], 1., first, Modifiers::SHIFT);
    // Cross the seam: the same drag must not change its scaling.
    assert_eq!(
        nav.pointer(
            &motion(PRIMARY, state([101., 96.], 1., Modifiers::empty())),
            Some(second)
        ),
        NavigationEffect::Redraw,
        "pan across seam redraws using captured viewport"
    );
    close(nav.camera().pan[0], 0.4);
    close(nav.camera().pan[1], -0.125);
    assert_eq!(
        release(&mut nav, [101., 96.], 1.),
        NavigationEffect::None,
        "pan release never requests pick"
    );
    assert!(!nav.dragging(), "pan release clears capture");
    Ok(())
}

#[test]
fn wheel_units_and_dpi_use_one_logical_zoom_policy() -> Result<(), Box<dyn std::error::Error>> {
    let mut line = nav();
    let mut pixel = nav();
    let viewport = Viewport::horizontal_panel([400, 600], 1, 0)?;
    let scroll = |delta, scale| {
        PointerEvent::Scroll(PointerScrollEvent {
            pointer: PRIMARY,
            state: state([50., 100.], scale, Modifiers::empty()),
            delta,
        })
    };
    let _ = line.pointer(&scroll(ScrollDelta::LineDelta(0., 2.), 1.), Some(viewport));
    let _ = pixel.pointer(
        &scroll(ScrollDelta::PixelDelta(PhysicalPosition::new(0., 64.)), 2.),
        Some(viewport),
    );
    close(line.camera().zoom, pixel.camera().zoom);
    let initial = nav().camera().zoom;
    assert!(
        line.camera().zoom > initial,
        "positive wheel delta increases zoom"
    );
    let _ = line.zoom(f64::MAX);
    close(line.camera().zoom, 100.);
    let _ = line.zoom(f64::MIN_POSITIVE);
    close(line.camera().zoom, 0.08);
    let before = line.camera();
    assert_eq!(
        line.zoom(f64::NAN),
        NavigationEffect::None,
        "nonfinite zoom factor is ignored"
    );
    assert_eq!(
        line.camera(),
        before,
        "invalid zoom leaves camera unchanged"
    );
    assert_eq!(
        line.pointer(&scroll(ScrollDelta::LineDelta(0., 2.), 1.), None),
        NavigationEffect::None,
        "wheel outside displayed panel does not navigate"
    );
    Ok(())
}

#[test]
fn layout_projection_and_programmatic_camera_share_render_math()
-> Result<(), Box<dyn std::error::Error>> {
    let mut nav = nav();
    let orientation = Orientation::from_rows([[0., -1., 0.], [1., 0., 0.], [0., 0., 1.]])?;
    nav.set_camera(Camera {
        zoom: 2.,
        orientation,
        ..nav.camera()
    })?;
    let extent = nav
        .projected_extent([1200, 600])
        .ok_or("valid projected extent")?;
    assert!(
        (extent - 400.).abs() < 0.001,
        "three-panel projection matches widest panel"
    );
    nav.set_selection(PanelSelection::Single(2))?;
    assert!(
        (nav.projected_extent([1200, 600])
            .ok_or("valid projected extent")?
            - 600.)
            .abs()
            < 0.001,
        "single-panel projection uses full extent"
    );
    assert_eq!(
        nav.set_selection(PanelSelection::Single(3)),
        Err(NavigationError::InvalidPanel),
        "out-of-range selection is rejected"
    );
    assert_eq!(
        nav.selection(),
        PanelSelection::Single(2),
        "failed selection preserves previous choice"
    );
    assert_eq!(
        nav.set_camera(Camera {
            zoom: 0.,
            ..nav.camera()
        }),
        Err(NavigationError::InvalidCamera),
        "nonpositive zoom is rejected"
    );
    nav.fit();
    assert_eq!(
        nav.camera().orientation,
        orientation,
        "fit preserves model orientation"
    );
    close(nav.camera().zoom, Camera::default().zoom);
    assert!(
        nav.projected_extent([0, 600]).is_none(),
        "zero-sized output has no projection"
    );
    Ok(())
}
