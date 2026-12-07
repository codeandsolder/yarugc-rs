// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Showcase a trasnsparent window.

use yarugc_app::RunError;
use yarugc_app::style::Style;
use yarugc_app::view::{FlexSpacer, MainAxisAlignment, flex_col, flex_row, text_button};
use yarugc_app::{Color, EventLoop, NativeApp, WindowId, WindowView};
use yarugc_widgets::layout::AsUnit;

#[derive(Debug, Clone)]
struct AppState {
    alpha: f32,

    window_id: WindowId,
    is_running: bool,
}

impl yarugc_app::AppState for AppState {
    fn keep_running(&self) -> bool {
        self.is_running
    }
}

fn app_logic(state: &mut AppState) -> impl Iterator<Item = WindowView<AppState>> + use<> {
    let base_color = Color::new([0., 0., 0., state.alpha]);

    let root_view = flex_col((
        FlexSpacer::Flex(1.),
        flex_row((
            text_button("-", |state: &mut AppState| {
                state.alpha = (state.alpha - 0.25).max(0.);
            }),
            text_button("+", |state: &mut AppState| {
                state.alpha = (state.alpha + 0.25).min(1.);
            }),
        ))
        .main_axis_alignment(MainAxisAlignment::Center)
        .gap(10.px()),
        FlexSpacer::Flex(1.),
    ))
    .padding(20.px());

    std::iter::once(
        yarugc_app::window(state.window_id, "Transparency Demo", root_view)
            .with_base_color(base_color)
            .with_options(|o| {
                o.with_transparent(true)
                    .on_close(|state: &mut AppState| state.is_running = false)
            }),
    )
}

fn main() -> Result<(), RunError> {
    NativeApp::new(
        AppState {
            window_id: WindowId::next(),
            is_running: true,
            alpha: 0.5,
        },
        app_logic,
    )
    .run_in(EventLoop::with_user_event())
}
