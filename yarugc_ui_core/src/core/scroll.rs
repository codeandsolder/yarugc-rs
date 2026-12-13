// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared logical scroll conversion for native and browser input.

use kurbo::{Size, Vec2};
use ui_events::ScrollDelta;

/// Standard retained-widget line displacement in logical pixels.
///
/// Keyboard and accessibility line commands use the same distance as wheel
/// line deltas. Controls with a different interaction policy may select
/// their own line size.
pub const WIDGET_SCROLL_LINE: f64 = 120.;

/// Resolve physical-pixel, line and page input into logical content motion.
///
/// Positive Y moves content downward, not the viewport downward through
/// content. Hosts normalize platform wheel direction before dispatch.
/// The caller provides logical line/page extents, which are independent of
/// DPI; physical pixel deltas alone are divided by the destination scale.
#[derive(Clone, Copy, Debug)]
pub struct ScrollPolicy {
    line: Vec2,
    page: Size,
}

impl ScrollPolicy {
    /// Select logical displacement per line and page, independently by axis.
    #[must_use = "Use this policy to resolve scroll input."]
    pub const fn new(line: Vec2, page: Size) -> Self {
        Self { line, page }
    }

    /// The standard retained-widget line policy and the visible content size.
    #[must_use = "Use this policy to resolve widget scroll input."]
    pub const fn widget(page: Size) -> Self {
        Self::new(Vec2::new(WIDGET_SCROLL_LINE, WIDGET_SCROLL_LINE), page)
    }

    /// Resolve a scroll delta at the target's scale.
    ///
    /// Invalid scales, nonfinite input and overflowed results are rejected
    /// before reaching layout, camera or widget state.
    #[must_use = "Ignore an invalid scroll delta."]
    pub fn logical(self, delta: ScrollDelta, scale: f64) -> Option<Vec2> {
        if !scale.is_finite() || scale <= 0. {
            return None;
        }
        let displacement = match delta {
            ScrollDelta::PixelDelta(point) => Vec2::new(point.x / scale, point.y / scale),
            ScrollDelta::LineDelta(x, y) => {
                Vec2::new(f64::from(x) * self.line.x, f64::from(y) * self.line.y)
            }
            ScrollDelta::PageDelta(x, y) => Vec2::new(
                f64::from(x) * self.page.width,
                f64::from(y) * self.page.height,
            ),
        };
        displacement.is_finite().then_some(displacement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dpi::PhysicalPosition;

    #[test]
    fn line_page_and_pixel_units_agree_at_different_scales() {
        let policy = ScrollPolicy::widget(Size::new(300., 240.));
        for scale in [0.5, 1., 1.5, 2., 4.] {
            assert_eq!(
                policy.logical(ScrollDelta::LineDelta(-1., 2.), scale),
                Some(Vec2::new(-120., 240.))
            );
            assert_eq!(
                policy
                    .logical(ScrollDelta::PageDelta(-0.4, 1.), scale)
                    .map(|p| p.y),
                Some(240.)
            );
            assert_eq!(
                policy.logical(
                    ScrollDelta::PixelDelta(PhysicalPosition::new(-120. * scale, 240. * scale)),
                    scale
                ),
                Some(Vec2::new(-120., 240.))
            );
        }
        let custom = ScrollPolicy::new(Vec2::new(16., 40.), Size::new(100., 80.));
        assert_eq!(
            custom.logical(ScrollDelta::LineDelta(2., -2.), 3.),
            Some(Vec2::new(32., -80.))
        );
        assert_eq!(
            custom.logical(ScrollDelta::PageDelta(0.5, -0.5), 3.),
            Some(Vec2::new(50., -40.))
        );
    }

    #[test]
    fn invalid_or_overflowed_motion_is_rejected_without_affecting_valid_units() {
        let policy = ScrollPolicy::widget(Size::new(300., 240.));
        for scale in [0., -1., f64::NAN, f64::INFINITY] {
            assert!(
                policy
                    .logical(ScrollDelta::LineDelta(0., 1.), scale)
                    .is_none()
            );
        }
        for delta in [
            ScrollDelta::LineDelta(f32::NAN, 1.),
            ScrollDelta::PageDelta(0., f32::INFINITY),
            ScrollDelta::PixelDelta(PhysicalPosition::new(0., f64::INFINITY)),
            ScrollDelta::PixelDelta(PhysicalPosition::new(f64::MAX, 1.)),
        ] {
            assert!(policy.logical(delta, 0.5).is_none());
        }
        let huge = ScrollPolicy::new(Vec2::new(f64::MAX, 1.), Size::new(300., 240.));
        assert!(huge.logical(ScrollDelta::LineDelta(2., 0.), 1.).is_none());
        assert_eq!(
            huge.logical(ScrollDelta::PageDelta(1., -1.), 1.),
            Some(Vec2::new(300., -240.)),
            "unused line policy must not affect a page event"
        );
    }
}
