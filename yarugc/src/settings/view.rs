// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use peniko::Color;
use xilem_masonry::WidgetView;
use xilem_masonry::masonry::properties::types::CrossAxisAlignment;
use xilem_masonry::masonry::{self, layout::AsUnit};
use xilem_masonry::style::Style;
use xilem_masonry::view::{
    AnyFlexChild, FlexExt, FlexSpacer, flex_col, flex_row, label, portal, sized_box, text_button,
};

use super::{Reconstruction, SettingsEditor, SettingsPage};

/// Settings-specific typography and spacing; widgets inherit the host theme.
#[derive(Clone, Copy, Debug)]
pub struct SettingsTheme {
    /// Heading size in logical pixels.
    pub heading_size: f32,
    /// Secondary text size in logical pixels.
    pub secondary_size: f32,
    /// Secondary text color.
    pub secondary: Color,
    /// Status and error text color.
    pub warning: Color,
    /// Window background, including the margin around controls.
    pub background: Color,
    /// Vertical and horizontal spacing in logical pixels.
    pub spacing: f64,
}

impl Default for SettingsTheme {
    fn default() -> Self {
        Self {
            heading_size: 24.0,
            secondary_size: 13.0,
            secondary: Color::from_rgb8(160, 165, 175),
            warning: Color::from_rgb8(240, 178, 100),
            background: masonry::theme::BACKGROUND_COLOR,
            spacing: 10.0,
        }
    }
}

/// Retained native settings view, embeddable in a cached or OS window.
/// Uses the host's default Masonry properties for all interactive controls.
pub fn settings_view(
    state: &SettingsEditor,
    theme: SettingsTheme,
) -> impl WidgetView<SettingsEditor> + use<> {
    let mut rows: Vec<AnyFlexChild<SettingsEditor>> = Vec::new();
    match state.page {
        SettingsPage::Graphics => graphics_rows(state, theme, &mut rows),
        SettingsPage::KeyBindings => {
            rows.push(
                label("Keyboard shortcuts")
                    .text_size(theme.heading_size)
                    .into_any_flex(),
            );
            rows.push(
                label("Select a shortcut and press a key combination. Escape cancels.")
                    .text_size(theme.secondary_size)
                    .color(theme.secondary)
                    .into_any_flex(),
            );
            for (index, binding) in state.draft.bindings.iter().enumerate() {
                let capturing = state.capture == Some(index);
                let name: String = if capturing {
                    "Press a key…".into()
                } else {
                    binding
                        .shortcut
                        .map_or_else(|| "Unbound".into(), |key| key.to_string())
                };
                rows.push(
                    flex_row((
                        label(binding.label.clone()).flex(1.0),
                        text_button(name, move |editor: &mut SettingsEditor| {
                            editor.begin_capture(index);
                        })
                        .width(180.px()),
                        text_button("Clear", move |editor: &mut SettingsEditor| {
                            editor.clear_binding(index);
                        })
                        .disabled(binding.shortcut.is_none()),
                    ))
                    .into_any_flex(),
                );
            }
        }
    }
    let status = state.error.clone().unwrap_or_else(|| {
        if state.dirty() {
            "Unapplied changes".into()
        } else {
            "All changes applied".into()
        }
    });
    let graphics = state.page == SettingsPage::Graphics;
    sized_box(
        flex_col((
            label("Settings").text_size(theme.heading_size),
            flex_row((
                text_button("Graphics", |s: &mut SettingsEditor| {
                    s.set_page(SettingsPage::Graphics);
                })
                .disabled(graphics),
                text_button("Key bindings", |s: &mut SettingsEditor| {
                    s.set_page(SettingsPage::KeyBindings);
                })
                .disabled(!graphics),
                FlexSpacer::Flex(1.0),
            )),
            portal(
                flex_col(rows)
                    .cross_axis_alignment(CrossAxisAlignment::Stretch)
                    .gap(theme.spacing.px()),
            )
            .constrain_horizontal(true)
            .must_fill(true)
            .flex(1.0),
            label(status)
                .text_size(theme.secondary_size)
                .color(if state.error.is_some() {
                    theme.warning
                } else {
                    theme.secondary
                }),
            flex_row((
                text_button("Restore defaults", SettingsEditor::reset_page),
                FlexSpacer::Flex(1.0),
                text_button("Revert", SettingsEditor::revert).disabled(!state.dirty()),
                text_button("Apply", SettingsEditor::request_apply).disabled(!state.can_apply()),
            )),
        ))
        .cross_axis_alignment(CrossAxisAlignment::Stretch)
        .gap(theme.spacing.px()),
    )
    .background_color(theme.background)
    .padding((theme.spacing * 1.5).px())
}

fn graphics_rows(
    state: &SettingsEditor,
    theme: SettingsTheme,
    rows: &mut Vec<AnyFlexChild<SettingsEditor>>,
) {
    let graphics = state.draft.graphics;
    rows.push(
        label("Graphics & display")
            .text_size(theme.heading_size)
            .into_any_flex(),
    );
    rows.push(label("Reconstruction").into_any_flex());
    let modes = [
        Reconstruction::TemporalUpscale,
        Reconstruction::Native,
        Reconstruction::TemporalAa,
        Reconstruction::Supersample,
    ];
    for mode in modes {
        let supported = state.capabilities.reconstruction.contains(&mode);
        let caption: String = if graphics.reconstruction == mode {
            format!("{} · Selected", mode.label())
        } else if supported {
            mode.label().into()
        } else {
            format!("{} · Unavailable", mode.label())
        };
        rows.push(
            text_button(caption, move |editor: &mut SettingsEditor| {
                editor.set_reconstruction(mode)
            })
            .disabled(!supported || graphics.reconstruction == mode)
            .into_any_flex(),
        );
    }
    rows.push(label("Internal resolution (per axis)").into_any_flex());
    let scales = graphics
        .reconstruction
        .scales()
        .iter()
        .map(|&scale| {
            text_button(format!("{scale}%"), move |editor: &mut SettingsEditor| {
                editor.draft.graphics.scale_percent = scale;
            })
            .disabled(scale == graphics.scale_percent)
            .into_any_flex()
        })
        .collect::<Vec<_>>();
    rows.push(flex_row(scales).into_any_flex());
    rows.push(label("Multisample antialiasing").into_any_flex());
    let samples = state
        .capabilities
        .samples
        .iter()
        .map(|&samples| {
            let mut candidate = graphics;
            candidate.samples = samples;
            text_button(
                if samples == 1 {
                    "Off".to_string()
                } else {
                    format!("{samples}×")
                },
                move |editor: &mut SettingsEditor| {
                    editor.draft.graphics.samples = samples;
                },
            )
            .disabled(samples == graphics.samples || !state.capabilities.supports(candidate))
            .into_any_flex()
        })
        .collect::<Vec<_>>();
    rows.push(flex_row(samples).into_any_flex());
    rows.push(
        flex_row((
            label("Vertical synchronization").flex(1.0),
            text_button(
                if graphics.vsync { "On" } else { "Off" },
                |editor: &mut SettingsEditor| {
                    editor.draft.graphics.vsync = !editor.draft.graphics.vsync;
                },
            )
            .disabled(!state.capabilities.unsynchronized),
        ))
        .into_any_flex(),
    );
    rows.push(
        label("UI remains at output resolution. Changes apply at a frame boundary.")
            .text_size(theme.secondary_size)
            .color(theme.secondary)
            .into_any_flex(),
    );
}
