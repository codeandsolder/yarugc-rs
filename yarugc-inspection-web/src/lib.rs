// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Browser host for the shared Yarugc inspection renderer.

#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
mod controls;
#[cfg(target_arch = "wasm32")]
mod host;
#[cfg(target_arch = "wasm32")]
mod surface;
#[cfg(target_arch = "wasm32")]
pub use browser::*;

#[cfg(target_arch = "wasm32")]
pub use controls::InspectionControls;

#[cfg(target_arch = "wasm32")]
pub use host::{CanvasEvent, InspectionHost};
