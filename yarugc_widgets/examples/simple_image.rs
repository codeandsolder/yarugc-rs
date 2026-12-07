// Copyright 2020 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! This showcase demonstrates how to use the image widget and its
//! properties. You can change the parameters in the GUI to see how
//! everything behaves.

// On Windows platform, don't show a console when opening the app.
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[cfg(not(test))]
use yarugc_widgets::core::{ErasedAction, WidgetId};
use yarugc_widgets::core::{NewWidget, PropertySet};
#[cfg(not(test))]
use yarugc_widgets::dpi::LogicalSize;
use yarugc_widgets::peniko::ImageFormat;
use yarugc_widgets::peniko::{ImageAlphaType, ImageData};
use yarugc_widgets::properties::ObjectFit;
#[cfg(not(test))]
use yarugc_widgets::theme::default_property_set;
use yarugc_widgets::widgets::Image;
#[cfg(not(test))]
use yarugc_winit::app::{AppDriver, DriverCtx, NewWindow, WindowId};
#[cfg(not(test))]
use yarugc_winit::winit::window::Window;

#[cfg(not(test))]
struct Driver;

#[cfg(not(test))]
impl AppDriver for Driver {
    fn on_action(
        &mut self,
        _window_id: WindowId,
        _ctx: &mut DriverCtx<'_>,
        _widget_id: WidgetId,
        _action: ErasedAction,
    ) {
    }
}

/// Return an image with hardcoded data
/// Creates the image displayed by this example.
/// # Errors
/// Returns a decode error if the embedded image cannot be decoded.
pub fn make_image() -> Result<NewWidget<Image>, image::ImageError> {
    let image_bytes = include_bytes!("./assets/PicWithAlpha.png");
    let image_data = image::load_from_memory(image_bytes)?.to_rgba8();
    let (width, height) = image_data.dimensions();
    let png_data = ImageData {
        data: image_data.to_vec().into(),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width,
        height,
    };

    Ok(NewWidget::new(Image::new(png_data)).with_props(PropertySet::one(ObjectFit::Contain)))
}

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let window_size = LogicalSize::new(650.0, 450.0);
    let window_attributes = Window::default_attributes()
        .with_title("Simple image example")
        .with_min_inner_size(window_size)
        .with_max_inner_size(window_size);

    yarugc_winit::app::run(
        vec![NewWindow::new(window_attributes, make_image()?.erased())],
        Driver,
        default_property_set(),
        yarugc_winit::app::Backend::VelloHybrid,
    )?;
    Ok(())
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use yarugc_ui_testing::{TestHarness, TestHarnessParams, assert_render_snapshot};
    use yarugc_widgets::theme::default_property_set;

    use super::*;

    #[test]
    fn screenshot_test() {
        // The way that the anti-aliasing/bilinear filtering lines up in this test
        // makes the output image surprisingly large.
        let test_params =
            TestHarnessParams::default().with_max_screenshot_size(16 * TestHarnessParams::KIBIBYTE);

        let mut harness =
            TestHarness::create_with(default_property_set(), make_image().unwrap(), test_params);
        assert_render_snapshot!(harness, "example_simple_image_initial");
    }
}
