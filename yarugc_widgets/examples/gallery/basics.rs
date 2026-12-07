// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::core::{NewWidget, StyleProperty, Widget};
use yarugc_widgets::properties::types::CrossAxisAlignment;
use yarugc_widgets::widgets::{Button, Flex, Label};

use crate::demo::{DemoPage, ShellTags, wrap_in_shell};

pub(super) struct BasicsDemo {
    shell: ShellTags,
}

impl BasicsDemo {
    pub(super) const fn new(shell: ShellTags) -> Self {
        Self { shell }
    }
}

impl DemoPage for BasicsDemo {
    fn name(&self) -> &'static str {
        "Basics: label + buttons"
    }

    fn shell_tags(&self) -> ShellTags {
        self.shell
    }

    fn build(&self) -> NewWidget<dyn Widget> {
        let body = Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_fixed(
                Label::new("This is a Masonry widget gallery.")
                    .with_style(StyleProperty::FontSize(18.0))
                    .prepare(),
            )
            .with_fixed_spacer(yarugc_widgets::layout::length!(12.0))
            .with_fixed(Button::with_text("A button").prepare())
            .with_fixed_spacer(yarugc_widgets::layout::length!(6.0))
            .with_fixed(Button::with_text("Another button").prepare());

        wrap_in_shell(self.shell, NewWidget::new(body).erased())
    }
}
