// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A widget gallery for Xilem/Masonry.

#[path = "shared/widgets.rs"]
mod app;

fn main() -> Result<(), xilem::RunError> {
    app::run(xilem::EventLoop::with_user_event())
}
