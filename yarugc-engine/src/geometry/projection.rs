// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared physical-pixel projection and unprojection for 3D tools.
use crate::scene::Viewport;
use anyhow::{Context, Result, ensure};
use nalgebra::{Matrix4, Vector3, Vector4};

/// Which WebGPU depth endpoint represents the near plane.
#[derive(Clone, Copy, Debug)]
pub enum DepthOrder {
    /// Depth increases with distance.
    Forward,
    /// Depth decreases with distance.
    Reverse,
}

/// A point inside the visible clip volume, in physical pixels.
#[derive(Clone, Copy, Debug)]
pub struct ScreenPoint {
    /// Pixel position measured from the presentation target's top-left corner.
    pub pixel: [f64; 2],
    /// Normalized WebGPU depth.
    pub depth: f64,
}

/// A ray originating on the near plane, with unit world-space direction.
#[derive(Clone, Copy, Debug)]
pub struct ScreenRay {
    /// World-space origin.
    pub origin: [f64; 3],
    /// Unit world-space direction.
    pub direction: [f64; 3],
}

impl ScreenRay {
    /// Intersect a world-space plane without narrowing its position to GPU precision.
    /// Returns no point for parallel rays or intersections behind the near plane.
    #[must_use = "Use the intersection as the cursor's world-space position."]
    pub fn intersect_plane(self, point: [f64; 3], normal: [f64; 3]) -> Option<[f64; 3]> {
        let origin = Vector3::from(self.origin);
        let direction = Vector3::from(self.direction);
        let normal = Vector3::from(normal).try_normalize(0.0)?;
        let denominator = direction.dot(&normal);
        if !denominator.is_finite() || denominator.abs() <= 1e-12 {
            return None;
        }
        let distance = (Vector3::from(point) - origin).dot(&normal) / denominator;
        if !distance.is_finite() || distance < 0.0 {
            return None;
        }
        let hit = origin + distance * direction;
        hit.iter()
            .all(|value| value.is_finite())
            .then_some(hit.into())
    }
}

/// One validated projection and its inverse, shared by overlays and picking.
#[derive(Clone, Debug)]
pub struct ScreenProjection {
    viewport: Viewport,
    forward: Matrix4<f64>,
    inverse: Matrix4<f64>,
}

impl ScreenProjection {
    /// Build from a column-major world-to-WebGPU-clip matrix.
    ///
    /// # Errors
    /// Rejects nonfinite or singular matrices.
    pub fn new(viewport: Viewport, columns: [[f64; 4]; 4]) -> Result<Self> {
        let forward = Matrix4::from_columns(&columns.map(Vector4::from));
        ensure!(
            forward.iter().all(|value| value.is_finite()),
            "nonfinite projection"
        );
        let inverse = forward.try_inverse().context("singular projection")?;
        ensure!(
            inverse.iter().all(|value| value.is_finite()),
            "nonfinite inverse projection"
        );
        Ok(Self {
            viewport,
            forward,
            inverse,
        })
    }

    /// Project a point into the actual letterboxed viewport. Points behind
    /// the camera or outside the clip volume are not interactive.
    #[must_use = "Use the projected pixel location and depth for the overlay."]
    pub fn project(&self, point: [f64; 3]) -> Option<ScreenPoint> {
        let [world_x, world_y, world_z] = point;
        let clip = self.forward * Vector4::new(world_x, world_y, world_z, 1.0);
        if clip.w <= 0.0 || !clip.iter().all(|value| value.is_finite()) {
            return None;
        }
        let ndc = clip.xyz() / clip.w;
        if !(-1.0..=1.0).contains(&ndc.x)
            || !(-1.0..=1.0).contains(&ndc.y)
            || !(0.0..=1.0).contains(&ndc.z)
        {
            return None;
        }
        let [x, y, width, height] = self.viewport.rect().map(f64::from);
        Some(ScreenPoint {
            pixel: [
                (ndc.x + 1.0).mul_add(width * 0.5, x),
                (1.0 - ndc.y).mul_add(height * 0.5, y),
            ],
            depth: ndc.z,
        })
    }

    /// Unproject a physical pixel in the viewport. Supports perspective and
    /// orthographic cameras, including a homogeneous far point at infinity.
    #[must_use = "Use the returned ray for world-space picking."]
    pub fn ray(&self, pixel: [f64; 2], order: DepthOrder) -> Option<ScreenRay> {
        let [x, y, width, height] = self.viewport.rect().map(f64::from);
        let horizontal = (pixel[0] - x) / width;
        let vertical = (pixel[1] - y) / height;
        if !(0.0..=1.0).contains(&horizontal) || !(0.0..=1.0).contains(&vertical) {
            return None;
        }
        let (near_depth, far_depth) = match order {
            DepthOrder::Forward => (0.0, 1.0),
            DepthOrder::Reverse => (1.0, 0.0),
        };
        let at = |depth| {
            self.inverse
                * Vector4::new(
                    horizontal.mul_add(2.0, -1.0),
                    vertical.mul_add(-2.0, 1.0),
                    depth,
                    1.0,
                )
        };
        let near = at(near_depth);
        let far = at(far_depth);
        if near.w == 0.0 || !near.iter().chain(far.iter()).all(|value| value.is_finite()) {
            return None;
        }
        let origin = near.xyz() / near.w;
        let direction: Vector3<f64> = if far.w == 0.0 {
            far.xyz() / near.w
        } else {
            far.xyz() / far.w - origin
        };
        let direction = direction.try_normalize(0.0)?;
        if !origin
            .iter()
            .chain(direction.iter())
            .all(|value| value.is_finite())
        {
            return None;
        }
        Some(ScreenRay {
            origin: origin.into(),
            direction: direction.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterboxed_reverse_projection_and_ray_round_trip() -> Result<()> {
        let viewport = Viewport::letterbox([1600, 900], [1, 1])?;
        let projection = ScreenProjection::new(
            viewport,
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        )?;
        let point = projection
            .project([0.5, 0.5, 0.25])
            .context("visible point")?;
        assert!((point.pixel[0] - 1025.0).abs() < 1e-10);
        assert!((point.pixel[1] - 225.0).abs() < 1e-10);
        let ray = projection
            .ray(point.pixel, DepthOrder::Reverse)
            .context("ray")?;
        let sample = Vector3::from(ray.origin) + Vector3::from(ray.direction) * 0.75;
        assert!((sample - Vector3::new(0.5, 0.5, 0.25)).norm() < 1e-10);
        assert!(projection.ray([20.0, 450.0], DepthOrder::Forward).is_none());
        Ok(())
    }

    #[test]
    fn drag_plane_intersection_rejects_parallel_and_behind_rays() {
        let ray = ScreenRay {
            origin: [1.0, 2.0, 3.0],
            direction: [0.0, 0.0, -1.0],
        };
        let hit = ray.intersect_plane([0.0; 3], [0.0, 0.0, 2.0]);
        assert_eq!(hit, Some([1.0, 2.0, 0.0]));
        assert!(ray.intersect_plane([0.0; 3], [0.0, 1.0, 0.0]).is_none());
        assert!(
            ray.intersect_plane([0.0, 0.0, 4.0], [0.0, 0.0, 1.0])
                .is_none()
        );
    }

    #[test]
    fn reverse_infinite_far_plane_produces_finite_ray() -> Result<()> {
        // clip = (x, y, 1, -z), near plane at z=-1.
        let projection = ScreenProjection::new(
            Viewport::letterbox([200, 200], [1, 1])?,
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, -1.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
        )?;
        let point = projection.project([2.0, 0.0, -4.0]).context("point")?;
        let ray = projection
            .ray(point.pixel, DepthOrder::Reverse)
            .context("ray")?;
        let direction = Vector3::from(ray.direction);
        let expected = Vector3::new(0.5, 0.0, -1.0).normalize();
        assert!((direction - expected).norm() < 1e-10);
        assert!(projection.project([0.0, 0.0, 1.0]).is_none());
        Ok(())
    }
}
