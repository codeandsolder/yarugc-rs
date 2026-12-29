// Copyright 2025 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use accesskit::{Node, Role};
use tracing::{Span, trace_span};

use crate::core::ScrollPolicy;
use crate::core::pointer::PointerButton;
use crate::core::{
    AccessCtx, ArcStr, ChildrenIds, DragTracker, EventCtx, LayoutCtx, MeasureCtx, MutateCtx,
    PaintCtx, PointerButtonEvent, PointerEvent, PointerScrollEvent, PropertiesMut, PropertiesRef,
    RegisterCtx, Widget, WidgetId, WidgetMut, actual_pointer_samples,
};
use crate::imaging::{Painter, record::Scene};
use crate::kurbo::{Axis, Point, Size, Vec2};
use crate::layout::{LenReq, Length};

/// The preferred size of the square Canvas.
const DEFAULT_LENGTH: Length = crate::layout::length!(100.);

/// A widget allowing custom drawing.
///
/// Use [`Canvas::update_scene`] to record drawing commands into the retained
/// `imaging` [`record::Scene`](Scene). Painting replays that scene without invoking
/// the drawing callback again.
#[derive(Default)]
pub struct Canvas {
    alt_text: Option<ArcStr>,
    /// The drawable area size after the first layout.
    size: Option<Size>,
    scene: Scene,
    interactive: bool,
    drag: Option<DragTracker>,
}

impl std::fmt::Debug for Canvas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Canvas")
            .field("size", &self.size)
            .field("has_alt_text", &self.alt_text.is_some())
            .finish_non_exhaustive()
    }
}

// --- MARK: BUILDERS
impl Canvas {
    /// Sets the text that will describe the canvas to screen readers.
    ///
    /// Users are encouraged to set alt text for the canvas.
    /// If possible, the alt-text should succinctly describe what the canvas represents.
    ///
    /// If the canvas is decorative users should set alt text to `""`.
    /// If it's too hard to describe through text, the alt text should be left unset.
    /// This allows accessibility clients to know that there is no accessible description of the canvas content.
    #[must_use = "Use the configured value."]
    pub fn with_alt_text(mut self, alt_text: impl Into<ArcStr>) -> Self {
        self.alt_text = Some(alt_text.into());
        self
    }
}

// --- MARK: METHODS
impl Canvas {
    /// Enables pointer gestures for this canvas.
    #[must_use = "Use the configured canvas."]
    pub const fn interactive(mut self, enabled: bool) -> Self {
        self.interactive = enabled;
        self
    }

    /// Returns the current content-box size, or zero before the first layout.
    #[must_use = "Use the returned value."]
    pub const fn size(&self) -> Size {
        match self.size {
            Some(size) => size,
            None => Size::ZERO,
        }
    }
}

// --- MARK: WIDGETMUT
impl Canvas {
    /// Changes whether the canvas consumes pointer gestures.
    pub const fn set_interactive(this: &mut WidgetMut<'_, Self>, enabled: bool) {
        this.widget.interactive = enabled;
        if !enabled {
            this.widget.drag = None;
        }
    }

    /// Updates the canvas scene.
    pub fn update_scene(
        this: &mut WidgetMut<'_, Self>,
        f: impl FnOnce(&mut MutateCtx<'_>, &mut Scene, Size),
    ) {
        let size = this.widget.size();
        this.widget.scene.clear();
        f(&mut this.ctx, &mut this.widget.scene, size);
        this.ctx.request_paint_only();
    }

    /// Sets the text that will describe the canvas to screen readers.
    ///
    /// See [`Canvas::with_alt_text`] for details.
    pub fn set_alt_text(this: &mut WidgetMut<'_, Self>, alt_text: Option<impl Into<ArcStr>>) {
        let alt_text = alt_text.map(Into::into);
        if this.widget.alt_text != alt_text {
            this.widget.alt_text = alt_text;
            this.ctx.request_accessibility_update();
        }
    }
}

/// An input gesture in the canvas's logical content-box coordinate space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CanvasInput {
    /// A completed primary click (not a drag).
    Click(Point),
    /// Incremental primary drag displacement in logical pixels.
    Drag(Vec2),
    /// Wheel displacement in logical pixels, with its local anchor.
    Scroll {
        /// Pointer position.
        position: Point,
        /// Wheel delta in logical content-motion units, normalized across hosts.
        delta: Vec2,
    },
}

/// Notifications emitted by a canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CanvasAction {
    /// First layout or a change in content-box size.
    Resized(Size),
    /// User interaction with an interactive canvas.
    Input(CanvasInput),
}

// --- MARK: IMPL WIDGET
impl Widget for Canvas {
    type Action = CanvasAction;

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if !self.interactive {
            return;
        }
        let input = match event {
            PointerEvent::Down(PointerButtonEvent {
                button: Some(PointerButton::Primary),
                state,
                ..
            }) => {
                self.drag = DragTracker::new(ctx.local_position(state.position), state.time, 4.0);
                if self.drag.is_some() {
                    ctx.capture_pointer();
                    ctx.set_handled();
                }
                return;
            }
            PointerEvent::Move(update) if ctx.is_pointer_capture_target() => {
                let Some(drag) = &mut self.drag else {
                    return;
                };
                for state in actual_pointer_samples(update) {
                    if let Some(delta) =
                        drag.advance(ctx.local_position(state.position), state.time)
                    {
                        ctx.submit_action::<Self::Action>(CanvasAction::Input(CanvasInput::Drag(
                            delta,
                        )));
                        ctx.set_handled();
                    }
                }
                return;
            }
            PointerEvent::Up(PointerButtonEvent {
                button: Some(PointerButton::Primary),
                state,
                ..
            }) if ctx.is_pointer_capture_target() => {
                let Some(mut drag) = self.drag.take() else {
                    return;
                };
                ctx.release_pointer();
                let position = ctx.local_position(state.position);
                if !drag.accepts_time(state.time) || !position.is_finite() {
                    return;
                }
                match drag.advance(position, state.time) {
                    Some(delta) => CanvasInput::Drag(delta),
                    None if !drag.dragged() => CanvasInput::Click(position),
                    None => return,
                }
            }
            PointerEvent::Cancel(..) => {
                self.drag = None;
                return;
            }
            PointerEvent::Scroll(PointerScrollEvent { state, delta, .. }) => {
                let Some(delta) = ScrollPolicy::widget(ctx.content_box().size())
                    .logical(*delta, ctx.scale_factor())
                else {
                    return;
                };
                let position = ctx.local_position(state.position);
                if !position.is_finite() {
                    return;
                }
                CanvasInput::Scroll { position, delta }
            }
            _ => return,
        };
        ctx.submit_action::<Self::Action>(CanvasAction::Input(input));
        ctx.set_handled();
    }

    fn register_children(&mut self, _ctx: &mut RegisterCtx<'_>) {}

    fn measure(
        &mut self,
        _ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        _axis: Axis,
        len_req: LenReq,
        _cross_length: Option<Length>,
    ) -> Length {
        // We use all the available space or fall back to our const preferred size.
        match len_req {
            LenReq::Fit(space) => space,
            _ => DEFAULT_LENGTH,
        }
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, size: Size) {
        if self.size != Some(size) {
            self.size = Some(size);
            ctx.submit_action::<Self::Action>(CanvasAction::Resized(size));
        }
        // We clip the contents we draw.
        ctx.set_clip_path(size.to_rect());
    }

    fn paint(
        &mut self,
        _: &mut PaintCtx<'_>,
        _props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        painter.replay(&self.scene);
    }

    fn accessibility_role(&self) -> Role {
        Role::Canvas
    }

    fn accessibility(
        &mut self,
        _ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        if let Some(alt_text) = &self.alt_text {
            node.set_description(&**alt_text);
        }
    }

    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }

    fn make_trace_span(&self, widget_id: WidgetId) -> Span {
        trace_span!("Canvas", id = widget_id.trace())
    }

    fn get_debug_text(&self) -> Option<String> {
        self.alt_text.as_ref().map(ToString::to_string)
    }
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use crate::dpi::PhysicalPosition;
    use yarugc_ui_testing::assert_render_snapshot;

    use super::*;
    use crate::core::{DefaultProperties, PropertySet, render_text};
    use crate::kurbo::{Affine, BezPath, Stroke};
    use crate::parley::{
        Alignment, AlignmentOptions, FontFamily, FontFamilyName, GenericFamily, StyleProperty,
    };
    use crate::peniko::Color;
    use crate::testing::{TestHarness, TestHarnessParams};

    #[test]
    fn first_zero_size_layout_notifies_and_unchanged_size_does_not() {
        use crate::layout::AsUnit;
        use crate::properties::Dimensions;

        let canvas = Canvas::default()
            .prepare()
            .with_props(Dimensions::fixed(0.px(), 0.px()));
        let mut harness =
            TestHarness::create_with_size(DefaultProperties::default(), canvas, (100, 100));
        let (action, id) = harness.pop_action::<CanvasAction>().unwrap().unwrap();
        assert_eq!(id, harness.root_id());
        assert_eq!(action, CanvasAction::Resized(Size::ZERO));
        assert!(harness.pop_action::<CanvasAction>().unwrap().is_none());

        harness
            .edit_root_widget(|mut canvas| {
                canvas.ctx.request_layout();
            })
            .unwrap();
        assert!(harness.pop_action::<CanvasAction>().unwrap().is_none());

        harness
            .edit_root_widget(|mut canvas| {
                canvas.insert_prop(Dimensions::fixed(30.px(), 20.px()));
            })
            .unwrap();
        let (action, _) = harness.pop_action::<CanvasAction>().unwrap().unwrap();
        assert_eq!(action, CanvasAction::Resized(Size::new(30., 20.)));
        assert_eq!(harness.root_widget().unwrap().size(), Size::new(30., 20.));
    }

    #[test]
    fn interactive_canvas_distinguishes_click_drag_and_scroll() {
        let mut harness = TestHarness::create_with_size(
            DefaultProperties::default(),
            Canvas::default().interactive(true).prepare(),
            (200, 200),
        );
        let _ = harness.pop_action::<CanvasAction>().unwrap();
        harness.mouse_move((25., 35.));
        harness.mouse_button_press(Some(PointerButton::Primary));
        harness.mouse_move((26., 36.));
        harness.mouse_button_release(Some(PointerButton::Primary));
        assert_eq!(
            harness.pop_action::<CanvasAction>().unwrap().unwrap().0,
            CanvasAction::Input(CanvasInput::Click(Point::new(26., 36.)))
        );
        harness.mouse_button_press(Some(PointerButton::Primary));
        harness.mouse_move((46., 56.));
        harness.mouse_button_release(Some(PointerButton::Primary));
        assert_eq!(
            harness.pop_action::<CanvasAction>().unwrap().unwrap().0,
            CanvasAction::Input(CanvasInput::Drag(Vec2::new(20., 20.)))
        );
        // Release at the same position may emit a zero incremental delta.
        while harness.pop_action::<CanvasAction>().unwrap().is_some() {}
        harness.mouse_wheel(Vec2::new(0., 40.));
        assert_eq!(
            harness.pop_action::<CanvasAction>().unwrap().unwrap().0,
            CanvasAction::Input(CanvasInput::Scroll {
                position: Point::new(46., 56.),
                delta: Vec2::new(0., 40.),
            })
        );
    }

    #[test]
    fn invalid_wheel_never_emits_an_action_or_poison_next_scroll() {
        use crate::core::{PointerState, ScrollDelta};
        use crate::testing::PRIMARY_MOUSE;
        let mut harness = TestHarness::create_with_size(
            DefaultProperties::default(),
            Canvas::default().interactive(true).prepare(),
            (200, 200),
        );
        let _ = harness.pop_action::<CanvasAction>().unwrap();
        let scroll = |delta| {
            PointerEvent::Scroll(PointerScrollEvent {
                pointer: PRIMARY_MOUSE,
                state: PointerState {
                    position: PhysicalPosition::new(25., 35.),
                    ..Default::default()
                },
                delta,
            })
        };
        for delta in [
            ScrollDelta::LineDelta(f32::NAN, 1.),
            ScrollDelta::PageDelta(0., f32::INFINITY),
            ScrollDelta::PixelDelta(PhysicalPosition::new(f64::NAN, 0.)),
        ] {
            harness.process_pointer_event(&scroll(delta));
            assert!(
                harness.pop_action::<CanvasAction>().unwrap().is_none(),
                "invalid scroll cannot publish a gesture"
            );
        }
        harness.process_pointer_event(&scroll(ScrollDelta::LineDelta(0., 1.)));
        assert_eq!(
            harness.pop_action::<CanvasAction>().unwrap().unwrap().0,
            CanvasAction::Input(CanvasInput::Scroll {
                position: Point::new(25., 35.),
                delta: Vec2::new(0., 120.)
            }),
            "valid scroll after rejected input retains the standard line policy"
        );
    }

    #[test]
    fn actual_coalesced_canvas_path_is_a_drag_not_a_click() {
        use crate::core::{PointerState, PointerUpdate};
        use crate::testing::PRIMARY_MOUSE;

        let mut harness = TestHarness::create_with_size(
            DefaultProperties::default(),
            Canvas::default().interactive(true).prepare(),
            (200, 200),
        );
        let _ = harness.pop_action::<CanvasAction>().unwrap();
        let state = |x, time| PointerState {
            position: PhysicalPosition::new(x, 35.0),
            time,
            ..Default::default()
        };
        let edge = |time| PointerButtonEvent {
            pointer: PRIMARY_MOUSE,
            button: Some(PointerButton::Primary),
            state: state(25.0, time),
        };
        harness.process_pointer_event(&PointerEvent::Down(edge(10)));
        harness.process_pointer_event(&PointerEvent::Move(PointerUpdate {
            pointer: PRIMARY_MOUSE,
            current: state(25.0, 13),
            coalesced: vec![state(100.0, 9), state(45.0, 11)],
            predicted: vec![state(150.0, 14)],
        }));
        harness.process_pointer_event(&PointerEvent::Up(edge(14)));
        let mut displacements = Vec::new();
        while let Some((action, _)) = harness.pop_action::<CanvasAction>().unwrap() {
            let CanvasAction::Input(CanvasInput::Drag(delta)) = action else {
                panic!("returning actual drag must not emit a click");
            };
            displacements.push(delta);
        }
        assert_eq!(
            displacements,
            [Vec2::new(20., 0.), Vec2::new(-20., 0.), Vec2::ZERO,]
        );

        harness.process_pointer_event(&PointerEvent::Down(edge(20)));
        harness.process_pointer_event(&PointerEvent::Move(PointerUpdate {
            pointer: PRIMARY_MOUSE,
            current: state(25.0, 21),
            coalesced: vec![state(100.0, 19)],
            predicted: vec![state(150.0, 22)],
        }));
        harness.process_pointer_event(&PointerEvent::Up(edge(22)));
        assert_eq!(
            harness.pop_action::<CanvasAction>().unwrap().unwrap().0,
            CanvasAction::Input(CanvasInput::Click(Point::new(25., 35.)))
        );
        assert!(harness.pop_action::<CanvasAction>().unwrap().is_none());
    }

    #[test]
    fn simple_canvas() {
        let canvas = Canvas::default()
            .with_alt_text("A triangle with a bright mint green fill and a gold brown border");

        let mut harness = TestHarness::create(
            DefaultProperties::default(),
            canvas.prepare().with_props(PropertySet::default()),
        );

        harness
            .edit_root_widget(|mut canvas| {
                Canvas::update_scene(&mut canvas, |_ctx, scene, size| {
                    let mut painter = Painter::new(scene);
                    let scale = Affine::scale_non_uniform(size.width, size.height);
                    let mut path = BezPath::new();
                    path.move_to((0.1, 0.1));
                    path.line_to((0.9, 0.9));
                    path.line_to((0.9, 0.1));
                    path.close_path();
                    path = scale * path;
                    painter.fill(&path, Color::from_rgb8(100, 240, 150)).draw();
                    painter
                        .stroke(&path, &Stroke::new(4.), Color::from_rgb8(200, 140, 50))
                        .draw();
                });
            })
            .unwrap();

        assert_render_snapshot!(harness, "canvas_simple");
    }

    #[test]
    fn text_canvas() {
        let canvas =
            Canvas::default().with_alt_text("The text 'Canvas' with a bright mint green fill");

        let harness_params = TestHarnessParams::default().with_size((200, 200));
        let mut harness = TestHarness::create_with(
            DefaultProperties::default(),
            canvas.prepare().with_props(PropertySet::default()),
            harness_params,
        );

        harness
            .edit_root_widget(|mut canvas| {
                Canvas::update_scene(&mut canvas, |ctx, scene, size| {
                    let mut painter = Painter::new(scene);
                    let (fcx, lcx) = ctx.text_contexts();
                    let mut text_layout_builder = lcx.ranged_builder(fcx, "Canvas", 1., true);
                    text_layout_builder.push_default(StyleProperty::FontFamily(
                        FontFamily::Single(FontFamilyName::Generic(GenericFamily::Serif)),
                    ));
                    text_layout_builder.push_default(StyleProperty::FontSize(
                        crate::widgets::text_layout::parley_width(size.height),
                    ));
                    let mut text_layout = text_layout_builder.build("Canvas");
                    text_layout.set_alignment(Alignment::Start, AlignmentOptions::default());
                    text_layout.break_all_lines(None);
                    let scale = Affine::scale_non_uniform(
                        size.width / f64::from(text_layout.width()),
                        size.height / f64::from(text_layout.height()),
                    );
                    render_text(
                        &mut painter,
                        scale,
                        &text_layout,
                        &[Color::from_rgb8(100, 240, 150).into()],
                        true,
                    );
                });
            })
            .unwrap();

        assert_render_snapshot!(harness, "canvas_text");
    }
}
