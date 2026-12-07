// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A stopwatch to display elapsed time.

#[cfg(target_os = "android")]
#[path = "../shared/stopwatch.rs"]
mod app;
#[cfg(target_os = "android")]
mod entry;
