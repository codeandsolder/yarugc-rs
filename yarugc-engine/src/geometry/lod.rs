// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! View-dependent geometry error projection and ordered LOD selection.
//! Material, object identity, and threshold policy remain with the caller.

/// Pixel thresholds for moving to a coarser tier or retaining a current tier.
#[derive(Clone, Copy, Debug)]
pub struct LodThresholds {
    /// Maximum projected error for entering a coarser tier.
    pub coarsen_px: f32,
    /// Maximum projected error for retaining a tier.
    pub refine_px: f32,
}

impl LodThresholds {
    /// Select the coarsest acceptable ordered tier, with tier zero the source.
    ///
    /// Nonfinite projection, invalid thresholds or invalid error metadata retain
    /// the source or last valid finer tier. Errors are in source geometry units.
    #[must_use = "Use the selected tier to choose the geometry range"]
    pub fn select(
        self,
        errors: impl IntoIterator<Item = f32>,
        pixels_per_unit: f32,
        previous: usize,
    ) -> usize {
        if !pixels_per_unit.is_finite()
            || pixels_per_unit < 0.0
            || !self.coarsen_px.is_finite()
            || !self.refine_px.is_finite()
            || self.coarsen_px < 0.0
            || self.refine_px < self.coarsen_px
        {
            return 0;
        }
        let mut selected = 0;
        let mut last_error = 0.0;
        for (tier, error) in errors.into_iter().enumerate().skip(1) {
            if !error.is_finite() || error < last_error {
                break;
            }
            last_error = error;
            let threshold = if tier > previous {
                self.coarsen_px
            } else {
                self.refine_px
            };
            if f64::from(pixels_per_unit) * f64::from(error) > f64::from(threshold) {
                break;
            }
            selected = tier;
        }
        selected
    }
}

fn dot(left: [f64; 3], right: [f64; 3]) -> f64 {
    left[0].mul_add(right[0], left[1].mul_add(right[1], left[2] * right[2]))
}

fn norm(vector: [f64; 3]) -> f64 {
    dot(vector, vector).sqrt()
}

fn cross(left: [f64; 3], right: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        left[j].mul_add(right[k], -left[k] * right[j])
    })
}

/// Upper bound on screen-space pixel displacement per source geometry unit.
///
/// The sphere encloses the world-space geometry; `source_scale` bounds the
/// world-space displacement of one unit of source-space error (including
/// nonuniform scaling and shear). Matrix columns follow WebGPU conventions.
/// Orthographic and perspective projections use the same Jacobian bound.
/// A sphere reaching the eye plane, invalid input, or unrepresentable result
/// returns infinity so the caller retains full resolution.
///
/// Uses double precision for intermediate products so finite f32 geometry
/// and projection matrices do not overflow or underflow squared norms.
#[must_use = "Use the projected scale to select a geometry tier"]
#[expect(
    clippy::cast_possible_truncation,
    reason = "The outward-rounded pixel scale is returned in the renderer's f32 ABI."
)]
pub fn projected_pixel_scale(
    columns: [[f32; 4]; 4],
    center: [f32; 3],
    radius: f32,
    source_scale: f32,
    viewport: [u32; 2],
) -> f32 {
    if !columns
        .iter()
        .flatten()
        .copied()
        .chain(center)
        .chain([radius, source_scale])
        .all(f32::is_finite)
        || radius < 0.0
        || source_scale < 0.0
        || viewport.contains(&0)
    {
        return f32::INFINITY;
    }
    let center = center.map(f64::from);
    let radius = f64::from(radius);
    let row = |index: usize| std::array::from_fn(|i| f64::from(columns[i][index]));
    let row_w = row(3);
    let clip_w = dot(row_w, center) + f64::from(columns[3][3]);
    // Account for cancellation in the homogeneous coordinate when the
    // camera and sphere center are far from the coordinate origin.
    let magnitude = dot(row_w.map(f64::abs), center.map(f64::abs)) + f64::from(columns[3][3]).abs();
    let depth_extent = radius * norm(row_w);
    let near_w = clip_w - depth_extent - (magnitude + depth_extent) * (8.0 * f64::EPSILON);
    if near_w <= 0.0 {
        return f32::INFINITY;
    }
    let row_bound = |axis: usize| {
        let projected = row(axis);
        let coordinate = dot(projected, center) + f64::from(columns[3][axis]);
        let numerator =
            std::array::from_fn(|i| projected[i].mul_add(clip_w, -row_w[i] * coordinate));
        let variation = radius * norm(cross(projected, row_w));
        // Upper bound the rounding error of the cancellation-prone numerator.
        let coordinate_magnitude =
            dot(projected.map(f64::abs), center.map(f64::abs)) + f64::from(columns[3][axis]).abs();
        let rounding =
            (norm(projected) * magnitude + norm(row_w) * coordinate_magnitude + variation)
                * (16.0 * f64::EPSILON);
        (norm(numerator) + variation + rounding) * (f64::from(viewport[axis]) * 0.5)
            / near_w.powi(2)
    };
    let scale = row_bound(0).hypot(row_bound(1)) * f64::from(source_scale);
    if scale > f64::from(f32::MAX) || !scale.is_finite() {
        return f32::INFINITY;
    }
    if scale == 0.0 {
        return 0.0;
    }
    (scale as f32).next_up()
}

#[cfg(test)]
mod tests {
    use super::*;
    const IDENTITY: [[f32; 4]; 4] = [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [0., 0., 0., 1.],
    ];

    #[test]
    fn orthographic_scale_and_invalid_input() {
        let scale = projected_pixel_scale(IDENTITY, [0.; 3], 10., 2., [800, 600]);
        assert!(
            (1000.0..1000.001).contains(&scale),
            "Frobenius bound must include both viewport axes and source scaling"
        );
        assert!(
            projected_pixel_scale(IDENTITY, [0.; 3], -1., 1., [800, 600]).is_infinite(),
            "negative radius must retain source"
        );
        assert!(
            projected_pixel_scale(IDENTITY, [0.; 3], 1., 1., [0, 600]).is_infinite(),
            "invalid viewport must retain source"
        );
    }

    #[test]
    fn perspective_near_eye_and_off_axis_error() {
        let projection = [
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., -1., -1.],
            [0., 0., -0.1, 0.],
        ];
        let near = projected_pixel_scale(projection, [0., 0., -2.], 0.5, 1., [1000; 2]);
        let far = projected_pixel_scale(projection, [0., 0., -20.], 0.5, 1., [1000; 2]);
        let off_axis = projected_pixel_scale(projection, [20., 0., -20.], 0.5, 1., [1000; 2]);
        assert!(
            near > far && off_axis > far,
            "near and off-axis projection must increase the error bound"
        );
        assert!(
            projected_pixel_scale(projection, [0., 0., -0.5], 0.5, 1., [1000; 2]).is_infinite(),
            "eye-plane intersection must retain source"
        );
        // Project two points within the sphere and bound their finite pixel displacement.
        let p = [20.0_f64, 0.0, -20.0];
        let q = [20.1_f64, 0.1, -19.9];
        let displacement =
            (500.0 * (q[0] / -q[2] - p[0] / -p[2])).hypot(500.0 * (q[1] / -q[2] - p[1] / -p[2]));
        let distance = norm(std::array::from_fn(|i| q[i] - p[i]));
        assert!(
            displacement <= distance * f64::from(off_axis),
            "off-axis displacement must fit the bound"
        );
    }

    #[test]
    fn homogeneous_matrix_scale_does_not_change_bound() {
        for factor in [1.0e-30_f32, 1.0e30] {
            let matrix = IDENTITY.map(|column| column.map(|value| value * factor));
            let scale = projected_pixel_scale(matrix, [0.; 3], 1., 1., [800, 600]);
            assert!(
                (500.0..500.001).contains(&scale),
                "homogeneous scaling must not change projection: {scale}"
            );
        }
    }

    #[test]
    fn hysteresis_retains_current_tier_and_rejects_invalid_metadata() {
        let tuning = LodThresholds {
            coarsen_px: 0.75,
            refine_px: 1.25,
        };
        let errors = [0., 0.1, 0.2, 0.4];
        assert_eq!(tuning.select(errors, 5., 0), 1, "coarsening threshold");
        assert_eq!(tuning.select(errors, 5., 2), 2, "retention threshold");
        assert_eq!(tuning.select(errors, 10., 2), 1, "refinement threshold");
        assert_eq!(
            tuning.select(errors, f32::INFINITY, 2),
            0,
            "eye intersection retains source"
        );
        assert_eq!(
            tuning.select([0., 0.1, f32::NAN, 0.01], 5., 0),
            1,
            "invalid tiers cannot select coarser geometry"
        );
    }
}
