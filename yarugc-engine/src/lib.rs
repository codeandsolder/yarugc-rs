// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared GPU-first simulation and presentation runtime.
//!
//! The native work scheduler coordinates terrain, scatter, simulation forecasts
//! and optional replay without giving each subsystem a separate worker pool.

#[cfg(not(target_arch = "wasm32"))]
pub mod compute;
