// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use anyhow::Result;
use peniko::FontData;
use std::num::NonZeroUsize;
use yarugc::{
    DynamicTextBatch, ReadoutRenderer, ReadoutStyle, masonry_imaging::texture_render::Renderer,
};
use yarugc_engine::{
    gpu_work::GpuContext,
    profiler::{Capture, Clock, History, LaneKind, Span, TimelineRenderer, TimelineView},
};

const WHITE: [u8; 4] = [231, 238, 247, 255];
const MUTED: [u8; 4] = [155, 175, 198, 255];
const ACCENT: [u8; 4] = [112, 208, 236, 255];
const INITIAL_DURATION: u64 = 100_000_000;

/// Physical layout and bounded per-lane history policy.
#[derive(Clone, Copy, Debug)]
pub struct PanelOptions {
    /// Completed intervals retained per source.
    pub history_per_lane: NonZeroUsize,
    /// Font size in physical pixels.
    pub font_size: f32,
    /// Initial output dimensions.
    pub extent: [u32; 2],
}

impl Default for PanelOptions {
    fn default() -> Self {
        Self {
            history_per_lane: NonZeroUsize::new(65_536).unwrap_or(NonZeroUsize::MIN),
            font_size: 13.0,
            extent: [1280, 720],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TextKey {
    generation: u64,
    status: String,
    detail: String,
}

/// A reusable timeline panel. The host owns the device, target and submission.
/// Bars and text are two instanced draws into the same render pass.
#[derive(Debug)]
pub struct ProfilerPanel {
    capture: Capture,
    history: History,
    view: TimelineView,
    timeline: TimelineRenderer,
    text: DynamicTextBatch,
    text_key: Option<TextKey>,
    follow: bool,
    cursor: Option<[u32; 2]>,
    editing_filter: bool,
}

impl ProfilerPanel {
    /// Create a panel using the host's existing device and shared glyph atlas.
    ///
    /// # Errors
    /// Reports invalid font or unsupported atlas configuration.
    pub fn new(
        gpu: GpuContext<'_>,
        imaging: &mut Renderer,
        font: &FontData,
        format: wgpu::TextureFormat,
        capture: Capture,
        options: PanelOptions,
    ) -> Result<Self> {
        let readouts = ReadoutRenderer::new(
            imaging,
            gpu.device,
            gpu.queue,
            font,
            ReadoutStyle {
                font_size: options.font_size,
                advance: None,
                hint: true,
                normalized_coords: &[],
            },
            ' '..='~',
        )?;
        let text = readouts.dynamic_text(format)?;
        let mut panel = Self {
            history: History::new(capture.clone(), options.history_per_lane),
            capture,
            view: TimelineView {
                origins: Default::default(),
                duration: INITIAL_DURATION,
                extent: options.extent,
                label_width: 280,
                row_height: 24,
                header_height: 72,
                first_row: 0,
                collapsed: Default::default(),
                filter: String::new(),
                selected: None,
            },
            timeline: TimelineRenderer::new(gpu.device, format),
            text,
            text_key: None,
            follow: true,
            cursor: None,
            editing_filter: false,
        };
        panel.resize(options.extent);
        Ok(panel)
    }

    /// Retained history for extensions, inspection and export.
    #[must_use = "Use the history result."]
    pub const fn history(&self) -> &History {
        &self.history
    }

    /// Current viewport, including clock origins and filter.
    #[must_use = "Use the view result."]
    pub const fn view(&self) -> &TimelineView {
        &self.view
    }

    /// Change the viewport dimensions, in physical pixels.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "The validated positive glyph cell size determines physical pixel spacing."
    )]
    #[expect(
        clippy::cast_sign_loss,
        reason = "The validated positive glyph cell size determines physical pixel spacing."
    )]
    pub fn resize(&mut self, extent: [u32; 2]) {
        self.view.extent = extent;
        self.view.row_height = (self.text.cell_size()[1].ceil() as u32)
            .saturating_add(6)
            .max(20);
        self.view.header_height = self.view.row_height.saturating_mul(3);
        self.view.label_width = 300.min(extent[0] / 3);
        self.clamp_scroll();
    }

    /// Follow the newest interval in each clock domain.
    pub fn follow_live(&mut self) {
        self.follow = true;
    }

    /// Freeze the current visible time range while continuing capture.
    pub fn freeze_view(&mut self) {
        self.follow = false;
    }

    /// Pause or resume capture; pausing also freezes the viewport.
    pub fn toggle_recording(&mut self) {
        let record = !self.capture.recording();
        self.capture.set_recording(record);
        self.follow = record;
    }

    /// Return to the default frame-scale live view.
    pub fn reset_view(&mut self) {
        self.view.duration = INITIAL_DURATION;
        self.view.first_row = 0;
        self.view.collapsed.clear();
        self.view.selected = None;
        self.follow_live();
    }

    /// Set an event name filter. Empty text displays all intervals.
    pub fn set_filter(&mut self, filter: String) {
        self.view.filter = filter;
    }

    /// Begin editing the filter with the native keyboard.
    pub fn begin_filter(&mut self) {
        self.editing_filter = true;
    }

    /// Whether keyboard input is currently directed into the filter.
    #[must_use = "Use the editing filter result."]
    pub const fn editing_filter(&self) -> bool {
        self.editing_filter
    }

    /// Append text to the filter.
    pub fn filter_input(&mut self, text: &str) {
        self.view
            .filter
            .extend(text.chars().filter(|ch| !ch.is_control()));
    }

    /// Delete one character from the filter.
    pub fn filter_backspace(&mut self) {
        self.view.filter.pop();
    }

    /// Complete filter editing, optionally clearing the filter.
    pub fn finish_filter(&mut self, clear: bool) {
        self.editing_filter = false;
        if clear {
            self.view.filter.clear();
        }
    }

    /// Set hover location in physical pixels.
    pub fn hover(&mut self, cursor: Option<[u32; 2]>) {
        self.cursor = cursor;
    }

    /// Zoom by one step, preserving the timestamp under the pointer for
    /// every clock domain. Zooming disengages automatic following.
    pub fn zoom(&mut self, x: u32, closer: bool) {
        self.freeze_view();
        let old = self.view.duration;
        let new = if closer {
            old.saturating_mul(4) / 5
        } else {
            old.saturating_add(old / 4)
        }
        .clamp(10, 3_600_000_000_000);
        let width = self.view.extent[0]
            .saturating_sub(self.view.label_width)
            .max(1);
        let pixel = x.saturating_sub(self.view.label_width).min(width);
        let shift = |duration| scale_time(duration, pixel, width);
        for origin in self.view.origins.values_mut() {
            *origin = if old >= new {
                origin.saturating_add(shift(old).saturating_sub(shift(new)))
            } else {
                origin.saturating_sub(shift(new).saturating_sub(shift(old)))
            };
        }
        self.view.duration = new;
    }

    /// Pan the timeline by a signed physical-pixel drag.
    pub fn pan(&mut self, pixels: i64) {
        self.freeze_view();
        let width = self.view.extent[0]
            .saturating_sub(self.view.label_width)
            .max(1);
        let amount = u64::try_from(
            u128::from(self.view.duration) * u128::from(pixels.unsigned_abs()) / u128::from(width),
        )
        .unwrap_or(u64::MAX);
        for origin in self.view.origins.values_mut() {
            *origin = if pixels >= 0 {
                origin.saturating_sub(amount)
            } else {
                origin.saturating_add(amount)
            };
        }
    }

    /// Scroll the flattened nesting rows.
    pub fn scroll_rows(&mut self, rows: i32) {
        if rows >= 0 {
            self.view.first_row = self
                .view
                .first_row
                .saturating_add(usize::try_from(rows).unwrap_or(usize::MAX));
        } else {
            self.view.first_row = self
                .view
                .first_row
                .saturating_sub(usize::try_from(rows.unsigned_abs()).unwrap_or(usize::MAX));
        }
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        let visible = self.view.extent[1]
            .saturating_sub(self.view.header_height)
            .div_ceil(self.view.row_height.max(1));
        self.view.first_row = self.view.first_row.min(
            self.view
                .row_count(&self.history)
                .saturating_sub(usize::try_from(visible.max(1)).unwrap_or(usize::MAX)),
        );
    }

    /// Click a lane header to toggle nesting, or select an exact event.
    pub fn click(&mut self, [x, y]: [u32; 2]) {
        if x < self.view.label_width {
            let lane = self
                .view
                .rows(&self.history)
                .find(|row| y >= row.y && y - row.y < self.view.row_height)
                .map(|row| row.lane);
            if let Some(lane) = lane {
                if !self.view.collapsed.remove(&lane) {
                    self.view.collapsed.insert(lane);
                }
                self.clamp_scroll();
            }
        } else {
            self.view.selected = self
                .view
                .hit(&self.history, x, y)
                .map(|(lane, span)| (lane, *span));
            if self.view.selected.is_some() {
                self.freeze_view();
            }
        }
    }

    fn update_view(&mut self) -> Result<()> {
        self.history.collect()?;
        // Keep all lanes using the same clock on exactly the same origin.
        for lane in self.history.lanes() {
            self.view
                .origins
                .entry(lane.info().clock)
                .or_insert_with(|| {
                    lane.latest()
                        .unwrap_or(0)
                        .saturating_sub(self.view.duration)
                });
        }
        if self.follow {
            for (&clock, origin) in &mut self.view.origins {
                let latest = if clock == Clock::CPU {
                    self.capture.now()
                } else {
                    self.history.latest(clock).unwrap_or(0)
                };
                *origin = latest.saturating_sub(self.view.duration);
            }
        }
        self.clamp_scroll();
        Ok(())
    }

    /// Drain traces and prepare retained GPU bars and labels.
    ///
    /// # Errors
    /// Reports GPU capacity or invalid target dimensions.
    pub fn prepare(&mut self, gpu: GpuContext<'_>) -> Result<()> {
        self.update_view()?;
        self.timeline
            .prepare(gpu.device, gpu.queue, &self.history, &self.view)?;
        let key = self.text_key();
        if self.text_key.as_ref() != Some(&key) {
            self.prepare_text(&key)?;
            self.text_key = Some(key);
        }
        Ok(())
    }

    fn text_key(&self) -> TextKey {
        let dropped = self
            .history
            .lanes()
            .iter()
            .map(|lane| lane.dropped())
            .fold(0_u64, u64::saturating_add);
        let evicted = self
            .history
            .lanes()
            .iter()
            .map(|lane| lane.evicted())
            .fold(0_u64, u64::saturating_add);
        let state = if self.capture.recording() {
            "REC"
        } else {
            "PAUSED"
        };
        let follow = if self.follow { "LIVE" } else { "VIEW FROZEN" };
        let status = format!(
            "{state}  {follow}   {} lanes   dropped {dropped}   expired {evicted}   filter: {}{}",
            self.history.lanes().len(),
            self.view.filter,
            if self.editing_filter { "_" } else { "" }
        );
        let hovered = self
            .cursor
            .and_then(|[x, y]| self.view.hit(&self.history, x, y))
            .map(|(lane, span)| (lane, *span));
        let detail = self.view.selected.or(hovered).map_or_else(
            || "Wheel: zoom / lane scroll    Drag: pan    Click: select/collapse    Space: record    F: follow    /: filter".to_owned(),
            |(lane, span)| self.describe(lane, span)
        );
        TextKey {
            generation: self.timeline.generation(),
            status,
            detail,
        }
    }

    fn describe(&self, lane: usize, span: Span) -> String {
        let info = self.history.lanes()[lane].info();
        format!(
            "{}  |  {}  |  {}  |  depth {}  |  {} clock",
            info.name,
            span.name,
            duration(span.end - span.start),
            span.depth,
            if info.clock == Clock::CPU {
                "host"
            } else {
                "independent"
            }
        )
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Physical pixels are converted to GPU f32 coordinates."
    )]
    fn prepare_text(&mut self, key: &TextKey) -> Result<()> {
        let [w, h] = self.view.extent.map(|v| v as f32);
        let row_height = self.view.row_height as f32;
        let header = self.view.header_height as f32;
        let label_width = self.view.label_width as f32;
        self.text.begin(self.view.extent);
        self.text
            .text([8.0, 0.0, w - 8.0, row_height], &key.status, ACCENT);
        self.text.text(
            [8.0, row_height, w - 8.0, row_height * 2.0],
            &key.detail,
            WHITE,
        );
        self.text.text(
            [8.0, header - row_height, label_width - 4.0, header],
            "THREAD / GPU QUEUE",
            MUTED,
        );
        for tick in self.view.ticks() {
            let x = self.view.tick_pixel(tick) as f32;
            self.text.text(
                [x + 4.0, header - row_height, (x + 98.0).min(w), header],
                &duration(tick),
                MUTED,
            );
        }
        for row in self.view.rows(&self.history) {
            let lane = &self.history.lanes()[row.lane];
            let y = row.y as f32;
            let prefix = match lane.info().kind {
                LaneKind::Cpu => "CPU",
                LaneKind::Gpu => {
                    if lane.info().clock == Clock::CPU {
                        "GPU"
                    } else {
                        "GPU*"
                    }
                }
                LaneKind::External => "EXT",
            };
            let first = lane.depths().next().unwrap_or(0);
            let name = if row.depth == first {
                format!(
                    "{prefix} {} {}",
                    if self.view.collapsed.contains(&row.lane) {
                        "+"
                    } else {
                        "-"
                    },
                    lane.info().name
                )
            } else {
                format!("    depth {}", row.depth)
            };
            self.text.text(
                [8.0, y, label_width - 4.0, (y + row_height).min(h)],
                &name,
                if lane.info().kind == LaneKind::Gpu {
                    ACCENT
                } else {
                    WHITE
                },
            );
        }
        for label in self.timeline.labels() {
            let [x0, y0, x1, y1] = label.bounds;
            self.text
                .text([x0 + 4.0, y0, x1 - 3.0, y1], label.span.name, WHITE);
        }
        self.text.prepare()?;
        Ok(())
    }

    /// Draw both timeline and labels directly into the same host render pass.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.timeline.draw(pass);
        self.text.draw(pass);
    }

    /// Number of submitted timeline and glyph instances.
    #[must_use = "Use the instance counts result."]
    pub const fn instance_counts(&self) -> [u32; 2] {
        [self.timeline.instance_count(), self.text.instance_count()]
    }
}

fn scale_time(duration: u64, pixel: u32, width: u32) -> u64 {
    u64::try_from(u128::from(duration) * u128::from(pixel) / u128::from(width.max(1)))
        .unwrap_or(u64::MAX)
}

fn duration(ns: u64) -> String {
    // Decimal integer formatting avoids precision loss at large timestamps.
    if ns >= 1_000_000_000 {
        format!(
            "{}.{:02} s",
            ns / 1_000_000_000,
            ns % 1_000_000_000 / 10_000_000
        )
    } else if ns >= 1_000_000 {
        format!("{}.{:02} ms", ns / 1_000_000, ns % 1_000_000 / 10_000)
    } else if ns >= 1_000 {
        format!("{}.{:02} us", ns / 1_000, ns % 1_000 / 10)
    } else {
        format!("{ns} ns")
    }
}
