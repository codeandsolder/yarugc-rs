// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use peniko::Color;
use yarugc_views::WidgetView;
use yarugc_views::style::Style;
use yarugc_views::view::{
    AnyFlexChild, FlexExt, FlexSpacer, flex_col, flex_row, label, portal, radio_button,
    radio_group, sized_box, switch, text_button,
};
use yarugc_views::yarugc_widgets::properties::types::CrossAxisAlignment;
use yarugc_views::yarugc_widgets::{self, layout::AsUnit};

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
            background: yarugc_widgets::theme::BACKGROUND_COLOR,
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
            flex_row((
                label("Settings").text_size(theme.heading_size).flex(1.0),
                text_button("Close", SettingsEditor::request_close),
            )),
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
    let modes = modes
        .into_iter()
        .map(|mode| {
            let supported = state.capabilities.reconstruction.contains(&mode);
            let caption = if supported {
                mode.label().to_string()
            } else {
                format!("{} · Unavailable", mode.label())
            };
            radio_button(
                caption,
                graphics.reconstruction == mode,
                move |editor: &mut SettingsEditor| {
                    editor.set_reconstruction(mode);
                },
            )
            .disabled(!supported)
            .into_any_flex()
        })
        .collect::<Vec<_>>();
    rows.push(radio_group(flex_col(modes).gap((theme.spacing * 0.5).px())).into_any_flex());
    let explanation = match graphics.reconstruction {
        Reconstruction::Native => "Full output resolution without a reconstruction pass.",
        Reconstruction::Supersample => "Higher scene resolution, then area-weighted downsampling.",
        Reconstruction::TemporalAa => "Full-resolution rendering with jittered temporal history.",
        Reconstruction::TemporalUpscale => {
            "Reduced scene resolution with motion-compensated temporal history."
        }
    };
    rows.push(
        label(explanation)
            .text_size(theme.secondary_size)
            .color(theme.secondary)
            .into_any_flex(),
    );
    rows.push(label("Internal resolution (per axis)").into_any_flex());
    let scales = graphics
        .reconstruction
        .scales()
        .iter()
        .map(|&scale| {
            radio_button(
                format!("{scale}%"),
                scale == graphics.scale_percent,
                move |editor: &mut SettingsEditor| {
                    editor.draft.graphics.scale_percent = scale;
                },
            )
            .into_any_flex()
        })
        .collect::<Vec<_>>();
    rows.push(radio_group(flex_row(scales).gap((theme.spacing * 0.5).px())).into_any_flex());
    let relative_pixels = u32::from(graphics.scale_percent).pow(2).div_ceil(100);
    rows.push(
        label(format!(
            "{relative_pixels}% of native scene pixels, before multisampling"
        ))
        .text_size(theme.secondary_size)
        .color(theme.secondary)
        .into_any_flex(),
    );
    display_rows(state, theme, rows);
}

fn display_rows(
    state: &SettingsEditor,
    theme: SettingsTheme,
    rows: &mut Vec<AnyFlexChild<SettingsEditor>>,
) {
    let graphics = state.draft.graphics;
    rows.push(label("Multisample antialiasing").into_any_flex());
    let samples = state
        .capabilities
        .samples
        .iter()
        .map(|&samples| {
            let mut candidate = graphics;
            candidate.samples = samples;
            radio_button(
                if samples == 1 {
                    "Off".to_string()
                } else {
                    format!("{samples}×")
                },
                samples == graphics.samples,
                move |editor: &mut SettingsEditor| {
                    editor.draft.graphics.samples = samples;
                },
            )
            .disabled(!state.capabilities.supports(candidate))
            .into_any_flex()
        })
        .collect::<Vec<_>>();
    rows.push(radio_group(flex_row(samples).gap((theme.spacing * 0.5).px())).into_any_flex());
    rows.push(
        flex_row((
            label("Vertical synchronization").flex(1.0),
            switch(graphics.vsync, |editor: &mut SettingsEditor, enabled| {
                editor.draft.graphics.vsync = enabled;
            })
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
