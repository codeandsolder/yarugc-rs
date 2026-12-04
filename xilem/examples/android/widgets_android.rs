// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A widget gallery for Xilem/Masonry.

#[cfg(target_os = "android")]
#[path = "../shared/widgets.rs"]
mod app;
#[cfg(target_os = "android")]
mod entry;
