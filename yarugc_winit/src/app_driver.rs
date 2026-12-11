// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::fmt::Debug;
use std::hash::Hash;
use std::num::NonZeroU64;
use yarugc_ui_core::util::IdAllocator;
use yarugc_upload::device_health::{DeviceFailure, DeviceHealth};

use tracing::field::DisplayValue;
use winit::event_loop::ActiveEventLoop;
use yarugc_ui_core::app::RenderRoot;
use yarugc_ui_core::core::{ErasedAction, WidgetId};

use crate::app::NativeAppState;
use crate::event_loop_runner::{NewWindow, Window, WindowCreationError};

/// A unique and persistent identifier for a window.
///
/// [`NativeAppState`] internally maps these to winit window ids ([`winit::window::WindowId`]).
/// Applications should only use this struct and not be concerned with the winit window ids.
/// The identifier remains stable while the window is suspended and resumed.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct WindowId(pub(crate) NonZeroU64);

impl WindowId {
    /// Allocate a new, unique `WindowId`.
    pub fn next() -> Self {
        static WINDOW_ID_COUNTER: IdAllocator = IdAllocator::new();
        Self(WINDOW_ID_COUNTER.allocate())
    }

    /// A serialized representation of the `WindowId` for debugging purposes.
    #[must_use = "Use the identifier in a trace."]
    pub fn trace(self) -> DisplayValue<NonZeroU64> {
        tracing::field::display(self.0)
    }
}

/// Identity of a GPU device incarnation, unique for the process lifetime.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct GpuDeviceId(pub(crate) NonZeroU64);

impl GpuDeviceId {
    pub(crate) fn next() -> Self {
        static DEVICE_ID_COUNTER: IdAllocator = IdAllocator::new();
        Self(DEVICE_ID_COUNTER.allocate())
    }
}

/// Context for the [`AppDriver`] trait.
#[derive(Debug)]
pub struct DriverCtx<'a> {
    state: &'a mut NativeAppState,
    event_loop: &'a ActiveEventLoop,
}

impl<'a> DriverCtx<'a> {
    pub(crate) const fn new(
        state: &'a mut NativeAppState,
        event_loop: &'a ActiveEventLoop,
    ) -> Self {
        Self { state, event_loop }
    }
}

/// Access to Masonry's WGPU device state.
///
/// This is provided via [`AppDriver::on_wgpu_ready`] so applications can create GPU resources
/// (textures, pipelines, etc.) using the same `Device`/`Queue` as Masonry.
#[derive(Debug)]
pub struct WgpuContext<'a> {
    /// Stable identity of this device incarnation.
    pub id: GpuDeviceId,
    /// The WGPU instance used by Masonry.
    pub instance: &'a wgpu::Instance,
    /// The WGPU adapter used to create the device.
    pub adapter: &'a wgpu::Adapter,
    /// The shared WGPU device.
    pub device: &'a wgpu::Device,
    /// The shared WGPU queue.
    pub queue: &'a wgpu::Queue,
    /// Health of this exact device incarnation, shared with secondary consumers.
    pub health: &'a DeviceHealth,
}

/// Strategy for selecting `wgpu::Limits` when requesting the WGPU device.
#[derive(Clone, Debug, Default)]
pub enum WgpuLimits {
    /// Use `wgpu::Limits::default()`.
    #[default]
    Default,
    /// Use `adapter.limits()` (maximum supported by the selected adapter).
    Adapter,
    /// Use the provided limits.
    Custom(Box<wgpu::Limits>),
}

/// A trait for defining how your app interacts with the Masonry widget tree.
///
/// When launching your app with [`crate::app::run`], you need to provide
/// a type that implements this trait.
pub trait AppDriver {
    /// A hook which will be executed when a widget emits an `action`.
    ///
    /// This action is type-erased, and the type of action emitted will depend on.
    /// Each widget should document which types of action it might emit.
    fn on_action(
        &mut self,
        window_id: WindowId,
        ctx: &mut DriverCtx<'_>,
        widget_id: WidgetId,
        action: ErasedAction,
    );

    /// A hook which will be executed for async actions sent outside the widget tree.
    ///
    /// This is called when the winit event loop gets a [`NativeUserEvent::AsyncAction`] event.
    ///
    /// [`NativeUserEvent::AsyncAction`]: crate::app::NativeUserEvent::AsyncAction
    fn on_async_action(
        &mut self,
        _window_id: WindowId,
        _ctx: &mut DriverCtx<'_>,
        _action: ErasedAction,
    ) {
    }

    /// Called exactly once, after the first resume and initial window setup.
    ///
    /// This is also called if the application starts without any windows.
    fn on_start(&mut self, _state: &mut NativeAppState) {}

    /// Called once for every successfully created window, before its first
    /// frame or any queued actions are delivered to the driver.
    fn on_window_created(&mut self, _window_id: WindowId, _window: &mut Window) {}

    /// Called when a queued window could not be created after resuming.
    ///
    /// Immediate creation failures are returned directly by the creation method.
    fn on_window_creation_failed(&mut self, _window_id: WindowId, _error: &WindowCreationError) {}

    /// A hook called when a user has requested to close a window.
    fn on_close_requested(&mut self, _window_id: WindowId, ctx: &mut DriverCtx<'_>) {
        ctx.exit();
    }

    /// Called before first use of each WGPU device.
    ///
    /// This also runs when a lost device has been replaced. Applications must
    /// recreate device-specific resources for the supplied device and queue.
    fn on_wgpu_ready(&mut self, _wgpu: &WgpuContext<'_>) {}

    /// Called once when a previously announced GPU device is lost.
    /// Release application-owned resources associated with this identity.
    fn on_wgpu_lost(&mut self, _id: GpuDeviceId, _failure: &DeviceFailure) {}
}

impl DriverCtx<'_> {
    // TODO - Add method to create timer

    /// Access the render root of a live window, if present.
    pub fn render_root(&mut self, window_id: WindowId) -> Option<&mut RenderRoot> {
        Some(&mut self.window(window_id)?.render_root)
    }

    /// Access the state of a live window, if present.
    pub fn window(&mut self, window_id: WindowId) -> Option<&mut Window> {
        self.state.window_mut(window_id)
    }

    /// Creates a new window, or queues it while suspended.
    ///
    /// # Errors
    /// Returns an error for a duplicate identifier or platform window creation failure.
    pub fn create_window(&mut self, new_window: NewWindow) -> Result<(), WindowCreationError> {
        self.state.create_window(self.event_loop, new_window)
    }

    /// Closes a live or queued window. Returns whether the window existed.
    pub fn close_window(&mut self, window_id: WindowId) -> bool {
        self.state.close_window(window_id)
    }

    /// Exits the application (stops the event loop).
    pub const fn exit(&mut self) {
        self.state.exit = true;
    }
}
