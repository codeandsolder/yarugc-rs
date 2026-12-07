// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A simple calculator example

#[cfg(target_os = "android")]
#[path = "../shared/calc.rs"]
mod app;
#[cfg(target_os = "android")]
mod entry;
