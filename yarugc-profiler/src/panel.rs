// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use anyhow::{Context, Result};
use num_traits::ToPrimitive;
use peniko::FontData;
use std::{
    cell::Ref,
    collections::BTreeSet,
    fmt::{self, Write},
    num::{NonZeroU32, NonZeroUsize},
    time::Duration,
};
use yarugc::{
    GpuTextBatch, ReadoutRenderer, ReadoutStyle, TextRunBatch, imaging::texture_render::Renderer,
};
use yarugc_engine::{
    gpu_work::GpuContext,
    trace::{
        CaptureOptions, FrameBoundary, GpuPassTimestamps, PendingTraceHit, RecordedTraceHit,
        ScopeInfo, TraceCapture, TraceGeometry, TraceGlyphRange, TraceGpuView, TraceHistory,
        TraceHit, TraceLabelOutput, TraceLabels, TraceLaneRows, TracePick, TraceScene,
        TraceScopeStyle, TraceViewport,
    },
    trace_scope_if,
};

mod input;

use input::Drag;

use crate::{
    chrome::Chrome,
    uploads::UploadView,
    view::{LaneKey, LaneLayout, ScreenRect, TraceView, duration},
};

const WHITE: [u8; 4] = [231, 238, 247, 255];
const MUTED: [u8; 4] = [155, 175, 198, 255];
const ACCENT: [u8; 4] = [112, 208, 236, 255];
const INITIAL_DURATION: u64 = 100_000_000;
const CONTROLS: &str = "Wheel: zoom / scroll   Drag: pan   Frame strip: inspect   F: live   H: history   Space: record   B: budget   [ ]: MiB   , .: seconds";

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PickRequest {
    point: [u32; 2],
    revision: u64,
    interaction: u64,
    selecting: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PanelView {
    Timeline,
    Uploads,
}

/// A reusable timeline panel on the host's existing device.
///
/// Interval placement, scope labels and hit testing use resident GPU records;
/// only frame/lane metadata and native control text are prepared on the host.
#[derive(Debug)]
pub struct ProfilerPanel {
    capture: TraceCapture,
    view: TraceView,
    timeline: TraceGeometry,
    chrome: Chrome,
    glyphs: GpuTextBatch,
    text: TextRunBatch,
    scopes: Vec<ScopeInfo>,
    styles: Vec<TraceScopeStyle>,
    style_filter: String,
    glyph_ranges: Vec<TraceGlyphRange>,
    glyph_ids: Vec<u32>,
    lanes: Vec<LaneLayout>,
    cpu_rows: Vec<TraceLaneRows>,
    prepared: Option<(u64, TraceView)>,
    storage_generation: u64,
    geometry_revision: u64,
    inspection_revision: u64,
    needs_geometry: bool,
    text_key: TextKey,
    text_scratch: TextKey,
    label_scratch: String,
    follow: bool,
    cursor: Option<[u32; 2]>,
    drag: Option<Drag>,
    select_at: Option<[u32; 2]>,
    selected: Option<TraceHit>,
    hover_hit: Option<TraceHit>,
    last_pick: Option<PickRequest>,
    recorded_pick: Option<(PickRequest, RecordedTraceHit)>,
    pending_pick: Option<(PickRequest, PendingTraceHit)>,
    editing_filter: bool,
    budget_input: Option<String>,
    budget_error: Option<String>,
    uploads: UploadView,
    active_view: PanelView,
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
        capture: TraceCapture,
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
        let glyphs =
            readouts.generated_text(format, NonZeroU32::new(65_536).context("glyph capacity")?)?;
        let storage_generation = capture.generation();
        let mut panel = Self {
            capture,
            view: TraceView {
                origin: 0,
                gpu_anchor: None,
                gpu_offset: 0,
                frame: None,
                duration: INITIAL_DURATION,
                extent: options.extent,
                label_width: 280,
                row_height: 24,
                header_height: 96,
                first_row: 0,
                collapsed: BTreeSet::new(),
                filter: String::new(),
            },
            timeline: TraceGeometry::new(gpu.device, format),
            chrome: Chrome::new(gpu.device, format),
            glyphs,
            text,
            scopes: Vec::new(),
            styles: Vec::new(),
            style_filter: String::new(),
            glyph_ranges: Vec::new(),
            glyph_ids: Vec::new(),
            lanes: Vec::new(),
            cpu_rows: Vec::new(),
            prepared: None,
            storage_generation,
            geometry_revision: 0,
            inspection_revision: 0,
            needs_geometry: true,
            text_key: TextKey::default(),
            text_scratch: TextKey::default(),
            label_scratch: String::new(),
            follow: true,
            cursor: None,
            drag: None,
            select_at: None,
            selected: None,
            hover_hit: None,
            last_pick: None,
            recorded_pick: None,
            pending_pick: None,
            editing_filter: false,
            budget_input: None,
            budget_error: None,
            uploads: UploadView::default(),
            active_view: PanelView::Timeline,
        };
        panel.resize(options.extent);
        Ok(panel)
    }

    /// Shared capture session for host extensions and self-profiling.
    #[must_use = "Use the capture session."]
    pub const fn capture(&self) -> &TraceCapture {
        &self.capture
    }

    /// Retained history for extensions, inspection and export.
    #[must_use = "Use the history result."]
    pub fn history(&self) -> Ref<'_, TraceHistory> {
        self.capture.history()
    }

    /// Current viewport, including clock origins and filter.
    #[must_use = "Use the view result."]
    pub const fn view(&self) -> &TraceView {
        &self.view
    }

    /// Change the viewport dimensions, in physical pixels.
    pub fn resize(&mut self, extent: [u32; 2]) {
        if self.view.extent != extent {
            self.cancel_pointer();
            self.invalidate_inspection();
        }
        self.view.extent = extent;
        self.hover(self.cursor);
        self.view.row_height = self.text.cell_size()[1]
            .ceil()
            .to_u32()
            .unwrap_or(u32::MAX)
            .saturating_add(6)
            .max(20);
        self.view.header_height = self.view.row_height.saturating_mul(4);
        self.view.label_width = 300.min(extent[0] / 3);
        self.clamp_scroll();
    }

    /// Follow the newest interval in each clock domain.
    pub const fn follow_live(&mut self) {
        if !self.follow {
            self.invalidate_inspection();
        }
        self.follow = true;
    }

    /// Freeze the current visible time range while continuing capture.
    pub const fn freeze_view(&mut self) {
        self.follow = false;
    }

    /// Pause or resume capture; pausing also freezes the viewport.
    ///
    /// # Errors
    /// The timestamp ring cannot resume or flush the last epoch.
    ///
    /// Call between host submissions, after application scopes have exited.
    pub fn toggle_recording(&mut self) -> Result<()> {
        let record = !self.capture.recording();
        self.capture.set_recording(record)?;
        if !record {
            // A stationary game may not produce another host frame. Complete
            // the already-open epoch once, without recording an inspection redraw.
            self.capture.finish_frame()?;
        }
        self.invalidate_inspection();
        self.follow = record;
        Ok(())
    }

    /// Fit the entire retained CPU timeline, anchored to the oldest
    /// available GPU frame in its independent clock domain.
    ///
    /// New capture continues, but the selected time range stays fixed.
    pub fn fit_history(&mut self) {
        let bounds = {
            let history = self.capture.history();
            history
                .frames()
                .front()
                .zip(history.frames().back())
                .map(|(first, last)| [first.cpu[0], last.cpu[1]])
        };
        let Some([start, end]) = bounds else {
            return;
        };
        let anchor = self.capture.gpu_history().and_then(|ring| {
            ring.frames()
                .find(|frame| frame.records != 0)
                .map(|frame| frame.epoch)
        });
        self.freeze_view();
        self.clear_selection();
        self.view.frame = None;
        self.view.origin = start;
        self.view.duration = end.saturating_sub(start).max(10);
        self.view.gpu_anchor = anchor;
        self.view.gpu_offset = 0;
    }

    /// Return to the default frame-scale live view.
    pub fn reset_view(&mut self) {
        self.view.duration = INITIAL_DURATION;
        self.view.first_row = 0;
        self.view.collapsed.clear();
        self.clear_selection();
        self.view.frame = None;
        self.view.gpu_anchor = None;
        self.view.gpu_offset = 0;
        self.follow_live();
    }

    /// Open an exact MiB/seconds budget editor.
    pub fn begin_budget(&mut self) {
        let limits = self.history_limits();
        self.budget_input = Some(format!(
            "{} {} {}",
            limits.bytes.get() / (1024 * 1024),
            limits.duration.as_secs_f64(),
            limits.frames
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
                let current = self.history_limits();
                let frames = fields
                    .next()
                    .map_or(Some(current.frames), |field| field.parse().ok())?;
                if seconds.is_zero() || fields.next().is_some() {
                    return None;
                }
                Some(CaptureOptions {
                    bytes: NonZeroUsize::new(bytes)?,
                    duration: seconds,
                    frames,
                    ..current
                })
            })();
            let Some(limits) = parsed else {
                self.budget_error =
                    Some("Enter positive MiB, seconds, optional frame slots".to_owned());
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
        self.clear_selection();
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
        self.clear_selection();
    }

    /// Delete one character from the filter.
    pub fn filter_backspace(&mut self) {
        if self.view.filter.pop().is_some() {
            self.clear_selection();
        }
    }

    /// Complete filter editing, optionally clearing the filter.
    pub fn finish_filter(&mut self, clear: bool) {
        self.editing_filter = false;
        if clear {
            self.view.filter.clear();
            self.clear_selection();
        }
    }

    /// Set hover location in physical pixels.
    pub fn hover(&mut self, cursor: Option<[u32; 2]>) {
        let cursor = cursor.filter(|&point| self.view.contains(point));
        if self.cursor != cursor {
            self.hover_hit = None;
            self.last_pick = None;
        }
        self.cursor = cursor;
    }

    /// Zoom by one step, preserving the timestamp under the pointer for
    /// every clock domain. Zooming disengages automatic following.
    pub fn zoom(&mut self, x: u32, closer: bool) {
        if self.uploads_open() {
            self.uploads.scroll(if closer { -3 } else { 3 });
            return;
        }
        self.freeze_view();
        self.invalidate_inspection();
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
        let old_offset = self.view.scale_time(pixel, old);
        let new_offset = self.view.scale_time(pixel, new);
        let shift =
            i64::try_from(i128::from(old_offset) - i128::from(new_offset)).unwrap_or_default();
        self.view.shift(shift);
        self.view.duration = new;
    }

    /// Pan the timeline by a signed physical-pixel drag.
    pub fn pan(&mut self, pixels: i64) {
        if self.uploads_open() {
            return;
        }
        self.freeze_view();
        self.invalidate_inspection();
        self.view.frame = None;
        let width = self.view.extent[0]
            .saturating_sub(self.view.label_width)
            .max(1);
        let amount = -i128::from(pixels) * i128::from(self.view.duration) / i128::from(width);
        self.view.shift(
            i64::try_from(amount.clamp(i128::from(i64::MIN), i128::from(i64::MAX)))
                .unwrap_or_default(),
        );
    }

    /// Scroll the flattened nesting rows.
    pub fn scroll_rows(&mut self, rows: i32) {
        if self.uploads_open() {
            self.uploads.scroll(rows);
            return;
        }
        let previous = self.view.first_row;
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
        if previous != self.view.first_row {
            self.invalidate_inspection();
        }
    }

    fn clamp_scroll(&mut self) {
        self.view.first_row = self.view.first_row.min(
            self.view
                .row_count(&self.lanes)
                .saturating_sub(self.view.visible_rows().max(1)),
        );
    }

    const fn invalidate_inspection(&mut self) {
        self.inspection_revision = self.inspection_revision.wrapping_add(1);
        self.select_at = None;
        self.hover_hit = None;
        self.last_pick = None;
    }

    const fn clear_selection(&mut self) {
        self.selected = None;
        self.invalidate_inspection();
    }

    /// Click a lane header or request targeted GPU event inspection.
    pub fn click(&mut self, point: [u32; 2]) {
        if !self.view.contains(point) {
            return;
        }
        let [x, y] = point;
        if y < self.view.row_height && x >= self.view.extent[0].saturating_sub(150) {
            self.toggle_uploads();
            return;
        }
        if self.uploads_open() {
            return;
        }
        let [top, bottom] = self.view.history_band();
        if (top..bottom).contains(&y) {
            let frame = self.view.overview_hit(&self.capture.history(), x);
            if let Some(frame) = frame {
                self.select_frame(frame);
            }
            return;
        }
        if x < self.view.label_width {
            let lane = self
                .view
                .rows(&self.lanes)
                .find(|row| (row.y..row.bottom).contains(&y))
                .map(|row| row.key);
            if let Some(lane) = lane {
                if !self.view.collapsed.remove(&lane) {
                    self.view.collapsed.insert(lane);
                }
                self.clamp_scroll();
                self.invalidate_inspection();
            }
        } else if y >= self.view.header_height {
            self.freeze_view();
            self.clear_selection();
            self.select_at = Some(point);
        }
    }

    fn select_frame(&mut self, frame: FrameBoundary) {
        self.freeze_view();
        self.clear_selection();
        self.view.select(frame);
    }

    /// Move to an adjacent retained frame.
    pub fn step_frame(&mut self, forward: bool) {
        let frame = {
            let history = self.capture.history();
            let current = self.view.frame;
            if forward {
                history
                    .frames()
                    .iter()
                    .find(|frame| current.is_none_or(|id| frame.epoch > id))
                    .copied()
            } else {
                history
                    .frames()
                    .iter()
                    .rev()
                    .find(|frame| current.is_none_or(|id| frame.epoch < id))
                    .copied()
            }
        };
        if let Some(frame) = frame {
            self.select_frame(frame);
        }
    }

    /// Inspect or edit the global trace retention budget.
    #[must_use = "Use the configured history limits."]
    pub fn history_limits(&self) -> CaptureOptions {
        self.capture.options()
    }

    /// Change retention; physical ring resizing starts a new storage generation.
    ///
    /// # Errors
    /// Reports an inconsistent retained index.
    pub fn set_history_limits(&self, limits: CaptureOptions) -> Result<()> {
        self.capture.reconfigure(limits)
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
        let history = self.capture.history();
        if self
            .selected
            .is_some_and(|hit| history.frame(hit.epoch).is_none())
        {
            self.selected = None;
        }
        if self
            .hover_hit
            .is_some_and(|hit| history.frame(hit.epoch).is_none())
        {
            self.hover_hit = None;
        }
        if self.follow {
            if let Some(frame) = history.frames().back().copied() {
                self.view.select(frame);
            }
        } else if let Some(id) = self.view.frame
            && history.frame(id).is_none()
        {
            self.view.frame = None;
            self.selected = None;
        }
        if self
            .view
            .gpu_anchor
            .is_some_and(|id| history.frame(id).is_none())
        {
            self.view.gpu_anchor = history.frames().front().map(|frame| frame.epoch);
            self.view.gpu_offset = 0;
        }
    }

    fn update_lanes(&mut self) {
        self.capture.visit_lanes(|info| {
            let key = LaneKey::Cpu(info.id);
            if let Err(index) = self.lanes.binary_search_by_key(&key, |lane| lane.key) {
                self.lanes.insert(
                    index,
                    LaneLayout {
                        key,
                        name: info.name.clone(),
                        max_depth: 0,
                    },
                );
            }
        });
        let history = self.capture.history();
        for lane in &mut self.lanes {
            if let LaneKey::Cpu(id) = lane.key {
                lane.max_depth = history.max_depth(id);
            }
        }
        if let Some(gpu) = self.capture.gpu_history() {
            let max_depth = gpu.max_depth();
            if let Some(lane) = self
                .lanes
                .last_mut()
                .filter(|lane| lane.key == LaneKey::Gpu)
            {
                lane.max_depth = max_depth;
            } else {
                self.lanes.push(LaneLayout {
                    key: LaneKey::Gpu,
                    name: "Graphics queue (independent clock)".into(),
                    max_depth,
                });
            }
        }
    }

    fn update_scopes(&mut self) -> Result<()> {
        let cursor = self.scopes.len();
        let _ = TraceCapture::visit_scopes_since(cursor, |site| self.scopes.push(site));
        for site in self.scopes.iter().skip(cursor) {
            let offset = self.glyph_ids.len();
            self.glyphs.append_glyph_ids(site.name, &mut self.glyph_ids);
            self.glyph_ranges.push(TraceGlyphRange {
                offset: u32::try_from(offset)?,
                count: u32::try_from(self.glyph_ids.len() - offset)?,
            });
            self.styles.push(TraceScopeStyle {
                color: scope_color(site.id),
                visible: 1,
            });
        }
        let changed = self.style_filter != self.view.filter;
        let start = if changed { 0 } else { cursor };
        for (site, style) in self.scopes[start..].iter().zip(&mut self.styles[start..]) {
            style.visible = u32::from(site.name.contains(&self.view.filter));
        }
        if changed {
            self.style_filter.clone_from(&self.view.filter);
        }
        Ok(())
    }

    fn prepare_geometry(&mut self, gpu: GpuContext<'_>) -> Result<()> {
        let revision = self.capture.revision();
        let changed = self
            .prepared
            .as_ref()
            .is_none_or(|(previous, _)| *previous != revision);
        if changed {
            self.update_view();
            self.update_lanes();
            self.clamp_scroll();
        }
        if self
            .prepared
            .as_ref()
            .is_some_and(|(previous, view)| *previous == revision && view == &self.view)
        {
            return Ok(());
        }
        self.update_scopes()?;
        let history = self.capture.history();
        let gpu_history = self.capture.gpu_history();
        let gpu_rows = self.view.lane_rows(&self.lanes, &mut self.cpu_rows);
        let device_view = gpu_history
            .as_deref()
            .zip(gpu_rows)
            .and_then(|(ring, rows)| {
                let anchor_epoch = self.view.gpu_anchor?;
                let ticks = ring
                    .period()
                    .viewport(self.view.gpu_offset, self.view.duration)?;
                Some(TraceGpuView {
                    ring,
                    anchor_epoch,
                    ticks,
                    frame_only: self.view.frame.is_some(),
                    first_depth: rows.first_depth,
                    count: rows.count,
                    top: rows.top,
                })
            });
        self.chrome
            .prepare(gpu, &history, &self.view, &self.lanes)?;
        self.timeline.prepare(
            gpu,
            TraceScene {
                history: &history,
                view: TraceViewport {
                    origin_ns: self.view.origin,
                    duration_ns: self.view.duration,
                    extent: self.view.extent,
                    left: self.view.label_width,
                    row_height: self.view.row_height,
                },
                rows: &self.cpu_rows,
                styles: &self.styles,
                gpu: device_view,
            },
        )?;
        self.prepared = Some((revision, self.view.clone()));
        self.geometry_revision = self.geometry_revision.wrapping_add(1);
        self.needs_geometry = true;
        Ok(())
    }

    /// Switch between timing history and upload traffic in the same viewport.
    pub fn toggle_uploads(&mut self) {
        self.active_view = match self.active_view {
            PanelView::Timeline => PanelView::Uploads,
            PanelView::Uploads => PanelView::Timeline,
        };
        self.uploads.invalidate();
        self.invalidate_inspection();
        self.text_key = TextKey::default();
    }

    /// Whether the upload report is selected.
    #[must_use = "Use the active profiler view"]
    pub const fn uploads_open(&self) -> bool {
        matches!(self.active_view, PanelView::Uploads)
    }

    /// Next upload sample when its report is visible.
    #[must_use = "Schedule the next upload sample"]
    pub fn upload_deadline(&self) -> Option<std::time::Instant> {
        self.uploads_open().then(|| self.uploads.deadline())
    }

    /// Whether a targeted inspection needs nonblocking device progress.
    #[must_use = "Schedule another redraw while inspection is pending"]
    pub const fn inspection_pending(&self) -> bool {
        self.pending_pick.is_some()
    }

    fn collect_inspection(&mut self, device: &wgpu::Device) -> Result<()> {
        if let Some((request, pending)) = &mut self.pending_pick {
            device.poll(wgpu::PollType::Poll)?;
            if let TracePick::Ready(hit) = pending.try_take()? {
                if request.interaction == self.inspection_revision {
                    let retained =
                        hit.filter(|hit| self.capture.history().frame(hit.epoch).is_some());
                    if request.selecting {
                        if self.select_at == Some(request.point) {
                            self.selected = retained;
                            self.select_at = None;
                        }
                    } else if self.cursor == Some(request.point) {
                        // Live hover intentionally reports the last submitted
                        // view, not a fictional hit on the not-yet-drawn frame.
                        self.hover_hit = retained;
                    }
                }
                self.pending_pick = None;
            }
        }
        Ok(())
    }

    /// Prepare metadata and GPU bindings for the previous completed frame.
    ///
    /// # Errors
    /// Device allocation or targeted inspection failure.
    pub fn prepare(&mut self, gpu: GpuContext<'_>, mode: OverlayMode) -> Result<()> {
        trace_scope_if!(mode == OverlayMode::Frame, "Profiler prepare");
        let generation = self.capture.generation();
        if generation != self.storage_generation {
            self.timeline.reset();
            self.lanes.clear();
            self.view.collapsed.clear();
            self.pending_pick = None;
            self.recorded_pick = None;
            self.clear_selection();
            self.prepared = None;
            self.storage_generation = generation;
            self.view.frame = None;
            self.view.gpu_anchor = None;
            self.view.gpu_offset = 0;
            self.view.origin = 0;
            self.follow = self.capture.recording();
        }
        self.collect_inspection(gpu.device)?;
        if self.uploads_open() {
            return self
                .uploads
                .prepare(&mut self.text, self.view.extent, self.view.row_height);
        }
        self.prepare_geometry(gpu)?;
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
        let stats = self.capture.stats();
        let options = self.capture.options();
        key.generation = self.geometry_revision;
        key.status.clear();
        key.detail.clear();
        let recording = if self.capture.recording() {
            "REC"
        } else {
            "PAUSED"
        };
        let follow = if self.follow { "LIVE" } else { "VIEW FROZEN" };
        write!(key.status, "{recording} {follow} ")?;
        if let Some(frame) = self.view.frame.and_then(|id| history.frame(id)) {
            let gpu = self.capture.gpu_history().is_some_and(|ring| {
                ring.frame(frame.epoch)
                    .is_some_and(|block| block.records > 0)
            });
            write!(
                key.status,
                "#{} {} {} (omitted {})",
                frame.epoch,
                DurationDisplay(duration(frame)),
                if gpu {
                    "GPU resident"
                } else {
                    "GPU unavailable"
                },
                frame.omitted
            )?;
        } else {
            key.status.push_str("timeline");
        }
        write!(
            key.status,
            " | {} lanes | {} / {} MiB ({}s / {} frames) | lost CPU {} GPU {} | expired {} | filter: {}{}",
            stats.lanes,
            stats.allocated_bytes.div_ceil(1024 * 1024),
            options.bytes.get() / (1024 * 1024),
            options.duration.as_secs_f64(),
            options.frames,
            stats.omitted_cpu,
            stats.omitted_gpu,
            stats.expired_cpu,
            self.view.filter,
            if self.editing_filter { "_" } else { "" }
        )?;
        if let Some(input) = &self.budget_input {
            write!(
                key.detail,
                "Budget MiB seconds frames > {input}_   Resize resets history   Enter: apply   Esc: cancel   {}",
                self.budget_error.as_deref().unwrap_or("")
            )?;
        } else if let Some(hit) = self.selected.or(self.hover_hit) {
            let site = self.scopes.get(hit.scope_id as usize).copied();
            let name = site.map_or("unregistered scope", |site| site.name);
            let elapsed = hit.timestamps[1].saturating_sub(hit.timestamps[0]);
            let (clock, elapsed) = if hit.clock == 0 {
                ("CPU", elapsed)
            } else {
                let Some(ring) = self.capture.gpu_history() else {
                    key.detail
                        .push_str("Selected GPU timestamp history is unavailable");
                    return Ok(());
                };
                ("GPU*", ring.period().ticks_to_ns(elapsed))
            };
            let lane = if hit.clock == 0 {
                self.lanes
                    .iter()
                    .find(|lane| lane.key == LaneKey::Cpu(hit.lane))
                    .map_or("", |lane| lane.name.as_ref())
            } else {
                "Graphics queue"
            };
            write!(
                key.detail,
                "{clock} {lane} | {name} | {} | depth {} | frame {}",
                DurationDisplay(elapsed),
                hit.depth,
                hit.epoch
            )?;
            if let Some(site) = site.filter(|site| !site.file.is_empty()) {
                write!(key.detail, " | {}:{}", site.file, site.line)?;
            }
        } else if self.select_at.is_some() {
            key.detail.push_str("Inspecting selected event...");
        } else {
            key.detail.push_str(CONTROLS);
        }
        Ok(())
    }

    fn prepare_text(&mut self, key: &TextKey) -> Result<()> {
        let [w, _] = self.view.extent;
        let row_height = self.view.row_height;
        let label_width = self.view.label_width;
        let [history_top, history_bottom] = self.view.history_band();
        let [ruler_top, ruler_bottom] = self.view.ruler_band();
        let bounds = |pixels| ScreenRect::pixels(pixels).shader_bounds();
        self.text.begin(self.view.extent);
        self.text.text(
            bounds([8, 0, w.saturating_sub(150), row_height]),
            &key.status,
            ACCENT,
        )?;
        self.text.cached_text(
            bounds([w.saturating_sub(150), 0, w, row_height]),
            "[ GPU uploads ]",
            ACCENT,
        )?;
        let detail_bounds = bounds([
            8,
            row_height,
            w.saturating_sub(8),
            row_height.saturating_mul(2),
        ]);
        if key.detail == CONTROLS {
            self.text.cached_text(detail_bounds, CONTROLS, WHITE)?;
        } else {
            self.text.text(detail_bounds, &key.detail, WHITE)?;
        }
        self.text.cached_text(
            bounds([
                8,
                history_top,
                label_width.saturating_sub(4),
                history_bottom,
            ]),
            "FRAME HISTORY",
            MUTED,
        )?;
        self.text.cached_text(
            bounds([8, ruler_top, label_width.saturating_sub(4), ruler_bottom]),
            "THREAD / GPU QUEUE",
            MUTED,
        )?;
        for tick in self.view.ticks() {
            let x = self.view.tick_pixel(tick);
            self.label_scratch.clear();
            write!(self.label_scratch, "{}", DurationDisplay(tick))?;
            self.text.text(
                bounds([
                    x.saturating_add(4),
                    ruler_top,
                    x.saturating_add(98).min(w),
                    ruler_bottom,
                ]),
                &self.label_scratch,
                MUTED,
            )?;
        }
        for row in self.view.rows(&self.lanes) {
            let lane = self
                .lanes
                .iter()
                .find(|lane| lane.key == row.key)
                .context("missing visible lane")?;
            let prefix = if row.key == LaneKey::Gpu {
                "GPU*"
            } else {
                "CPU"
            };
            self.label_scratch.clear();
            if row.depth == 0 {
                write!(
                    self.label_scratch,
                    "{prefix} {} {}",
                    if self.view.collapsed.contains(&row.key) {
                        "+"
                    } else {
                        "-"
                    },
                    lane.name
                )?;
            } else {
                write!(self.label_scratch, "    depth {}", row.depth)?;
            }
            self.text.cached_text(
                bounds([8, row.y, label_width.saturating_sub(4), row.bottom]),
                &self.label_scratch,
                if row.key == LaneKey::Gpu {
                    ACCENT
                } else {
                    WHITE
                },
            )?;
        }
        self.text.prepare()?;
        Ok(())
    }

    fn encode_trace_geometry(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        if !self.needs_geometry {
            return Ok(());
        }
        let target = self.glyphs.begin(encoder, self.view.extent)?;
        self.timeline.encode(
            gpu,
            encoder,
            Some(TraceLabels {
                ranges: &self.glyph_ranges,
                ids: &self.glyph_ids,
                output: TraceLabelOutput {
                    cells: target.cells,
                    arguments: target.arguments,
                    capacity: target.capacity,
                    cell_size: target.cell_size,
                    color: u32::from_le_bytes(WHITE),
                },
            }),
        )?;
        self.needs_geometry = false;
        Ok(())
    }

    fn encode_inspection(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        if self.pending_pick.is_some() || self.recorded_pick.is_some() {
            return Ok(());
        }
        let selecting = self.select_at.is_some();
        let Some(point) = self.select_at.or(self.cursor) else {
            return Ok(());
        };
        if !self.view.contains(point)
            || point[0] < self.view.label_width
            || point[1] < self.view.header_height
        {
            return Ok(());
        }
        let request = PickRequest {
            point,
            revision: self.geometry_revision,
            interaction: self.inspection_revision,
            selecting,
        };
        if self.last_pick != Some(request) {
            let recorded = self.timeline.encode_pick(gpu, encoder, point)?;
            self.recorded_pick = Some((request, recorded));
            self.last_pick = Some(request);
        }
        Ok(())
    }

    /// Encode GPU preparation and a single timeline render pass.
    ///
    /// # Errors
    /// GPU resource preparation or targeted inspection failure.
    pub fn encode(
        &mut self,
        gpu: GpuContext<'_>,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
        mode: OverlayMode,
    ) -> Result<()> {
        trace_scope_if!(mode == OverlayMode::Frame, "Profiler panel");
        self.prepare(gpu, mode)?;
        if self.view.extent.contains(&0) {
            return Ok(());
        }
        {
            let capture = self.capture.clone();
            TraceCapture::encode_gpu(
                (mode == OverlayMode::Frame).then_some(&capture),
                "Profiler GPU preparation",
                encoder,
                |encoder| {
                    if self.uploads_open() {
                        return Ok(());
                    }
                    self.encode_trace_geometry(gpu, encoder)?;
                    self.encode_inspection(gpu, encoder)
                },
            )?;
        }
        if mode == OverlayMode::Frame {
            self.capture.with_gpu_frame(|frame| {
                let timestamp_writes = frame
                    .and_then(|frame| frame.pass_timestamps("Profiler overlay"))
                    .map(GpuPassTimestamps::render);
                self.render_pass(encoder, target, load, timestamp_writes);
            });
        } else {
            self.render_pass(encoder, target, load, None);
        }
        Ok(())
    }

    fn render_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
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
            timestamp_writes,
            ..Default::default()
        });
        self.draw(&mut pass);
    }

    /// Call after submitting the encoder containing the panel. Mapping is
    /// limited to an explicitly requested 48-byte event inspection.
    ///
    /// # Errors
    /// The diagnostic result could not begin mapping.
    pub fn after_submit(&mut self) -> Result<()> {
        if let Some((request, recorded)) = self.recorded_pick.take() {
            self.pending_pick = Some((request, recorded.begin()?));
        }
        Ok(())
    }

    /// Draw chrome, resident bars, generated labels and native control text.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if !self.uploads_open() {
            self.chrome.draw(pass);
            self.timeline.draw(pass);
            self.glyphs.draw(pass);
        }
        self.text.draw(pass);
    }

    /// Candidate interval records and static chrome rectangle count.
    #[must_use = "Use diagnostic candidate counts"]
    pub fn candidate_counts(&self) -> [u32; 2] {
        [self.timeline.candidate_count(), self.chrome.count()]
    }

    /// Compute dispatches submitted to prepare the interval geometry.
    #[must_use = "Use dispatch count to measure command batching"]
    pub fn interval_dispatches(&self) -> usize {
        self.timeline.dispatch_count()
    }

    /// Actual rectangle instances after GPU screen-space reduction.
    #[must_use = "Use the submitted interval instance count"]
    pub fn interval_instances(&self) -> u32 {
        self.timeline.instance_count()
    }
}

const fn scope_color(id: u32) -> u32 {
    const COLORS: [[u8; 4]; 8] = [
        [65, 122, 161, 255],
        [101, 111, 176, 255],
        [40, 128, 116, 255],
        [154, 104, 77, 255],
        [115, 93, 154, 255],
        [88, 125, 84, 255],
        [146, 85, 117, 255],
        [85, 121, 142, 255],
    ];
    u32::from_le_bytes(COLORS[(id.wrapping_mul(0x9e37_79b9) >> 29) as usize])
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
