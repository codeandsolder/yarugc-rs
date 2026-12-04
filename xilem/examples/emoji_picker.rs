// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A simple emoji picker.

#[path = "shared/emoji_picker.rs"]
mod app;

fn main() -> Result<(), xilem::RunError> {
    app::run(xilem::EventLoop::with_user_event())
}
