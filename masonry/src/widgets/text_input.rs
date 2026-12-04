// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use std::any::TypeId;

use accesskit::{Node, Role};
use tracing::{Span, trace_span};

use crate::TextAlign;
use crate::core::{
    AccessCtx, ArcStr, ChildrenIds, EventCtx, LayoutCtx, MeasureCtx, NewWidget, NoAction, PaintCtx,
    PointerButton, PointerButtonEvent, PointerEvent, PrePaintProps, PropertiesMut, PropertiesRef,
    RegisterCtx, TextEvent, Update, UpdateCtx, UsesProperty, Widget, WidgetId, WidgetMut,
    WidgetPod, paint_background, paint_border, paint_box_shadow,
};
use crate::imaging::Painter;
use crate::kurbo::{Axis, Point, Size};
use crate::layout::{LayoutSize, LenReq, Length};
use crate::properties::{CaretColor, ContentColor, LineBreaking, PlaceholderColor, SelectionColor};
use crate::widgets::{Label, TextArea};

/// The text input widget displays text which can be edited by the user,
/// inside a surrounding box.
///
/// This currently does not support newlines entered by the user,
/// although pre-existing newlines are handled correctly.
///
/// This widget itself does not emit any actions.
/// However, the child widget will do so, as it is user editable.
/// The ID of the child can be accessed using [`area_pod`](Self::area_pod).
///
/// At runtime, most properties of the text will be set using [`text_mut`](Self::text_mut).
/// This is because `TextInput` largely serves as a wrapper around a [`TextArea`].
///
/// # Classes
///
/// When the window is not focused, this widget will have the `#unfocused` [class].
///
/// [class]: masonry_core::doc::masonry_concepts#classes
pub struct TextInput {
    text: WidgetPod<TextArea<true>>,

    // TODO: We want placeholder to match wordwrap property of main text.
    // TODO: We want placeholder to clip even when wordwrap is enabled.
    placeholder: WidgetPod<Label>,
    placeholder_text: ArcStr,

    /// The text alignment for both the text area and placeholder.
    text_alignment: TextAlign,

    /// Whether to clip the contained text.
    clip: bool,
}

impl std::fmt::Debug for TextInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextInput")
            .field("text", &self.text)
            .field("placeholder", &self.placeholder)
            .field("text_alignment", &self.text_alignment)
            .field("clip", &self.clip)
            .field("placeholder_bytes", &self.placeholder_text.len())
            .finish_non_exhaustive()
    }
}

// --- MARK: BUILDERS
impl TextInput {
    /// Creates a new `TextInput` with the given text.
    ///
    /// To use non-default text properties, use [`from_text_area`](Self::from_text_area) instead.
    #[must_use = "Use the returned value."]
    pub fn new(text: &str) -> Self {
        Self::from_text_area(TextArea::new_editable(text).prepare())
    }

    /// Creates a new `TextInput` from a styled text area.
    #[must_use = "Use the returned value."]
    pub fn from_text_area(text: NewWidget<TextArea<true>>) -> Self {
        let text_alignment = text.widget.text_alignment();
        Self {
            text: text.into_pod(),
            placeholder: Label::new("")
                .accessibility_hidden(true)
                .prepare()
                .with_props(LineBreaking::Clip)
                .into_pod(),
            placeholder_text: "".into(),
            text_alignment,
            clip: false,
        }
    }

    /// Sets the text alignment for both the input text and placeholder.
    #[must_use = "Use the returned value."]
    pub const fn with_text_alignment(mut self, text_alignment: TextAlign) -> Self {
        self.text_alignment = text_alignment;
        self
    }

    /// The text that will be displayed when this input is empty.
    ///
    /// To modify this on active text input, use [`set_placeholder`](Self::set_placeholder).
    #[must_use = "Use the configured value."]
    pub fn with_placeholder(mut self, placeholder_text: impl Into<ArcStr>) -> Self {
        let placeholder_text = placeholder_text.into();
        let label = Label::new(placeholder_text.clone()).with_text_alignment(self.text_alignment);
        self.placeholder = label
            .accessibility_hidden(true)
            .prepare()
            .with_props(LineBreaking::Clip)
            .into_pod();
        self.placeholder_text = placeholder_text;
        self
    }

    /// Whether to clip the text to the drawn boundaries.
    ///
    /// If this is set to true, it is recommended, but not required, that this
    /// wraps a text area with [word wrapping](TextArea::with_word_wrap) enabled.
    ///
    /// To modify this on active text input, use [`set_clip`](Self::set_clip).
    #[must_use = "Use the returned value."]
    pub const fn with_clip(mut self, clip: bool) -> Self {
        self.clip = clip;
        self
    }
}

// --- MARK: METHODS
impl TextInput {
    /// Reads the underlying text area.
    ///
    /// Useful for getting its ID, as most actions from the text input will be sent by the child.
    #[must_use = "Use the returned value."]
    pub const fn area_pod(&self) -> &WidgetPod<TextArea<true>> {
        &self.text
    }
}

// --- MARK: WIDGETMUT
impl TextInput {
    /// Edits the underlying text area.
    ///
    /// Used to modify most properties of the text.
    pub fn text_mut<'t>(
        this: &'t mut WidgetMut<'_, Self>,
    ) -> Option<WidgetMut<'t, TextArea<true>>> {
        this.ctx.get_mut(this.widget.text.id())
    }

    /// Edits the child label representing the placeholder text.
    pub fn placeholder_mut<'t>(this: &'t mut WidgetMut<'_, Self>) -> Option<WidgetMut<'t, Label>> {
        this.ctx.get_mut(this.widget.placeholder.id())
    }

    /// The text that will be displayed when this input is empty.
    ///
    /// The runtime equivalent of [`with_placeholder`](Self::with_placeholder).
    pub fn set_placeholder(this: &mut WidgetMut<'_, Self>, placeholder_text: impl Into<ArcStr>) {
        let placeholder_text = placeholder_text.into();
        this.widget.placeholder_text = placeholder_text.clone();
        if let Some(mut child) = Self::placeholder_mut(this) {
            Label::set_text(&mut child, placeholder_text.clone());
        }
        if let Some(mut child) = Self::text_mut(this) {
            TextArea::set_placeholder(&mut child, placeholder_text);
        }
    }

    /// Whether to clip the text to the drawn boundaries.
    ///
    /// If this is set to true, it is recommended, but not required, that this
    /// wraps a text area with [word wrapping](TextArea::set_word_wrap) enabled.
    ///
    /// The runtime equivalent of [`with_clip`](Self::with_clip).
    pub fn set_clip(this: &mut WidgetMut<'_, Self>, clip: bool) {
        if this.widget.clip != clip {
            this.widget.clip = clip;
            this.ctx.request_layout();
        }
    }

    /// Sets the text alignment for both the input text and placeholder.
    pub fn set_text_alignment(this: &mut WidgetMut<'_, Self>, text_alignment: TextAlign) {
        this.widget.text_alignment = text_alignment;
        if let Some(mut child) = Self::text_mut(this) {
            TextArea::set_text_alignment(&mut child, text_alignment);
        }
        if let Some(mut child) = Self::placeholder_mut(this) {
            Label::set_text_alignment(&mut child, text_alignment);
        }
    }
}

impl UsesProperty<CaretColor> for TextInput {}
impl UsesProperty<PlaceholderColor> for TextInput {}
impl UsesProperty<SelectionColor> for TextInput {}

// --- MARK: IMPL WIDGET
impl Widget for TextInput {
    type Action = NoAction;

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if matches!(
            event,
            PointerEvent::Down(PointerButtonEvent {
                button: None | Some(PointerButton::Primary),
                ..
            })
        ) {
            // If the user clicks the padding area around the text,
            // we still want to focus the text area.
            ctx.set_focus(self.text.id());
        }
    }

    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        if let TextEvent::WindowFocusChange(focused) = event {
            if *focused {
                ctx.remove_class("#unfocused");
            } else {
                ctx.add_class("#unfocused");
            }
        }
    }

    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        ctx.register_child(&mut self.text);
        ctx.register_child(&mut self.placeholder);
    }

    fn property_changed(&mut self, ctx: &mut UpdateCtx<'_>, property_type: TypeId) {
        if property_type == TypeId::of::<CaretColor>() {
            super::text_area::inherit_property::<CaretColor, CaretColor, TextArea<true>>(
                ctx,
                self.text.id(),
                std::convert::identity,
            );
        } else if property_type == TypeId::of::<SelectionColor>() {
            super::text_area::inherit_property::<SelectionColor, SelectionColor, TextArea<true>>(
                ctx,
                self.text.id(),
                std::convert::identity,
            );
        } else if property_type == TypeId::of::<PlaceholderColor>() {
            super::text_area::inherit_property::<PlaceholderColor, ContentColor, Label>(
                ctx,
                self.placeholder.id(),
                |color| ContentColor::new(color.color),
            );
        }
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        match event {
            Update::WidgetAdded => {
                self.property_changed(ctx, TypeId::of::<CaretColor>());
                self.property_changed(ctx, TypeId::of::<SelectionColor>());
                self.property_changed(ctx, TypeId::of::<PlaceholderColor>());
                ctx.mutate_self_later::<Self>(|mut input| {
                    let placeholder_text = input.widget.placeholder_text.clone();
                    let alignment = input.widget.text_alignment;
                    Self::set_text_alignment(&mut input, alignment);
                    if let Some(mut child) = Self::text_mut(&mut input) {
                        TextArea::set_placeholder(&mut child, placeholder_text);
                    }
                });
            }
            // We check for `ChildFocusChanged` instead of `FocusChanged`
            // because the actual widget that receives focus is the child `TextArea`
            Update::ChildFocusChanged(_) => {
                ctx.request_pre_paint();
            }
            _ => {}
        }
    }

    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        axis: Axis,
        len_req: LenReq,
        cross_length: Option<Length>,
    ) -> Length {
        match len_req {
            LenReq::Max | LenReq::Min => {
                let auto_length = len_req.into();
                let context_size = LayoutSize::maybe(axis.cross(), cross_length);

                ctx.compute_length(&self.text, auto_length, context_size, axis, cross_length)
            }
            // We always want to use all the offered space,
            // even on the block axis as we have multi-line display.
            LenReq::Fit(space) => space,
        }
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, size: Size) {
        ctx.run_layout(&self.text, size);

        let child_origin = Point::ORIGIN;
        ctx.place_child(&self.text, child_origin);

        ctx.derive_baselines(&self.text);

        let text_is_empty = ctx.get_child(&self.text).is_some_and(TextArea::is_empty);
        ctx.set_stashed(&self.placeholder, !text_is_empty);
        if text_is_empty {
            ctx.run_layout(&self.placeholder, size);
            ctx.place_child(&self.placeholder, child_origin);
        }

        if self.clip {
            ctx.set_clip_path(size.to_rect());
        } else {
            ctx.clear_clip_path();
        }
    }

    fn pre_paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let bbox = ctx.border_box();
        let cache = ctx.property_cache();
        let p = PrePaintProps::fetch(props, cache);

        paint_box_shadow(painter, bbox, p.box_shadow, p.corner_radius);
        paint_background(painter, bbox, p.background, p.border_width, p.corner_radius);
        paint_border(
            painter,
            bbox,
            p.border_color,
            p.border_width,
            p.corner_radius,
        );
    }

    fn paint(
        &mut self,
        _ctx: &mut PaintCtx<'_>,
        _props: &PropertiesRef<'_>,
        _painter: &mut Painter<'_>,
    ) {
    }

    fn accessibility_role(&self) -> Role {
        Role::GenericContainer
    }

    fn accessibility(
        &mut self,
        _ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        _node: &mut Node,
    ) {
    }

    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::from_slice(&[self.text.id(), self.placeholder.id()])
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("TextInput", id = id.trace())
    }

    fn get_debug_text(&self) -> Option<String> {
        self.clip.then(|| "(clip)".into())
    }
}

// --- MARK: TESTS
// TODO - Add more tests
#[cfg(test)]
mod tests {
    use masonry_testing::TestHarnessParams;

    use super::*;
    use crate::core::{StyleProperty, TextEvent};
    use crate::dpi::PhysicalSize;
    use crate::testing::{TestHarness, assert_render_snapshot};
    use crate::theme::test_property_set;
    use crate::widgets::TextArea;

    const HARNESS_PARAMS: TestHarnessParams = {
        let mut params = TestHarnessParams::DEFAULT;
        params.window_size = PhysicalSize::new(150, 40);
        params.root_padding = 15;
        params
    };

    #[test]
    fn text_input_outline() {
        let text_input = NewWidget::new(TextInput::from_text_area(
            TextArea::new_editable("TextInput contents")
                .with_style(StyleProperty::FontSize(14.0))
                .prepare(),
        ));
        let mut harness = TestHarness::create_with(test_property_set(), text_input, HARNESS_PARAMS);

        assert_render_snapshot!(harness, "text_input_outline");

        let mut text_area_id = None;
        harness
            .edit_root_widget(|mut text_input| {
                let mut text_input = TextInput::text_mut(&mut text_input).unwrap();
                text_area_id = Some(text_input.ctx.widget_id());

                TextArea::select_text(&mut text_input, "contents");
            })
            .unwrap();
        harness.focus_on(text_area_id);

        assert_render_snapshot!(harness, "text_input_selection");

        harness.process_text_event(&TextEvent::WindowFocusChange(false));

        assert_render_snapshot!(harness, "text_input_selection_unfocused");

        harness.process_text_event(&TextEvent::WindowFocusChange(true));
        harness.animate_ms(500 + 1);

        assert_render_snapshot!(harness, "text_input_cursor_blink");
    }

    #[test]
    fn initial_alignment_matches_runtime_alignment_for_text_and_placeholder() {
        for contents in ["", "Typed text"] {
            let make = || TextInput::new(contents).with_placeholder("Search");
            let mut initial = TestHarness::create_with(
                test_property_set(),
                make().with_text_alignment(TextAlign::End).prepare(),
                HARNESS_PARAMS,
            );
            let mut runtime =
                TestHarness::create_with(test_property_set(), make().prepare(), HARNESS_PARAMS);
            runtime
                .edit_root_widget(|mut input| {
                    TextInput::set_text_alignment(&mut input, TextAlign::End);
                })
                .unwrap();

            let child_id = initial.root_widget().unwrap().area_pod().id();
            let child = initial.get_widget_with_id(child_id).unwrap();
            assert_eq!(
                child.downcast::<TextArea<true>>().unwrap().text_alignment(),
                TextAlign::End
            );
            assert_eq!(initial.render().unwrap(), runtime.render().unwrap());
        }
    }

    #[test]
    fn wrapper_preserves_preconfigured_text_alignment() {
        let area = TextArea::new_editable("")
            .with_text_alignment(TextAlign::Center)
            .prepare();
        let id = area.id();
        let mut wrapped = TestHarness::create_with(
            test_property_set(),
            TextInput::from_text_area(area)
                .with_placeholder("Search")
                .prepare(),
            HARNESS_PARAMS,
        );
        let mut explicit = TestHarness::create_with(
            test_property_set(),
            TextInput::new("")
                .with_text_alignment(TextAlign::Center)
                .with_placeholder("Search")
                .prepare(),
            HARNESS_PARAMS,
        );
        assert_eq!(
            wrapped
                .get_widget_with_id(id)
                .unwrap()
                .downcast::<TextArea<true>>()
                .unwrap()
                .text_alignment(),
            TextAlign::Center
        );
        assert_eq!(wrapped.render().unwrap(), explicit.render().unwrap());
    }

    #[test]
    fn placeholder() {
        let text_input = NewWidget::new(
            TextInput::from_text_area(
                TextArea::new_editable("")
                    .with_style(StyleProperty::FontSize(14.0))
                    .prepare(),
            )
            .with_placeholder("HELLO WORLD"),
        );

        let mut harness = TestHarness::create_with(test_property_set(), text_input, HARNESS_PARAMS);

        assert_render_snapshot!(harness, "text_input_placeholder");
    }

    #[test]
    fn placeholder_is_exposed_on_text_area_accessibility_node() {
        let text_input = NewWidget::new(TextInput::new("").with_placeholder("Search"));
        let text_area_id = text_input.widget.area_pod().id();
        let placeholder_id = text_input.widget.placeholder.id();
        let mut harness = TestHarness::create_with(test_property_set(), text_input, HARNESS_PARAMS);

        let text_input_node = harness.access_node(harness.root_id()).unwrap();
        assert_eq!(text_input_node.data().placeholder(), None);
        assert_eq!(text_input_node.child_ids().count(), 2);

        let placeholder_node = harness.access_node(placeholder_id).unwrap();
        assert!(placeholder_node.is_hidden());

        let text_area_node = harness.access_node(text_area_id).unwrap();
        assert_eq!(text_area_node.data().placeholder(), Some("Search"));

        harness
            .edit_root_widget(|mut text_input| {
                TextInput::set_placeholder(&mut text_input, "Filter");
            })
            .unwrap();
        let _ = harness.redraw();

        let text_area_node = harness.access_node(text_area_id).unwrap();
        assert_eq!(text_area_node.data().placeholder(), Some("Filter"));
    }

    #[test]
    fn text_input_clips() {
        let text_input = NewWidget::new(
            TextInput::from_text_area(
                TextArea::new_editable("TextInput contents which should be clipped")
                    .with_style(StyleProperty::FontSize(14.0))
                    .with_word_wrap(false)
                    .prepare(),
            )
            .with_clip(true),
        );
        let mut harness = TestHarness::create_with(test_property_set(), text_input, HARNESS_PARAMS);

        assert_render_snapshot!(harness, "text_input_clip");
    }
}
