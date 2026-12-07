// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::app::RenderRoot;
use yarugc_widgets::core::{
    ErasedAction, Handled, NewWidget, StyleProperty, Widget, WidgetId, WidgetTag,
};
use yarugc_widgets::properties::types::CrossAxisAlignment;
use yarugc_widgets::widgets::{Flex, Label, RadioButton, RadioButtonSelected, RadioGroup};

use crate::demo::{CONTENT_GAP, DemoPage, ShellTags, wrap_in_shell};

pub(super) struct RadioButtonsDemo {
    shell: ShellTags,
    state_label: WidgetTag<Label>,
}

impl RadioButtonsDemo {
    pub(super) fn new(shell: ShellTags) -> Self {
        Self {
            shell,
            state_label: WidgetTag::unique(),
        }
    }
}

impl DemoPage for RadioButtonsDemo {
    fn name(&self) -> &'static str {
        "Radio buttons"
    }

    fn shell_tags(&self) -> ShellTags {
        self.shell
    }

    fn build(&self) -> NewWidget<dyn Widget> {
        let buttons = Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Center)
            .with_fixed(NewWidget::new(RadioButton::new(false, "Monday")))
            .with_fixed(NewWidget::new(RadioButton::new(false, "Tuesday")))
            .with_fixed(NewWidget::new(RadioButton::new(false, "Wednesday")))
            .with_fixed(NewWidget::new(RadioButton::new(false, "Thursday")))
            .with_fixed(NewWidget::new(RadioButton::new(false, "Friday")))
            .with_fixed(NewWidget::new(RadioButton::new(false, "Saturday")))
            .with_fixed(NewWidget::new(RadioButton::new(false, "Other Saturday")));
        let group = RadioGroup::new(NewWidget::new(buttons));

        let body = Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_fixed(
                NewWidget::new(
                    Label::new("No button selected").with_style(StyleProperty::FontSize(13.0)),
                )
                .with_tag(self.state_label),
            )
            .with_fixed_spacer(CONTENT_GAP)
            .with_fixed(NewWidget::new(group));

        wrap_in_shell(self.shell, NewWidget::new(body).erased())
    }

    fn on_action(
        &mut self,
        render_root: &mut RenderRoot,
        action: &ErasedAction,
        widget_id: WidgetId,
    ) -> Handled {
        if !action.is::<RadioButtonSelected>() {
            return Handled::No;
        }

        let Some(Some(selected_text)) = render_root.edit_widget(
            widget_id,
            |mut button: yarugc_widgets::core::WidgetMut<'_, RadioButton>| {
                RadioButton::label_mut(&mut button).map(|label| label.widget.text().clone())
            },
        ) else {
            return Handled::No;
        };

        let _ = render_root.edit_widget_with_tag(self.state_label, move |mut label| {
            Label::set_text(&mut label, format!("Selected: {selected_text}"));
        });
        Handled::Yes
    }
}
