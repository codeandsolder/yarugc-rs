// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::app::RenderRoot;
use yarugc_widgets::core::{
    ErasedAction, Handled, NewWidget, StyleProperty, Widget, WidgetId, WidgetTag,
};
use yarugc_widgets::properties::types::CrossAxisAlignment;
use yarugc_widgets::widgets::{Checkbox, CheckboxToggled, Flex, Label};

use crate::demo::{CONTENT_GAP, DemoPage, ShellTags, wrap_in_shell};

pub(super) struct CheckboxDemo {
    shell: ShellTags,
    state_label: WidgetTag<Label>,
    checkbox: WidgetTag<Checkbox>,
}

impl CheckboxDemo {
    pub(super) fn new(shell: ShellTags) -> Self {
        Self {
            shell,
            state_label: WidgetTag::unique(),
            checkbox: WidgetTag::unique(),
        }
    }
}

impl DemoPage for CheckboxDemo {
    fn name(&self) -> &'static str {
        "Checkbox"
    }

    fn shell_tags(&self) -> ShellTags {
        self.shell
    }

    fn build(&self) -> NewWidget<dyn Widget> {
        let checkbox = NewWidget::new(Checkbox::new(false, "Check me")).with_tag(self.checkbox);

        let body = Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_fixed(
                NewWidget::new(
                    Label::new("Checked: false").with_style(StyleProperty::FontSize(13.0)),
                )
                .with_tag(self.state_label),
            )
            .with_fixed_spacer(CONTENT_GAP)
            .with_fixed(checkbox);

        wrap_in_shell(self.shell, NewWidget::new(body).erased())
    }

    fn on_action(
        &mut self,
        render_root: &mut RenderRoot,
        action: &ErasedAction,
        widget_id: WidgetId,
    ) -> Handled {
        let Some(toggled) = action.downcast_ref::<CheckboxToggled>() else {
            return Handled::No;
        };
        let checked = toggled.0;

        let checkbox_id = render_root
            .get_widget_with_tag(self.checkbox)
            .map(|widget| widget.id());
        if Some(widget_id) != checkbox_id {
            return Handled::No;
        }

        let _ = render_root.edit_widget_with_tag(self.state_label, |mut label| {
            Label::set_text(&mut label, format!("Checked: {checked}"));
        });
        let _ = render_root.edit_widget_with_tag(self.checkbox, |mut checkbox| {
            Checkbox::set_checked(&mut checkbox, checked);
        });
        Handled::Yes
    }
}
