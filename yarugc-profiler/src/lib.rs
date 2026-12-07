// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Native profiler panel and host-owned secondary window.
//!
//! Capture and clocks live in the engine; the panel and native event routing
//! are deliberately independent of the application being profiled.

pub(crate) mod chrome;
mod panel;
mod uploads;
pub(crate) mod view;
mod window;

pub use panel::{OverlayMode, PanelOptions, ProfilerPanel};
pub use view::{LaneKey, TraceView};
pub use window::{ProfilerWindow, WindowAction, WindowTarget};
pub use yarugc_engine::trace;
