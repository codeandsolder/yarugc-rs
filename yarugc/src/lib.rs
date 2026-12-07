// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Host-owned GPU surfaces and retained window composition.
//!
//! No surface, adapter selection, event loop, or presentation is owned by this crate.
//! The host chooses and enables an imaging backend. The optional
//! `readouts` feature selects the shared Hybrid glyph atlas for fixed-cell layers.

mod compositor;
mod geometry;
/// Scene resolution and GPU reconstruction, independent of UI extent.
pub mod graphics;
mod input;
#[cfg(feature = "readouts")]
mod readout;
mod window;

pub use compositor::{Composition, CompositionError, Compositor, Layer, Surface};
pub use geometry::{Placement, SlotGeometry};
pub use input::{InputRouter, PlacedWindow};
#[cfg(feature = "readouts")]
pub use readout::{
    GpuGlyphCell, GpuTextBatch, GpuTextOutput, ReadoutBatch, ReadoutError, ReadoutRasterStats,
    ReadoutRenderer, ReadoutSlot, ReadoutStyle, TextRunBatch,
};
pub use window::{CachedWindow, Refresh, RefreshError};
pub use yarugc_imaging as imaging;
pub use yarugc_imaging::AlphaMode;
pub use yarugc_ui_core as ui;
#[cfg(feature = "settings")]
pub use yarugc_widgets as widgets;

/// Native, themeable settings views and host-owned settings state.
#[cfg(feature = "settings")]
pub mod settings;
