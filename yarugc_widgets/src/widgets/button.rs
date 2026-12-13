// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use std::any::TypeId;
use std::sync::Arc;

use accesskit::{AriaCurrent, Node, Role};
use include_doc_path::include_doc_path;
use tracing::{Span, trace_span};

use super::selection_control::{Activation, ActivationButtons, ActivationKeys};
use crate::core::pointer::PointerButton;
use crate::core::{
    AccessCtx, AccessEvent, EventCtx, NewWidget, PointerEvent, PropertiesMut, PropertiesRef,
    TextEvent, Update, UpdateCtx, Widget, WidgetId, WidgetMut, WidgetPod,
};
use crate::layout::{Length, UnitPoint};
use crate::theme;
use crate::widgets::Label;

/// A button with a child widget.
///
/// Emits [`ButtonPress`] when pressed.
///
#[doc = concat!(
    "![Button with text label](",
    include_doc_path!("screenshots/button_hello.png"),
    ")",
)]
#[derive(Debug)]
pub struct Button {
    child: WidgetPod<dyn Widget>,
    activation: Activation,
    aria_current: Option<AriaCurrent>,
}

// --- MARK: BUILDERS
impl Button {
    /// Creates a new button with a child widget.
    ///
    /// The child widget probably shouldn't be interactive,
    /// to avoid behaviour which might be confusing to the user.
    ///
    /// # Examples
    ///
    /// ```
    /// use yarugc_widgets::widgets::{Button, Label};
    /// use yarugc_widgets::core::Widget;
    ///
    /// let button = Button::new(Label::new("Increment").prepare());
    /// ```
    #[must_use = "Use the returned value."]
    pub fn new(child: NewWidget<impl Widget + ?Sized>) -> Self {
        Self {
            child: child.erased().into_pod(),
            activation: Activation::new(),
            aria_current: None,
        }
    }

    /// Marks this button as the current item in a navigation or related set.
    #[must_use = "Use the configured button."]
    pub const fn with_aria_current(mut self, current: AriaCurrent) -> Self {
        self.aria_current = Some(current);
        self
    }

    /// Creates a new button with a label widget.
    ///
    /// # Examples
    ///
    /// ```
    /// use yarugc_widgets::widgets::Button;
    /// use yarugc_widgets::core::Widget;
    ///
    /// let button = Button::with_text("Increment");
    /// ```
    pub fn with_text(text: impl Into<Arc<str>>) -> Self {
        Self::new(Label::new(text).prepare())
    }
}

// --- MARK: WIDGETMUT
impl Button {
    child_accessors!(child, set_child, child_mut, erased);

    /// Sets the accessible current-item state independently of enabled state.
    pub fn set_aria_current(this: &mut WidgetMut<'_, Self>, current: Option<AriaCurrent>) {
        if this.widget.aria_current != current {
            this.widget.aria_current = current;
            this.ctx.request_accessibility_update();
        }
    }
}

/// A button was pressed.
#[derive(PartialEq, Eq, Debug)]
pub struct ButtonPress {
    /// The pointer button that has been pressed.
    ///
    /// Is `None` for keyboard or accessibility activation. Touch contacts use the primary button.
    pub button: Option<PointerButton>,
}

impl ButtonPress {
    /// Whether this press activates an ordinary button.
    ///
    /// Primary pointer contacts and keyboard/accessibility actions activate
    /// ordinary buttons; secondary and auxiliary buttons are opt-in.
    #[must_use = "Use this predicate when dispatching ordinary button actions."]
    pub const fn is_primary_activation(&self) -> bool {
        matches!(self.button, None | Some(PointerButton::Primary))
    }
}

// --- MARK: IMPL WIDGET
impl Widget for Button {
    type Action = ButtonPress;

    // The standard control minimum keeps adjacent widgets aligned.
    yarugc_ui_core::single_child_container!(
        child,
        UnitPoint::CENTER,
        min = (Length::ZERO, theme::BASIC_WIDGET_HEIGHT)
    );

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if let Some(release) = Activation::pointer_event(ctx, event, ActivationButtons::Any) {
            ctx.submit_action::<Self::Action>(ButtonPress {
                button: release.button,
            });
        }
    }

    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        if self
            .activation
            .keyboard_with_keys(ctx, event, ActivationKeys::SpaceOrEnter)
        {
            ctx.submit_action::<Self::Action>(ButtonPress { button: None });
        }
    }

    fn on_access_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &AccessEvent,
    ) {
        if Activation::access(ctx, event) {
            ctx.submit_action::<Self::Action>(ButtonPress { button: None });
        }
    }

    fn update(&mut self, _ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        self.activation.update(event);
    }

    fn property_changed(&mut self, _ctx: &mut UpdateCtx<'_>, _property_type: TypeId) {}

    fn accessibility_role(&self) -> Role {
        Role::Button
    }

    fn accessibility(
        &mut self,
        _ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        if let Some(current) = self.aria_current {
            node.set_aria_current(current);
        }
        node.add_action(accesskit::Action::Click);
    }

    fn propagates_pointer_interaction(&self) -> bool {
        false
    }

    fn accepts_focus(&self) -> bool {
        // Buttons can be tab-focused...
        true
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("Button", id = id.trace())
    }
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use std::assert_matches;
    use yarugc_ui_core::core::WidgetTag;
    use yarugc_ui_testing::{TestHarnessParams, assert_failing_render_snapshot};

    use super::*;
    use crate::core::keyboard::{Key, NamedKey};
    use crate::core::{CollectionWidget, PointerButton, PropertySet, StyleProperty};
    use crate::layout::AsUnit;
    use crate::properties::{
        BorderColor, BorderWidth, BoxShadow, ContentColor, CornerRadius, Gap, Padding,
    };
    use crate::testing::{TestHarness, assert_render_snapshot};
    use crate::theme::{ACCENT_COLOR, test_property_set};
    use crate::widgets::{Flex, Grid, GridParams, Label, SizedBox};

    #[test]
    fn simple_button() {
        let widget = NewWidget::new(Button::with_text("Hello"));

        let params =
            TestHarnessParams::size_and_padding((100, 40), TestHarnessParams::ROOT_PADDING);
        let mut harness = TestHarness::create_with(test_property_set(), widget, params);
        let button_id = harness.root_id();

        assert_render_snapshot!(harness, "button_hello");

        assert!(harness.pop_action_erased().is_none());

        harness
            .mouse_click_on(button_id, Some(PointerButton::Primary))
            .unwrap();
        assert_eq!(
            harness.pop_action::<ButtonPress>().unwrap(),
            Some((
                ButtonPress {
                    button: Some(PointerButton::Primary)
                },
                button_id
            ))
        );

        // Check that Tab focuses on the widget
        harness.focus_on(None);
        harness.press_tab_key(false);
        assert_eq!(harness.focused_widget().map(|w| w.id()), Some(button_id));

        harness.process_text_event(&TextEvent::key_down(Key::Character(" ".into())));
        harness.process_text_event(&TextEvent::key_up(Key::Character(" ".into())));
        assert_eq!(
            harness.pop_action().unwrap(),
            Some((ButtonPress { button: None }, button_id))
        );
    }

    #[test]
    fn activation_requires_a_matching_focused_key_press() {
        let mut harness =
            TestHarness::create(test_property_set(), Button::with_text("Button").prepare());
        let id = harness.root_id();
        harness.focus_on(Some(id));
        for key in [Key::Character(" ".into()), Key::Named(NamedKey::Enter)] {
            let press = TextEvent::key_down(key.clone());
            let release = TextEvent::key_up(key);
            harness.process_text_event(&release);
            assert!(harness.pop_action_erased().is_none());
            harness.process_text_event(&press);
            harness.process_text_event(&TextEvent::WindowFocusChange(false));
            harness.process_text_event(&TextEvent::WindowFocusChange(true));
            harness.process_text_event(&release);
            assert!(harness.pop_action_erased().is_none());
            harness.process_text_event(&press);
            harness.process_text_event(&release);
            assert_eq!(
                harness.pop_action::<ButtonPress>().unwrap(),
                Some((ButtonPress { button: None }, id))
            );
        }
        harness
            .mouse_click_on(id, Some(PointerButton::Secondary))
            .unwrap();
        assert_eq!(
            harness.pop_action::<ButtonPress>().unwrap(),
            Some((
                ButtonPress {
                    button: Some(PointerButton::Secondary)
                },
                id
            ))
        );
    }

    #[test]
    fn accessible_click_targets_only_the_intended_control() {
        use accesskit::{Action, ActionRequest, TreeId};
        let label = Label::new("Button").prepare();
        let label_id = label.id();
        let mut harness = TestHarness::create(test_property_set(), Button::new(label).prepare());
        let button_id = harness.root_id();
        let click = |id: WidgetId| ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: id.into(),
            data: None,
        };
        harness.process_access_event(click(label_id));
        assert!(harness.pop_action_erased().is_none());
        harness.process_access_event(click(button_id));
        assert_eq!(
            harness.pop_action::<ButtonPress>().unwrap(),
            Some((ButtonPress { button: None }, button_id))
        );
    }

    #[test]
    fn mouse_down_requests_focus() {
        let widget = NewWidget::new(Button::with_text("Hello"));
        let mut harness = TestHarness::create(test_property_set(), widget);
        let button_id = harness.root_id();

        harness.focus_on(None);
        harness.mouse_move_to(button_id).unwrap();
        harness.mouse_button_press(Some(PointerButton::Primary));

        assert_eq!(harness.focused_widget_id(), Some(button_id));
    }

    #[test]
    fn edit_button() {
        let image_1 = {
            let label = Label::new("The quick brown fox jumps over the lazy dog")
                .with_style(StyleProperty::FontSize(20.0));
            let label = NewWidget::new(label)
                .with_props(PropertySet::new().with(ContentColor::new(ACCENT_COLOR)));

            let button = NewWidget::new(Button::new(label));

            let mut harness = TestHarness::create_with_size(test_property_set(), button, (50, 50));

            harness.render().unwrap()
        };

        let image_2 = {
            let button = NewWidget::new(Button::with_text("Hello world"));

            let mut harness = TestHarness::create_with_size(test_property_set(), button, (50, 50));

            harness
                .edit_root_widget(|mut button| {
                    let mut label = Button::child_mut::<Label>(&mut button).unwrap();

                    Label::set_text(&mut label, "The quick brown fox jumps over the lazy dog");

                    label.insert_prop(ContentColor::new(ACCENT_COLOR));
                    Label::insert_style(&mut label, StyleProperty::FontSize(20.0));
                })
                .unwrap();

            harness.render().unwrap()
        };

        // We don't use assert_eq because we don't want rich assert
        assert!(image_1 == image_2);
    }

    #[test]
    fn set_properties() {
        let red = crate::palette::css::RED;
        let button = NewWidget::new(Button::with_text("Some random text"));

        let mut harness = TestHarness::create_with_size(test_property_set(), button, (200, 80));

        harness
            .edit_root_widget(|mut button| {
                button.insert_prop(BorderColor { color: red });
                button.insert_prop(BorderWidth { width: 5.px() });
                button.insert_prop(CornerRadius { radius: 20.px() });
                button.insert_prop(Padding::from_vh(3.px(), 8.px()));

                let mut label = Button::child_mut::<Label>(&mut button).unwrap();
                label.insert_prop(ContentColor::new(red));
            })
            .unwrap();

        assert_render_snapshot!(harness, "button_set_properties");
    }

    #[test]
    fn with_shadows() {
        use crate::palette::css::ORANGE;

        let grid = Grid::with_dimensions(2, 2)
            .with(Button::with_text("A").prepare(), GridParams::pos(0, 0))
            .with(Button::with_text("B").prepare(), GridParams::pos(1, 0))
            .with(Button::with_text("C").prepare(), GridParams::pos(0, 1))
            .with(Button::with_text("D").prepare(), GridParams::pos(1, 1));
        let root_widget = NewWidget::new(grid).with_props(
            PropertySet::new()
                .with(Padding::all(20.px()))
                .with(Gap::new(40.px())),
        );

        let test_params = TestHarnessParams::default().with_size((300, 300));
        let mut harness = TestHarness::create_with(test_property_set(), root_widget, test_params);

        harness
            .edit_root_widget(|mut grid| {
                {
                    let mut button = Grid::get_mut::<Button>(&mut grid, 0).unwrap();
                    button.insert_prop(BoxShadow::new(ORANGE, (10., 10.)));
                }

                {
                    let mut button = Grid::get_mut::<Button>(&mut grid, 1).unwrap();
                    button.insert_prop(BoxShadow::new(ORANGE, (-10., 10.)).blur(5.px()));
                }

                {
                    let mut button = Grid::get_mut::<Button>(&mut grid, 2).unwrap();
                    button.insert_prop(BoxShadow::new(ORANGE, (-10., -10.)).blur(0.px()));
                }

                {
                    let mut button = Grid::get_mut::<Button>(&mut grid, 3).unwrap();
                    button.insert_prop(BoxShadow::new(ORANGE, (0., 0.)).blur(5.px()));
                }
            })
            .unwrap();

        assert_render_snapshot!(harness, "button_shadows");

        // Check that slightly changing the blur radius makes the screenshot test fail.
        harness
            .edit_root_widget(|mut grid| {
                // Copy-pasted from second case above.
                {
                    let mut button = Grid::get_mut::<Button>(&mut grid, 1).unwrap();
                    button.insert_prop(BoxShadow::new(ORANGE, (-10., 10.)).blur(2.5.px()));
                }
            })
            .unwrap();
        assert_failing_render_snapshot!(harness, "button_shadows");
    }

    /// We document that several other non-interactive widgets in Masonry can be correctly used as children in buttons.
    ///
    /// We validate that each of these actually are correctly supported.
    fn validate_noninteractive_child<W: Widget>(child: NewWidget<W>) {
        let child_id = child.id();
        let mut button = Button::new(child).prepare();
        button.properties.insert(Padding::all(10.px()));
        let button_id = button.id();
        let mut harness = TestHarness::create(test_property_set(), button);

        harness.mouse_move_to_unchecked(child_id).unwrap();
        let button = harness.get_widget_with_id(button_id).unwrap();
        assert!(
            button.ctx().is_hovered(),
            "The child shouldn't prevent hover."
        );
        harness.mouse_button_press(Some(PointerButton::Primary));
        let button = harness.get_widget_with_id(button_id).unwrap();
        assert!(
            button.ctx().is_pointer_capture_target(),
            "A non-interactive child shouldn't prevent pointer capture."
        );
        harness.mouse_button_release(Some(PointerButton::Primary));
        let (_, event_id) = harness
            .pop_action::<<Button as Widget>::Action>()
            .unwrap()
            .expect("There should be an action.");
        assert_eq!(
            event_id, button_id,
            "The event should come from the button."
        );
    }

    #[test]
    fn label_child() {
        let child = Label::new("Some text").prepare();
        validate_noninteractive_child(child);
    }

    #[test]
    fn sized_box_child() {
        let child = SizedBox::empty().width(50.px()).height(50.px()).prepare();
        validate_noninteractive_child(child);
    }

    #[test]
    fn flex_child() {
        let child = Flex::row()
            .with_fixed(Label::new("Some text").prepare())
            .prepare();
        validate_noninteractive_child(child);
    }
    // We could imagine more involved tests, e.g. a button with an icon
    // or a with a keyboard shortcut indicator.

    #[test]
    fn textless_button() {
        let tag = WidgetTag::unique();
        let button = Button::with_text("").prepare().with_tag(tag);
        let parent = Flex::row().with(button, 0.).prepare();

        let params =
            TestHarnessParams::size_and_padding((100, 40), TestHarnessParams::ROOT_PADDING);
        let mut harness = TestHarness::create_with(test_property_set(), parent, params);
        let button_id = harness.get_widget(tag).unwrap().id();

        assert_render_snapshot!(harness, "button_no_text");

        harness
            .mouse_click_on(button_id, Some(PointerButton::Primary))
            .unwrap();
        assert_matches!(
            harness.pop_action::<ButtonPress>().unwrap(),
            Some((ButtonPress { .. }, ..))
        );
    }
}
