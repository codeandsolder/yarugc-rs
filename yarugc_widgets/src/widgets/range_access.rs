// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared accessibility contract for adjustable ranges.

use std::cmp::Ordering;

use accesskit::{Action, ActionData, Node, Orientation};

use crate::core::AccessEvent;
use crate::kurbo::Axis;

/// What the control can do with an accessibility range.
pub(super) enum RangeActions {
    Settable,
    Step { wrap: bool },
}

/// The actual current value and its inclusive bounds.
pub(super) struct RangeAccess<T> {
    pub(super) min: T,
    pub(super) max: T,
    pub(super) value: T,
}

impl<T: PartialOrd> RangeAccess<T> {
    pub(super) fn add_actions(&self, node: &mut Node, mode: RangeActions) {
        if self.min.partial_cmp(&self.max) != Some(Ordering::Less) {
            return;
        }
        let wrap = match mode {
            RangeActions::Settable => {
                node.add_action(Action::SetValue);
                false
            }
            RangeActions::Step { wrap } => wrap,
        };
        if wrap || self.value < self.max {
            node.add_action(Action::Increment);
        }
        if wrap || self.value > self.min {
            node.add_action(Action::Decrement);
        }
    }
}

impl RangeAccess<f64> {
    pub(super) fn describe(&self, node: &mut Node, axis: Axis, step: Option<f64>) {
        node.set_orientation(match axis {
            Axis::Horizontal => Orientation::Horizontal,
            Axis::Vertical => Orientation::Vertical,
        });
        node.set_value(self.value.to_string());
        node.set_numeric_value(self.value);
        node.set_min_numeric_value(self.min);
        node.set_max_numeric_value(self.max);
        if let Some(step) = step {
            node.set_numeric_value_step(step);
        }
    }
}

pub(super) enum NumericAdjustment {
    Increment,
    Decrement,
    Set(f64),
}

impl NumericAdjustment {
    // Both numeric and string payloads are valid AccessKit SetValue inputs.
    // The control remains responsible for quantization, clamping and updates.
    pub(super) fn from_event(event: &AccessEvent) -> Option<Self> {
        match event.action {
            Action::Increment => Some(Self::Increment),
            Action::Decrement => Some(Self::Decrement),
            Action::SetValue => match &event.data {
                Some(ActionData::NumericValue(value)) => Some(Self::Set(*value)),
                Some(ActionData::Value(value)) => value.parse().ok().map(Self::Set),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use accesskit::{Action, ActionData, ActionRequest, TreeId};

    use crate::core::{Widget, WidgetId};
    use crate::layout::AsUnit;
    use crate::testing::TestHarness;
    use crate::theme::test_property_set;
    use crate::widgets::{SizedBox, Slider, SliderMoved, SliderState, Split};

    fn request(id: WidgetId, action: Action, data: Option<ActionData>) -> ActionRequest {
        ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: id.into(),
            data,
        }
    }

    #[test]
    fn slider_accessibility_accepts_both_set_value_payloads_and_quantizes() {
        let slider = Slider::new(0.0, 100.0, 0.0).prepare();
        let mut harness = TestHarness::create_with_size(test_property_set(), slider, (200, 32));
        let id = harness.root_id();
        harness
            .edit_root_widget(|mut slider| {
                Slider::set_state(&mut slider, SliderState::new(0.0, 100.0, 0.0, Some(10.0)));
            })
            .unwrap();
        for (data, expected) in [
            (ActionData::NumericValue(23.0), 20.0),
            (ActionData::Value("77".into()), 80.0),
        ] {
            harness.process_access_event(request(id, Action::SetValue, Some(data)));
            assert_eq!(
                harness.pop_action::<SliderMoved>().unwrap(),
                Some((SliderMoved { value: expected }, id)),
                "platform value is quantized"
            );
        }
        for data in [
            None,
            Some(ActionData::Value("invalid".into())),
            Some(ActionData::NumericValue(f64::NAN)),
        ] {
            harness.process_access_event(request(id, Action::SetValue, data));
            assert!(
                harness.pop_action_erased().is_none(),
                "invalid payload cannot change the value"
            );
        }
        let _ = harness.redraw();
        assert_eq!(
            harness.access_node(id).unwrap().data().numeric_value(),
            Some(80.0),
            "invalid payloads leave the last valid value"
        );
    }

    #[test]
    fn split_accessibility_reports_and_moves_the_actual_pane_size() {
        let split = Split::new(SizedBox::empty().prepare(), SizedBox::empty().prepare())
            .min_lengths(10.px(), 10.px())
            .split_fraction(0.5)
            .draggable(true)
            .prepare();
        let mut harness = TestHarness::create_with_size(test_property_set(), split, (206, 40));
        let id = harness.root_id();
        for (data, expected) in [
            (ActionData::Value("50".into()), 50.0),
            (ActionData::NumericValue(100.0), 100.0),
        ] {
            harness.process_access_event(request(id, Action::SetValue, Some(data)));
            let _ = harness.redraw();
            let node = harness.access_node(id).unwrap();
            assert_eq!(
                node.data().numeric_value(),
                Some(expected),
                "accessible value is effective pane size"
            );
            assert!(
                node.data().supports_action(Action::SetValue),
                "movable splitter advertises direct adjustment"
            );
            let root = harness.root_widget().unwrap();
            assert!(
                (root.children()[0].ctx().border_box().width() - expected).abs() < 1e-8,
                "visible pane matches the accessible value"
            );
        }
        harness
            .edit_root_widget(|mut split| Split::set_draggable(&mut split, false))
            .unwrap();
        let _ = harness.redraw();
        let node = harness.access_node(id).unwrap();
        for action in [Action::SetValue, Action::Increment, Action::Decrement] {
            assert!(
                !node.data().supports_action(action),
                "fixed splitter has no adjustment actions"
            );
        }
    }
}
