// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! This example uses variable fonts in a touch sensitive digital clock.

#[path = "shared/variable_clock.rs"]
mod app;

fn main() -> anyhow::Result<()> {
    app::run(yarugc_app::EventLoop::with_user_event())
}
