// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A to-do-list app, loosely inspired by todomvc.

#[cfg(target_os = "android")]
#[path = "../shared/to_do_mvc.rs"]
mod app;
#[cfg(target_os = "android")]
mod entry;
