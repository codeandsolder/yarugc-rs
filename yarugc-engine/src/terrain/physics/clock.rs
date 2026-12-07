// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Independent target time, submitted physics time, and completed physics time.
//!
//! A renderer may interpolate available snapshots; it never advances simulation
//! time or chooses the integration step.
use std::{io, time::Duration};

const RATE_SCALE: u128 = 1_000_000;
const SECOND: u128 = 1_000_000_000 * RATE_SCALE;

/// One bounded GPU submission; it may contain many fixed integration steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepBatch {
    /// Absolute tick before the first step.
    pub start_tick: u64,
    /// Number of fixed integration steps.
    pub steps: u32,
    /// Integration frequency in hertz.
    pub hz: u32,
}

/// Exact rational target clock.
///
/// Warp is measured in millionths of real time. Changing warp preserves
/// accumulated fractions and does not change dt.
#[derive(Debug)]
pub struct SimulationClock {
    hz: u32,
    target_credit: u128,
    target_tick: u64,
    complete: u64,
}

impl SimulationClock {
    /// Construct an independent fixed-step timeline.
    ///
    /// # Errors
    /// Rejects a zero integration frequency.
    pub fn new(hz: u32) -> io::Result<Self> {
        Self::at_tick(hz, 0)
    }

    /// Start an independent contact timeline at an absolute tick, for
    /// example when a vessel leaves analytic orbit propagation.
    ///
    /// # Errors
    /// Rejects a zero integration frequency.
    pub fn at_tick(hz: u32, tick: u64) -> io::Result<Self> {
        if hz == 0 {
            return Err(io::Error::other("zero physics frequency"));
        }
        Ok(Self {
            hz,
            target_credit: u128::from(tick) * SECOND,
            target_tick: tick,
            complete: tick,
        })
    }

    /// Accrue requested simulation time independently of GPU availability.
    ///
    /// Zero warp pauses the target clock; outstanding work remains valid.
    ///
    /// # Errors
    /// Rejects time overflow.
    pub fn advance(&mut self, elapsed: Duration, warp_millionths: u64) -> io::Result<()> {
        let increment = elapsed
            .as_nanos()
            .checked_mul(u128::from(warp_millionths))
            .and_then(|v| v.checked_mul(u128::from(self.hz)))
            .ok_or_else(|| io::Error::other("warp overflow"))?;
        let next = self
            .target_credit
            .checked_add(increment)
            .ok_or_else(|| io::Error::other("simulation time overflow"))?;
        let whole = next / SECOND;
        self.target_tick = u64::try_from(whole).map_err(io::Error::other)?;
        self.target_credit = next;
        Ok(())
    }

    /// Requested physics tick, including any uncomputed work.
    #[must_use = "Compare target with actual progress"]
    pub const fn target_tick(&self) -> u64 {
        self.target_tick
    }

    /// Requested timestamp, rounded down to a nanosecond.
    ///
    /// Fractional nanosecond warp credit remains internal and survives rate
    /// changes.
    #[must_use = "Use independent target time for scheduling and display"]
    pub const fn target_nanoseconds(&self) -> u128 {
        self.target_credit / (self.hz as u128 * RATE_SCALE)
    }

    /// Exact tick-to-timestamp conversion, rounded down once, not an
    /// accumulated floating-point dt.
    ///
    /// Rendering can sample any timestamp.
    #[must_use = "Timestamp the completed state rather than the render frame"]
    pub const fn tick_nanoseconds(&self, tick: u64) -> u128 {
        tick as u128 * 1_000_000_000 / self.hz as u128
    }

    #[must_use = "Use fixed dt independently of rendering and warp"]
    /// Fixed step duration in seconds.
    pub fn dt_seconds(&self) -> f64 {
        1.0 / f64::from(self.hz)
    }

    #[must_use = "Use completed physics time for authoritative snapshots"]
    /// Latest confirmed completed tick.
    pub const fn completed_tick(&self) -> u64 {
        self.complete
    }

    /// Bound per-dispatch work and the entire scheduled backlog.
    ///
    /// The caller supplies the physics engine's recording tick, not a second
    /// copy of its submission state. Abandoned work is automatically
    /// eligible again when the engine restores its prior submitted tick.
    /// No accrued simulation time is discarded when either bound is hit.
    ///
    /// # Errors
    /// Rejects a scheduled tick outside the requested and completed interval.
    pub fn plan(
        &self,
        scheduled_tick: u64,
        max_steps: u32,
        max_in_flight: u32,
    ) -> io::Result<Option<StepBatch>> {
        if !(self.complete..=self.target_tick()).contains(&scheduled_tick) {
            return Err(io::Error::other("invalid scheduled physics tick"));
        }
        let available = self.target_tick() - scheduled_tick;
        let room = u64::from(max_in_flight).saturating_sub(scheduled_tick - self.complete);
        let steps = u32::try_from(available.min(room).min(u64::from(max_steps)))
            .map_err(io::Error::other)?;
        Ok((steps != 0).then_some(StepBatch {
            start_tick: scheduled_tick,
            steps,
            hz: self.hz,
        }))
    }

    /// Accept an ordered completion notification against actual submitted time.
    ///
    /// # Errors
    /// Rejects time regression, completion of unsubmitted work or a
    /// submitted tick beyond the target clock.
    pub fn completed(&mut self, tick: u64, submitted_tick: u64) -> io::Result<()> {
        if !(self.complete..=self.target_tick()).contains(&submitted_tick)
            || !(self.complete..=submitted_tick).contains(&tick)
        {
            return Err(io::Error::other("invalid simulation completion"));
        }
        self.complete = tick;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_cadence_and_batch_sizes_do_not_change_tick_count() -> io::Result<()> {
        let mut clock = SimulationClock::new(240)?;
        for _ in 0..1000 {
            clock.advance(Duration::from_micros(1001), 10_000_000)?;
        }
        assert_eq!(clock.target_tick(), 2402);
        let mut single = SimulationClock::new(240)?;
        single.advance(Duration::from_millis(1001), 10_000_000)?;
        assert_eq!(single.target_tick(), clock.target_tick());
        assert_eq!(
            clock.plan(0, 64, 128)?,
            Some(StepBatch {
                start_tick: 0,
                steps: 64,
                hz: 240
            }),
            "Dispatch budget limits the first batch"
        );
        assert_eq!(
            clock.plan(64, 1000, 128)?,
            Some(StepBatch {
                start_tick: 64,
                steps: 64,
                hz: 240
            }),
            "Only the remaining in-flight budget may be used"
        );
        assert!(
            clock.plan(128, 1000, 128)?.is_none(),
            "Full backlog defers work"
        );
        assert!(
            clock.completed(129, 128).is_err(),
            "Cannot complete unsubmitted work"
        );
        clock.completed(128, 128)?;
        assert_eq!(clock.plan(128, 1000, 128)?.map(|b| b.start_tick), Some(128));
        assert!(
            clock.plan(127, 1000, 128).is_err(),
            "Cannot schedule behind completion"
        );
        clock.advance(Duration::from_secs(1), 0)?;
        assert_eq!(clock.target_tick(), 2402);
        // A producer can continue scheduling from its actual state even after
        // a recording is abandoned. The clock retains all requested credit.
        let mut scheduled = 128;
        while let Some(batch) = clock.plan(scheduled, 71, 1000)? {
            scheduled += u64::from(batch.steps);
            clock.completed(scheduled, scheduled)?;
        }
        assert_eq!(clock.completed_tick(), clock.target_tick());
        Ok(())
    }

    #[test]
    fn high_epoch_retains_exact_tick_and_time_credit() -> io::Result<()> {
        let epoch = u64::from(u32::MAX) - 100;
        let mut clock = SimulationClock::at_tick(240, epoch)?;
        assert_eq!(clock.target_nanoseconds(), clock.tick_nanoseconds(epoch));
        clock.advance(Duration::from_secs(1), 1_000_000)?;
        assert_eq!(clock.target_tick(), epoch + 240);
        assert_eq!(
            clock.plan(epoch, 300, 300)?,
            Some(StepBatch {
                start_tick: epoch,
                steps: 240,
                hz: 240
            })
        );
        clock.completed(epoch + 240, epoch + 240)?;
        assert_eq!(clock.completed_tick(), epoch + 240);
        Ok(())
    }

    #[test]
    fn fractional_warp_survives_changes_and_no_work_is_lost() -> io::Result<()> {
        let mut clock = SimulationClock::new(240)?;
        clock.advance(Duration::from_millis(1), 500_000)?;
        assert_eq!(clock.target_tick(), 0);
        clock.advance(Duration::from_millis(19), 500_000)?;
        assert_eq!(clock.target_tick(), 2);
        clock.advance(Duration::from_millis(1), 10_000_000)?;
        assert_eq!(clock.target_tick(), 4);
        assert!(
            clock.plan(0, 0, 10)?.is_none(),
            "A zero-step budget must not create a batch"
        );
        assert_eq!(clock.plan(0, 10, 10)?.map(|batch| batch.steps), Some(4));
        Ok(())
    }
}
