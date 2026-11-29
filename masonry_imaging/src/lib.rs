// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

#![doc(
    html_logo_url = "https://raw.githubusercontent.com/linebender/xilem/main/docs/assets/masonry-logo.svg"
)]
//! Imaging helpers owned by Masonry.
//!
//! `masonry_imaging` owns the bridge between Masonry paint output and concrete imaging backends.
//!
//! - selecting explicitly enabled GPU rendering backends without owning their device
//! - exposing host-neutral texture rendering helpers for writing into caller-provided WGPU
//!   targets
//!
//! This crate does not own window integration, surfaces, or compositor policy.
//!
//! # Feature flags
//!
//! No rendering backend is enabled by default. Hosts opt into the implementations they use.
//!
//! - `imaging_vello`: Enables Vello texture rendering on native and browser WebGPU.
//! - `imaging_vello_hybrid`: Enables Vello Hybrid texture rendering on native and browser WebGPU.
//! - `imaging_skia`: Enables native Skia texture rendering.

// LINEBENDER LINT SET - lib.rs - v3
// See https://linebender.org/wiki/canonical-lints/
#![cfg_attr(not(test), deny(unused_crate_dependencies))]
#![deny(clippy::print_stdout, clippy::print_stderr)]
#![cfg_attr(target_pointer_width = "64", deny(clippy::trivially_copy_pass_by_ref))]
// END LINEBENDER LINT SET
#![cfg_attr(docsrs, feature(doc_cfg))]

/// Host-neutral texture rendering helpers for texture-capable backends.
pub mod texture_render;

#[cfg(feature = "imaging_vello_hybrid")]
pub use imaging_vello_hybrid::{
    GlyphAtlasStats, OutlineGlyphStyle, PrepareOutlineGlyphsError, PreparedOutlineGlyphs,
};

/// Alpha representation of a GPU texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaMode {
    /// RGB already multiplied by alpha.
    Premultiplied,
    /// RGB independent of alpha.
    Straight,
}
