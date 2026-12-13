// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared native and browser retained animation behavior.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
use yarugc::CachedWindow;
use yarugc_ui_core::{
    accesskit::Role,
    app::{RenderDiagnostics, RenderRootOptions, WindowSizePolicy},
    core::{
        ChildrenIds, DefaultProperties, LayoutCtx, MeasureCtx, NewWidget, NoAction, PaintCtx,
        PropertiesMut, PropertiesRef, RegisterCtx, Update, UpdateCtx, Widget,
    },
    dpi::PhysicalSize,
    imaging::Painter,
    kurbo::{Axis, Size},
    layout::{LenReq, Length},
    util::{Duration, Instant},
};

#[derive(Debug)]
struct Probe {
    elapsed: Rc<RefCell<Vec<u64>>>,
    continuing: Rc<Cell<bool>>,
}

impl Widget for Probe {
    type Action = NoAction;

    fn register_children(&mut self, _: &mut RegisterCtx<'_>) {}
    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }
    fn accessibility_role(&self) -> Role {
        Role::GenericContainer
    }
    fn measure(
        &mut self,
        _: &mut MeasureCtx<'_>,
        _: &PropertiesRef<'_>,
        _: Axis,
        _: LenReq,
        _: Option<Length>,
    ) -> Length {
        Length::px(4.0)
    }
    fn layout(&mut self, _: &mut LayoutCtx<'_>, _: &PropertiesRef<'_>, _: Size) {}
    fn paint(&mut self, _: &mut PaintCtx<'_>, _: &PropertiesRef<'_>, _: &mut Painter<'_>) {}

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _: &mut PropertiesMut<'_>, event: &Update) {
        if matches!(event, Update::WidgetAdded) {
            ctx.request_anim_frame();
        }
    }

    fn on_anim_frame(&mut self, ctx: &mut UpdateCtx<'_>, _: &mut PropertiesMut<'_>, elapsed: u64) {
        self.elapsed.borrow_mut().push(elapsed);
        if self.continuing.get() {
            ctx.request_anim_frame();
        }
        ctx.request_paint_only();
    }
}

pub(super) fn exercise_animation() {
    let elapsed = Rc::new(RefCell::new(Vec::new()));
    let continuing = Rc::new(Cell::new(true));
    let widget = NewWidget::new(Probe {
        elapsed: Rc::clone(&elapsed),
        continuing: Rc::clone(&continuing),
    });
    let id = widget.id();
    let mut window = CachedWindow::new(
        widget,
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            diagnostics: RenderDiagnostics::default(),
            font_context: yarugc_ui_core::app::empty_font_context(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(16, 16),
            scale_factor: 1.0,
        },
        |_| {},
    );
    let base = Instant::now();
    let time = |ms| base + Duration::from_millis(ms);
    assert!(window.needs_animation(), "new widget schedules a frame");
    window.root().advance_animation(time(100));
    window.root().advance_animation(time(116));
    window.root().advance_animation(time(116));
    window.root().advance_animation(time(115));
    assert_eq!(
        &*elapsed.borrow(),
        &[0, 16_000_000],
        "only chronological continuing frames dispatch"
    );
    window.root().pause_animation();
    assert!(
        window.needs_animation(),
        "pausing preserves pending animation"
    );
    window.root().advance_animation(time(10_000));
    continuing.set(false);
    window.root().advance_animation(time(10_010));
    assert!(
        !window.needs_animation(),
        "finished widget does not keep host scheduling alive"
    );
    window.root().advance_animation(time(20_000));
    assert_eq!(
        &*elapsed.borrow(),
        &[0, 16_000_000, 0, 10_000_000],
        "hidden time is not charged and idle frames do not dispatch"
    );
    continuing.set(true);
    assert!(
        window
            .root()
            .edit_widget(
                id,
                |mut widget: yarugc_ui_core::core::WidgetMut<'_, Probe>| widget
                    .ctx
                    .request_anim_frame()
            )
            .is_some(),
        "probe can restart animation"
    );
    window.root().advance_animation(time(30_000));
    assert_eq!(
        &*elapsed.borrow(),
        &[0, 16_000_000, 0, 10_000_000, 0],
        "a fresh animation has zero elapsed time after idle"
    );
}
