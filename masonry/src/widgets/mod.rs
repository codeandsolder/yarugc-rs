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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{NewWidget, Widget};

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
