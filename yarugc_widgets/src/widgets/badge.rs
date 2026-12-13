// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use accesskit::{Node, Role};
use include_doc_path::include_doc_path;
use tracing::{Span, trace_span};

use crate::core::{
    AccessCtx, NewWidget, NoAction, PropertiesMut, PropertiesRef, StyleProperty, Update, UpdateCtx,
    Widget, WidgetId, WidgetPod,
};
use crate::layout::UnitPoint;
use crate::parley::style::FontWeight;
use crate::widgets::Label;

/// A non-interactive badge (pill) widget that hosts a single child.
///
/// Badges are typically used for short labels like "New", "Beta", or "99+".
///
/// To overlay a badge on top of another widget (for example, an unread count on an "Inbox"
/// button), see [`Badged`](crate::widgets::Badged).
///
#[doc = concat!(
    "![Badge with text](",
    include_doc_path!("screenshots/badge_with_text.png"),
    ")",
)]
///
/// # Examples
/// ```
/// use yarugc_widgets::core::Widget;
/// use yarugc_widgets::widgets::{Badge, Label};
///
/// let badge = Badge::new(Label::new("New").prepare());
/// ```
///
/// [`Background`]: crate::properties::Background
/// [`CornerRadius`]: crate::properties::CornerRadius
#[derive(Debug)]
pub struct Badge {
    child: WidgetPod<dyn Widget>,
}

/// How a numeric badge count is formatted when it exceeds a maximum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeCountOverflow {
    /// Always show the exact count value.
    Exact,
    /// If the count exceeds `max`, show `max` or `max+` depending on `show_plus`.
    Cap {
        /// The maximum value to display.
        max: u32,
        /// Whether to append a `+` when `count > max`.
        show_plus: bool,
    },
}

impl Default for BadgeCountOverflow {
    fn default() -> Self {
        Self::Cap {
            max: 99,
            show_plus: true,
        }
    }
}

/// The displayed content of a text or numeric badge.
///
/// Counts are resolved to their visible value before allocating text, so
/// different counts above the same cap compare equal.
#[derive(Clone, PartialEq, Eq)]
pub enum BadgeLabel {
    /// Literal text.
    Text(Arc<str>),
    /// A resolved numeric value and optional overflow suffix.
    Count {
        /// Value actually displayed.
        value: u32,
        /// Whether the value is followed by a plus sign.
        plus: bool,
    },
}

impl std::fmt::Debug for BadgeLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) => f
                .debug_struct("BadgeLabel::Text")
                .field("text_bytes", &text.len())
                .finish(),
            Self::Count { value, plus } => f
                .debug_struct("BadgeLabel::Count")
                .field("value", value)
                .field("plus", plus)
                .finish(),
        }
    }
}

impl BadgeLabel {
    /// Resolve a count according to the supplied overflow policy.
    #[must_use = "Use the resolved badge label."]
    pub const fn count(count: u32, overflow: BadgeCountOverflow) -> Self {
        match overflow {
            BadgeCountOverflow::Cap { max, show_plus } if count > max => Self::Count {
                value: max,
                plus: show_plus,
            },
            _ => Self::Count {
                value: count,
                plus: false,
            },
        }
    }

    /// Materialize the visible label text.
    #[must_use = "Use the text for the badge label."]
    pub fn text(&self) -> Arc<str> {
        match self {
            Self::Text(text) => text.clone(),
            Self::Count { value, plus: true } => format!("{value}+").into(),
            Self::Count { value, plus: false } => value.to_string().into(),
        }
    }
}

// --- MARK: BUILDERS
impl Badge {
    /// Creates a new badge with the provided child.
    #[must_use = "Use the returned value."]
    pub fn new(child: NewWidget<impl Widget + ?Sized>) -> Self {
        Self {
            child: child.erased().into_pod(),
        }
    }

    /// Creates a new badge containing a styled text label.
    ///
    /// This is a convenience helper for the common "pill with text" use-case.
    ///
    /// # Examples
    /// ```
    /// use yarugc_widgets::core::Widget;
    /// use yarugc_widgets::widgets::Badge;
    ///
    /// let badge = Badge::with_text("New");
    /// ```
    pub fn with_text(text: impl Into<Arc<str>>) -> Self {
        let label = Label::new(text)
            .with_style(StyleProperty::FontSize(12.0))
            .with_style(StyleProperty::FontWeight(FontWeight::BOLD))
            .prepare();

        Self::new(label)
    }

    /// Creates a badge displaying a numeric count using the default overflow behavior.
    ///
    /// For a conditional badge that is hidden at `0`, see [`Badge::count_nonzero`].
    #[must_use = "Use the returned value."]
    pub fn count(count: u32) -> Self {
        Self::count_with_overflow(count, BadgeCountOverflow::default())
    }

    /// Creates a badge displaying a numeric count, with explicit overflow formatting.
    #[must_use = "Use the returned value."]
    pub fn count_with_overflow(count: u32, overflow: BadgeCountOverflow) -> Self {
        Self::with_text(BadgeLabel::count(count, overflow).text())
    }

    /// Creates a numeric badge only when `count` is non-zero.
    #[must_use = "Use the returned value."]
    pub fn count_nonzero(count: u32) -> Option<Self> {
        (count != 0).then(|| Self::count(count))
    }
}

// --- MARK: WIDGETMUT
impl Badge {
    child_accessors!(child, set_child, child_mut, erased);
}

// --- MARK: IMPL WIDGET
impl Widget for Badge {
    type Action = NoAction;

    yarugc_ui_core::single_child_container!(child, UnitPoint::CENTER);

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        if matches!(event, Update::DisabledChanged(_)) {
            ctx.request_paint_only();
        }
    }

    fn accepts_pointer_interaction(&self) -> bool {
        false
    }

    fn propagates_pointer_interaction(&self) -> bool {
        false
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

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("Badge", id = id.trace())
    }
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::PointerButton;

    use crate::testing::{TestHarness, TestHarnessParams, assert_render_snapshot};
    use crate::theme::test_property_set;
    use crate::widgets::Label;

    const ROOT_PADDING: u32 = TestHarnessParams::ROOT_PADDING;

    #[test]
    fn badge_is_non_interactive() {
        let widget = Badge::new(Label::new("New").prepare()).prepare();
        let mut harness = TestHarness::create_with_size(test_property_set(), widget, (80, 40));
        let badge_id = harness.root_id();

        assert!(harness.mouse_move_to(badge_id).is_err());
        harness.mouse_move_to_unchecked(badge_id).unwrap();
        harness.mouse_button_press(Some(PointerButton::Primary));
        harness.mouse_button_release(Some(PointerButton::Primary));
        assert!(harness.pop_action_erased().is_none());
        assert!(harness.focused_widget().is_none());
    }

    #[test]
    fn badge_with_text() {
        let widget = Badge::with_text("New").prepare();
        let params = TestHarnessParams::size_and_padding((120, 60), ROOT_PADDING);
        let mut harness = TestHarness::create_with(test_property_set(), widget, params);

        assert_render_snapshot!(harness, "badge_with_text");
    }

    #[test]
    fn numeric_badge_displays_the_selected_overflow_policy() {
        for (count, overflow, expected) in [
            (0, BadgeCountOverflow::default(), "0"),
            (99, BadgeCountOverflow::default(), "99"),
            (100, BadgeCountOverflow::default(), "99+"),
            (u32::MAX, BadgeCountOverflow::Exact, "4294967295"),
            (
                10,
                BadgeCountOverflow::Cap {
                    max: 0,
                    show_plus: false,
                },
                "0",
            ),
            (
                10,
                BadgeCountOverflow::Cap {
                    max: 3,
                    show_plus: true,
                },
                "3+",
            ),
        ] {
            let badge = Badge::count_with_overflow(count, overflow).prepare();
            let harness = TestHarness::create_with_size(test_property_set(), badge, (120, 60));
            let root = harness.root_widget().unwrap();
            let children = root.children();
            let label = children[0].downcast::<Label>().unwrap();
            assert_eq!(label.text().as_ref(), expected, "visible badge count");
        }
        assert!(
            Badge::count_nonzero(0).is_none(),
            "zero count may be hidden"
        );
    }

    #[test]
    fn badge_count_overflow() {
        let widget = Badge::count(120).prepare();
        let params = TestHarnessParams::size_and_padding((120, 60), ROOT_PADDING);
        let mut harness = TestHarness::create_with(test_property_set(), widget, params);

        assert_render_snapshot!(harness, "badge_count_overflow");
    }
}
