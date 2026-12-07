// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! This example uses variable fonts in a touch sensitive digital clock.

#[cfg(target_os = "android")]
#[path = "../shared/variable_clock.rs"]
mod app;
#[cfg(target_os = "android")]
mod entry;
