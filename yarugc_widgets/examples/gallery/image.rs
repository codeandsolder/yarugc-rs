// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use yarugc_widgets::core::{NewWidget, PropertySet, StyleProperty, Widget};
use yarugc_widgets::layout::AsUnit;
use yarugc_widgets::peniko::{ImageAlphaType, ImageData, ImageFormat};
use yarugc_widgets::properties::ObjectFit;
use yarugc_widgets::properties::types::CrossAxisAlignment;
use yarugc_widgets::widgets::{Flex, Image, Label, SizedBox};

use crate::demo::{CONTENT_GAP, DemoPage, ShellTags, wrap_in_shell};

pub(super) fn make_image_data() -> Result<ImageData, image::ImageError> {
    let image_bytes = include_bytes!("../assets/PicWithAlpha.png");
    let image_data = image::load_from_memory(image_bytes)?.to_rgba8();
    let (width, height) = image_data.dimensions();
    Ok(ImageData {
        data: image_data.to_vec().into(),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width,
        height,
    })
}

pub(super) struct ImageDemo {
    shell: ShellTags,
}

impl ImageDemo {
    pub(super) const fn new(shell: ShellTags) -> Self {
        Self { shell }
    }
}

impl DemoPage for ImageDemo {
    fn name(&self) -> &'static str {
        "Image"
    }

    fn shell_tags(&self) -> ShellTags {
        self.shell
    }

    fn build(&self) -> NewWidget<dyn Widget> {
        let Ok(image_data) = make_image_data() else {
            return wrap_in_shell(
                self.shell,
                Label::new("Failed to decode embedded image")
                    .prepare()
                    .erased(),
            );
        };
        let image =
            NewWidget::new(Image::new(image_data)).with_props(PropertySet::one(ObjectFit::Contain));

        let body = Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_fixed(
                Label::new("An `Image` widget (ObjectFit::Contain).")
                    .with_style(StyleProperty::FontSize(14.0))
                    .prepare(),
            )
            .with_fixed_spacer(CONTENT_GAP)
            .with_fixed(SizedBox::new(image).size(420.px(), 280.px()).prepare());

        wrap_in_shell(self.shell, NewWidget::new(body).erased())
    }
}
