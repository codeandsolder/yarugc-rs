// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Host-owned GPU surfaces and retained window composition.
//!
//! No surface, adapter selection, event loop, or presentation is owned by this crate.
//! The host chooses and enables an imaging backend. The optional
//! `readouts` feature selects the shared Hybrid glyph atlas for fixed-cell layers.

#[cfg(feature = "action-panel")]
mod action_panel;
mod compositor;
#[cfg(feature = "action-panel")]
pub use action_panel::{ActionPanel, PanelContent, PanelLine, PanelSlider};
mod geometry;
mod input;
#[cfg(feature = "readouts")]
mod readout;
mod window;

#[cfg(feature = "inspection")]
pub mod inspection;

#[cfg(all(feature = "web-input", target_arch = "wasm32"))]
pub use yarugc_web_input as web_input;

pub use compositor::{Composition, CompositionCache, CompositionError, Compositor, Layer, Surface};
pub use geometry::{Placement, SlotGeometry};
pub use input::{InputRouter, PlacedWindow, PointerDispatch};
#[cfg(feature = "readouts")]
pub use readout::{
    GpuGlyphCell, GpuTextBatch, GpuTextOutput, ReadoutBatch, ReadoutError, ReadoutRasterStats,
    ReadoutRenderer, ReadoutSlot, ReadoutStyle, TextRunBatch,
};
pub use window::{CachedWindow, Refresh, RefreshError};
pub use yarugc_imaging as imaging;
pub use yarugc_imaging::AlphaMode;
pub use yarugc_ui_core as ui;
#[cfg(any(feature = "settings", feature = "action-panel"))]
pub use yarugc_widgets as widgets;

/// Native, themeable settings views and host-owned settings state.
#[cfg(feature = "settings")]
pub mod settings;

/// Central host GPU uploads and traffic accounting.
pub use yarugc_upload as upload;
