// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Shows driving a Xilem application from a pre-existing Winit event loop.
//! Currently, this supports running as its own window alongside an existing application, or
//! accessing raw events from winit.
//! Support for more custom embeddings would be welcome, but needs more design work

use winit::application::ApplicationHandler;
use winit::event::ElementState;
use winit::keyboard::{KeyCode, PhysicalKey};
use yarugc_app::RunError;
use yarugc_app::style::Style;
use yarugc_app::view::{Label, button, flex_row, label, sized_box};
use yarugc_app::{EventLoop, NativeApp, WidgetView, WindowOptions};
use yarugc_widgets::layout::AsUnit;
use yarugc_widgets::properties::types::{CrossAxisAlignment, MainAxisAlignment};
use yarugc_widgets::theme::default_property_set;
use yarugc_winit::app::{AppDriver, NativeUserEvent};

/// A component to make a bigger than usual button.
fn big_button<F: Fn(&mut i32) + Send + Sync + 'static>(
    label: impl Into<Label>,
    callback: F,
) -> impl WidgetView<i32> {
    sized_box(button(label.into(), callback)).dims(40.px())
}

fn app_logic(data: &mut i32) -> impl WidgetView<i32> + use<> {
    flex_row((
        big_button("-", |data| {
            *data -= 1;
        }),
        label(format!("count: {data}")).text_size(32.),
        big_button("+", |data| {
            *data += 1;
        }),
    ))
    .cross_axis_alignment(CrossAxisAlignment::Center)
    .main_axis_alignment(MainAxisAlignment::Center)
}

/// An application not managed by `NativeApp`, but which wishes to embed the retained UI.
struct ExternalApp {
    native_app_state: yarugc_winit::app::NativeAppState,
    app_driver: Box<dyn AppDriver>,
}

impl ApplicationHandler<NativeUserEvent> for ExternalApp {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        self.native_app_state
            .handle_resumed(event_loop, &mut *self.app_driver);
    }

    fn suspended(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        self.native_app_state.handle_suspended(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        self.native_app_state.handle_window_event(
            event_loop,
            window_id,
            &event,
            self.app_driver.as_mut(),
        );
    }

    fn user_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        event: NativeUserEvent,
    ) {
        self.native_app_state
            .handle_user_event(event_loop, event, self.app_driver.as_mut());
    }
    fn device_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        // Handle Escape directly in the external event loop.
        if let winit::event::DeviceEvent::Key(key) = event
            && key.state == ElementState::Pressed
            && key.physical_key == PhysicalKey::Code(KeyCode::Escape)
        {
            event_loop.exit();
        }
    }
}

fn main() -> Result<(), RunError> {
    let window_size = winit::dpi::LogicalSize::new(800.0, 800.0);
    let window_options = WindowOptions::new("External event loop").with_min_inner_size(window_size);

    let yarugc_app = NativeApp::new_simple(0, app_logic, window_options);

    let event_loop = EventLoop::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    let (driver, windows) = yarugc_app
        .into_driver_and_windows(move |event| proxy.send_event(event).map_err(|err| err.0));
    let native_app_state = yarugc_winit::app::NativeAppState::new(
        event_loop.create_proxy(),
        event_loop.owned_display_handle(),
        windows,
        default_property_set(),
        yarugc_app::Backend::VelloHybrid,
    )?;

    let mut app = ExternalApp {
        native_app_state,
        app_driver: Box::new(driver),
    };
    Ok(event_loop.run_app(&mut app)?)
}
