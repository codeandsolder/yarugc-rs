// Copyright 2019 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use std::any::TypeId;

use accesskit::{Node, Role, Toggled};
use include_doc_path::include_doc_path;
use tracing::{Span, trace_span};

use super::selection_control::{indicator_border, indicator_side};
use crate::core::{
    AccessCtx, ArcStr, ChildrenIds, EventCtx, LayoutCtx, MeasureCtx, NewWidget, PaintCtx,
    PropertiesMut, PropertiesRef, Property, RegisterCtx, Update, UpdateCtx, UsesProperty, Widget,
    WidgetId, WidgetMut, WidgetPod,
};
use crate::imaging::Painter;
use crate::kurbo::{Axis, BezPath, Cap, Dashes, Join, Size, Stroke};
use crate::layout::{LenReq, Length};
use crate::properties::{
    BorderColor, BorderWidth, CheckmarkColor, CheckmarkStrokeWidth, CornerRadius,
};
use crate::widgets::Label;

/// A checkbox that can be toggled.
///
#[doc = concat!(
    "![Checkbox with checked state](",
    include_doc_path!("screenshots/checkbox_hello_checked.png"),
    ")",
)]
///
/// Emits [`CheckboxToggled`] when it should toggle.
/// Note that the checked state does not automatically toggle, and so one of
/// the responses to a `CheckboxToggled` is to call [`Checkbox::set_checked`]
/// on the originating widget.
///
/// This allows higher-level components to choose how the checkbox responds,
/// and ensure that its value is based on their correct source of truth.
#[derive(Debug)]
pub struct Checkbox {
    checked: bool,
    activation: super::selection_control::Activation,
    // FIXME - Remove label child, have this widget only be a box with a checkmark.
    label: WidgetPod<Label>,
}

// --- MARK: BUILDERS
impl Checkbox {
    /// Creates a new `Checkbox` with a text label.
    pub fn new(checked: bool, text: impl Into<ArcStr>) -> Self {
        Self {
            checked,
            activation: super::selection_control::Activation::new(),
            label: WidgetPod::new(Label::new(text)),
        }
    }

    /// Creates a new `Checkbox` with the given label.
    #[must_use = "Use the returned value."]
    pub fn from_label(checked: bool, label: NewWidget<Label>) -> Self {
        Self {
            checked,
            activation: super::selection_control::Activation::new(),
            label: label.into_pod(),
        }
    }
}

// --- MARK: WIDGETMUT
impl Checkbox {
    /// Checks or unchecks the box.
    pub fn set_checked(this: &mut WidgetMut<'_, Self>, checked: bool) {
        if this.widget.checked != checked {
            this.widget.checked = checked;
            this.ctx.request_render();
        }
    }

    label_text_accessors!();
}

impl UsesProperty<CheckmarkStrokeWidth> for Checkbox {}
impl UsesProperty<CheckmarkColor> for Checkbox {}

/// The action type emitted by [`Checkbox`] when it is activated.
///
/// The field is the target toggle state (i.e. true is "this checkbox would like to become checked").
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct CheckboxToggled(pub bool);

impl Checkbox {
    fn activate(&self, ctx: &mut EventCtx<'_>) {
        ctx.submit_action::<CheckboxToggled>(CheckboxToggled(!self.checked));
    }
}

// --- MARK: IMPL WIDGET
impl Widget for Checkbox {
    type Action = CheckboxToggled;

    super::selection_control::activation_methods!();

    fn accepts_focus(&self) -> bool {
        true
    }

    fn propagates_pointer_interaction(&self) -> bool {
        false
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        self.activation.update(event);
        if matches!(
            event,
            Update::HoveredChanged(_)
                | Update::ActiveChanged(_)
                | Update::FocusChanged(_)
                | Update::DisabledChanged(_)
        ) {
            ctx.request_paint_only();
        }
    }

    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        ctx.register_child(&mut self.label);
    }

    fn property_changed(&mut self, ctx: &mut UpdateCtx<'_>, property_type: TypeId) {
        if BorderWidth::matches(property_type) {
            ctx.request_layout();
        }
        if CornerRadius::matches(property_type)
            || BorderColor::matches(property_type)
            || CheckmarkStrokeWidth::matches(property_type)
            || CheckmarkColor::matches(property_type)
        {
            ctx.request_paint_only();
        }
    }

    super::selection_control::control_methods!();

    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let side = indicator_side(ctx.content_box().size());
        if side <= 0.0 {
            return;
        }
        let check_size = Size::new(side, side);

        let cache = ctx.property_cache();
        let border_width = indicator_border(side, *props.get::<BorderWidth>(cache));
        let border_radius = CornerRadius {
            radius: props
                .get::<CornerRadius>(cache)
                .radius
                .min(Length::px(side / 2.0)),
        };

        let border_rect = border_width.border_rect(check_size.to_rect(), border_radius);

        let border_color = *props.get::<BorderColor>(cache);

        // Paint the checkbox box border
        let border_stroke = Stroke::new(border_width.width.get()).with_join(Join::Miter);
        if border_width.width.get() > 0.0 {
            painter
                .stroke(border_rect, &border_stroke, border_color.color)
                .draw();
        }

        // Paint the checkmark if checked
        if self.checked {
            let checkmark_width = *props.get::<CheckmarkStrokeWidth>(cache);
            let brush = *props.get::<CheckmarkColor>(cache);

            // The nominal checkmark is centered in an 18px square. Scale
            // with constrained content and further fit it inside the border.
            let interior = (-2.0_f64).mul_add(border_width.width.get(), side);
            let stroke_width = (checkmark_width.width * (side / 18.0)).min(interior / 3.0);
            if !checkmark_width.width.is_finite() || stroke_width <= 0.0 {
                return;
            }
            let scale = (side / 18.0).min((interior - stroke_width) / 10.0);
            let center = side / 2.0;
            let mut path = BezPath::new();
            path.move_to(((-5.0_f64).mul_add(scale, center), center));
            path.line_to((center - scale, 4.0_f64.mul_add(scale, center)));
            path.line_to((
                5.0_f64.mul_add(scale, center),
                (-4.0_f64).mul_add(scale, center),
            ));

            let style = Stroke {
                width: stroke_width,
                join: Join::Round,
                miter_limit: 10.0,
                start_cap: Cap::Round,
                end_cap: Cap::Round,
                dash_pattern: Dashes::default(),
                dash_offset: 0.0,
            };
            painter.stroke(path, &style, brush.color).draw();
        }
    }

    fn accessibility_role(&self) -> Role {
        Role::CheckBox
    }

    fn accessibility(
        &mut self,
        _ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        node.add_action(accesskit::Action::Click);
        if self.checked {
            node.set_toggled(Toggled::True);
        } else {
            node.set_toggled(Toggled::False);
        }
    }

    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::from_slice(&[self.label.id()])
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("Checkbox", id = id.trace())
    }

    fn get_debug_text(&self) -> Option<String> {
        if self.checked {
            Some("[X]".to_string())
        } else {
            Some("[ ]".to_string())
        }
    }
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::PointerButton;
    use crate::core::{PropertySet, StyleProperty, TextEvent, keyboard::Key};
    use crate::layout::AsUnit;
    use crate::properties::{ContentColor, Padding};
    use crate::testing::{TestHarness, TestHarnessParams, assert_render_snapshot};
    use crate::theme::{ACCENT_COLOR, test_property_set};
    use crate::widgets::Flex;

    #[test]
    fn simple_checkbox() {
        let widget = NewWidget::new(Checkbox::new(false, "Hello"));

        let mut harness = TestHarness::create_with_size(test_property_set(), widget, (100, 40));
        let checkbox_id = harness.root_id();

        assert_render_snapshot!(harness, "checkbox_hello_unchecked");

        assert!(harness.pop_action_erased().is_none());

        harness
            .mouse_click_on(checkbox_id, Some(PointerButton::Primary))
            .unwrap();
        assert_eq!(
            harness.pop_action::<CheckboxToggled>().unwrap(),
            Some((CheckboxToggled(true), checkbox_id))
        );

        assert_eq!(harness.focused_widget_id(), Some(checkbox_id));
        harness.focus_on(None);
        assert_render_snapshot!(harness, "checkbox_hello_hovered");

        harness
            .edit_root_widget(|mut checkbox| Checkbox::set_checked(&mut checkbox, true))
            .unwrap();

        assert_render_snapshot!(harness, "checkbox_hello_checked");

        harness.focus_on(None);
        harness.press_tab_key(false);
        assert_eq!(harness.focused_widget().map(|w| w.id()), Some(checkbox_id));

        harness.process_text_event(&TextEvent::key_down(Key::Character(" ".into())));
        harness.process_text_event(&TextEvent::key_up(Key::Character(" ".into())));
        assert_eq!(
            harness.pop_action::<CheckboxToggled>().unwrap(),
            Some((CheckboxToggled(false), checkbox_id))
        );
    }

    #[test]
    fn checkbox_focus_indicator() {
        use crate::properties::types::MainAxisAlignment;

        let checkbox = NewWidget::new(Checkbox::new(true, "Focus test"));
        let checkbox_id = checkbox.id();

        let root = NewWidget::new(
            Flex::row()
                .with_fixed(checkbox)
                .main_axis_alignment(MainAxisAlignment::Center),
        );
        let mut harness = TestHarness::create_with_size(test_property_set(), root, (120, 40));

        harness.focus_on(Some(checkbox_id));
        assert_render_snapshot!(harness, "checkbox_focus_focused");
    }

    #[test]
    fn checkbox_with_padding() {
        let checkbox = NewWidget::new(Checkbox::new(true, "Padding"))
            .with_props(Padding::from_vh(8.px(), 16.px()));
        let checkbox_id = checkbox.id();
        let params =
            TestHarnessParams::size_and_padding((180, 72), TestHarnessParams::ROOT_PADDING);
        let mut harness = TestHarness::create_with(test_property_set(), checkbox, params);

        harness.focus_on(Some(checkbox_id));
        assert_render_snapshot!(harness, "checkbox_with_padding_focused");
    }

    #[test]
    fn edit_checkbox() {
        let image_1 = {
            let label = Label::new("The quick brown fox jumps over the lazy dog")
                .with_style(StyleProperty::FontSize(20.0));
            let label = NewWidget::new(label)
                .with_props(PropertySet::new().with(ContentColor::new(ACCENT_COLOR)));
            let checkbox = NewWidget::new(Checkbox::from_label(true, label));

            let mut harness =
                TestHarness::create_with_size(test_property_set(), checkbox, (50, 50));

            harness.render().unwrap()
        };

        let image_2 = {
            let checkbox = NewWidget::new(Checkbox::new(false, "Hello world"));

            let mut harness =
                TestHarness::create_with_size(test_property_set(), checkbox, (50, 50));

            harness
                .edit_root_widget(|mut checkbox| {
                    Checkbox::set_checked(&mut checkbox, true);
                    Checkbox::set_text(
                        &mut checkbox,
                        ArcStr::from("The quick brown fox jumps over the lazy dog"),
                    );

                    let mut label = Checkbox::label_mut(&mut checkbox).unwrap();
                    label.insert_prop(ContentColor::new(ACCENT_COLOR));
                    Label::insert_style(&mut label, StyleProperty::FontSize(20.0));
                })
                .unwrap();

            harness.render().unwrap()
        };

        // We don't use assert_eq because we don't want rich assert
        assert!(image_1 == image_2);
    }
}
