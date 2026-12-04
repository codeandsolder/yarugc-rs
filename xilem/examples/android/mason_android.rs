// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A playground used in the development for new Xilem Masonry features.

#[cfg(target_os = "android")]
#[path = "../shared/mason.rs"]
mod app;
#[cfg(target_os = "android")]
mod entry;
