// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use crate::kurbo::{Axis, Point};
use crate::layout::{LenReq, Length};

/// Resolves the inline width for horizontal text measurement.
/// Horizontal measurement ignores the cross constraint, whereas vertical
/// measurement uses it when available. Without wrapping the width is unbounded.
pub(super) fn measure_max_advance(
    word_wrap: bool,
    axis: Axis,
    len_req: LenReq,
    cross_length: Option<Length>,
) -> Option<f32> {
    if !word_wrap {
        return None;
    }
    let width = if axis == Axis::Horizontal {
        match len_req {
            LenReq::Min => Some(Length::ZERO),
            LenReq::Max => None,
            LenReq::Fit(space) => Some(space),
        }
    } else {
        match len_req {
            LenReq::Min => cross_length.or(Some(Length::ZERO)),
            LenReq::Max | LenReq::Fit(_) => cross_length,
        }
    };
    width.map(|value| parley_width(value.get()))
}

// Parley stores text geometry in f32. Preserve the finite width domain even
// when an otherwise valid logical length exceeds single-precision range.
#[expect(
    clippy::cast_possible_truncation,
    reason = "Parley widths use f32; saturate the nonnegative logical extent before rounding"
)]
pub(super) fn parley_width(width: f64) -> f32 {
    width.max(0.0).min(f64::from(f32::MAX)) as f32
}

// Reject invalid transformed pointers before dispatching selection operations.
// Finite positions beyond the text engine's numeric range still represent
// dragging outside the text, so retain their direction and saturate.
#[expect(
    clippy::cast_possible_truncation,
    reason = "Parley pointer positions use finite single-precision coordinates"
)]
pub(super) fn parley_point(point: Point) -> Option<(f32, f32)> {
    if !point.is_finite() {
        return None;
    }
    let limit = f64::from(f32::MAX);
    Some((
        point.x.clamp(-limit, limit) as f32,
        point.y.clamp(-limit, limit) as f32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_widths_remain_finite_at_the_backend_boundary() {
        assert_eq!(
            parley_width(f64::MAX).to_bits(),
            f32::MAX.to_bits(),
            "oversized logical width saturates"
        );
        assert_eq!(
            parley_width(123.25).to_bits(),
            123.25_f32.to_bits(),
            "ordinary widths retain precision"
        );
        assert_eq!(
            parley_width(0.0).to_bits(),
            0.0_f32.to_bits(),
            "zero width remains zero"
        );
        assert_eq!(
            measure_max_advance(
                true,
                Axis::Horizontal,
                LenReq::Fit(Length::px(f64::MAX)),
                None
            ),
            Some(f32::MAX),
            "measurement and layout use the same finite width boundary"
        );
        assert_eq!(
            measure_max_advance(
                false,
                Axis::Horizontal,
                LenReq::Fit(Length::px(f64::MAX)),
                None
            ),
            None,
            "unwrapped text remains unbounded"
        );
    }

    #[test]
    fn text_selection_rejects_nonfinite_positions() {
        assert_eq!(
            parley_point(Point::new(f64::NAN, 1.0)),
            None,
            "NaN cannot reach selection"
        );
        assert_eq!(
            parley_point(Point::new(1.0, f64::INFINITY)),
            None,
            "infinite coordinates cannot reach selection"
        );
        assert_eq!(
            parley_point(Point::new(-f64::MAX, f64::MAX)),
            Some((-f32::MAX, f32::MAX)),
            "finite out-of-range coordinates preserve direction"
        );
        assert_eq!(
            parley_point(Point::new(1.25, -2.5)),
            Some((1.25, -2.5)),
            "ordinary pointer coordinates retain their signs"
        );
    }
}
