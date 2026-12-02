// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use anyhow::Result;
use peniko::FontData;
use std::{
    cell::Ref,
    collections::BTreeSet,
    fmt::{self, Write},
    num::NonZeroUsize,
    time::Duration,
};
use yarugc::{
    ReadoutRenderer, ReadoutStyle, TextRunBatch, masonry_imaging::texture_render::Renderer,
};
use yarugc_engine::{
    gpu_work::GpuContext,
    profiler::{
        Capture, Clock, ClockView, ClockViews, FrameSummary, GpuFrame, History, HistoryLimits,
        LaneKind, TimelineRenderer, TimelineView,
    },
};

const WHITE: [u8; 4] = [231, 238, 247, 255];
const MUTED: [u8; 4] = [155, 175, 198, 255];
const ACCENT: [u8; 4] = [112, 208, 236, 255];
const INITIAL_DURATION: u64 = 100_000_000;
const CONTROLS: &str = "Wheel: zoom / scroll   Drag: pan   Frame strip: inspect   F: live   Space: record   B: budget   [ ]: MiB   , .: seconds";

/// Distinguish application-frame self-profiling from standalone inspection.
/// Inspection redraws must not add timestamps to a future game frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverlayMode {
    /// Include the viewer's work in the application's current frame.
    Frame,
    /// Redraw retained history without recording a new overlay scope.
    Inspection,
}

/// Physical layout options. Capture history is configured on the session.
#[derive(Clone, Copy, Debug)]
pub struct PanelOptions {
    /// Font size in physical pixels.
    pub font_size: f32,
    /// Initial output dimensions.
    pub extent: [u32; 2],
}

impl Default for PanelOptions {
    fn default() -> Self {
        Self {
            font_size: 13.0,
            extent: [1280, 720],
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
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
    view: TimelineView,
    timeline: TimelineRenderer,
    text: TextRunBatch,
    text_key: TextKey,
    text_scratch: TextKey,
    label_scratch: String,
    follow: bool,
    cursor: Option<[u32; 2]>,
    editing_filter: bool,
    budget_input: Option<String>,
    budget_error: Option<String>,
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
        let text = readouts.text_runs(format)?;
        let mut panel = Self {
            capture,
            view: TimelineView {
                clocks: ClockViews::default(),
                frame: None,
                duration: INITIAL_DURATION,
                extent: options.extent,
                label_width: 280,
                row_height: 24,
                header_height: 96,
                first_row: 0,
                collapsed: BTreeSet::new(),
                filter: String::new(),
                selected: None,
            },
            timeline: TimelineRenderer::new(gpu.device, format),
            text,
            text_key: TextKey::default(),
            text_scratch: TextKey::default(),
            label_scratch: String::new(),
            follow: true,
            cursor: None,
            editing_filter: false,
            budget_input: None,
            budget_error: None,
        };
        panel.resize(options.extent);
        Ok(panel)
    }

    /// Shared capture session for host extensions and self-profiling.
    #[must_use = "Use the capture session."]
    pub const fn capture(&self) -> &Capture {
        &self.capture
    }

    /// Retained history for extensions, inspection and export.
    #[must_use = "Use the history result."]
    pub fn history(&self) -> Ref<'_, History> {
        self.capture.history()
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
        self.view.header_height = self.view.row_height.saturating_mul(4);
        self.view.label_width = 300.min(extent[0] / 3);
        self.clamp_scroll();
    }

    /// Follow the newest interval in each clock domain.
    pub const fn follow_live(&mut self) {
        self.follow = true;
    }

    /// Freeze the current visible time range while continuing capture.
    pub const fn freeze_view(&mut self) {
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
        for clock in self.view.clocks.iter_mut() {
            clock.clip = None;
        }
        self.view.frame = None;
        self.follow_live();
    }

    /// Open an exact MiB/seconds budget editor.
    pub fn begin_budget(&mut self) {
        let limits = self.history_limits();
        self.budget_input = Some(format!(
            "{} {}",
            limits.bytes.get() / (1024 * 1024),
            limits.duration.as_secs_f64()
        ));
        self.budget_error = None;
    }

    /// Whether the budget editor owns keyboard focus.
    #[must_use = "Use the budget editor state."]
    pub const fn editing_budget(&self) -> bool {
        self.budget_input.is_some()
    }

    /// Append numeric budget input.
    pub fn budget_input(&mut self, text: &str) {
        if let Some(input) = &mut self.budget_input {
            input.extend(
                text.chars()
                    .filter(|ch| ch.is_ascii_digit() || matches!(ch, '.' | ' ')),
            );
            self.budget_error = None;
        }
    }

    /// Edit or clear the current budget field.
    pub fn budget_backspace(&mut self, clear: bool) {
        if let Some(input) = &mut self.budget_input {
            if clear {
                input.clear();
            } else {
                input.pop();
            }
            self.budget_error = None;
        }
    }

    /// Apply a valid exact budget; invalid input remains editable.
    pub fn finish_budget(&mut self, apply: bool) {
        if apply && let Some(input) = &self.budget_input {
            let mut fields = input.split_whitespace();
            let parsed = (|| {
                let bytes = fields
                    .next()?
                    .parse::<usize>()
                    .ok()?
                    .checked_mul(1024 * 1024)?;
                let seconds = Duration::try_from_secs_f64(fields.next()?.parse().ok()?).ok()?;
                if seconds.is_zero() || fields.next().is_some() {
                    return None;
                }
                Some(HistoryLimits {
                    bytes: NonZeroUsize::new(bytes)?,
                    duration: seconds,
                })
            })();
            let Some(limits) = parsed else {
                self.budget_error = Some("Enter two positive values: MiB seconds".to_owned());
                return;
            };
            if let Err(error) = self.set_history_limits(limits) {
                self.budget_error = Some(error.to_string());
                return;
            }
        }
        self.budget_input = None;
        self.budget_error = None;
    }

    /// Set an event name filter. Empty text displays all intervals.
    pub fn set_filter(&mut self, filter: String) {
        self.view.filter = filter;
    }

    /// Begin editing the filter with the native keyboard.
    pub const fn begin_filter(&mut self) {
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
    pub const fn hover(&mut self, cursor: Option<[u32; 2]>) {
        self.cursor = cursor;
    }

    /// Zoom by one step, preserving the timestamp under the pointer for
    /// every clock domain. Zooming disengages automatic following.
    pub fn zoom(&mut self, x: u32, closer: bool) {
        self.freeze_view();
        for clock in self.view.clocks.iter_mut() {
            clock.clip = None;
        }
        self.view.frame = None;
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
        for clock in self.view.clocks.iter_mut() {
            let origin = &mut clock.origin;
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
        for clock in self.view.clocks.iter_mut() {
            clock.clip = None;
        }
        self.view.frame = None;
        let width = self.view.extent[0]
            .saturating_sub(self.view.label_width)
            .max(1);
        let amount = u64::try_from(
            u128::from(self.view.duration) * u128::from(pixels.unsigned_abs()) / u128::from(width),
        )
        .unwrap_or(u64::MAX);
        for clock in self.view.clocks.iter_mut() {
            let origin = &mut clock.origin;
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
                .row_count(&self.capture.history())
                .saturating_sub(usize::try_from(visible.max(1)).unwrap_or(usize::MAX)),
        );
    }

    /// Click a lane header to toggle nesting, or select an exact event.
    pub fn click(&mut self, [x, y]: [u32; 2]) {
        if y >= self
            .view
            .header_height
            .saturating_sub(self.view.row_height.saturating_mul(2))
            && y < self.view.header_height.saturating_sub(self.view.row_height)
        {
            let frame = self.view.overview_hit(&self.capture.history(), x);
            if let Some(frame) = frame {
                self.select_frame(frame);
            }
            return;
        }
        if x < self.view.label_width {
            let lane = self
                .view
                .rows(&self.capture.history())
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
                .hit(&self.capture.history(), x, y)
                .map(|(lane, span)| (lane, span.clone()));
            if self.view.selected.is_some() {
                self.freeze_view();
            }
        }
    }

    fn frame_view(&mut self, frame: FrameSummary) {
        self.view.frame = Some(frame.id);
        self.view.clocks = ClockViews {
            cpu: Some(ClockView {
                origin: frame.cpu[0],
                clip: Some(frame.cpu),
            }),
            gpu: None,
        };
        let mut duration = frame.duration_ns();
        if let GpuFrame::Ready(gpu) = frame.gpu {
            self.view.clocks.gpu = Some(ClockView {
                origin: gpu[0],
                clip: Some(gpu),
            });
            duration = duration.max(gpu[1].saturating_sub(gpu[0]));
        }
        self.view.duration = duration.max(10);
    }

    fn select_frame(&mut self, frame: FrameSummary) {
        self.freeze_view();
        self.view.selected = None;
        self.frame_view(frame);
    }

    /// Move to an adjacent retained frame.
    pub fn step_frame(&mut self, forward: bool) {
        let frame = {
            let history = self.capture.history();
            let current = self.view.frame;
            if forward {
                history
                    .frames()
                    .find(|frame| current.is_none_or(|id| frame.id > id))
            } else {
                history
                    .frames()
                    .rev()
                    .find(|frame| current.is_none_or(|id| frame.id < id))
            }
        };
        if let Some(frame) = frame {
            self.select_frame(frame);
        }
    }

    /// Inspect or edit the global trace retention budget.
    #[must_use = "Use the configured history limits."]
    pub fn history_limits(&self) -> HistoryLimits {
        self.capture.history().limits()
    }

    /// Change the retention budget without interrupting capture.
    ///
    /// # Errors
    /// Reports an inconsistent retained index.
    pub fn set_history_limits(&self, limits: HistoryLimits) -> Result<()> {
        self.capture.set_limits(limits)
    }

    /// Double or halve the memory or time limit using the native controls.
    ///
    /// # Errors
    /// Reports an inconsistent retained index.
    pub fn adjust_budget(&self, memory: bool, increase: bool) -> Result<()> {
        let mut limits = self.history_limits();
        if memory {
            let bytes = limits.bytes.get();
            let bytes = if increase {
                bytes.saturating_mul(2)
            } else {
                bytes / 2
            };
            limits.bytes = NonZeroUsize::new(bytes.clamp(1024 * 1024, 1024 * 1024 * 1024))
                .unwrap_or(NonZeroUsize::MIN);
        } else {
            let duration = if increase {
                limits.duration.saturating_mul(2)
            } else {
                limits.duration / 2
            };
            limits.duration = duration.clamp(Duration::from_secs(1), Duration::from_secs(600));
        }
        self.set_history_limits(limits)
    }

    fn update_view(&mut self) {
        let frame = {
            let history = self.capture.history();
            if self.follow {
                history.live_frame()
            } else {
                self.view.frame.and_then(|id| history.frame(id))
            }
        };
        if let Some(frame) = frame {
            self.frame_view(frame);
        }
        self.clamp_scroll();
    }

    /// Prepare retained GPU bars and labels from the completed host frame.
    ///
    /// # Errors
    /// Reports GPU capacity or invalid target dimensions.
    pub fn prepare(&mut self, gpu: GpuContext<'_>, mode: OverlayMode) -> Result<()> {
        puffin::profile_scope_if!(mode == OverlayMode::Frame, "Profiler prepare");
        self.update_view();
        self.timeline
            .prepare(gpu.device, gpu.queue, &self.capture.history(), &self.view)?;
        let mut key = std::mem::take(&mut self.text_scratch);
        self.fill_text_key(&mut key)?;
        if self.text_key != key {
            self.prepare_text(&key)?;
            std::mem::swap(&mut self.text_key, &mut key);
        }
        self.text_scratch = key;
        Ok(())
    }

    fn fill_text_key(&self, key: &mut TextKey) -> Result<()> {
        let history = self.capture.history();
        key.generation = self.timeline.generation();
        key.status.clear();
        key.detail.clear();
        let state = if self.capture.recording() {
            "REC"
        } else {
            "PAUSED"
        };
        let follow = if self.follow { "LIVE" } else { "VIEW FROZEN" };
        let limits = history.limits();
        write!(key.status, "{state} {follow} ")?;
        if let Some(frame) = self.view.frame.and_then(|id| history.frame(id)) {
            let latest = history.frames().next_back().map_or(frame.id, |f| f.id);
            let gpu = match frame.gpu {
                GpuFrame::Pending => "GPU pending",
                GpuFrame::Ready(_) => "GPU ready",
                GpuFrame::Unavailable => "GPU unavailable",
            };
            write!(
                key.status,
                "#{} {} {gpu} (lag {}, omitted {})",
                frame.id,
                DurationDisplay(frame.duration_ns()),
                latest.saturating_sub(frame.id),
                frame.lost_spans
            )?;
        } else {
            key.status.push_str("timeline");
        }
        write!(
            key.status,
            " | {} lanes | {} / {} MiB, {}s | GPU lost {} | omitted {} | expired {} | filter: {}{}",
            history.lanes().len(),
            history.bytes().div_ceil(1024 * 1024),
            limits.bytes.get() / (1024 * 1024),
            limits.duration.as_secs_f64(),
            history.gpu_dropped(),
            history.lost_spans(),
            history.expired(),
            self.view.filter,
            if self.editing_filter { "_" } else { "" }
        )?;
        if let Some(input) = &self.budget_input {
            write!(
                key.detail,
                "Budget MiB seconds > {input}_   Enter: apply   Esc: cancel   Ctrl+A: clear   {}",
                self.budget_error.as_deref().unwrap_or("")
            )?;
        } else {
            let selected = self
                .view
                .selected
                .as_ref()
                .map(|(lane, span)| (*lane, span))
                .or_else(|| self.cursor.and_then(|[x, y]| self.view.hit(&history, x, y)));
            if let Some((lane, span)) = selected {
                let info = history.lanes()[lane].info();
                write!(
                    key.detail,
                    "{}  |  {}  |  {}  |  depth {}  |  {} clock  |  {}",
                    info.name,
                    span.name(),
                    DurationDisplay(span.end.saturating_sub(span.start)),
                    span.depth,
                    if info.clock == Clock::Cpu {
                        "host"
                    } else {
                        "independent"
                    },
                    span.location()
                )?;
            } else {
                key.detail.push_str(CONTROLS);
            }
        }
        Ok(())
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
            .text([8.0, 0.0, w - 8.0, row_height], &key.status, ACCENT)?;
        let detail_bounds = [8.0, row_height, w - 8.0, row_height * 2.0];
        if key.detail == CONTROLS {
            self.text.cached_text(detail_bounds, CONTROLS, WHITE)?;
        } else {
            self.text.text(detail_bounds, &key.detail, WHITE)?;
        }
        self.text.cached_text(
            [
                8.0,
                2.0_f32.mul_add(-row_height, header),
                label_width - 4.0,
                header - row_height,
            ],
            "FRAME HISTORY",
            MUTED,
        )?;
        self.text.cached_text(
            [8.0, header - row_height, label_width - 4.0, header],
            "THREAD / GPU QUEUE",
            MUTED,
        )?;
        for tick in self.view.ticks() {
            let x = self.view.tick_pixel(tick) as f32;
            self.label_scratch.clear();
            write!(self.label_scratch, "{}", DurationDisplay(tick))?;
            self.text.text(
                [x + 4.0, header - row_height, (x + 98.0).min(w), header],
                &self.label_scratch,
                MUTED,
            )?;
        }
        let history = self.capture.history();
        for row in self.view.rows(&history) {
            let lane = &history.lanes()[row.lane];
            let y = row.y as f32;
            let prefix = match lane.info().kind {
                LaneKind::Cpu => "CPU",
                LaneKind::Gpu => {
                    if lane.info().clock == Clock::Cpu {
                        "GPU"
                    } else {
                        "GPU*"
                    }
                }
            };
            let first = lane.depths().next().unwrap_or(0);
            self.label_scratch.clear();
            if row.depth == first {
                write!(
                    self.label_scratch,
                    "{prefix} {} {}",
                    if self.view.collapsed.contains(&row.lane) {
                        "+"
                    } else {
                        "-"
                    },
                    lane.info().name
                )?;
            } else {
                write!(self.label_scratch, "    depth {}", row.depth)?;
            }
            self.text.cached_text(
                [8.0, y, label_width - 4.0, (y + row_height).min(h)],
                &self.label_scratch,
                if lane.info().kind == LaneKind::Gpu {
                    ACCENT
                } else {
                    WHITE
                },
            )?;
        }
        for label in self.timeline.labels() {
            let [x0, y0, x1, y1] = label.bounds;
            self.text
                .cached_text([x0 + 4.0, y0, x1 - 3.0, y1], label.span.name(), WHITE)?;
        }
        self.text.prepare()?;
        Ok(())
    }

    /// Encode the profiler into one render pass, including its own GPU timing.
    /// The caller resolves the shared GPU queries before submitting the encoder.
    ///
    /// # Errors
    /// Reports resource preparation errors.
    pub fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
        mode: OverlayMode,
    ) -> Result<()> {
        puffin::profile_scope_if!(mode == OverlayMode::Frame, "Profiler panel");
        self.prepare(gpu, mode)?;
        let profiler = match mode {
            OverlayMode::Frame => self.capture.gpu_profiler(),
            OverlayMode::Inspection => None,
        };
        let query = profiler
            .as_ref()
            .map(|profiler| profiler.begin_pass_query("Profiler overlay", encoder));
        {
            puffin::profile_scope_if!(mode == OverlayMode::Frame, "Profiler encode");
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("profiler timeline and labels"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes: query
                    .as_ref()
                    .and_then(yarugc_engine::profiler::wgpu_profiler::GpuProfilerQuery::render_pass_timestamp_writes),
                ..Default::default()
            });
            self.draw(&mut pass);
        }
        if let Some((profiler, query)) = profiler.as_ref().zip(query) {
            profiler.end_query(encoder, query);
        }
        Ok(())
    }

    /// Draw both timeline and labels directly into the same host render pass.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.timeline.draw(pass);
        self.text.draw(pass);
    }

    /// Submitted rectangle instances and candidate glyph cells.
    #[must_use = "Use the instance counts result."]
    pub const fn instance_counts(&self) -> [u32; 2] {
        [self.timeline.instance_count(), self.text.cell_count()]
    }
}

fn scale_time(duration: u64, pixel: u32, width: u32) -> u64 {
    u64::try_from(u128::from(duration) * u128::from(pixel) / u128::from(width.max(1)))
        .unwrap_or(u64::MAX)
}

struct DurationDisplay(u64);

impl fmt::Display for DurationDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ns = self.0;
        // Decimal integer formatting avoids precision loss at large timestamps.
        if ns >= 1_000_000_000 {
            write!(
                f,
                "{}.{:02} s",
                ns / 1_000_000_000,
                ns % 1_000_000_000 / 10_000_000
            )
        } else if ns >= 1_000_000 {
            write!(f, "{}.{:02} ms", ns / 1_000_000, ns % 1_000_000 / 10_000)
        } else if ns >= 1_000 {
            write!(f, "{}.{:02} us", ns / 1_000, ns % 1_000 / 10)
        } else {
            write!(f, "{ns} ns")
        }
    }
}
