// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A stopwatch to display elapsed time.

#[path = "shared/stopwatch.rs"]
mod app;

fn main() -> anyhow::Result<()> {
    app::run(yarugc_app::EventLoop::with_user_event())
}
