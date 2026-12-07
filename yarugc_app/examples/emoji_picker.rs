// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A simple emoji picker.

#[path = "shared/emoji_picker.rs"]
mod app;

fn main() -> Result<(), yarugc_app::RunError> {
    app::run(yarugc_app::EventLoop::with_user_event())
}
