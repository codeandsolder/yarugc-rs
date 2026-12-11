// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! CPU picking of shared immutable indexed geometry. Rays may be transformed
//! into local coordinates without normalization; the hit parameter is preserved.
use crate::bvh::{self, Bounds, Node};
use std::io;

/// Intersection with an authored triangle, in the mesh's local coordinates.
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    /// Ray parameter, not necessarily a metric distance.
    pub t: f64,
    /// Original triangle ordinal before BVH reordering.
    pub triangle: u32,
    /// Weights for the triangle's three vertices.
    pub barycentric: [f64; 3],
    /// Local geometric normal, not normalized.
    pub normal: [f64; 3],
}

/// Face selection independent of the direction's magnitude.
#[derive(Clone, Copy, Debug)]
pub enum Faces {
    /// Front-facing triangles only.
    Front,
    /// Both sides.
    Both,
}

#[derive(Clone, Copy, Debug)]
struct Triangle {
    ordinal: u32,
    vertices: [[f32; 3]; 3],
}

/// A stackless BVH shared by all instances of an immutable mesh.
#[derive(Debug)]
pub struct MeshPicker {
    nodes: Vec<Node>,
    triangles: Vec<Triangle>,
}

fn subtract(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

use super::{cross, dot};

fn bounds_hit(node: &Node, origin: [f64; 3], direction: [f64; 3], mut far: f64) -> bool {
    let mut near = 0.0_f64;
    for axis in 0..3 {
        let min = f64::from(node.min[axis]) - origin[axis];
        let max = f64::from(node.max[axis]) - origin[axis];
        let d = direction[axis];
        if d == 0.0 {
            if min > 0.0 || max < 0.0 {
                return false;
            }
        } else {
            let a = min / d;
            let b = max / d;
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return false;
            }
        }
    }
    true
}

impl Triangle {
    fn hit(self, origin: [f64; 3], direction: [f64; 3], maximum: f64, faces: Faces) -> Option<Hit> {
        let [first, second, third] = self.vertices.map(|weight_c| weight_c.map(f64::from));
        let ab = subtract(second, first);
        let ac = subtract(third, first);
        let direction_cross = cross(direction, ac);
        let det = dot(ab, direction_cross);
        if det == 0.0 || matches!(faces, Faces::Front) && det < 0.0 {
            return None;
        }
        let offset = subtract(origin, first);
        let weight_b = dot(offset, direction_cross) / det;
        if !(0.0..=1.0).contains(&weight_b) {
            return None;
        }
        let offset_cross = cross(offset, ab);
        let weight_c = dot(direction, offset_cross) / det;
        if !(0.0..=1.0 - weight_b).contains(&weight_c) {
            return None;
        }
        let parameter = dot(ac, offset_cross) / det;
        if !(0.0..=maximum).contains(&parameter) || !parameter.is_finite() {
            return None;
        }
        Some(Hit {
            t: parameter,
            triangle: self.ordinal,
            barycentric: [1.0 - weight_b - weight_c, weight_b, weight_c],
            normal: cross(ab, ac),
        })
    }
}

impl MeshPicker {
    /// Build a BVH from an immutable indexed triangle list. Empty meshes are valid.
    ///
    /// # Errors
    /// Invalid indices, nonfinite positions, or an unrepresentable BVH.
    pub fn new(positions: impl IntoIterator<Item = [f32; 3]>, indices: &[u32]) -> io::Result<Self> {
        let positions: Vec<_> = positions.into_iter().collect();
        if !indices.len().is_multiple_of(3) || positions.iter().flatten().any(|v| !v.is_finite()) {
            return Err(io::Error::other("invalid triangle mesh"));
        }
        let mut triangles = Vec::with_capacity(indices.len() / 3);
        for (ordinal, triangle) in indices.as_chunks::<3>().0.iter().enumerate() {
            let vertex = |i: u32| {
                positions
                    .get(i as usize)
                    .copied()
                    .ok_or_else(|| io::Error::other("invalid triangle index"))
            };
            triangles.push(Triangle {
                ordinal: u32::try_from(ordinal).map_err(io::Error::other)?,
                vertices: [
                    vertex(triangle[0])?,
                    vertex(triangle[1])?,
                    vertex(triangle[2])?,
                ],
            });
        }
        let mut nodes = Vec::new();
        if !triangles.is_empty() {
            bvh::build(&mut nodes, &mut triangles, 0, |t| {
                Bounds::triangle(t.vertices)
            })?;
        }
        Ok(Self { nodes, triangles })
    }

    /// Nearest intersection up to the supplied inclusive ray parameter.
    /// Origin and direction must be finite; direction must be nonzero.
    #[must_use = "Use the nearest hit to select geometry."]
    pub fn pick(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        maximum: f64,
        faces: Faces,
    ) -> Option<Hit> {
        if origin.into_iter().chain(direction).any(|x| !x.is_finite())
            || direction.iter().all(|component| *component == 0.0)
            || maximum.is_nan()
            || maximum < 0.0
        {
            return None;
        }
        let mut nearest = maximum;
        let mut hit: Option<Hit> = None;
        let mut i = 0;
        while let Some(node) = self.nodes.get(i) {
            if !bounds_hit(node, origin, direction, nearest) {
                i = node.escape as usize;
                continue;
            }
            if node.count != 0 {
                let first = node.first as usize;
                for triangle in &self.triangles[first..first + node.count as usize] {
                    if let Some(candidate) = triangle.hit(origin, direction, nearest, faces)
                        && hit.is_none_or(|old| {
                            candidate
                                .t
                                .partial_cmp(&old.t)
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then_with(|| candidate.triangle.cmp(&old.triangle))
                                .is_lt()
                        })
                    {
                        nearest = candidate.t;
                        hit = Some(candidate);
                    }
                }
            }
            i += 1;
        }
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nearest_instance_parameter_and_faces() -> io::Result<()> {
        let mut positions = Vec::new();
        for z in 0_u8..20 {
            let z = f32::from(z);
            positions.extend([[0., 0., z], [1., 0., z], [0., 1., z]]);
        }
        let indices: Vec<_> = (0..60).collect();
        let mesh = MeshPicker::new(positions, &indices)?;
        let hit = mesh
            .pick(
                [0.25, 0.25, 30.],
                [0., 0., -2.],
                f64::INFINITY,
                Faces::Front,
            )
            .expect("hit");
        assert_eq!(hit.triangle, 19);
        assert!((hit.t - 5.5).abs() < 1e-12);
        for (actual, expected) in hit.barycentric.into_iter().zip([0.5, 0.25, 0.25]) {
            assert!((actual - expected).abs() < 1e-12);
        }
        assert!(
            mesh.pick([0.25, 0.25, 30.], [0., 0., -2.], 5., Faces::Both)
                .is_none()
        );
        assert!(
            mesh.pick([0.25, 0.25, -1.], [0., 0., 1.], f64::INFINITY, Faces::Front)
                .is_none()
        );
        assert_eq!(
            mesh.pick([0.25, 0.25, -1.], [0., 0., 1.], f64::INFINITY, Faces::Both)
                .expect("hit")
                .triangle,
            0
        );
        assert!(
            mesh.pick([2., 0.25, 30.], [0., 0., -2.], f64::INFINITY, Faces::Both)
                .is_none()
        );
        Ok(())
    }
}
