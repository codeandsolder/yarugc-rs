// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;
use yarugc_ui_core::parley::{
    FontContext,
    fontique::{FallbackKey, Script},
};
use yarugc_ui_core::peniko::Blob;

/// Roboto is our current test font.
pub(crate) const ROBOTO: &[u8] = include_bytes!("roboto/Roboto-Regular.ttf");

/// Construct a deterministic font context with the bundled Roboto test font
/// registered as the Latin-script fallback.
#[must_use = "Pass the deterministic font context to the render root."]
pub(crate) fn test_font_context() -> FontContext {
    let mut context = yarugc_ui_core::app::empty_font_context();
    let families = context
        .collection
        .register_fonts(Blob::new(Arc::new(ROBOTO)), None);
    context.collection.append_fallbacks(
        FallbackKey::new(Script::from_bytes(*b"Latn"), None),
        families.iter().map(|(family, _)| *family),
    );
    context
}
