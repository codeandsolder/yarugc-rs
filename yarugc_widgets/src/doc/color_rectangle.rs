// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

// This file is the template for the ColorRectangle examples in docs.
// Because these examples each include chunklets of code, it's hard to make them compile.
// Instead, make sure this file compiles, and whenever you change this file, make sure to
// also mirror the change in the respective examples.

// TODO - Find some way to check that code chunks in docs
// are up to date with this file.

use crate as yarugc_widgets;

// Note: The "// ---" lines separate blocks of code which are included together in
// a tutorial example. So for example, the first code block in the widget tutorial
// imports Color and Size, and then successive code blocks import more items.

use yarugc_widgets::peniko::Color;
// ---
use yarugc_widgets::core::{AccessEvent, EventCtx, PointerEvent, PropertiesMut, TextEvent, Widget};
// ---
use yarugc_widgets::core::{Update, UpdateCtx};
// ---
use yarugc_widgets::core::{LayoutCtx, MeasureCtx, PropertiesRef};
use yarugc_widgets::kurbo::{Axis, Size};
use yarugc_widgets::layout::{LenReq, Length};
// ---
use yarugc_widgets::accesskit::{Node, Role};
use yarugc_widgets::core::{AccessCtx, PaintCtx};
use yarugc_widgets::imaging::Painter;
// ---
use tracing::{Span, trace_span};
use yarugc_ui_core::layout::AsUnit;
use yarugc_widgets::core::WidgetId;
// ---
use yarugc_widgets::core::{ChildrenIds, RegisterCtx};
// ---
use yarugc_widgets::core::WidgetMut;
// ---
use std::any::TypeId;
use yarugc_widgets::core::{NoAction, UsesProperty};
use yarugc_widgets::properties::ContentColor;
// ---

#[derive(Debug)]
pub struct ColorRectangle {
    color: Color,
}

impl ColorRectangle {
    #[must_use = "Use the returned value."]
    pub const fn new(color: Color) -> Self {
        Self { color }
    }
}

// ---

impl ColorRectangle {
    pub fn set_color(this: &mut WidgetMut<'_, Self>, color: Color) {
        this.widget.color = color;
        this.ctx.request_paint_only();
    }
}

// ---

#[derive(Debug)]
pub struct ColorRectanglePress;

impl Widget for ColorRectangle {
    type Action = ColorRectanglePress;

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if matches!(event, PointerEvent::Down(_)) {
            ctx.submit_action::<Self::Action>(ColorRectanglePress);
        }
    }

    fn on_text_event(
        &mut self,
        _ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        _event: &TextEvent,
    ) {
    }

    fn on_access_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &AccessEvent,
    ) {
        if matches!(event.action, accesskit::Action::Click) {
            ctx.submit_action::<Self::Action>(ColorRectanglePress);
        }
    }

    // ---

    fn on_anim_frame(
        &mut self,
        _ctx: &mut UpdateCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        _interval: u64,
    ) {
    }
    #[cfg(false)] // We show two `update` implementations; check that both parse.
    fn update(
        &mut self,
        _ctx: &mut UpdateCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        _event: &Update,
    ) {
    }

    // ---

    fn measure(
        &mut self,
        _ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        axis: Axis,
        len_req: LenReq,
        _cross_length: Option<Length>,
    ) -> Length {
        rectangle_length(axis, len_req)
    }

    fn layout(&mut self, _ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, _size: Size) {}

    // ---

    #[cfg(false)] // We show two `paint` implementations; check that both parse.
    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        _props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let rect = ctx.size().to_rect();
        painter.fill(rect, self.color).draw();
    }

    fn accessibility_role(&self) -> Role {
        Role::Button
    }

    fn accessibility(
        &mut self,
        _ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        node.add_action(accesskit::Action::Click);
    }

    // ---

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("ColorRectangle", id = id.trace())
    }

    // ---

    fn register_children(&mut self, _ctx: &mut RegisterCtx<'_>) {}
    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }

    // ---

    // Second implementation from "Creating a new widget" tutorial.
    // We use these methods in the trait, so that hovering is detected in our unit tests.

    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        _props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let rect = ctx.content_box();
        let color = if ctx.is_hovered() {
            Color::from_rgb8(0xD2, 0xD2, 0xD2)
        } else {
            self.color
        };
        painter.fill(rect, color).draw();
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        if matches!(event, Update::HoveredChanged(_)) {
            ctx.request_render();
        }
    }
}

// ---

// Implementation from "Reading widget properties" tutorial.

/// The property-based rectangle from the properties tutorial. Its content color
/// comes from the widget's property set rather than a dedicated state field.
#[derive(Debug)]
pub struct PropertyRectangle;

impl UsesProperty<ContentColor> for PropertyRectangle {}

impl Widget for PropertyRectangle {
    type Action = NoAction;

    fn register_children(&mut self, _ctx: &mut RegisterCtx<'_>) {}

    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }

    fn measure(
        &mut self,
        _ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        axis: Axis,
        len_req: LenReq,
        _cross_length: Option<Length>,
    ) -> Length {
        rectangle_length(axis, len_req)
    }

    fn layout(&mut self, _ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, _size: Size) {}

    fn property_changed(&mut self, ctx: &mut UpdateCtx<'_>, property_type: TypeId) {
        ContentColor::prop_changed(ctx, property_type);
    }

    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let color = props.get::<ContentColor>(ctx.property_cache()).color;
        painter.fill(ctx.content_box(), color).draw();
    }

    fn accessibility_role(&self) -> Role {
        Role::GenericContainer
    }
}

fn rectangle_length(axis: Axis, len_req: LenReq) -> Length {
    match len_req {
        LenReq::Min | LenReq::Max => match axis {
            Axis::Horizontal => 200.px(),
            Axis::Vertical => 100.px(),
        },
        LenReq::Fit(space) => space,
    }
}

// ---

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::PointerButton;
    use insta::assert_debug_snapshot;
    use yarugc_widgets::layout::AsUnit;
    use yarugc_widgets::properties::Dimensions;
    use yarugc_widgets::testing::TestHarness;
    use yarugc_widgets::theme::default_property_set;
    // ---
    use yarugc_widgets::testing::assert_render_snapshot;
    // ---

    const BLUE: Color = Color::from_rgb8(0, 0, u8::MAX);

    #[test]
    fn simple_rect() {
        let widget = ColorRectangle::new(BLUE)
            .prepare()
            .with_props(Dimensions::MIN);

        let mut harness = TestHarness::create(default_property_set(), widget);

        assert_debug_snapshot!(harness.root_widget().unwrap());

        // ---

        assert_render_snapshot!(harness, "rect_blue_rectangle");
    }

    // ---

    #[test]
    fn hovered() {
        let widget = ColorRectangle::new(BLUE)
            .prepare()
            .with_props(Dimensions::MIN);

        let mut harness = TestHarness::create(default_property_set(), widget);
        let rect_id = harness.root_id();

        // Computes the rect's layout and sends an PointerEvent
        // placing the mouse at its center.
        harness.mouse_move_to(rect_id).unwrap();
        assert_render_snapshot!(harness, "rect_hovered_rectangle");
    }

    // ---

    #[test]
    fn edit_rect() {
        const RED: Color = Color::from_rgb8(u8::MAX, 0, 0);
        let widget = ColorRectangle::new(BLUE)
            .prepare()
            .with_props(Dimensions::MIN);

        let mut harness = TestHarness::create(default_property_set(), widget);

        harness
            .edit_root_widget(|mut rect| {
                rect.insert_prop(Dimensions::fixed(50.px(), 50.px()));
                ColorRectangle::set_color(&mut rect, RED);
            })
            .unwrap();

        assert_render_snapshot!(harness, "rect_big_red_rectangle");
    }

    // ---

    #[test]
    fn property_rectangle_repaints_when_content_color_changes() {
        let widget = PropertyRectangle
            .prepare()
            .with_props(Dimensions::MIN)
            .with_props(ContentColor::new(yarugc_widgets::palette::css::RED));
        let mut harness = TestHarness::create_with_size(default_property_set(), widget, (200, 100));
        let before = harness.render().unwrap();

        harness
            .edit_root_widget(|mut rectangle| {
                rectangle.insert_prop(ContentColor::new(yarugc_widgets::palette::css::BLUE));
            })
            .unwrap();
        let after = harness.render().unwrap();

        // Honor the test harness's existing skip-render setting on unsupported platforms.
        if !std::env::var("SKIP_RENDER_TESTS").is_ok_and(|value| !value.is_empty()) {
            let (width, height) = before.dimensions();
            assert_eq!(
                before.get_pixel(width / 2, height / 2).0,
                [255, 0, 0, 255],
                "initial content color is painted"
            );
            assert_eq!(
                after.get_pixel(width / 2, height / 2).0,
                [0, 0, 255, 255],
                "property mutation schedules a repaint with the new color"
            );
        }
    }

    #[test]
    fn on_click() {
        let widget = ColorRectangle::new(BLUE)
            .prepare()
            .with_props(Dimensions::MIN);

        let mut harness = TestHarness::create(default_property_set(), widget);
        let rect_id = harness.root_id();

        harness
            .mouse_click_on(rect_id, Some(PointerButton::Primary))
            .unwrap();
        assert!(matches!(
            harness.pop_action::<ColorRectanglePress>().unwrap(),
            Some((ColorRectanglePress, _))
        ));
    }
}
