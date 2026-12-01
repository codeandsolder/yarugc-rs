// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Conservative directional broad phase for the currently displayed terrain cut.
use crate::bvh::{self, Bounds, Node};
use anyhow::{Result, ensure};
use planetmap::Chunk;

// Three rounded products and two additions in a unit-vector dot product,
// plus rounding of the computed norm and cosine. The enlarged bounding
// box additionally accounts for the admissible norm error of both vectors.
const DOT_ROUNDING: f64 = 8.0 * f64::EPSILON;
const CHORD_ROUNDING: f64 = 8.0 * DOT_ROUNDING;

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    index: usize,
    center: [f64; 3],
    cosine: f64,
    bounds: Bounds,
}

impl Candidate {
    fn new(index: usize, chunk: Chunk, margin: f64) -> Self {
        let center = chunk.origin::<f64>();
        let center = [center.x, center.y, center.z];
        let cosine = (chunk.angular_radius_bound() + margin)
            .min(std::f64::consts::PI)
            .cos();
        // dot(c,d) >= cos(theta) implies
        // |c-d|² <= |c|² + |d|² - 2*cos(theta).
        // Enclose the entire spherical cap, including roundoff in the
        // terminal dot test and admissible query norm error. Round each
        // f32 bound outward, not the queried f64 direction.
        let chord = ((-2.0_f64).mul_add(cosine, dot(center, center) + 1.0) + CHORD_ROUNDING)
            .max(0.0)
            .sqrt();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "unit-sphere bounds are rounded outwards by one f32 ULP"
        )]
        let bounds = Bounds {
            min: center.map(|v| ((v - chord) as f32).next_down()),
            max: center.map(|v| ((v + chord) as f32).next_up()),
        };
        Self {
            index,
            center,
            cosine,
            bounds,
        }
    }

    fn includes(&self, direction: [f64; 3]) -> bool {
        dot(self.center, direction) >= self.cosine - DOT_ROUNDING
    }
}

/// Directional broad phase over an immutable ordered terrain cut.
///
/// Reuses the engine's stackless BVH. Returned indices refer to the
/// caller's input order; neighboring candidate caps deliberately overlap.
/// Triangle support queries remain the authority for actual intersections.
#[derive(Debug)]
pub struct SupportCandidates {
    nodes: Vec<Node>,
    items: Vec<Candidate>,
}

impl SupportCandidates {
    /// Build once for a displayed cut, with additional angular coverage
    /// chosen by the caller for local geometry displacement and roundoff.
    ///
    /// # Errors
    /// Rejects negative/nonfinite angular margins or overflowing BVH indices.
    pub fn new(chunks: impl IntoIterator<Item = Chunk>, angular_margin: f64) -> Result<Self> {
        ensure!(
            angular_margin.is_finite() && angular_margin >= 0.0,
            "invalid terrain support angular margin"
        );
        let mut items = chunks
            .into_iter()
            .enumerate()
            .map(|(index, chunk)| Candidate::new(index, chunk, angular_margin))
            .collect::<Vec<_>>();
        let mut nodes = Vec::new();
        if !items.is_empty() {
            bvh::build(&mut nodes, &mut items, 0, |item| item.bounds)?;
        }
        Ok(Self { nodes, items })
    }

    /// Find every conservative candidate containing a unit world direction.
    /// Replaces the output with indices in the original cut order.
    ///
    /// # Errors
    /// Rejects nonfinite or nonunit directions without altering the output.
    pub fn query(&self, direction: [f64; 3], output: &mut Vec<usize>) -> Result<()> {
        ensure!(
            (dot(direction, direction) - 1.0).abs() <= DOT_ROUNDING,
            "terrain support query direction must be a finite unit vector"
        );
        output.clear();
        let mut current = 0;
        while let Some(node) = self.nodes.get(current) {
            let outside = direction.into_iter().enumerate().any(|(axis, component)| {
                component < f64::from(node.min[axis]) || component > f64::from(node.max[axis])
            });
            if outside {
                current = node.escape as usize;
                continue;
            }
            if node.count != 0 {
                let first = node.first as usize;
                let end = first + node.count as usize;
                output.extend(
                    self.items[first..end]
                        .iter()
                        .filter(|item| item.includes(direction))
                        .map(|item| item.index),
                );
            }
            current += 1;
        }
        output.sort_unstable();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetmap::cubemap::Face;

    fn unit(direction: [f64; 3]) -> [f64; 3] {
        let length = dot(direction, direction).sqrt();
        direction.map(|v| v / length)
    }

    #[test]
    fn directional_index_preserves_overlapping_caps_on_seams_and_deep_cuts() -> Result<()> {
        let mut chunks = Vec::new();
        for face in Face::iter() {
            for y in 0..16 {
                for x in 0..16 {
                    chunks.push(Chunk::try_new(4, face, x, y)?);
                }
            }
        }
        // Include an independently refined path all the way to the
        // smallest addressable cell, where cos(theta) can round to one.
        for depth in 5..=Chunk::MAX_DEPTH {
            chunks.push(Chunk::try_new(depth, Face::Px, (1 << depth) - 1, 0)?);
        }
        let margin = 1e-8;
        let index = SupportCandidates::new(chunks.iter().copied(), margin)?;
        let references = chunks
            .iter()
            .map(|chunk| {
                let center = chunk.origin::<f64>();
                (
                    [center.x, center.y, center.z],
                    (chunk.angular_radius_bound() + margin).cos(),
                )
            })
            .collect::<Vec<_>>();
        let directions = references.iter().map(|(center, _)| *center).chain(
            [-1.0, 0.0, 1.0].into_iter().flat_map(|x| {
                [-1.0, 0.0, 1.0].into_iter().flat_map(move |y| {
                    [-1.0, 0.0, 1.0]
                        .into_iter()
                        .filter(move |&z| x != 0.0 || y != 0.0 || z != 0.0)
                        .map(move |z| unit([x, y, z]))
                })
            }),
        );
        let mut actual = Vec::new();
        for direction in directions {
            index.query(direction, &mut actual)?;
            for (i, &(center, cosine)) in references.iter().enumerate() {
                let product = dot(center, direction);
                if product >= cosine {
                    assert!(actual.binary_search(&i).is_ok(), "candidate lost: {i}");
                } else if product < cosine - DOT_ROUNDING {
                    assert!(
                        actual.binary_search(&i).is_err(),
                        "unexpected candidate: {i}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn cap_boundary_rounding_is_conservative_at_all_depths() -> Result<()> {
        for depth in 0..=Chunk::MAX_DEPTH {
            let chunk = Chunk::try_new(depth, Face::Px, (1 << depth) - 1, 0)?;
            let center = chunk.origin::<f64>();
            let axis = [center.x, center.y, center.z];
            let tangent = unit([-axis[1], axis[0], 0.0]);
            let angle = chunk.angular_radius_bound();
            let index = SupportCandidates::new([chunk], 0.0)?;
            let mut candidates = Vec::new();
            for offset in [-1e-8, -f64::EPSILON, 0.0, f64::EPSILON, 1e-8] {
                let (sine, cosine) = (angle + offset).sin_cos();
                let direction = unit(std::array::from_fn(|i| {
                    axis[i].mul_add(cosine, tangent[i] * sine)
                }));
                index.query(direction, &mut candidates)?;
                let reference = dot(axis, direction);
                if reference >= angle.cos() {
                    assert_eq!(candidates, [0], "cap boundary lost at depth {depth}");
                } else if reference < angle.cos() - DOT_ROUNDING {
                    assert_eq!(candidates.len(), 0, "outside cap at depth {depth}");
                }
            }
        }
        let roots = Face::iter().map(Chunk::root).collect::<Vec<_>>();
        let index = SupportCandidates::new(roots, f64::MAX)?;
        let mut candidates = Vec::new();
        index.query(unit([1.0, -2.0, 3.0]), &mut candidates)?;
        assert_eq!(
            candidates,
            [0, 1, 2, 3, 4, 5],
            "full-sphere cap retains every cut entry"
        );
        Ok(())
    }

    #[test]
    fn empty_and_invalid_queries_are_distinct() -> Result<()> {
        assert!(SupportCandidates::new([], f64::NAN).is_err());
        let index = SupportCandidates::new([], 0.0)?;
        let mut output = vec![3];
        assert!(index.query([0.0; 3], &mut output).is_err());
        assert_eq!(output, [3]);
        assert!(index.query([f64::NAN, 0.0, 1.0], &mut output).is_err());
        index.query([1.0, 0.0, 0.0], &mut output)?;
        assert_eq!(output.len(), 0, "empty cut has no candidates");
        Ok(())
    }
}
