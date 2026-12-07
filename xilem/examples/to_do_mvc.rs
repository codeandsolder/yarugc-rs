// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A to-do-list app, loosely inspired by todomvc.

#[path = "shared/to_do_mvc.rs"]
mod app;

fn main() -> Result<(), xilem::RunError> {
    app::run(xilem::EventLoop::with_user_event())
}
