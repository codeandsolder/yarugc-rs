// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::app::RenderRoot;
use yarugc_widgets::core::{
    ErasedAction, Handled, NewWidget, StyleProperty, Widget, WidgetId, WidgetTag,
};
use yarugc_widgets::properties::types::CrossAxisAlignment;
use yarugc_widgets::widgets::{Flex, Label, Switch, SwitchToggled};

use crate::demo::{CONTENT_GAP, DemoPage, ShellTags, wrap_in_shell};

pub(super) struct SwitchDemo {
    shell: ShellTags,
    state_label: WidgetTag<Label>,
    switch: WidgetTag<Switch>,
}

impl SwitchDemo {
    pub(super) fn new(shell: ShellTags) -> Self {
        Self {
            shell,
            state_label: WidgetTag::unique(),
            switch: WidgetTag::unique(),
        }
    }
}

impl DemoPage for SwitchDemo {
    fn name(&self) -> &'static str {
        "Switch"
    }

    fn shell_tags(&self) -> ShellTags {
        self.shell
    }

    fn build(&self) -> NewWidget<dyn Widget> {
        let switch = NewWidget::new(Switch::new(false)).with_tag(self.switch);

        let body = Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_fixed(
                NewWidget::new(Label::new("On: false").with_style(StyleProperty::FontSize(13.0)))
                    .with_tag(self.state_label),
            )
            .with_fixed_spacer(CONTENT_GAP)
            .with_fixed(switch);

        wrap_in_shell(self.shell, NewWidget::new(body).erased())
    }

    fn on_action(
        &mut self,
        render_root: &mut RenderRoot,
        action: &ErasedAction,
        widget_id: WidgetId,
    ) -> Handled {
        let Some(toggled) = action.downcast_ref::<SwitchToggled>() else {
            return Handled::No;
        };
        let toggled = toggled.0;

        let switch_id = render_root
            .get_widget_with_tag(self.switch)
            .map(|widget| widget.id());
        if Some(widget_id) != switch_id {
            return Handled::No;
        }

        let _ = render_root.edit_widget_with_tag(self.state_label, |mut label| {
            Label::set_text(&mut label, format!("On: {toggled}"));
        });
        let _ = render_root.edit_widget_with_tag(self.switch, |mut switch| {
            Switch::set_on(&mut switch, toggled);
        });
        Handled::Yes
    }
}
