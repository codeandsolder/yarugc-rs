// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! A playground used in the development for new Xilem Masonry features.

#[path = "shared/mason.rs"]
mod app;

fn main() -> anyhow::Result<()> {
    app::run(yarugc_app::EventLoop::with_user_event())
}
