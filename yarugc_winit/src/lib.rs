// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

// After you edit the crate's doc comment, run this command, then check README.md for any missing links
// cargo rdme --workspace-project=yarugc_winit

#![doc(
    html_logo_url = "https://raw.githubusercontent.com/linebender/xilem/main/docs/assets/masonry-logo.svg"
)]

//! This is the [Winit][winit] backend for the [Masonry][] GUI framework.
//!
//! See [Masonry's documentation][] for more details, examples and resources.
//!
//! # Example
//!
//! ```rust
//! use yarugc_widgets::core::{ErasedAction, NewWidget, Widget, WidgetId, WidgetPod};
//! use yarugc_widgets::dpi::LogicalSize;
//! use yarugc_widgets::theme::default_property_set;
//! use yarugc_winit::app::{AppDriver, DriverCtx, NewWindow, WindowId};
//! use yarugc_winit::winit::window::Window;
//!
//! struct Driver {
//!     // ...
//! }
//!
//! impl AppDriver for Driver {
//!     fn on_action(
//!         &mut self,
//!         window_id: WindowId,
//!         ctx: &mut DriverCtx<'_>,
//!         widget_id: WidgetId,
//!         action: ErasedAction,
//!     ) {
//!         // ...
//!     }
//! }
//!
//! fn main() {
//!     let main_widget = {
//!         // ...
//!         # yarugc_widgets::widgets::Label::new("hello")
//!     };
//!
//!     let window_size = LogicalSize::new(400.0, 400.0);
//!     let window_attributes = Window::default_attributes()
//!         .with_title("My Masonry App")
//!         .with_resizable(true)
//!         .with_min_inner_size(window_size);
//!
//!     let driver = Driver {
//!         // ...
//!     };
//!     # return;
//!     let event_loop = yarugc_winit::app::EventLoop::with_user_event()
//!         .build()
//!         .unwrap();
//!     yarugc_winit::app::run_with(
//!         event_loop,
//!         vec![NewWindow::new(
//!             window_attributes,
//!             NewWidget::new(main_widget).erased(),
//!         )],
//!         driver,
//!         default_property_set(),
//!         yarugc_winit::app::Backend::VelloHybrid,
//!     )
//!     .unwrap();
//! }
//! ```
//!
//! (See the Masonry documentation for more detailed examples.)
//!
//! [Masonry's documentation]: https://docs.rs/yarugc_widgets
//! [Masonry]: https://crates.io/crates/yarugc_widgets

// LINEBENDER LINT SET - lib.rs - v3
// See https://linebender.org/wiki/canonical-lints/
// These lints shouldn't apply to examples or tests.
#![cfg_attr(not(test), deny(unused_crate_dependencies))]
// These lints shouldn't apply to examples.
#![deny(clippy::print_stdout, clippy::print_stderr)]
// Targeting e.g. 32-bit means structs containing usize can give false positives for 64-bit.
#![cfg_attr(target_pointer_width = "64", deny(clippy::trivially_copy_pass_by_ref))]
// END LINEBENDER LINT SET
#![cfg_attr(docsrs, feature(doc_cfg))]

mod app_driver;
mod clipboard;
mod convert_winit_event;
mod event_loop_runner;
mod vello_util;

pub use winit;

/// Types needed for running a Masonry app.
pub mod app {
    pub use super::app_driver::{AppDriver, DriverCtx, GpuDeviceId, WgpuContext, WindowId};
    pub use super::event_loop_runner::{
        DecorationMode, EventLoop, EventLoopBuilder, EventLoopProxy, NativeAppState,
        NativeUserEvent, NewWindow, RunError, Window, WindowCreationError, run, run_with,
    };
    pub use yarugc_imaging::texture_render::Backend;
    pub use yarugc_upload::device::{DeviceRequest, LimitPolicy, OptionalCapability};
    pub use yarugc_upload::device_health::{DeviceFailure, DeviceHealth};

    pub(crate) use super::convert_winit_event::{ui_resize_direction_to_winit, winit_ime_to_ui};
}
