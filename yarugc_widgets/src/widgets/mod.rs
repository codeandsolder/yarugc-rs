// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! Common widgets.

mod align;
mod badge;
mod badged;
mod button;
mod canvas;
mod checkbox;
mod collapse_panel;
mod disclosure_button;
mod divider;
mod flex;
mod grid;
mod image;
mod image_common;
mod indexed_stack;
mod label;
mod numeric_grid;
mod pagination;
mod passthrough;
mod portal;
mod progress_bar;
mod prose;
mod radio_button;
mod radio_group;
mod range_access;
mod resize_observer;
mod scroll_bar;
mod selection_control;
mod selector;
mod selector_item;
mod sized_box;
mod slider;
mod spinner;
mod split;
mod step_input;
#[cfg(feature = "svg")]
mod svg;
mod switch;
mod text_area;
mod text_input;
mod text_layout;
mod variable_label;
mod virtual_scroll;
mod window_chrome;
mod zstack;

// TODO - Split off widgets and other exports?
// (e.g. actions, param types)

pub use self::align::*;
pub use self::badge::*;
pub use self::badged::*;
pub use self::button::*;
pub use self::canvas::*;
pub use self::checkbox::*;
pub use self::collapse_panel::*;
pub use self::disclosure_button::*;
pub use self::divider::*;
pub use self::flex::*;
pub use self::grid::*;
pub use self::image::*;
pub use self::indexed_stack::*;
pub use self::label::*;
pub use self::pagination::*;
pub use self::passthrough::*;
pub use self::portal::*;
pub use self::progress_bar::*;
pub use self::prose::*;
pub use self::radio_button::*;
pub use self::radio_group::*;
pub use self::resize_observer::*;
pub use self::scroll_bar::*;
pub use self::selector::*;
pub use self::selector_item::*;
pub use self::sized_box::*;
pub use self::slider::*;
pub use self::spinner::*;
pub use self::split::*;
pub use self::step_input::*;
#[cfg(feature = "svg")]
pub use self::svg::*;
pub use self::switch::*;
pub use self::text_area::*;
pub use self::text_input::*;
pub use self::variable_label::*;
pub use self::virtual_scroll::*;
pub use self::window_chrome::*;
pub use self::zstack::*;

// Peniko stores gradient offsets as f32. Keep the hard-stop pair identical,
// and use the same normalized boundary for both slider and progress painting.
#[expect(
    clippy::cast_possible_truncation,
    reason = "Normalized paint offsets are rounded to the gradient's f32 representation"
)]
fn split_gradient(
    start: impl Into<crate::kurbo::Point>,
    end: impl Into<crate::kurbo::Point>,
    fraction: f64,
    before: crate::peniko::Color,
    after: crate::peniko::Color,
) -> crate::peniko::Gradient {
    let fraction = fraction.clamp(0.0, 1.0) as f32;
    crate::peniko::Gradient::new_linear(start, end).with_stops([
        (0.0, before),
        (fraction, before),
        (fraction, after),
        (1.0, after),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{NewWidget, Widget};

    #[test]
    fn split_gradient_preserves_discontinuous_stop_pair() {
        use crate::peniko::Color;
        let before = Color::from_rgb8(255, 0, 0);
        let after = Color::from_rgb8(0, 0, 255);
        let gradient = split_gradient((0.0, 0.0), (100.0, 0.0), 0.375, before, after);
        assert_eq!(
            gradient
                .stops
                .iter()
                .map(|stop| stop.offset.to_bits())
                .collect::<Vec<_>>(),
            [0.0_f32, 0.375, 0.375, 1.0].map(f32::to_bits),
            "the two stops share the same exact f32 coordinate"
        );
        assert_ne!(
            gradient.stops[1].color, gradient.stops[2].color,
            "the coincident stops form a hard edge"
        );
    }

    #[test]
    fn generic_container_debug_does_not_require_debug_children() {
        let child = || NewWidget::new(SizedBox::empty()).erased();
        let portal: Portal<dyn Widget> = Portal::new(child());
        let split: Split<dyn Widget, dyn Widget> = Split::new(child(), child());
        assert!(
            format!("{portal:?}").contains("viewport_pos:"),
            "portal debug exposes scroll geometry"
        );
        assert!(
            format!("{split:?}").contains("chosen_point:"),
            "split debug exposes split geometry"
        );
    }

    #[test]
    fn widget_debug_reports_state_without_dumping_text_or_callbacks() {
        let text = "sample content";
        let label = format!("{:?}", Label::new(text));
        assert!(
            label.contains("text_bytes: 14"),
            "label debug reports text size"
        );
        assert!(!label.contains(text), "label debug does not dump content");
        let area = format!("{:?}", TextArea::new_editable(text));
        assert!(
            area.contains("editable: true"),
            "text area debug reports editing mode"
        );
        assert!(
            !area.contains(text),
            "text area debug does not dump content"
        );
        let step = StepInput::new(1, 1, 0, 10).with_display(|state| state.value.to_string());
        let debug = format!("{step:?}");
        assert!(
            debug.contains("value: 1"),
            "step debug reports current value"
        );
        assert!(
            debug.contains("custom_display: true"),
            "step debug reports custom formatter presence"
        );
    }
}
