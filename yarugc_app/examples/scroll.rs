// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! An example showcasing the capabilities of the Portal widget.

use yarugc_app::RunError;
use yarugc_app::peniko::color::AlphaColor;
use yarugc_app::style::Style;
use yarugc_app::view::{
    CrossAxisAlignment, GridExt, GridParams, GridTrackSize, MainAxisAlignment, flex_col, flex_row,
    grid, label, portal, repeat_tracks, sized_box, text_button,
};
use yarugc_app::{EventLoop, NativeApp, WidgetView, WindowOptions};
use yarugc_view_core::one_of::Either;
use yarugc_widgets::layout::AsUnit;

#[derive(Debug, Clone, Copy, Default)]
/// The layout mode we use.
enum BlocksLayout {
    /// A grid layout.
    ///
    /// We would like this to be the only supported option, but Grid currently
    /// completely ignores the size of its items, so it doesn't accurately show
    /// what we want it to show.
    Grid,
    /// A flex layout, using a flex for each row each
    /// inside a single flex column containing all the rows.
    #[default]
    Flex,
}

struct AppState {
    vertical_count: u16,
    horizontal_count: u16,
    blocks_layout: BlocksLayout,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            vertical_count: 30,
            horizontal_count: 30,
            blocks_layout: BlocksLayout::default(),
        }
    }
}

fn color_block(
    row_idx: u16,
    col_idx: u16,
    vertical_count: u16,
    horizontal_count: u16,
) -> impl WidgetView<AppState> + use<> {
    let row_idx = f32::from(row_idx);
    let col_idx = f32::from(col_idx);
    let vertical_count = f32::from(vertical_count);
    let horizontal_count = f32::from(horizontal_count);

    sized_box(label(format!("r{row_idx}c{col_idx}")))
        .dims(50.px())
        .background_color(AlphaColor::new([
            row_idx / vertical_count,
            col_idx / horizontal_count,
            80. / 255.,
            1.0,
        ]))
}

fn grid_blocks(state: &AppState) -> impl WidgetView<AppState> + use<> {
    let (vertical_count, horizontal_count) = (state.vertical_count, state.horizontal_count);

    grid(
        (0..vertical_count)
            .flat_map(|row_idx| {
                (0..horizontal_count).map(move |col_idx| {
                    color_block(row_idx, col_idx, vertical_count, horizontal_count)
                        .grid_params(GridParams::pos(col_idx, row_idx))
                })
            })
            .collect::<Vec<_>>(),
    )
    .columns(repeat_tracks(
        horizontal_count as _,
        GridTrackSize::FRACTION,
    ))
    .rows(repeat_tracks(vertical_count as _, GridTrackSize::FRACTION))
    .gap(10.px())
}

fn flex_blocks(state: &AppState) -> impl WidgetView<AppState> + use<> {
    let (vertical_count, horizontal_count) = (state.vertical_count, state.horizontal_count);

    flex_col(
        (0..vertical_count)
            .map(|row_idx| {
                flex_row(
                    (0..horizontal_count)
                        .map(|col_idx| {
                            color_block(row_idx, col_idx, vertical_count, horizontal_count)
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>(),
    )
}

fn blocks(state: &AppState) -> impl WidgetView<AppState> + use<> {
    match state.blocks_layout {
        BlocksLayout::Grid => Either::A(grid_blocks(state)),
        BlocksLayout::Flex => Either::B(flex_blocks(state)),
    }
}

fn app_logic(state: &mut AppState) -> impl WidgetView<AppState> + use<> {
    let blocks_layout_switch = flex_row((
        label("Switch layout:"),
        text_button(
            format!("{:?}", state.blocks_layout),
            |state: &mut AppState| {
                let next = match state.blocks_layout {
                    BlocksLayout::Grid => BlocksLayout::Flex,
                    BlocksLayout::Flex => BlocksLayout::Grid,
                };
                state.blocks_layout = next;
            },
        ),
    ));
    let vertical_controls = flex_row((
        label("Vertical blocks (rows):"),
        text_button("-", |appstate: &mut AppState| {
            appstate.vertical_count = appstate.vertical_count.saturating_sub(1);
        }),
        text_button("+", |appstate: &mut AppState| {
            appstate.vertical_count = appstate.vertical_count.saturating_add(1);
        }),
    ));
    let horizontal_controls = flex_row((
        label("Horizontal blocks (columns):"),
        text_button("-", |appstate: &mut AppState| {
            appstate.horizontal_count = appstate.horizontal_count.saturating_sub(1);
        }),
        text_button("+", |appstate: &mut AppState| {
            appstate.horizontal_count = appstate.horizontal_count.saturating_add(1);
        }),
    ));

    let content = flex_col((
        blocks_layout_switch,
        vertical_controls,
        horizontal_controls,
        blocks(state),
    ))
    .main_axis_alignment(MainAxisAlignment::Start)
    .cross_axis_alignment(CrossAxisAlignment::Start);

    portal(content)
}

fn main() -> Result<(), RunError> {
    let app = NativeApp::new_simple(AppState::default(), app_logic, WindowOptions::new("Scroll"));
    app.run_in(EventLoop::with_user_event())?;
    Ok(())
}
