// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared floating-point arithmetic for numeric controls.

/// Above this limit, grid indices cannot reliably retain fractional offsets.
pub(super) const EXACT_GRID_LIMIT: f64 = 4_503_599_627_370_496.0;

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
