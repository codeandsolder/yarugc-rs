// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

// After you edit the crate's doc comment, run this command, then check README.md for any missing links
// cargo rdme --workspace-project=yarugc_widgets

#![doc(
    html_logo_url = "https://raw.githubusercontent.com/linebender/xilem/main/docs/assets/masonry-logo.svg"
)]

//! Masonry is a foundational framework for building GUI libraries in Rust.
//!
//! The developers of Masonry are developing [Xilem][], a reactive UI library built on top of Masonry.
//! Masonry's API is geared towards creating GUI libraries; if you are creating an application, we recommend also considering Xilem.
//!
//! Masonry gives you a platform-independent manager, which owns and maintains a widget tree.
//! It also gives you tools to inspect that widget tree at runtime, write unit tests on it, and generally have an easier time debugging and maintaining your app.
//!
//! The framework is not opinionated about what your user-facing abstraction will be: you can implement immediate-mode GUI, the Elm architecture, functional reactive GUI, etc., on top of Masonry.
//!
//! It *is* opinionated about its internals: things like text focus, pointer interactions and accessibility events are often handled in a centralized way.
//!
//! Masonry is built on top of:
//!
//! - [Imaging][imaging] (by default [Vello][vello] and [wgpu][wgpu] for 2D graphics.
//! - [Parley][parley] for the text stack.
//! - [AccessKit][accesskit] for plugging into accessibility APIs.
//!
//! Masonry can be used with any windowing library which allows the window content to be rendered using `wgpu`.
//! There are currently two backends for using Masonry to create operating system windows:
//!
//! - [Masonry Winit][yarugc_winit] for most platforms.
//! - `masonry_android_view` for Android. This can currently be found in the [Android View repository](https://github.com/rust-mobile/android-view),
//!   and is not yet generally usable.
//!
//! <!-- TODO: Document that Masonry is a set of baseline widgets and properties built on Masonry core, which can also be used completely independently -->
//!
//! # Example
//!
//! The to-do-list example looks like this, using Masonry Winit as the backend:
//!
//! ```rust
//! use yarugc_widgets::core::{ErasedAction, NewWidget, PropertySet, Widget, WidgetId, WidgetTag};
//! use yarugc_widgets::dpi::LogicalSize;
//! use yarugc_widgets::layout::Length;
//! use yarugc_widgets::peniko::color::AlphaColor;
//! use yarugc_widgets::properties::Padding;
//! use yarugc_widgets::theme::default_property_set;
//! use yarugc_widgets::widgets::{Button, ButtonPress, Flex, Label, Portal, TextAction, TextArea, TextInput};
//! use yarugc_winit::app::{AppDriver, DriverCtx, NewWindow, WindowId};
//! use yarugc_winit::winit::window::Window;
//!
//! const TEXT_INPUT_TAG: WidgetTag<TextInput> = WidgetTag::named("text-input");
//! const LIST_TAG: WidgetTag<Flex> = WidgetTag::named("list");
//! const WIDGET_SPACING: Length = yarugc_widgets::layout::length!(5.0);
//!
//! struct Driver {
//!     next_task: String,
//!     window_id: WindowId,
//! }
//!
//! impl AppDriver for Driver {
//!     fn on_action(
//!         &mut self,
//!         window_id: WindowId,
//!         ctx: &mut DriverCtx<'_>,
//!         _widget_id: WidgetId,
//!         action: ErasedAction,
//!     ) {
//!         debug_assert_eq!(window_id, self.window_id, "unknown window");
//!
//!         if action.is::<ButtonPress>() {
//!             let Some(render_root) = ctx.render_root(window_id) else { return; };
//!
//!             let _ = render_root.edit_widget_with_tag(TEXT_INPUT_TAG, |mut text_input| {
//!                 let Some(mut text_area) = TextInput::text_mut(&mut text_input) else { return; };
//!                 TextArea::reset_text(&mut text_area, "");
//!             });
//!             let _ = render_root.edit_widget_with_tag(LIST_TAG, |mut list| {
//!                 let child = Label::new(self.next_task.clone()).prepare();
//!                 Flex::add_fixed(&mut list, child);
//!             });
//!         } else if action.is::<TextAction>() {
//!             let action = action.downcast::<TextAction>().unwrap();
//!             match *action {
//!                 TextAction::Changed(new_text) => {
//!                     self.next_task = new_text.clone();
//!                 }
//!                 TextAction::Entered(_) => {}
//!                 TextAction::Cancelled => {}
//!             }
//!         }
//!     }
//! }
//!
//! /// Return initial to-do-list without items.
//! pub fn make_widget_tree() -> NewWidget<impl Widget> {
//!     let text_input = NewWidget::new(
//!         TextInput::new("").with_placeholder("ex: 'Do the dishes', 'File my taxes', ..."),
//!     )
//!     .with_tag(TEXT_INPUT_TAG);
//!     let button = NewWidget::new(Button::with_text("Add task"));
//!
//!     let list = Flex::column()
//!         .with_fixed(
//!             NewWidget::new(Flex::row().with(text_input, 1.0).with_fixed(button))
//!                 .with_props(PropertySet::new().with(Padding::all(WIDGET_SPACING))),
//!         )
//!         .with_spacer(WIDGET_SPACING);
//!
//!     NewWidget::new(Portal::new(NewWidget::new(list).with_tag(LIST_TAG)))
//! }
//!
//! fn main() {
//!     let window_size = LogicalSize::new(400.0, 400.0);
//!     let window_attributes = Window::default_attributes()
//!         .with_title("To-do list")
//!         .with_resizable(true)
//!         .with_min_inner_size(window_size);
//!     let driver = Driver {
//!         next_task: String::new(),
//!         window_id: WindowId::next(),
//!     };
//!     # make_widget_tree();
//!     # return;
//!
//!     let event_loop = yarugc_winit::app::EventLoop::with_user_event()
//!         .build()
//!         .unwrap();
//!     yarugc_winit::app::run_with(
//!         event_loop,
//!         vec![
//!             NewWindow::new_with_id(
//!                 driver.window_id,
//!                 window_attributes,
//!                 make_widget_tree().erased(),
//!             )
//!             .with_base_color(AlphaColor::from_rgb8(2, 6, 23)),
//!         ],
//!         driver,
//!         default_property_set(),
//!         yarugc_winit::app::Backend::VelloHybrid,
//!     )
//!     .unwrap();
//! }
//! ```
//!
//! Running this will open a window that looks like this:
//!
//! ![Screenshot of the to-do-list example][to-do-screenshot]
//!
//! # Feature flags
//!
//! The following crate [feature flags](https://doc.rust-lang.org/cargo/reference/features.html#dependency-features) are available:
//!
//! - `svg`: Enables SVG image widgets. Renderer and window-system selection belongs to the host.
//! - `testing`: Re-exports the test harness from [Masonry Testing][yarugc_ui_testing].
//!
//! # Debugging features
//!
//! Masonry apps currently ship with several debugging features built in:
//!
//! - A rudimentary widget inspector - toggled by the F11 key.
//! - A debug mode painting widget layout rectangles - toggled by the F12 key.
//! - Host-selected tracing via `yarugc_diagnostics` or the host’s own subscriber.
//!
//! Masonry Core does not install a subscriber. Native hosts can opt into `yarugc_winit/diagnostics` or `yarugc_winit/tracy`.
//!
//! [yarugc_winit]: https://crates.io/crates/yarugc_winit
//! [Xilem]: https://github.com/linebender/xilem/tree/main/xilem
//! [yarugc_ui_testing]: https://docs.rs/yarugc_ui_testing/latest/yarugc_ui_testing/
//! [vello]: https://crates.io/crates/vello
//! [wgpu]: https://crates.io/crates/wgpu
#![cfg_attr(
    not(docsrs),
    doc = "\n**Warning: This documentation is meant to be read on docs.rs. Screenshots may fail to load otherwise.**\n\n"
)]
// Screenshot generated in the unit test for the `to_do_list` example.
#![doc = concat!(
    "[to-do-screenshot]: ",
    include_doc_path::include_doc_path!("screenshots/example_to_do_list_initial.png")
)]
//!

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

// TODO - re-add #[doc(hidden)]
pub mod doc;

#[cfg(test)]
mod tests;

// Containers share the same registered child replacement and access contract.
macro_rules! child_accessors {
    ($field:ident, $setter:ident, $getter:ident, erased) => {
        /// Replaces the child widget with a new one.
        pub fn $setter(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            child: $crate::core::NewWidget<impl $crate::core::Widget + ?Sized>,
        ) {
            this.ctx
                .replace_child(&mut this.widget.$field, child.erased().into_pod());
        }

        /// Returns a mutable handle to a registered child of the requested type.
        pub fn $getter<'t, W: $crate::core::Widget + $crate::core::FromDynWidget + ?Sized>(
            this: &'t mut $crate::core::WidgetMut<'_, Self>,
        ) -> Option<$crate::core::WidgetMut<'t, W>> {
            this.ctx.get_mut(this.widget.$field.id())
        }
    };
    ($field:ident, $setter:ident, $getter:ident, $ty:ty) => {
        /// Replaces the child widget with a new one.
        pub fn $setter(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            child: $crate::core::NewWidget<$ty>,
        ) {
            this.ctx
                .replace_child(&mut this.widget.$field, child.into_pod());
        }

        /// Returns a mutable handle to the child if registered.
        pub fn $getter<'t>(
            this: &'t mut $crate::core::WidgetMut<'_, Self>,
        ) -> Option<$crate::core::WidgetMut<'t, $ty>> {
            this.ctx.get_mut(this.widget.$field.id())
        }
    };
}

// Optional child hosts share insertion, replacement, clearing and typed lookup.
macro_rules! optional_child_accessors {
    ($field:ident, $setter:ident, $clear:ident, $getter:ident) => {
        /// Inserts or replaces the optional child widget.
        pub fn $setter(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            child: $crate::core::NewWidget<impl $crate::core::Widget + ?Sized>,
        ) {
            this.ctx
                .replace_optional_child(&mut this.widget.$field, Some(child.erased().into_pod()));
        }

        /// Removes the child widget, if present.
        pub fn $clear(this: &mut $crate::core::WidgetMut<'_, Self>) {
            this.ctx
                .replace_optional_child(&mut this.widget.$field, None);
        }

        /// Returns a mutable handle to the registered child of the requested type.
        pub fn $getter<'t, W: $crate::core::Widget + $crate::core::FromDynWidget + ?Sized>(
            this: &'t mut $crate::core::WidgetMut<'_, Self>,
        ) -> Option<$crate::core::WidgetMut<'t, W>> {
            this.ctx.get_mut(this.widget.$field.as_ref()?.id())
        }
    };
}

// Delegate the public collection interface to one structural editing policy.
macro_rules! collection_methods {
    ($params:ty) => {
        fn len(&self) -> usize {
            super::collection::len(self)
        }

        fn is_empty(&self) -> bool {
            self.len() == 0
        }

        fn get_mut<'t, W: $crate::core::Widget + $crate::core::FromDynWidget + ?Sized>(
            this: &'t mut $crate::core::WidgetMut<'_, Self>,
            idx: usize,
        ) -> Option<$crate::core::WidgetMut<'t, W>> {
            super::collection::get_mut(this, idx)
        }

        fn add(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            child: $crate::core::NewWidget<impl $crate::core::Widget + ?Sized>,
            params: impl Into<$params>,
        ) {
            let slot = <Self as super::collection::SlotCollection>::make_slot(child, params.into());
            super::collection::append(this, slot);
        }

        fn insert(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            idx: usize,
            child: $crate::core::NewWidget<impl $crate::core::Widget + ?Sized>,
            params: impl Into<$params>,
        ) -> Result<(), $crate::core::CollectionError> {
            super::collection::insert(this, idx, || {
                <Self as super::collection::SlotCollection>::make_slot(child, params.into())
            })
        }

        fn set(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            idx: usize,
            child: $crate::core::NewWidget<impl $crate::core::Widget + ?Sized>,
            params: impl Into<$params>,
        ) -> Result<(), $crate::core::CollectionError> {
            super::collection::replace(this, idx, || {
                <Self as super::collection::SlotCollection>::make_slot(child, params.into())
            })
        }

        fn swap(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            a: usize,
            b: usize,
        ) -> Result<(), $crate::core::CollectionError> {
            super::collection::swap(this, a, b)
        }

        fn remove(
            this: &mut $crate::core::WidgetMut<'_, Self>,
            idx: usize,
        ) -> Result<(), $crate::core::CollectionError> {
            super::collection::remove(this, idx)
        }

        fn clear(this: &mut $crate::core::WidgetMut<'_, Self>) {
            super::collection::clear(this);
        }
    };
}

macro_rules! label_text_accessors {
    () => {
        /// Sets the text. The allocation is explicit in the `ArcStr` argument.
        pub fn set_text(this: &mut WidgetMut<'_, Self>, new_text: ArcStr) {
            if let Some(mut child) = Self::label_mut(this) {
                Label::set_text(&mut child, new_text);
            }
        }

        /// Returns a mutable handle to the registered label.
        pub fn label_mut<'t>(this: &'t mut WidgetMut<'_, Self>) -> Option<WidgetMut<'t, Label>> {
            this.ctx.get_mut(this.widget.label.id())
        }
    };
}

// Validate before modifying a collection or converting its input.
const fn check_slot(index: usize, len: usize) -> Result<(), core::CollectionError> {
    if index < len {
        Ok(())
    } else {
        Err(core::CollectionError::OutOfBounds { index, len })
    }
}

const fn check_insert_slot(index: usize, len: usize) -> Result<(), core::CollectionError> {
    if index <= len {
        Ok(())
    } else {
        Err(core::CollectionError::OutOfBounds { index, len })
    }
}

// Both indices must be valid before either slot can change.
fn swap_slots<T>(slots: &mut [T], a: usize, b: usize) -> Result<(), core::CollectionError> {
    check_slot(a, slots.len())?;
    check_slot(b, slots.len())?;
    slots.swap(a, b);
    Ok(())
}

// Layout coordinates are f64 by design; huge child counts may be rounded.
#[expect(
    clippy::cast_precision_loss,
    reason = "Layout coordinates use floating-point logical pixels, not exact integer counts."
)]
const fn layout_count(count: usize) -> f64 {
    count as f64
}

pub mod layers;
pub mod properties;
pub mod theme;
pub mod widgets;

pub use accesskit;
pub use parley::{Alignment as TextAlign, AlignmentOptions as TextAlignOptions};
#[cfg(feature = "svg")]
pub use resvg::usvg;
pub use yarugc_ui_core::imaging;
pub use yarugc_ui_core::palette;
pub use yarugc_ui_core::{app, core, dpi, kurbo, layout, parley, peniko, ui_events, util};
#[cfg(any(feature = "testing", test))]
pub use yarugc_ui_testing as testing;
