// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Canonical integer grid placement in the regional chart.

use super::{TICKS_PER_METRE, TerrainRequest, invalid};
use i_love_proland::terrain::RegionChart;
use std::io;

// All callers have already validated the chart or clamped a coordinate to
// its nonnegative, bounded tick domain. Round inward at the final address.
#[expect(
    clippy::cast_possible_truncation,
    reason = "Floor a finite coordinate bounded by the validated chart extent."
)]
#[expect(
    clippy::cast_sign_loss,
    reason = "Chart extent and clamped origin coordinates are nonnegative."
)]
const fn floor_tick(value: f64) -> u32 {
    value.floor() as u32
}

pub(super) fn chart_extent_ticks(chart: RegionChart) -> io::Result<u32> {
    if !chart.is_valid() {
        return Err(invalid("invalid GPU terrain chart extent"));
    }
    Ok(floor_tick(chart.extent() * TICKS_PER_METRE))
}

// Compute the span once in the canonical integer address space. All
// regular-grid consumers use the same validation, including authored grids.
pub(super) const fn grid_span_ticks(side: u32, spacing: u32) -> Option<u32> {
    if side < 2 || spacing == 0 {
        return None;
    }
    (side - 1).checked_mul(spacing)
}

pub(super) fn request_fits(request: TerrainRequest, side: u32, extent: u32) -> bool {
    grid_span_ticks(side, request.spacing_ticks)
        .and_then(|span| extent.checked_sub(span))
        .is_some_and(|limit| {
            request
                .origin_ticks
                .into_iter()
                .all(|origin| origin <= limit)
        })
}

/// Placement bounds for a square regular terrain grid on an aligned origin
/// lattice. The final partial chart interval is always rounded inward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerrainGridBounds {
    // All distances and addresses are in lattice ticks.
    span: u32,
    alignment: u32,
    max_origin: u32,
}

impl TerrainGridBounds {
    /// Validate the grid span and origin alignment against the chart.
    /// Alignment is independent of sample spacing: overlapping grids may
    /// start at any tick, or on a common coarser lattice for exact retiling.
    ///
    /// # Errors
    /// Rejects invalid charts, sides smaller than two, zero spacing or
    /// alignment, overflowing spans, and grids wider than the chart.
    pub fn new(
        chart: RegionChart,
        side: u16,
        spacing_ticks: u32,
        alignment_ticks: u32,
    ) -> io::Result<Self> {
        if alignment_ticks == 0 {
            return Err(invalid("zero terrain grid alignment"));
        }
        let span_ticks = grid_span_ticks(u32::from(side), spacing_ticks)
            .ok_or_else(|| invalid("invalid terrain grid dimensions or span overflow"))?;
        let limit = chart_extent_ticks(chart)?
            .checked_sub(span_ticks)
            .ok_or_else(|| invalid("terrain grid is wider than its chart"))?;
        Ok(Self {
            span: span_ticks,
            alignment: alignment_ticks,
            max_origin: limit / alignment_ticks * alignment_ticks,
        })
    }

    /// Largest aligned origin that keeps the entire grid inside the chart.
    #[must_use = "Use the maximum aligned origin for grid placement"]
    pub const fn max_origin_ticks(self) -> u32 {
        self.max_origin
    }

    /// Center the grid on a metric chart position, clamping to chart bounds
    /// and rounding the origin down to the requested alignment.
    ///
    /// # Errors
    /// Rejects nonfinite center coordinates.
    pub fn centered_origin(self, center_m: [f64; 2]) -> io::Result<[u32; 2]> {
        if !center_m.into_iter().all(f64::is_finite) {
            return Err(invalid("nonfinite terrain grid center"));
        }
        Ok(center_m.map(|coordinate| {
            let origin = coordinate
                .mul_add(TICKS_PER_METRE, -0.5 * f64::from(self.span))
                .clamp(0.0, f64::from(self.max_origin));
            floor_tick(origin) / self.alignment * self.alignment
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chart(spacing_m: f64) -> RegionChart {
        RegionChart {
            radius_m: 600_000.0,
            latitude_rad: 0.0,
            longitude_rad: 0.0,
            spacing_m,
            cells: 1,
        }
    }

    #[test]
    fn grid_placement_rounds_partial_extent_inward_and_respects_alignment() -> io::Result<()> {
        let chart = chart(10.03);
        assert_eq!(chart_extent_ticks(chart)?, 160);
        let fine = TerrainGridBounds::new(chart, 3, 17, 1)?;
        let aligned = TerrainGridBounds::new(chart, 3, 17, 16)?;
        assert_eq!(fine.max_origin_ticks(), 126);
        assert_eq!(aligned.max_origin_ticks(), 112);
        assert_eq!(fine.centered_origin([4.25, 4.31])?, [51, 51]);
        assert_eq!(aligned.centered_origin([4.25, 4.31])?, [48, 48]);
        assert_eq!(aligned.centered_origin([-1.0, 1000.0])?, [0, 112]);
        Ok(())
    }

    #[test]
    fn request_validation_agrees_with_aligned_placement_at_chart_edges() -> io::Result<()> {
        let chart = chart(10.03);
        let extent = chart_extent_ticks(chart)?;
        for (side, spacing) in [(2, 1), (3, 17), (11, 16)] {
            let bounds = TerrainGridBounds::new(chart, side, spacing, 1)?;
            let limit = bounds.max_origin_ticks();
            let request = TerrainRequest {
                origin_ticks: [limit, limit],
                spacing_ticks: spacing,
                slot: 0,
            };
            assert!(request_fits(request, u32::from(side), extent));
            for origin in [[limit + 1, limit], [limit, limit + 1], [u32::MAX, 0]] {
                assert!(!request_fits(
                    TerrainRequest {
                        origin_ticks: origin,
                        ..request
                    },
                    u32::from(side),
                    extent
                ));
            }
        }
        let request = TerrainRequest {
            origin_ticks: [0; 2],
            spacing_ticks: u32::MAX,
            slot: 0,
        };
        assert!(!request_fits(request, 3, extent));
        assert!(!request_fits(request, 1, extent));
        assert!(!request_fits(
            TerrainRequest {
                spacing_ticks: 0,
                ..request
            },
            2,
            extent
        ));
        Ok(())
    }

    #[test]
    fn grid_placement_rejects_invalid_geometry_without_saturating_addresses() -> io::Result<()> {
        let valid = chart(10.0);
        for (side, spacing, alignment) in [
            (1, 16, 1),
            (2, 0, 1),
            (2, 16, 0),
            (3, u32::MAX, 1),
            (12, 16, 1),
        ] {
            assert!(TerrainGridBounds::new(valid, side, spacing, alignment).is_err());
        }
        assert!(TerrainGridBounds::new(chart(f64::NAN), 2, 1, 1).is_err());
        let exact = TerrainGridBounds::new(valid, 11, 16, 16)?;
        assert_eq!(exact.max_origin_ticks(), 0);
        assert_eq!(exact.centered_origin([9.0, 8.0])?, [0, 0]);
        assert!(exact.centered_origin([f64::INFINITY, 0.0]).is_err());
        Ok(())
    }
}
