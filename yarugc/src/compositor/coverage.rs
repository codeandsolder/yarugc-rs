// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Conservative, disjoint texture support for composition.
//!
//! Producers can declare immutable bounds of potentially nontransparent
//! texels. Quantize outward, include a bilinear sampling guard and union
//! before generating geometry: overlapping bounds must never blend twice.

use yarugc_ui_core::kurbo::Rect;

#[derive(Debug)]
pub(super) enum Coverage {
    Full,
    Rects(Vec<Rect>),
}

#[derive(Clone, Copy, Debug)]
struct Region {
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
}

// Limit scratch to 4 MiB regardless of the device's maximum texture size.
// Coarsening only increases the conservative support, never removes content.
const MAX_GRID_ENTRIES: u64 = 1 << 20;

impl Coverage {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Finite physical bounds are rounded and clamped to the u32 texture extent."
    )]
    #[expect(
        clippy::cast_sign_loss,
        reason = "Finite physical bounds are rounded and clamped to the u32 texture extent."
    )]
    pub(super) fn from_bounds(
        [width, height]: [u32; 2],
        bounds: impl IntoIterator<Item = Rect>,
    ) -> Self {
        if width == 0 || height == 0 {
            return Self::Rects(Vec::new());
        }
        let mut bounds = bounds.into_iter().peekable();
        if bounds.peek().is_none() {
            return Self::Rects(Vec::new());
        }
        let mut step = 1_u32;
        let (cols, rows) = loop {
            let cols = width.div_ceil(step);
            let rows = height.div_ceil(step);
            if (u64::from(cols) + 1).saturating_mul(u64::from(rows) + 1) <= MAX_GRID_ENTRIES {
                break (cols, rows);
            }
            step *= 2;
        };
        let stride = cols as usize + 1;
        let entries = stride * (rows as usize + 1);
        let mut grid = Vec::<i32>::new();
        if grid.try_reserve_exact(entries).is_err() {
            return Self::Full;
        }
        grid.resize(entries, 0);
        let mut count = 0_i32;
        let index = |x: u32, y: u32| y as usize * stride + x as usize;
        for rect in bounds {
            if !rect.is_finite() {
                return Self::Full;
            }
            if rect.width() <= 0.0 || rect.height() <= 0.0 {
                continue;
            }
            // One texel on each side covers the linear sampler's support,
            // including fractional, rotated, reflected and scaled placements.
            let x0 = (rect.x0.floor() - 1.0).clamp(0.0, f64::from(width)) as u32;
            let x1 = (rect.x1.ceil() + 1.0).clamp(0.0, f64::from(width)) as u32;
            let y0 = (rect.y0.floor() - 1.0).clamp(0.0, f64::from(height)) as u32;
            let y1 = (rect.y1.ceil() + 1.0).clamp(0.0, f64::from(height)) as u32;
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let Some(next) = count.checked_add(1) else {
                return Self::Full;
            };
            count = next;
            let (x0, x1) = (x0 / step, x1.div_ceil(step));
            let (y0, y1) = (y0 / step, y1.div_ceil(step));
            // Rectangle difference array: O(1) per input bound, even for
            // millions of overlapping bounds. Prefix sums recover the union.
            grid[index(x0, y0)] += 1;
            grid[index(x1, y0)] -= 1;
            grid[index(x0, y1)] -= 1;
            grid[index(x1, y1)] += 1;
        }
        if count == 0 {
            return Self::Rects(Vec::new());
        }

        let mut regions = Vec::<Region>::new();
        let mut previous = Vec::<usize>::new();
        let mut current = Vec::<usize>::new();
        let pixel_x = |x: u32| x.saturating_mul(step).min(width);
        let pixel_y = |y: u32| y.saturating_mul(step).min(height);
        let area = u64::from(width) * u64::from(height);
        let mut covered = 0_u64;

        for y in 0..rows {
            let mut row_sum = 0_i32;
            for x in 0..cols {
                let i = index(x, y);
                row_sum += grid[i];
                grid[i] = row_sum + if y == 0 { 0 } else { grid[i - stride] };
            }
            current.clear();
            let mut prior = 0;
            let mut x = 0;
            while x < cols {
                if grid[index(x, y)] == 0 {
                    x += 1;
                    continue;
                }
                let x0 = x;
                while x < cols && grid[index(x, y)] != 0 {
                    x += 1;
                }
                let x1 = x;
                covered +=
                    u64::from(pixel_x(x1) - pixel_x(x0)) * u64::from(pixel_y(y + 1) - pixel_y(y));
                while prior < previous.len() && regions[previous[prior]].x0 < x0 {
                    prior += 1;
                }
                let region = if let Some(&i) = previous.get(prior)
                    && regions[i].x0 == x0
                    && regions[i].x1 == x1
                {
                    regions[i].y1 = y + 1;
                    i
                } else {
                    if regions.try_reserve(1).is_err() {
                        return Self::Full;
                    }
                    regions.push(Region {
                        x0,
                        x1,
                        y0: y,
                        y1: y + 1,
                    });
                    regions.len() - 1
                };
                if current.try_reserve(1).is_err() {
                    return Self::Full;
                }
                current.push(region);
                // No advantage if the saved source pixels cannot even pay for
                // the six vertices per region. Full coverage is always correct.
                if covered.saturating_add(regions.len() as u64 * 6) >= area {
                    return Self::Full;
                }
            }
            std::mem::swap(&mut previous, &mut current);
        }

        // Coordinates are at most the u32 texture extent; conversion is exact.
        let normalized_x = |x| f64::from(pixel_x(x)) / f64::from(width);
        let normalized_y = |y| f64::from(pixel_y(y)) / f64::from(height);
        let mut rects = Vec::new();
        if rects.try_reserve_exact(regions.len()).is_err() {
            return Self::Full;
        }
        rects.extend(regions.into_iter().map(|r| {
            Rect::new(
                normalized_x(r.x0),
                normalized_y(r.y0),
                normalized_x(r.x1),
                normalized_y(r.y1),
            )
        }));
        Self::Rects(rects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_unions_overlapping_bounds_and_keeps_filter_guard() {
        let bounds = [
            Rect::new(10.0, 10.0, 20.0, 20.0),
            Rect::new(15.0, 15.0, 25.0, 25.0),
            Rect::new(10.0, 10.0, 20.0, 20.0),
        ];
        let Coverage::Rects(rects) = Coverage::from_bounds([100, 100], bounds) else {
            panic!("sparse bounds must not require full geometry");
        };
        for (i, a) in rects.iter().enumerate() {
            assert!(
                rects[i + 1..].iter().all(|b| a.intersect(*b).area() == 0.0),
                "rectangles must never blend twice"
            );
        }
        let area = rects.iter().map(Rect::area).sum::<f64>();
        assert!(
            (area * 10_000.0 - (12.0 * 12.0 * 2.0 - 7.0 * 7.0)).abs() < 1e-8,
            "overlap union includes exactly the filter guard"
        );
        for p in [(0.091, 0.091), (0.259, 0.259), (0.151, 0.151)] {
            assert!(
                rects.iter().any(|r| r.contains(p)),
                "filter support at {p:?}"
            );
        }
    }

    #[test]
    fn full_empty_and_coarsened_support_are_conservative() {
        assert!(
            matches!(Coverage::from_bounds([64, 64], []), Coverage::Rects(r) if r.is_empty()),
            "empty producer has no coverage"
        );
        assert!(
            matches!(
                Coverage::from_bounds([64, 64], [Rect::new(0.0, 0.0, 64.0, 64.0)]),
                Coverage::Full
            ),
            "dense bounds fall back to a full quad"
        );
        let Coverage::Rects(rects) =
            Coverage::from_bounds([16_384, 16_384], [Rect::new(100.0, 200.0, 110.0, 210.0)])
        else {
            panic!("small region should remain sparse on a large surface");
        };
        assert_eq!(rects.len(), 1, "coarsened sparse region is contiguous");
        assert!(
            rects[0].contains((99.1 / 16384.0, 199.1 / 16384.0)),
            "coarsening preserves lower filter support"
        );
        assert!(
            rects[0].contains((110.9 / 16384.0, 210.9 / 16384.0)),
            "coarsening preserves upper filter support"
        );
    }
}
