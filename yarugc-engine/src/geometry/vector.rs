// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Vector primitives for array-based geometry without changing its storage ABI.
use num_traits::Float;

/// Dot product with two fused multiply-add operations.
#[must_use = "Use the computed vector operation."]
#[inline]
pub fn dot<T: Float>(a: [T; 3], b: [T; 3]) -> T {
    a[0].mul_add(b[0], a[1].mul_add(b[1], a[2] * b[2]))
}

/// Right-handed cross product with fused difference of products.
#[must_use = "Use the computed vector operation."]
#[inline]
pub fn cross<T: Float>(a: [T; 3], b: [T; 3]) -> [T; 3] {
    [
        a[1].mul_add(b[2], -a[2] * b[1]),
        a[2].mul_add(b[0], -a[0] * b[2]),
        a[0].mul_add(b[1], -a[1] * b[0]),
    ]
}

/// Component-wise difference.
#[must_use = "Use the computed vector operation."]
#[inline]
pub fn sub<T: Float>(a: [T; 3], b: [T; 3]) -> [T; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

#[cfg(test)]
mod tests {
    use super::{cross, dot, sub};

    #[test]
    fn right_handed_geometry() {
        let a = [1.0_f32, 2.0, 3.0];
        let b = [-2.0, 1.0, 4.0];
        assert_eq!(dot(a, b), 12.0);
        assert_eq!(cross(a, b), [5.0, -10.0, 5.0]);
        assert_eq!(cross(b, a), [-5.0, 10.0, -5.0]);
        assert_eq!(dot(cross(a, b), a), 0.0);
        assert_eq!(sub(a, b), [3.0, 1.0, -1.0]);
        let a = a.map(f64::from);
        let b = b.map(f64::from);
        assert_eq!(dot(a, b), 12.0);
        assert_eq!(cross(a, b), [5.0, -10.0, 5.0]);
        assert_eq!(sub(a, b), [3.0, 1.0, -1.0]);
    }
}
