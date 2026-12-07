// Copyright 2019 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! This is a very small example of how to setup a native retained-UI application.
//! It does the almost bare minimum while still being useful.

// On Windows platform, don't show a console when opening the app.
#![windows_subsystem = "windows"]

use yarugc_widgets::core::{ErasedAction, NewWidget, StyleProperty, Widget as _, WidgetId};
use yarugc_widgets::dpi::LogicalSize;
use yarugc_widgets::layout::Length;
use yarugc_widgets::parley::style::FontWeight;
use yarugc_widgets::theme::default_property_set;
use yarugc_widgets::widgets::{Button, ButtonPress, Flex, Label};
use yarugc_winit::app::{AppDriver, DriverCtx, NewWindow, WindowId};
use yarugc_winit::winit::window::Window;

const VERTICAL_WIDGET_SPACING: Length = yarugc_widgets::layout::length!(20.0);

struct Driver {
    window_id: WindowId,
}

impl AppDriver for Driver {
    fn on_action(
        &mut self,
        window_id: WindowId,
        _ctx: &mut DriverCtx<'_>,
        _widget_id: WidgetId,
        action: ErasedAction,
    ) {
        debug_assert_eq!(window_id, self.window_id, "unknown window");

        if action.is::<ButtonPress>() {
            println!("Hello");
        } else {
            // TODO: tracing::error?
            eprintln!("Unexpected action {action:?}");
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let label = Label::new("Hello")
        .with_style(StyleProperty::FontSize(32.0))
        // Ideally there's be an Into in Parley for this
        .with_style(StyleProperty::FontWeight(FontWeight::BOLD));
    let button = Button::with_text("Say hello");

    // Arrange the two widgets vertically, with some padding
    let main_widget = Flex::column()
        .with_fixed(label.prepare())
        .with_fixed_spacer(VERTICAL_WIDGET_SPACING)
        .with_fixed(button.prepare());

    let window_size = LogicalSize::new(400.0, 400.0);
    let window_attributes = Window::default_attributes()
        .with_title("Hello World!")
        .with_resizable(true)
        .with_min_inner_size(window_size);

    let driver = Driver {
        window_id: WindowId::next(),
    };

    yarugc_winit::app::run(
        vec![NewWindow::new_with_id(
            driver.window_id,
            window_attributes,
            NewWidget::new(main_widget).erased(),
        )],
        driver,
        default_property_set(),
        yarugc_winit::app::Backend::VelloHybrid,
    )?;
    Ok(())
}
