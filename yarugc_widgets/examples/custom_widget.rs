// Copyright 2019 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! An example of a custom drawing widget.
//! We draw an image, some text, a shape, and a curve.

// On Windows platform, don't show a console when opening the app.
#![cfg_attr(not(test), windows_subsystem = "windows")]

use tracing::{Span, trace_span};
use yarugc_widgets::accesskit::{Node, Role};
#[cfg(not(test))]
use yarugc_widgets::core::ErasedAction;
use yarugc_widgets::core::{
    AccessCtx, AccessEvent, ChildrenIds, EventCtx, LayoutCtx, MeasureCtx, NewWidget, NoAction,
    PaintCtx, PointerEvent, PropertiesMut, PropertiesRef, RegisterCtx, TextEvent, Widget, WidgetId,
};
use yarugc_widgets::imaging::Painter;
use yarugc_widgets::kurbo::{Affine, Axis, BezPath, Point, Rect, Size, Stroke};
use yarugc_widgets::layout::{AsUnit, LenReq, Length};
use yarugc_widgets::parley::FontFamilyName;
use yarugc_widgets::parley::style::{FontFamily, GenericFamily, StyleProperty};
use yarugc_widgets::peniko::{Color, ImageBrush, ImageFormat};
use yarugc_widgets::peniko::{ImageAlphaType, ImageData};
use yarugc_widgets::properties::ObjectFit;
#[cfg(not(test))]
use yarugc_widgets::theme::default_property_set;
use yarugc_widgets::{TextAlign, TextAlignOptions, palette};
#[cfg(not(test))]
use yarugc_winit::app::{AppDriver, DriverCtx, NewWindow, WindowId};
#[cfg(not(test))]
use yarugc_winit::winit::window::Window;

#[cfg(not(test))]
struct Driver;

#[cfg(not(test))]
impl AppDriver for Driver {
    fn on_action(
        &mut self,
        _window_id: WindowId,
        _ctx: &mut DriverCtx<'_>,
        _widget_id: WidgetId,
        _action: ErasedAction,
    ) {
    }
}

/// A widget with a custom implementation of the Widget trait.
#[derive(Debug)]
pub struct CustomWidget(
    /// Text displayed by the widget.
    pub String,
);

impl Widget for CustomWidget {
    type Action = NoAction;

    fn on_pointer_event(
        &mut self,
        _ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        _event: &PointerEvent,
    ) {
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
        _ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        _event: &AccessEvent,
    ) {
    }

    fn register_children(&mut self, _ctx: &mut RegisterCtx<'_>) {}

    fn measure(
        &mut self,
        _ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        axis: Axis,
        len_req: LenReq,
        _cross_length: Option<Length>,
    ) -> Length {
        // We currently just define our preferred min/max,
        // but often it takes actual work to derive these.
        let min_size = Size::new(100., 50.);
        let max_size = Size::new(200., 200.);

        // Measurement is per axis, so we only care about a single dimension right now
        let min_length = min_size.get_coord(axis).px();
        let max_length = max_size.get_coord(axis).px();

        // Return a result based on the parent's request
        match len_req {
            LenReq::Min => min_length,
            LenReq::Max => max_length,
            LenReq::Fit(space) => space.max(min_length).min(max_length),
        }
    }

    fn layout(&mut self, _layout_ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, _size: Size) {
        // This method is a good place to calculate size-dependent values
    }

    // The paint method gets called last, after an event flow.
    // It goes event -> update -> layout -> paint, and each method can influence the next.
    // Basically, anything that changes the appearance of a widget causes a paint.
    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        _props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        // Clear the whole widget with the color of your choice
        let content_box = ctx.content_box();
        let size = content_box.size();
        painter.fill(content_box, palette::css::WHITE).draw();

        // Create an arbitrary bezier path
        let mut path = BezPath::new();
        path.move_to(Point::ORIGIN);
        path.quad_to((60.0, 120.0), (size.width, size.height));
        // Create a color
        let stroke_color = Color::from_rgb8(0, 128, 0);
        // Stroke the path with thickness 5.0
        painter
            .stroke(&path, &Stroke::new(5.0), stroke_color)
            .draw();

        // Rectangles: the path for practical people
        let rect = Rect::from_origin_size((10.0, 10.0), (100.0, 100.0));
        // Note the Color:from_rgba8 which includes an alpha channel (7F in this case)
        let fill_color = Color::from_rgba8(0x00, 0x00, 0x00, 0x7F);
        painter.fill(rect, fill_color).draw();

        // To render text, we first create a text layout builder and then set the text properties.
        let (fcx, lcx) = ctx.text_contexts();
        let mut text_layout_builder = lcx.ranged_builder(fcx, &self.0, 1.0, true);

        text_layout_builder.push_default(StyleProperty::FontFamily(FontFamily::Single(
            FontFamilyName::Generic(GenericFamily::Serif),
        )));
        text_layout_builder.push_default(StyleProperty::FontSize(24.0));

        let mut text_layout = text_layout_builder.build(&self.0);
        text_layout.set_alignment(TextAlign::Start, TextAlignOptions::default());
        text_layout.break_all_lines(None);

        // We can pass a transform matrix to rotate the text we render
        yarugc_widgets::core::render_text(
            painter,
            Affine::rotate(std::f64::consts::FRAC_PI_4).then_translate((80.0, 40.0).into()),
            &text_layout,
            &[fill_color.into()],
            true,
        );

        // Let's burn some CPU to make a (partially transparent) image buffer
        let image_data = make_image_data();
        let image_data = ImageBrush::new(ImageData {
            data: image_data.into(),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: 256,
            height: 256,
        });
        let transform = ObjectFit::Stretch.affine(content_box, Rect::new(0., 0., 256., 256.));
        painter.draw_image(&image_data, transform);
    }

    fn accessibility_role(&self) -> Role {
        Role::Window
    }

    fn accessibility(
        &mut self,
        _ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        let text = &self.0;
        node.set_label(
            format!("This is a demo of the Masonry Widget trait. Masonry has accessibility tree support. The demo shows colored shapes with the text '{text}'."),
        );
    }

    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("CustomWidget", id = id.trace())
    }
}

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let my_string = "Masonry + Vello".to_string();
    let window_attributes = Window::default_attributes().with_title("Fancy colors");

    yarugc_winit::app::run(
        vec![NewWindow::new(
            window_attributes,
            NewWidget::new(CustomWidget(my_string)).erased(),
        )],
        Driver,
        default_property_set(),
        yarugc_winit::app::Backend::VelloHybrid,
    )?;
    Ok(())
}

// A complete 8-bit coordinate ramp. Iterating byte coordinates directly
// guarantees the image values without truncating larger pixel indices.
fn make_image_data() -> Vec<u8> {
    let mut result = Vec::with_capacity(256 * 256 * 4);
    for y in u8::MIN..=u8::MAX {
        for x in u8::MIN..=u8::MAX {
            result.extend_from_slice(&[x, y, !x, 127]);
        }
    }
    result
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use yarugc_ui_testing::{TestHarness, TestHarnessParams, assert_render_snapshot};
    use yarugc_widgets::theme::default_property_set;

    use super::*;

    #[test]
    fn image_ramp_preserves_every_byte_coordinate() {
        let data = make_image_data();
        assert_eq!(
            data.len(),
            256 * 256 * 4,
            "RGBA8 image must have 256 rows and columns"
        );
        for (row, y) in data.as_chunks::<1024>().0.iter().zip(u8::MIN..=u8::MAX) {
            for (pixel, x) in row.as_chunks::<4>().0.iter().zip(u8::MIN..=u8::MAX) {
                assert_eq!(*pixel, [x, y, !x, 127], "incorrect color at {x},{y}");
            }
        }
    }

    #[test]
    fn screenshot_test() {
        let my_string = "Masonry + Vello".to_string();

        // This is a screenshot of an example, so it being slightly larger than a normal test is expected.
        let test_params =
            TestHarnessParams::default().with_max_screenshot_size(16 * TestHarnessParams::KIBIBYTE);

        let mut harness = TestHarness::create_with(
            default_property_set(),
            NewWidget::new(CustomWidget(my_string)),
            test_params,
        );
        assert_render_snapshot!(harness, "example_custom_widget_initial");
    }
}
