// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use accesskit::{Node, Role};
use include_doc_path::include_doc_path;
use tracing::{Span, trace_span};

use crate::core::{
    AccessCtx, ChildrenIds, FromDynWidget, LayoutCtx, MeasureCtx, NewWidget, NoAction, PaintCtx,
    PropertiesRef, RegisterCtx, Widget, WidgetId, WidgetMut, WidgetPod,
};
use crate::imaging::Painter;
use crate::kurbo::{Axis, Point, Size, Vec2};
use crate::layout::{LayoutSize, LenReq, Length, SizeDef};

/// Where a badge is placed relative to the content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgePlacement {
    /// Place the badge at the content's top-left corner.
    TopLeft,
    /// Place the badge at the content's top-right corner.
    TopRight,
    /// Place the badge at the content's bottom-left corner.
    BottomLeft,
    /// Place the badge at the content's bottom-right corner.
    BottomRight,
}

impl BadgePlacement {
    const fn resolve(self, content_size: Size) -> Point {
        match self {
            Self::TopLeft => Point::new(0.0, 0.0),
            Self::TopRight => Point::new(content_size.width, 0.0),
            Self::BottomLeft => Point::new(0.0, content_size.height),
            Self::BottomRight => Point::new(content_size.width, content_size.height),
        }
    }
}

/// A widget that overlays a "badge" widget on top of some content.
///
/// This is useful for adding count/status badges to existing widgets, like a button
/// ("Inbox" + "3") or an avatar with an "online" dot.
///
/// The overlaid badge is often a [`Badge`](crate::widgets::Badge).
///
#[doc = concat!(
    "![Badged button](",
    include_doc_path!("screenshots/badged_button.png"),
    ")",
)]
///
/// The `Badged` widget's size is determined solely by its content; the badge does not
/// affect layout and may overflow the content bounds.
#[derive(Debug)]
pub struct Badged {
    content: WidgetPod<dyn Widget>,
    badge: Option<WidgetPod<dyn Widget>>,
    placement: BadgePlacement,
    offset: Vec2,
}

// --- MARK: BUILDERS
impl Badged {
    /// Creates a new `Badged` widget.
    ///
    /// By default, the badge is placed at the content's top-right corner, with the badge's center
    /// anchored to that corner (so it overlaps the content by about half).
    #[must_use = "Use the returned value."]
    pub fn new(
        content: NewWidget<impl Widget + ?Sized>,
        badge: NewWidget<impl Widget + ?Sized>,
    ) -> Self {
        Self::new_optional(content, Some(badge.erased()))
    }

    /// Creates a new `Badged` widget that may omit the badge entirely.
    ///
    /// This is useful for conditional badges, e.g. hiding an unread-count badge when the count is 0.
    #[must_use = "Use the returned value."]
    pub fn new_optional(
        content: NewWidget<impl Widget + ?Sized>,
        badge: Option<NewWidget<dyn Widget>>,
    ) -> Self {
        Self {
            content: content.erased().into_pod(),
            badge: badge.map(NewWidget::into_pod),
            placement: BadgePlacement::TopRight,
            offset: Vec2::ZERO,
        }
    }

    /// Returns whether a badge is currently present.
    #[must_use = "Use the returned value."]
    pub fn has_badge(&self) -> bool {
        self.badge.is_some()
    }

    /// Sets where the badge is placed relative to the content.
    #[must_use = "Use the returned value."]
    pub const fn with_badge_placement(mut self, placement: BadgePlacement) -> Self {
        self.placement = placement;
        self
    }

    /// Sets an additional offset applied after placing the badge.
    ///
    /// This can be used to nudge the badge further outside or inside the content bounds.
    #[must_use = "Use the returned value."]
    pub const fn with_badge_offset(mut self, offset: Vec2) -> Self {
        self.offset = offset;
        self
    }
}

// --- MARK: WIDGETMUT
impl Badged {
    /// Replaces the content widget with a new one.
    pub fn set_content(this: &mut WidgetMut<'_, Self>, content: NewWidget<impl Widget + ?Sized>) {
        this.ctx.remove_child(std::mem::replace(
            &mut this.widget.content,
            content.erased().into_pod(),
        ));
    }

    /// Replaces the badge widget with a new one.
    pub fn set_badge(this: &mut WidgetMut<'_, Self>, badge: NewWidget<impl Widget + ?Sized>) {
        if let Some(old) = this.widget.badge.replace(badge.erased().into_pod()) {
            this.ctx.remove_child(old);
        } else {
            this.ctx.children_changed();
        }
    }

    /// Sets where the badge is placed relative to the content.
    pub fn set_badge_placement(this: &mut WidgetMut<'_, Self>, placement: BadgePlacement) {
        if this.widget.placement != placement {
            this.widget.placement = placement;
            this.ctx.request_layout();
        }
    }

    /// Sets an additional offset applied after placing the badge.
    pub fn set_badge_offset(this: &mut WidgetMut<'_, Self>, offset: Vec2) {
        if this.widget.offset != offset {
            this.widget.offset = offset;
            this.ctx.request_layout();
        }
    }

    /// Removes the badge entirely.
    pub fn clear_badge(this: &mut WidgetMut<'_, Self>) {
        if let Some(old) = this.widget.badge.take() {
            this.ctx.remove_child(old);
        }
    }

    /// Returns a mutable reference to the content widget.
    pub fn content_mut<'t, W: Widget + FromDynWidget + ?Sized>(
        this: &'t mut WidgetMut<'_, Self>,
    ) -> Option<WidgetMut<'t, W>> {
        this.ctx.get_mut(this.widget.content.id())
    }

    /// Returns a mutable reference to the badge widget.
    pub fn badge_mut<'t, W: Widget + FromDynWidget + ?Sized>(
        this: &'t mut WidgetMut<'_, Self>,
    ) -> Option<WidgetMut<'t, W>> {
        this.widget
            .badge
            .as_ref()
            .and_then(|badge| this.ctx.get_mut(badge.id()))
    }
}

// --- MARK: IMPL WIDGET
impl Widget for Badged {
    type Action = NoAction;

    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        ctx.register_child(&mut self.content);
        if let Some(badge) = &mut self.badge {
            ctx.register_child(badge);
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
        let auto_length = len_req.into();
        let context_size = LayoutSize::maybe(axis.cross(), cross_length);
        ctx.compute_length(&self.content, auto_length, context_size, axis, cross_length)
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, size: Size) {
        let content_size = ctx.compute_size(&self.content, SizeDef::fit(size), size.into());
        ctx.run_layout(&self.content, content_size);
        ctx.place_child(&self.content, Point::ORIGIN);
        ctx.derive_baselines(&self.content);

        let Some(badge) = &mut self.badge else {
            return;
        };

        let badge_size = ctx.compute_size(badge, SizeDef::MAX, size.into());
        ctx.run_layout(badge, badge_size);

        let content_anchor = self.placement.resolve(content_size);

        let badge_origin = content_anchor + self.offset
            - Vec2::new(badge_size.width * 0.5, badge_size.height * 0.5);
        ctx.place_child(badge, badge_origin);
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
        let mut ids = ChildrenIds::from_slice(&[self.content.id()]);
        ids.extend(self.badge.iter().map(WidgetPod::id));
        ids
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("Badged", id = id.trace())
    }
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use super::*;

    use crate::testing::{TestHarness, TestHarnessParams, assert_render_snapshot};
    use crate::theme::test_property_set;
    use crate::widgets::{Align, Badge, Button};

    const ROOT_PADDING: u32 = TestHarnessParams::ROOT_PADDING;

    #[test]
    fn badged_button() {
        let widget = Align::centered(
            Badged::new(
                Button::with_text("Inbox").prepare(),
                Badge::with_text("3").prepare(),
            )
            .prepare(),
        )
        .prepare();

        let params = TestHarnessParams::size_and_padding((240, 120), ROOT_PADDING);
        let mut harness = TestHarness::create_with(test_property_set(), widget, params);

        assert_render_snapshot!(harness, "badged_button");
    }

    #[test]
    fn decorative_badge_does_not_block_overlapped_button() {
        use crate::core::PointerButton;
        use crate::widgets::ButtonPress;

        let button = Button::with_text("Inbox").prepare();
        let button_id = button.id();
        let badge = Badge::with_text("3").prepare();
        let badge_id = badge.id();
        let widget = Align::centered(Badged::new(button, badge).prepare()).prepare();
        let mut harness = TestHarness::create_with_size(test_property_set(), widget, (240, 120));
        let rect = |id| {
            let widget = harness.get_widget_with_id(id).unwrap();
            widget
                .ctx()
                .window_transform()
                .transform_rect_bbox(widget.ctx().border_box())
        };
        let overlap = rect(button_id).intersect(rect(badge_id));
        assert!(overlap.width() > 0.0 && overlap.height() > 0.0);
        harness.mouse_move(overlap.center());
        harness.mouse_button_press(Some(PointerButton::Primary));
        harness.mouse_button_release(Some(PointerButton::Primary));
        assert_eq!(
            harness.pop_action::<ButtonPress>().unwrap(),
            Some((
                ButtonPress {
                    button: Some(PointerButton::Primary)
                },
                button_id
            ))
        );
    }

    #[test]
    fn badged_button_optional_badge() {
        let widget = Align::centered(
            Badged::new_optional(Button::with_text("Inbox").prepare(), None).prepare(),
        )
        .prepare();

        let params = TestHarnessParams::size_and_padding((240, 120), ROOT_PADDING);
        let mut harness = TestHarness::create_with(test_property_set(), widget, params);

        assert_render_snapshot!(harness, "badged_button_no_badge");
    }
}
