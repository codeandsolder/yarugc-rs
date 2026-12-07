// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! An example of an app with multiple windows.

// On Windows platform, don't show a console when opening the app.
#![windows_subsystem = "windows"]

use std::collections::HashMap;
use std::fmt::Write;

use yarugc_app::RunError;
use yarugc_app::view::{flex_col, label, text_button, text_input};
use yarugc_app::{
    AppState, Color, EventLoop, EventLoopBuilder, NativeApp, WindowId, WindowView, window,
};

struct State {
    new_counter_name: String,
    counters: HashMap<WindowId, Counter>,
    running: bool,
    main_window_id: WindowId,
}

struct Counter {
    name: String,
    color: Option<Color>,
    value: isize,
}

impl AppState for State {
    fn keep_running(&self) -> bool {
        self.running
    }
}

fn app_logic(state: &mut State) -> impl Iterator<Item = WindowView<State>> + use<> {
    let mut summary = String::new();
    for Counter { name, value, .. } in state.counters.values() {
        let _ = writeln!(summary, "{name}: {value}");
    }
    std::iter::once(
        window(
            state.main_window_id,
            "Multiple windows",
            flex_col((
                label(summary),
                text_input(
                    state.new_counter_name.clone(),
                    |state: &mut State, new_name| {
                        state.new_counter_name = new_name;
                    },
                ),
                text_button("Add".to_string(), |state: &mut State| {
                    if state
                        .counters
                        .values()
                        .any(|counter| counter.name == state.new_counter_name)
                    {
                        // TODO: show error if name already exists
                        return;
                    }

                    let name = std::mem::take(&mut state.new_counter_name);
                    let color = name.parse::<Color>().ok();
                    state.counters.insert(
                        WindowId::next(),
                        Counter {
                            name,
                            color,
                            value: 0,
                        },
                    );
                }),
            )),
        )
        .with_options(|o| o.on_close(|state: &mut State| state.running = false)),
    )
    .chain(
        state
            .counters
            .iter()
            .map(|(window_id, Counter { name, color, value })| {
                let window_id = *window_id;
                let mut window_view = window(
                    window_id,
                    name,
                    flex_col((
                        label(format!("count: {value}")),
                        text_button("+".to_string(), move |state: &mut State| {
                            if let Some(counter) = state.counters.get_mut(&window_id) {
                                counter.value = counter.value.saturating_add(1);
                            }
                        }),
                        text_button("-".to_string(), move |state: &mut State| {
                            if let Some(counter) = state.counters.get_mut(&window_id) {
                                counter.value = counter.value.saturating_sub(1);
                            }
                        }),
                    )),
                )
                .with_options(|o| {
                    o.on_close(move |state: &mut State| {
                        state.counters.remove(&window_id);
                    })
                });
                if let Some(color) = *color {
                    window_view = window_view.with_base_color(color);
                }
                window_view
            }),
    )
    .collect::<Vec<_>>()
    .into_iter()
}

fn run(event_loop: EventLoopBuilder) -> Result<(), RunError> {
    let data = State {
        new_counter_name: String::new(),
        counters: HashMap::new(),
        running: true,
        main_window_id: WindowId::next(),
    };
    let app = NativeApp::new(data, app_logic).with_default_base_color(Color::from_rgb8(57, 71, 31));
    app.run_in(event_loop)
}

fn main() -> Result<(), RunError> {
    run(EventLoop::with_user_event())
}
