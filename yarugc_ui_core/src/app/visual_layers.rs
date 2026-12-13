// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use kurbo::{Affine, Rect};

use crate::core::WidgetId;
use crate::imaging::record::{Scene, ValidateError, replay_transformed};
use crate::imaging::render::RenderSource;
use crate::imaging::{PaintSink, Painter};
use peniko::Color;

/// Snapshot of Masonry's current visual layers in painter order.
///
/// This is the semantic paint output of Masonry, shared by every host.
#[derive(Debug)]
pub struct VisualLayerPlan {
    /// Layers in painter order, back to front.
    pub layers: Vec<VisualLayer>,
}

/// A single visual layer in Masonry's paint output.
///
/// The retained scene is stored in layer-local coordinates. Apply [`transform`](Self::transform)
/// to composite it into window space. The root layer uses the identity transform.
#[derive(Debug)]
pub struct VisualLayer {
    /// The visual content represented by this layer.
    pub kind: VisualLayerKind,
    /// Transform from layer-local space to window space.
    pub transform: Affine,
    /// The widget that requested this layer boundary.
    pub widget_id: WidgetId,
}

/// The content represented by a visual layer.
#[derive(Debug)]
pub enum VisualLayerKind {
    /// Retained Masonry scene content in layer-local coordinates.
    Scene(Scene),
    /// A placeholder for externally realized content.
    ///
    /// The `bounds` are expressed in layer-local coordinates and should be transformed
    /// by the layer's [`VisualLayer::transform`] into window space.
    External {
        /// Placeholder bounds in layer-local coordinates.
        bounds: Rect,
    },
}

/// A placeholder that must be realized by a host compositor rather than dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnresolvedExternalLayer {
    /// Widget whose external content has not been supplied.
    pub widget_id: WidgetId,
}

impl core::fmt::Display for UnresolvedExternalLayer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "external layer for widget {} requires host composition",
            self.widget_id
        )
    }
}

impl core::error::Error for UnresolvedExternalLayer {}

/// Visual layers and physical geometry recorded at the same root rewrite boundary.
///
/// A host chooses its retained target from this extent, then flattens the layers
/// using the recorded DPI rather than reading a possibly changed root.
#[derive(Debug)]
pub struct RootFrame {
    pub(crate) layers: VisualLayerPlan,
    pub(crate) extent: [u32; 2],
    pub(crate) scale_factor: f64,
}

impl RootFrame {
    /// Physical extent of the recorded layout.
    #[must_use = "Allocate the render target for this extent."]
    pub const fn extent(&self) -> [u32; 2] {
        self.extent
    }

    /// Retained paint output for hosts that resolve external layers themselves.
    #[must_use = "Use the recorded layers."]
    pub const fn layers(&self) -> &VisualLayerPlan {
        &self.layers
    }

    /// Flatten the recorded layout into a single target at its physical DPI.
    ///
    /// # Errors
    /// An external layer still requires host composition.
    pub fn prepare(&self, background: Color) -> Result<PreparedFrame<'_>, UnresolvedExternalLayer> {
        PreparedFrame::new(
            self.extent,
            background,
            Affine::scale(self.scale_factor),
            &self.layers,
        )
    }
}

/// A borrowed, validated-for-flattening frame source shared by all rasterizers.
///
/// The host supplies the physical extent, background and window-to-target transform.
/// Scene transforms remain in painter order; no intermediate scene or overlay list
/// is allocated. External content must be resolved by a compositor instead.
#[derive(Clone, Copy, Debug)]
pub struct PreparedFrame<'a> {
    extent: [u32; 2],
    background: Color,
    transform: Affine,
    plan: &'a VisualLayerPlan,
}

impl<'a> PreparedFrame<'a> {
    /// Prepare a single-target render source.
    /// # Errors
    /// Returns the first unresolved external layer in painter order.
    pub fn new(
        extent: [u32; 2],
        background: Color,
        transform: Affine,
        plan: &'a VisualLayerPlan,
    ) -> Result<Self, UnresolvedExternalLayer> {
        if let Some(layer) = plan
            .layers
            .iter()
            .find(|layer| matches!(layer.kind, VisualLayerKind::External { .. }))
        {
            return Err(UnresolvedExternalLayer {
                widget_id: layer.widget_id,
            });
        }
        Ok(Self {
            extent,
            background,
            transform,
            plan,
        })
    }

    /// Physical dimensions of the target.
    #[must_use = "Use the frame's physical extent."]
    pub const fn extent(&self) -> [u32; 2] {
        self.extent
    }
}

impl RenderSource for PreparedFrame<'_> {
    fn validate(&self) -> Result<(), ValidateError> {
        for layer in &self.plan.layers {
            if let VisualLayerKind::Scene(scene) = &layer.kind {
                scene.validate()?;
            }
        }
        Ok(())
    }

    fn paint_into(&mut self, sink: &mut dyn PaintSink) {
        let [width, height] = self.extent.map(f64::from);
        Painter::new(sink).fill_rect(Rect::new(0.0, 0.0, width, height), self.background);
        for layer in &self.plan.layers {
            // Construction rejects external layers and the plan is immutably borrowed.
            if let VisualLayerKind::Scene(scene) = &layer.kind {
                replay_transformed(scene, sink, self.transform * layer.transform);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled_scene(rect: Rect, color: Color) -> Scene {
        let mut scene = Scene::new();
        Painter::new(&mut scene).fill_rect(rect, color);
        scene
    }

    #[test]
    fn frame_replays_all_scenes_in_painter_order_with_the_host_transform() {
        let first = filled_scene(Rect::new(0.0, 0.0, 10.0, 10.0), Color::from_rgb8(255, 0, 0));
        let second = filled_scene(Rect::new(0.0, 0.0, 4.0, 4.0), Color::from_rgb8(0, 0, 255));
        let first_transform = Affine::translate((1.0, 2.0));
        let second_transform = Affine::translate((20.0, 5.0));
        let plan = VisualLayerPlan {
            layers: vec![
                VisualLayer {
                    kind: VisualLayerKind::Scene(first.clone()),
                    transform: first_transform,
                    widget_id: WidgetId::next(),
                },
                VisualLayer {
                    kind: VisualLayerKind::Scene(second.clone()),
                    transform: second_transform,
                    widget_id: WidgetId::next(),
                },
            ],
        };
        let transform = Affine::translate((3.0, 4.0)) * Affine::scale(2.0);
        let background = Color::from_rgb8(10, 20, 30);
        let mut frame = PreparedFrame::new([64, 32], background, transform, &plan).unwrap();
        frame.validate().unwrap();
        let mut actual = Scene::new();
        frame.paint_into(&mut actual);
        let mut expected = Scene::new();
        Painter::new(&mut expected).fill_rect(Rect::new(0.0, 0.0, 64.0, 32.0), background);
        replay_transformed(&first, &mut expected, transform * first_transform);
        replay_transformed(&second, &mut expected, transform * second_transform);
        assert_eq!(
            actual, expected,
            "all render sources preserve exact transformed painter order"
        );
    }

    #[test]
    fn flattening_never_silently_omits_external_content() {
        let id = WidgetId::next();
        let plan = VisualLayerPlan {
            layers: vec![VisualLayer {
                kind: VisualLayerKind::External {
                    bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
                },
                transform: Affine::IDENTITY,
                widget_id: id,
            }],
        };
        let error =
            PreparedFrame::new([64, 32], Color::TRANSPARENT, Affine::IDENTITY, &plan).unwrap_err();
        assert_eq!(
            error.widget_id, id,
            "the error identifies the unresolved producer"
        );
    }
}
