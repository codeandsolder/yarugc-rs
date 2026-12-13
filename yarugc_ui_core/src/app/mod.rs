// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Types needed for running a Masonry app.

mod layer_stack;
mod render_root;
mod visual_layers;

pub use crate::passes::{PassTracing, TracePass};
pub use render_root::{
    RenderDiagnostics, RenderRoot, RenderRootOptions, RenderRootSignal, WindowSizePolicy,
    empty_font_context,
};
pub use visual_layers::{
    PreparedFrame, RootFrame, UnresolvedExternalLayer, VisualLayer, VisualLayerKind,
    VisualLayerPlan,
};

pub(crate) use render_root::{
    LayerCommand, MutateCallback, PointerCapture, PointerPress, RenderRootState,
};
