// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

#![recursion_limit = "256"]

//! Shared GPU-first simulation and presentation runtime.
//!
//! The native work scheduler coordinates terrain, scatter, simulation forecasts
//! and optional replay without giving each subsystem a separate worker pool.

#[cfg(not(target_arch = "wasm32"))]
pub mod compute;

mod kernel;

/// Aligned GPU buffer uploads and resident immutable geometry prefixes.
pub mod buffer;

pub(crate) mod bvh;
/// Shared adapter selection and device capability negotiation.
pub use yarugc_upload::device;
/// Resident indexed geometry and indirect cluster visibility.
pub mod geometry;
/// Selectable engineering inspection geometry.
pub mod inspection;

/// GPU queue admission and asynchronous completion.
pub mod gpu_work;
/// Scene resolution and GPU reconstruction, independent of UI extent.
pub mod graphics;
pub mod primitive;
pub mod raster_statistics;
/// Queue-ordered readback and staging-buffer mapping.
pub mod readback;
/// Scene render attachments and presentation geometry.
pub mod scene;
/// Bounded GPU timestamp queries and asynchronous sample collection.
pub mod timing;
/// Direct native GPU trace recording.
#[cfg(not(target_arch = "wasm32"))]
pub mod trace;

/// Resident regional terrain, mesh contacts and physical simulation.
pub mod terrain;

// Use the runtime-owned versions wherever terrain and vegetation types cross
// the engine boundary; consumers do not need independent Git pins.
pub use i_love_proland;
pub use planetmap;

/// Shared GPU vegetation rendering and residency.
#[cfg(feature = "vegetation-gpu")]
pub mod vegetation;

/// Central host GPU uploads and traffic accounting.
pub use yarugc_upload as upload;
