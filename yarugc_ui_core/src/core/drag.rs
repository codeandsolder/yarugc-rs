// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared drag recognition in caller-selected coordinate units.

use kurbo::{Point, Vec2};

/// A sticky drag threshold and chronological actual movement history.
///
/// The caller owns contact identity and coordinate mapping. Threshold and
/// positions must use the same units; project onto one axis for a one-axis
/// gesture. A zero threshold enables immediate movement, while a positive
/// threshold preserves the entire displacement from the press on crossing it.
#[derive(Clone, Copy, Debug)]
pub struct DragTracker {
    last: Point,
    time: u64,
    threshold: f64,
    dragged: bool,
}

impl DragTracker {
    /// Start a gesture at a finite point and nonnegative finite threshold.
    #[must_use = "Retain the tracker for the captured contact."]
    pub fn new(point: Point, time: u64, threshold: f64) -> Option<Self> {
        (point.is_finite() && threshold.is_finite() && threshold >= 0.0).then_some(Self {
            last: point,
            time,
            threshold,
            dragged: false,
        })
    }

    /// Whether a sample is at least as recent as the last accepted sample.
    #[must_use = "Ignore stale samples and releases."]
    pub const fn accepts_time(&self, time: u64) -> bool {
        time >= self.time
    }

    /// Whether the drag threshold has ever been crossed.
    #[must_use = "A completed drag must not be interpreted as a click."]
    pub const fn dragged(&self) -> bool {
        self.dragged
    }

    /// Process one actual sample, returning the incremental movement only
    /// after the threshold is reached. Predicted samples must not be passed.
    #[must_use = "Apply movement to the consumer's retained interaction state."]
    pub fn advance(&mut self, point: Point, time: u64) -> Option<Vec2> {
        if !self.accepts_time(time) || !point.is_finite() {
            return None;
        }
        let delta = point - self.last;
        if !delta.x.is_finite() || !delta.y.is_finite() {
            return None;
        }
        self.time = time;
        if !self.dragged && delta.x.hypot(delta.y) < self.threshold {
            return None;
        }
        self.dragged = true;
        self.last = point;
        Some(delta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_is_sticky_and_stale_samples_do_not_move() {
        let start = Point::new(100., 10.);
        let mut drag = DragTracker::new(start, 10, 4.).unwrap();
        assert_eq!(drag.advance(Point::new(103., 10.), 11), None);
        assert_eq!(drag.advance(Point::new(1000., 10.), 9), None);
        assert_eq!(drag.advance(Point::new(1000., 10.), 10), None);
        assert!(!drag.dragged());
        assert_eq!(
            drag.advance(Point::new(104., 10.), 12),
            Some(Vec2::new(4., 0.))
        );
        assert_eq!(drag.advance(Point::new(105., 10.), 11), None);
        assert_eq!(drag.advance(start, 13), Some(Vec2::new(-4., 0.)));
        assert!(drag.dragged());
    }

    #[test]
    fn invalid_samples_do_not_poison_a_gesture_and_zero_threshold_moves_immediately() {
        let start = Point::ORIGIN;
        assert!(DragTracker::new(Point::new(f64::NAN, 0.), 0, 4.).is_none());
        assert!(DragTracker::new(start, 0, -1.).is_none());
        assert!(DragTracker::new(start, 0, f64::INFINITY).is_none());
        let mut drag = DragTracker::new(start, 0, 0.).unwrap();
        assert_eq!(drag.advance(Point::new(f64::INFINITY, 0.), 100), None);
        assert_eq!(
            drag.advance(Point::new(0.25, 0.), 1),
            Some(Vec2::new(0.25, 0.))
        );
        assert!(drag.dragged());
    }
}
