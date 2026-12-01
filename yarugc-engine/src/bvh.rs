// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared immutable pre-order spatial hierarchy with stackless escape links.
#![expect(
    clippy::redundant_pub_crate,
    reason = "Shared BVH internals are crate-visible; unreachable_pub rejects public declarations in this internal module."
)]
use std::io;

const LEAF_ITEMS: usize = 8;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Bounds {
    pub(crate) min: [f32; 3],
    pub(crate) max: [f32; 3],
}

impl Bounds {
    pub(crate) fn triangle([first, second, third]: [[f32; 3]; 3]) -> Self {
        Self {
            min: std::array::from_fn(|i| first[i].min(second[i]).min(third[i])),
            max: std::array::from_fn(|i| first[i].max(second[i]).max(third[i])),
        }
    }

    fn union(self, other: Self) -> Self {
        Self {
            min: std::array::from_fn(|i| self.min[i].min(other.min[i])),
            max: std::array::from_fn(|i| self.max[i].max(other.max[i])),
        }
    }

    fn widest_axis(self) -> usize {
        let span: [f32; 3] = std::array::from_fn(|i| self.max[i] - self.min[i]);
        (0..3)
            .max_by(|&a, &b| span[a].total_cmp(&span[b]))
            .unwrap_or(0)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Node {
    pub(crate) min: [f32; 3],
    pub(crate) first: u32,
    pub(crate) max: [f32; 3],
    pub(crate) count: u32,
    pub(crate) escape: u32,
    pub(crate) padding: [u32; 3],
}

/// Preorder traversal with escape links.
///
/// A leaf references a contiguous item range. No traversal stack,
/// recursion or fixed depth on GPU.
pub(crate) fn build<T>(
    nodes: &mut Vec<Node>,
    items: &mut [T],
    first: u32,
    bounds_of: impl Fn(&T) -> Bounds + Copy,
) -> io::Result<()> {
    let bounds = items
        .iter()
        .map(bounds_of)
        .reduce(Bounds::union)
        .ok_or_else(|| io::Error::other("empty BVH node"))?;
    let index = nodes.len();
    nodes.push(Node {
        min: bounds.min,
        max: bounds.max,
        first,
        count: 0,
        escape: 0,
        padding: [0; 3],
    });
    if items.len() <= LEAF_ITEMS {
        nodes[index].count = u32::try_from(items.len()).map_err(io::Error::other)?;
    } else {
        let axis = bounds.widest_axis();
        let mid = items.len() / 2;
        let key = |t: &T| {
            let b = bounds_of(t);
            b.min[axis].mul_add(0.5, b.max[axis] * 0.5)
        };
        items.select_nth_unstable_by(mid, |a, b| key(a).total_cmp(&key(b)));
        let (left, right) = items.split_at_mut(mid);
        build(nodes, left, first, bounds_of)?;
        let offset = first
            .checked_add(u32::try_from(mid).map_err(io::Error::other)?)
            .ok_or_else(|| io::Error::other("BVH item index overflow"))?;
        build(nodes, right, offset, bounds_of)?;
    }
    nodes[index].escape = u32::try_from(nodes.len()).map_err(io::Error::other)?;
    Ok(())
}
