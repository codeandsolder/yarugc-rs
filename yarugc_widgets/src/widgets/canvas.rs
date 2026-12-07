// Copyright 2025 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use accesskit::{Node, Role};
use tracing::{Span, trace_span};

use crate::core::pointer::PointerButton;
use crate::core::{
    AccessCtx, ArcStr, ChildrenIds, EventCtx, LayoutCtx, MeasureCtx, MutateCtx, PaintCtx,
    PointerButtonEvent, PointerEvent, PointerScrollEvent, PointerUpdate, PropertiesMut,
    PropertiesRef, RegisterCtx, Widget, WidgetId, WidgetMut,
};
use crate::dpi::{LogicalPosition, PhysicalPosition};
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
    press: Option<Point>,
    previous: Option<Point>,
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
            this.widget.press = None;
            this.widget.previous = None;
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
        /// Wheel delta (positive axes follow the platform scroll event).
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
                button: Some(PointerButton::Primary) | None,
                state,
                ..
            }) => {
                self.press = Some(ctx.local_position(state.position));
                self.previous = None;
                ctx.capture_pointer();
                ctx.set_handled();
                return;
            }
            PointerEvent::Move(PointerUpdate { current, .. })
                if ctx.is_pointer_capture_target() =>
            {
                let position = ctx.local_position(current.position);
                let Some(start) = self.press else {
                    return;
                };
                if self.previous.is_none() && start.distance(position) < 4.0 {
                    return;
                }
                CanvasInput::Drag(position - self.previous.replace(position).unwrap_or(start))
            }
            PointerEvent::Up(PointerButtonEvent {
                button: Some(PointerButton::Primary) | None,
                state,
                ..
            }) if ctx.is_pointer_capture_target() => {
                let position = ctx.local_position(state.position);
                let Some(start) = self.press.take() else {
                    return;
                };
                ctx.release_pointer();
                match self.previous.take() {
                    Some(previous) => CanvasInput::Drag(position - previous),
                    None if start.distance(position) < 4.0 => CanvasInput::Click(position),
                    None => CanvasInput::Drag(position - start),
                }
            }
            PointerEvent::Cancel(..) => {
                self.press = None;
                self.previous = None;
                return;
            }
            PointerEvent::Scroll(PointerScrollEvent { state, delta, .. }) => {
                let scale = ctx.scale_factor();
                let size = ctx.content_box().size();
                let line = PhysicalPosition::new(120.0 * scale, 120.0 * scale);
                let page = PhysicalPosition::new(size.width * scale, size.height * scale);
                let LogicalPosition { x, y } =
                    delta.to_pixel_delta(line, page).to_logical::<f64>(scale);
                CanvasInput::Scroll {
                    position: ctx.local_position(state.position),
                    delta: Vec2::new(x, y),
                }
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
