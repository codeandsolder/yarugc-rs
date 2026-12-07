// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Host-owned GPU surfaces and retained window composition.
//!
//! No surface, adapter selection, event loop, or presentation is owned by this crate.
//! The host chooses and enables a Masonry imaging backend. The optional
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
#[cfg(feature = "settings")]
pub use masonry;
pub use masonry_core;
pub use masonry_imaging;
pub use masonry_imaging::AlphaMode;
#[cfg(feature = "readouts")]
pub use readout::{
    GpuGlyphCell, GpuTextBatch, GpuTextOutput, ReadoutBatch, ReadoutError, ReadoutRasterStats,
    ReadoutRenderer, ReadoutSlot, ReadoutStyle, TextRunBatch,
};
pub use window::{CachedWindow, Refresh, RefreshError};

/// Native, themeable settings views and host-owned settings state.
#[cfg(feature = "settings")]
pub mod settings;
