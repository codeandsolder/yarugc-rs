// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A simple calculator example

#[path = "shared/calc.rs"]
mod app;

fn main() -> Result<(), yarugc_app::RunError> {
    app::run(yarugc_app::EventLoop::with_user_event())
}
