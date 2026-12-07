// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::iter::Once;
use std::sync::Arc;

use winit::error::EventLoopError;
use yarugc_widgets::core::DefaultProperties;
use yarugc_widgets::peniko::{Blob, Color};
use yarugc_widgets::theme::{BACKGROUND_COLOR, default_property_set};
use yarugc_winit::app::{
    Backend, EventLoopBuilder, NativeAppState, NativeUserEvent, NewWindow, WindowId,
};

use crate::core::map_state;
use crate::window_options::WindowCallbacks;
use crate::{ViewDriver, WidgetView, WindowOptions, WindowView};

/// Error during application startup or execution.
#[derive(Debug)]
pub enum RunError {
    /// The window event loop could not be started or run.
    EventLoop(EventLoopError),
    /// The native host could not initialize or run.
    Host(yarugc_winit::app::RunError),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EventLoop(err) => err.fmt(f),
            Self::Host(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EventLoop(err) => Some(err),
            Self::Host(err) => Some(err),
        }
    }
}

impl From<EventLoopError> for RunError {
    fn from(err: EventLoopError) -> Self {
        Self::EventLoop(err)
    }
}

impl From<yarugc_winit::app::RunError> for RunError {
    fn from(err: yarugc_winit::app::RunError) -> Self {
        Self::Host(err)
    }
}

pub(crate) type StartCallback = Box<dyn FnOnce(&mut NativeAppState)>;

// TODO - Rename to `AppLauncher` or something.

/// Runtime builder.
#[must_use = "A native app does nothing unless run."]
pub struct NativeApp<State, Logic> {
    state: State,
    logic: Logic,
    default_properties: Option<DefaultProperties>,
    default_base_color: Color,
    backend: Backend,
    // Font data to include in loading.
    fonts: Vec<Blob<u8>>,
    // Callback invoked once on startup, after windows creation.
    on_start: Option<StartCallback>,
}

impl<State, Logic> std::fmt::Debug for NativeApp<State, Logic> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeApp")
            .field("state_type", &std::any::type_name::<State>())
            .field("logic_type", &std::any::type_name::<Logic>())
            .field("has_default_properties", &self.default_properties.is_some())
            .field("default_base_color", &self.default_base_color)
            .field("backend", &self.backend)
            .field("font_count", &self.fonts.len())
            .field("has_start_callback", &self.on_start.is_some())
            .finish_non_exhaustive()
    }
}

/// State type used by [`NativeApp::new_simple`].
pub struct ExitOnClose<S> {
    state: S,
    running: bool,
}

impl<S> std::fmt::Debug for ExitOnClose<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExitOnClose")
            .field("state_type", &std::any::type_name::<S>())
            .field("running", &self.running)
            .finish_non_exhaustive()
    }
}

impl<S> AppState for ExitOnClose<S> {
    fn keep_running(&self) -> bool {
        self.running
    }
}

impl<State>
    NativeApp<
        ExitOnClose<State>,
        Box<dyn FnMut(&mut ExitOnClose<State>) -> Once<WindowView<ExitOnClose<State>>>>,
    >
{
    /// Create an app builder for a single window app with fixed window attributes
    /// that exits once the window is closed.
    ///
    /// If you want to have multiple windows or change e.g. the window title depending
    /// on the state you should instead use [`NativeApp::new`] (which this function wraps).
    pub fn new_simple<View>(
        state: State,
        mut logic: impl FnMut(&mut State) -> View + 'static,
        window_options: WindowOptions<State>,
    ) -> Self
    where
        View: WidgetView<State>,
    {
        let window_id = WindowId::next();
        let callbacks = Arc::new(window_options.callbacks);
        NativeApp::new_inner(
            ExitOnClose {
                state,
                running: true,
            },
            Box::new(move |ExitOnClose { state, .. }| {
                let callbacks = callbacks.clone();
                let on_close = move |wrapper: &mut ExitOnClose<_>| {
                    wrapper.running = false;
                    if let Some(on_close) = &callbacks.on_close {
                        on_close(&mut wrapper.state);
                    }
                };
                std::iter::once(
                    crate::window(
                        window_id,
                        String::new(),
                        map_state(logic(state), |wrapper: &mut ExitOnClose<_>| {
                            &mut wrapper.state
                        }),
                    )
                    .with_options(|_| WindowOptions {
                        reactive: window_options.reactive.clone(),
                        diagnostics: window_options.diagnostics,
                        initial: window_options.initial.clone(),
                        callbacks: WindowCallbacks {
                            on_close: Some(Box::new(on_close)),
                        },
                    }),
                )
            }),
        )
    }
}

/// The trait [`NativeApp::new`] expects to be implemented for the state.
///
/// [`NativeApp::new_simple`] does not use this trait implementation.
pub trait AppState {
    /// Returns whether the application should keep running or exit.
    ///
    /// Checked after every state mutation (actions, close requests, etc.).
    fn keep_running(&self) -> bool;
}

impl<State, Logic, WindowIter> NativeApp<State, Logic>
where
    State: AppState + 'static,
    Logic: FnMut(&mut State) -> WindowIter + 'static,
    WindowIter: Iterator<Item = WindowView<State>>,
{
    /// Initialize the builder state for your app with an app logic function that returns a window iterator.
    pub fn new(state: State, logic: Logic) -> Self
    where
        State: AppState,
    {
        Self::new_inner(state, logic)
    }

    fn new_inner(state: State, logic: Logic) -> Self {
        Self {
            state,
            logic,
            default_properties: None,
            default_base_color: BACKGROUND_COLOR,
            backend: Backend::VelloHybrid,
            fonts: Vec::new(),
            on_start: None,
        }
    }

    /// Load a font when this `NativeApp` is run.
    ///
    /// This is an interim API whilst font lifecycles are determined.
    pub fn with_font(mut self, data: impl Into<Blob<u8>>) -> Self {
        self.fonts.push(data.into());
        self
    }

    // TODO: Find better ways to customize default property set.
    /// Sets default properties of widget tree.
    pub fn with_default_properties(mut self, default_properties: DefaultProperties) -> Self {
        self.default_properties = Some(default_properties);
        self
    }

    // TODO: Find better ways to customize default base color.
    /// Sets default base color of windows.
    pub const fn with_default_base_color(mut self, default_base_color: Color) -> Self {
        self.default_base_color = default_base_color;
        self
    }

    /// Select the renderer used by the native window host. Defaults to Vello.
    /// The chosen backend must be enabled by its corresponding Cargo feature.
    pub const fn with_render_backend(mut self, backend: Backend) -> Self {
        self.backend = backend;
        self
    }

    /// Registers a callback to be called once the application has started
    pub fn with_on_start(mut self, callback: impl FnOnce(&mut NativeAppState) + 'static) -> Self {
        self.on_start = Some(Box::new(callback));
        self
    }

    /// Run app with custom window attributes.
    ///
    /// # Errors
    /// Returns an error if the event loop cannot be created or run.
    pub fn run_in(mut self, mut event_loop: EventLoopBuilder) -> Result<(), RunError> {
        let event_loop = event_loop.build()?;
        let proxy = event_loop.create_proxy();
        let default_properties = self
            .default_properties
            .take()
            .unwrap_or_else(default_property_set);
        let backend = self.backend;
        let (driver, windows) =
            self.into_driver_and_windows(move |event| proxy.send_event(event).map_err(|err| err.0));
        Ok(yarugc_winit::app::run_with(
            event_loop,
            windows,
            driver,
            default_properties,
            backend,
        )?)
    }

    /// Builds the [`ViewDriver`] and the initial windows.
    ///
    /// The given event sink function sends the given event to the event loop
    /// and returns the given event as an error in case the event loop is stopped.
    ///
    /// The application owns any asynchronous execution runtime.
    pub fn into_driver_and_windows(
        self,
        proxy: impl Fn(NativeUserEvent) -> Result<(), NativeUserEvent> + Send + Sync + 'static,
    ) -> (ViewDriver<State, Logic>, Vec<NewWindow>) {
        ViewDriver::new(
            self.state,
            self.logic,
            proxy,
            self.default_base_color,
            self.fonts,
            self.on_start,
        )
    }
}
