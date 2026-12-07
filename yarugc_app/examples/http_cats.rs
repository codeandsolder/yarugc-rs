// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! An example demonstrating the use of Async web requests in Xilem to access the <https://http.cat/> API.
//! This also demonstrates image loading.

#[path = "shared/http_cats.rs"]
mod app;

fn main() -> anyhow::Result<()> {
    app::run(yarugc_app::EventLoop::with_user_event())
}
