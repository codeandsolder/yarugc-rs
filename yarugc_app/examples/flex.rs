// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Flex properties can be set in Xilem.

use yarugc_app::RunError;
use yarugc_app::style::Style;
use yarugc_app::view::{FlexExt as _, FlexSpacer, Label, button, flex_row, label, sized_box};
use yarugc_app::{EventLoop, NativeApp, TextAlign, WidgetView, WindowOptions};
use yarugc_widgets::layout::AsUnit;
use yarugc_widgets::properties::types::{CrossAxisAlignment, MainAxisAlignment};

/// A component to make a bigger than usual button.
fn big_button<F: Fn(&mut i32) + Send + Sync + 'static>(
    label: impl Into<Label>,
    callback: F,
) -> impl WidgetView<i32> {
    sized_box(button(label.into(), callback)).dims(40.px())
}

fn app_logic(data: &mut i32) -> impl WidgetView<i32> + use<> {
    // This is the flex view, alternatives are `flex_col` or `flex` which allows dynamically switching the axis
    flex_row((
        FlexSpacer::Flex(1.0),
        big_button("-", |data| {
            *data -= 1;
        }),
        FlexSpacer::Fixed(30.px()),
        label(format!("count: {data}"))
            .text_size(32.)
            .text_alignment(TextAlign::Center)
            .flex(5.0),
        FlexSpacer::Fixed(30.px()),
        big_button("+", |data| {
            *data += 1;
        }),
        FlexSpacer::Flex(1.0),
    ))
    .cross_axis_alignment(CrossAxisAlignment::Center)
    .main_axis_alignment(MainAxisAlignment::Center)
}

fn main() -> Result<(), RunError> {
    let app = NativeApp::new_simple(0, app_logic, WindowOptions::new("Centered Flex"));
    app.run_in(EventLoop::with_user_event())?;
    Ok(())
}
