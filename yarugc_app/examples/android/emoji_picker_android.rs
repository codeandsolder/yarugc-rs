// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A simple emoji picker.

#[cfg(target_os = "android")]
#[path = "../shared/emoji_picker.rs"]
mod app;
#[cfg(target_os = "android")]
mod entry;
