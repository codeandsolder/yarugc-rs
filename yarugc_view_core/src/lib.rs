// Copyright 2022 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

// After you edit the crate's doc comment, run this command, then check README.md for any missing links
// cargo rdme --workspace-project=yarugc_view_core

//! Xilem Core provides primitives which are used by [Xilem][] (a cross-platform GUI toolkit) and [Xilem Web][] (a web frontend framework).
//! If you are using Xilem, [its documentation][yarugc_app docs] will probably be more helpful for you. <!-- TODO: In the long-term, we probably also need a book? -->
//!
//! Xilem apps will interact with some of the functions from this crate, particularly fundamental views such as [`memoize`][] and [`lens`][].
//! Xilem apps which use custom widgets (and therefore must implement custom views), will implement the [`View`][] trait.
//!
//! If you wish to implement the Xilem pattern in a different domain (such as for a terminal user interface), this crate can be used to do so.
//! Though, while Xilem Core should be able to support all kinds of domains, the crate prioritizes the ergonomics for users of Xilem.
//!
//! # Hot reloading
//!
//! Xilem Core does not currently include infrastructure to enable hot reloading, but this is planned.
//! The current proposal would split the application into two processes:
//!
//!  - The app process, which contains the app state and create the views, which would be extremely lightweight and can be recompiled and restarted quickly.
//!  - The display process, which contains the widgets and would be long-lived, updating to match the new state of the view tree provided by the app process.
//!
//! # Quickstart
//!
//! <!-- TODO? -->
//!
//! # `no_std` support
//!
//! Xilem Core supports running with `#![no_std]`, but does require [`alloc`][] to be available.
//!
//! [Xilem]: https://crates.io/crates/yarugc_app
//! [Xilem Web]: https://crates.io/crates/yarugc_dom
//! [yarugc_app docs]: https://docs.rs/yarugc_app/latest/yarugc_app/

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
#![forbid(unsafe_code)]
#![no_std]

extern crate alloc;

pub use anymore;

mod debug;
mod element;
mod element_splice;
mod environment;
mod message;
mod message_context;
mod message_proxy;
mod view;
mod view_ctx;
mod view_sequence;

// TODO - Make views (and view_sequences?) pub.
mod view_sequences;
mod views;

pub use self::element::{AnyElement, Mut, NoElement, SuperElement, ViewElement};
pub use self::element_splice::{AppendVec, ElementSplice, NoElements};
pub use self::environment::{
    Environment, Provides, Rebuild, Resource, ResourceActionMapper, WithContext,
    on_action_with_context, provides, with_context,
};
pub use self::message::{DynMessage, MessageResult, SendMessage};
pub use self::message_context::MessageCtx;
pub use self::message_proxy::{MessageProxy, ProxyError, RawProxy};
pub use self::view::{View, ViewMarker};
pub use self::view_ctx::{RouteGeneration, ViewId, ViewPathTracker};
pub use self::view_sequence::{Count, ViewSequence};
pub use self::view_sequences::{ResetOnKey, WithoutElements, reset_on_key, without_elements};
pub use self::views::{
    ActionMapper, CancelTask, Fork, Lens, MapMessage, MapState, Memoize, MessageMapper, OrphanView,
    RunOnce, TaskLifetime, TaskView, fork, frozen, lens, map_action, map_message_result, map_state,
    memoize, one_of, run_once, run_once_raw, task_view,
};

// TODO - Remove this re-export and rewrite code importing it
pub use self::views::AnyView;

pub mod docs;

/// Concrete retained states used by the built-in views and view sequences.
///
/// These names are available to extension authors composing custom lifecycle
/// implementations. Construct the states through the associated build methods,
/// not by manually initializing their private routing and lifecycle fields.
pub mod state {
    pub use crate::environment::{ProvidesState, WithContextState};
    pub use crate::view_sequences::{OptionSeqState, ResetOnKeyState, VecViewState};
    pub use crate::views::{AnyViewState, MemoizeState, SharedViewState, one_of::OneOfState};
}
