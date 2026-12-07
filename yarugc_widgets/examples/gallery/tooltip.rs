// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::app::RenderRoot;
use yarugc_widgets::core::{
    ErasedAction, Handled, NewWidget, StyleProperty, Widget, WidgetId, WidgetTag,
};
use yarugc_widgets::kurbo::Point;
use yarugc_widgets::layers::Tooltip;
use yarugc_widgets::properties::types::CrossAxisAlignment;
use yarugc_widgets::widgets::{Button, ButtonPress, Flex, Label};

use crate::demo::{CONTENT_GAP, DemoPage, ShellTags, wrap_in_shell};

pub(super) struct TooltipDemo {
    shell: ShellTags,
    show_btn: WidgetTag<Button>,
}

impl TooltipDemo {
    pub(super) fn new(shell: ShellTags) -> Self {
        Self {
            shell,
            show_btn: WidgetTag::unique(),
        }
    }
}

impl DemoPage for TooltipDemo {
    fn name(&self) -> &'static str {
        "Tooltip"
    }

    fn shell_tags(&self) -> ShellTags {
        self.shell
    }

    fn build(&self) -> NewWidget<dyn Widget> {
        let show = NewWidget::new(Button::with_text("Show tooltip")).with_tag(self.show_btn);

        let body = Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_fixed(
                Label::new("Click the button to create a tooltip layer.")
                    .with_style(StyleProperty::FontSize(14.0))
                    .prepare(),
            )
            .with_fixed_spacer(CONTENT_GAP)
            .with_fixed(show);

        wrap_in_shell(self.shell, NewWidget::new(body).erased())
    }

    fn on_action(
        &mut self,
        render_root: &mut RenderRoot,
        action: &ErasedAction,
        widget_id: WidgetId,
    ) -> Handled {
        if !action.is::<ButtonPress>() {
            return Handled::No;
        }

        let id = render_root
            .get_widget_with_tag(self.show_btn)
            .map(|widget| widget.id());
        if Some(widget_id) != id {
            return Handled::No;
        }

        let tooltip = NewWidget::new(Tooltip::new(
            Label::new("Hello from a tooltip layer!")
                .with_style(StyleProperty::FontSize(14.0))
                .prepare(),
        ));
        render_root.add_layer(
            tooltip.erased(),
            yarugc_widgets::core::LayerPlacement::Absolute(Point::new(320.0, 120.0)),
        );
        Handled::Yes
    }
}
