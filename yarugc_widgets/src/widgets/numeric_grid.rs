// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared floating-point arithmetic for numeric controls.

mod binary;

use binary::BinaryMagnitude;
use num_traits::ToPrimitive;

/// Above this limit, grid indices cannot reliably retain fractional offsets.
pub(super) const EXACT_GRID_LIMIT: f64 = 4_503_599_627_370_496.0;

// All integral indices through 2^53 can be represented exactly in f64.
const EXACT_INTEGER_LIMIT: u64 = 1 << 53;

/// Add a scaled step, rounding the displacement separately for ordinary
/// decimal UI steps (such as -1 + 1000 * 0.001). If the displacement alone
/// overflows, use FMA to retain representable cancellation with the base.
pub(super) fn step_sum(base: f64, step: f64, index: f64) -> f64 {
    let displacement = index * step;
    if displacement.is_finite() {
        base + displacement
    } else {
        index.mul_add(step, base)
    }
}

// A signed count is also used in pointer-distance calculations, where
// rounding to the available floating-point precision is intentional.
#[expect(
    clippy::cast_precision_loss,
    reason = "Pointer distances use f64 and small integral step indices are exact."
)]
pub(super) const fn ticks_as_float(ticks: i64) -> f64 {
    ticks as f64
}

/// Add an integral number of steps without losing low bits of large counts.
///
/// Ordinary indices retain separate displacement rounding for decimal UI
/// steps. Beyond the exact integer range, round the exact product-plus-base
/// instead, so cancellation does not erase the low bits of the count.
pub(super) fn integral_step_sum(base: f64, step: f64, count: i64) -> f64 {
    if count.unsigned_abs() <= EXACT_INTEGER_LIMIT {
        return step_sum(base, step, ticks_as_float(count));
    }
    let displacement = BinaryMagnitude::of(step).multiply(count.unsigned_abs());
    let origin = BinaryMagnitude::of(base);
    let negative = count.is_negative();
    let (magnitude, exponent, negative) =
        displacement.sum(origin, negative, base.is_sign_negative());
    magnitude.round(exponent, negative)
}

/// Count steps to reach an upper bound, saturating at the integer limit.
///
/// Keep ordinary rounded decimal-grid indices consistent with `step_sum`.
/// Large indices use the exact binary difference and divisor instead of a
/// binary64 quotient that cannot distinguish adjacent integer counts.
pub(super) fn integral_step_count(base: f64, target: f64, step: f64) -> u64 {
    if target <= base {
        return 0;
    }
    let index = grid_index(base, target, step);
    // A positive exact quotient may underflow to zero, but still needs a step.
    if index == 0.0 {
        return 1;
    }
    if index < EXACT_GRID_LIMIT * 2.0 {
        return index.ceil().to_u64().unwrap_or(u64::MAX);
    }
    let (difference, exponent, negative) = BinaryMagnitude::of(target).sum(
        BinaryMagnitude::of(base),
        target.is_sign_negative(),
        !base.is_sign_negative(),
    );
    if negative {
        return 0;
    }
    difference.ceil_div(exponent, BinaryMagnitude::of(step))
}

/// Fractional grid index, including finite endpoints whose difference overflows.
///
/// Halving the operands first preserves the index in that case.
pub(super) fn grid_index(base: f64, target: f64, step: f64) -> f64 {
    let delta = target - base;
    if delta.is_finite() {
        delta / step
    } else {
        base.mul_add(-0.5, target * 0.5) / (step * 0.5)
    }
}

// Use a signed centered remainder rather than rem_euclid: a tiny negative
// residue must not be rounded to an entire positive interval.
const fn centered_remainder(value: f64, step: f64) -> f64 {
    let residue = value % step;
    let complement = step - residue.abs();
    if residue.abs() > complement {
        -complement.copysign(residue)
    } else {
        residue
    }
}

/// Signed distance from the nearest grid point, anchored at base.
///
/// On an exact midpoint the larger grid value wins. Center the residues
/// before subtracting so the difference cannot overflow even for huge
/// intervals. Retain the rounding residual during wraparound, where two
/// phases close to opposite ends of the interval can nearly cancel.
pub(super) const fn grid_phase(base: f64, target: f64, step: f64) -> f64 {
    let a = centered_remainder(target, step);
    let b = -centered_remainder(base, step);
    // FastTwoSum with the larger magnitude first. The exact sum is hi + lo.
    let (large, small) = if a.abs() >= b.abs() { (a, b) } else { (b, a) };
    let hi = large + small;
    let lo = small - (hi - large);
    let magnitude = hi.abs();
    let complement = step - magnitude;
    if hi > 0.0 && magnitude >= complement && (magnitude > complement || lo >= 0.0) {
        (hi - step) + lo
    } else if hi < 0.0 && magnitude >= complement && (magnitude > complement || lo < 0.0) {
        (hi + step) + lo
    } else {
        hi
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_integral_step_sum_preserves_low_count_bits() {
        let boundary = 9_007_199_254_740_992.0;
        let count = (1_i64 << 53) + 1;
        let two63 = 9_223_372_036_854_775_808.0;
        assert_eq!(integral_step_sum(-boundary, 1.0, count), 1.0);
        assert_eq!(integral_step_sum(boundary, 1.0, -count), -1.0);
        assert_eq!(integral_step_sum(-two63, 1.0, i64::MAX), -1.0);
        assert_eq!(integral_step_sum(two63, 1.0, i64::MIN + 1), 1.0);
        assert_eq!(integral_step_sum(two63, 1.0, i64::MIN), 0.0);
        assert_eq!(integral_step_sum(-1.0, 0.001, 1000), 0.0);
    }

    #[test]
    fn exact_integral_step_sum_retains_tie_direction_and_subnormal_cancellation() {
        let tiny = f64::from_bits(1);
        let boundary = 9_007_199_254_740_992.0_f64;
        let count = (1_i64 << 53) + 1;
        for (base, expected) in [
            (0.0, boundary),
            (tiny, boundary.next_up()),
            (-tiny, boundary),
        ] {
            assert_eq!(
                integral_step_sum(base, 1.0, count).to_bits(),
                expected.to_bits()
            );
            assert_eq!(
                integral_step_sum(-base, 1.0, -count).to_bits(),
                (-expected).to_bits()
            );
        }
        let base = -boundary * tiny;
        assert_eq!(
            integral_step_sum(base, tiny, count).to_bits(),
            tiny.to_bits()
        );
        let step = 2.0_f64.powi(961);
        let expected = 1023.0 * step;
        assert_eq!(integral_step_sum(-f64::MAX, step, i64::MAX), expected);
        assert_eq!(integral_step_sum(f64::MAX, step, -i64::MAX), -expected);
        assert_eq!(integral_step_sum(0.0, step, i64::MAX), f64::INFINITY);
    }

    #[test]
    fn exact_integral_step_count_resolves_full_width_bounds() {
        let boundary = 9_007_199_254_740_992.0;
        let two63 = 9_223_372_036_854_775_808.0_f64;
        let tiny = f64::from_bits(1);
        for (base, target, step, expected) in [
            (-1.0, boundary, 1.0, (1_u64 << 53) + 1),
            (-tiny, boundary, 1.0, (1_u64 << 53) + 1),
            (tiny, boundary, 1.0, 1_u64 << 53),
            (-1.0, two63, 1.0, (1_u64 << 63) + 1),
            (-two63, two63, 1.0, u64::MAX),
            (-two63, two63.next_down(), 1.0, u64::MAX - 1023),
            (0.0, tiny, f64::MAX, 1),
            (0.0, 0.0, tiny, 0),
            (0.0, 7.0, 0.7, 10),
        ] {
            assert_eq!(integral_step_count(base, target, step), expected);
        }
    }

    #[test]
    fn relative_grid_phase_preserves_cancellation_and_midpoints() {
        let tiny = f64::from_bits(1);
        let base = -9_007_199_254_740_992.0;
        assert_eq!(grid_phase(base, -tiny, 1.0).to_bits(), (-tiny).to_bits());
        assert_eq!(grid_phase(base, tiny, 1.0).to_bits(), tiny.to_bits());
        assert_eq!(grid_phase(base, 0.5, 1.0), -0.5);
        assert_eq!(grid_phase(base, -0.5, 1.0), -0.5);
        assert_eq!(
            grid_phase(-0.5, 0.5_f64.next_down(), 1.0),
            -2.0_f64.powi(-54)
        );
        assert_eq!(
            grid_phase(0.5, -0.5_f64.next_down(), 1.0),
            2.0_f64.powi(-54)
        );
        assert_eq!(grid_phase(-0.5, 0.5, 1.0), 0.0);
    }

    #[test]
    fn relative_grid_phase_is_finite_for_full_float_domain() {
        let tiny = f64::from_bits(1);
        for step in [tiny, 3.0 * tiny, 0.25, 1.0, f64::MAX] {
            for base in [-f64::MAX, -0.5, -tiny, 0.0, tiny, 0.5, f64::MAX] {
                for target in [-f64::MAX, -0.5, -tiny, 0.0, tiny, 0.5, f64::MAX] {
                    let phase = grid_phase(base, target, step);
                    assert!(phase.is_finite());
                    assert!(phase.abs() <= step - phase.abs());
                    assert_eq!(grid_phase(base, base, step), 0.0);
                }
            }
        }
        assert_eq!(grid_index(-f64::MAX, f64::MAX, f64::MAX), 2.0);
    }
}
