// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Bounded GPU timestamp reservations and asynchronous sample collection.

use crate::readback::PendingMap;
use std::{io, sync::Arc};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn validate_queries(device: &wgpu::Device, count: u32) -> io::Result<()> {
    if count == 0 || count > wgpu::QUERY_SET_MAX_QUERIES {
        return Err(invalid("invalid GPU timestamp query count"));
    }
    if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        return Err(invalid("device lacks timestamp queries"));
    }
    Ok(())
}

fn buffers(device: &wgpu::Device, count: u32, label: &str) -> (wgpu::Buffer, wgpu::Buffer) {
    let size = u64::from(count) * 8;
    let allocate = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage,
            mapped_at_creation: false,
        })
    };
    (
        allocate(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
        allocate(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ),
    )
}

/// Allocate timestamp queries and matching resolve and readback buffers.
///
/// The caller records queries and owns submission and mapping.
/// # Errors
/// Rejects invalid counts or devices without timestamp support.
pub fn timestamp_buffers(
    device: &wgpu::Device,
    count: u32,
    label: &str,
) -> io::Result<(wgpu::QuerySet, wgpu::Buffer, wgpu::Buffer)> {
    validate_queries(device, count)?;
    let query = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some(label),
        ty: wgpu::QueryType::Timestamp,
        count,
    });
    let (resolved, readback) = buffers(device, count, label);
    Ok((query, resolved, readback))
}

/// Validated nanoseconds per GPU timestamp tick.
///
/// A finite positive binary32 calibration is exactly a binary rational.
/// Integer conversions below round once, with halfway values away from zero,
/// without first rounding an entire tick count to a floating-point mantissa.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimestampPeriod {
    significand: u32,
    exponent: i32,
}

impl TimestampPeriod {
    /// Decode the hardware timestamp calibration.
    ///
    /// # Errors
    /// Rejects zero, negative and non-finite periods.
    pub fn new(period_ns: f32) -> io::Result<Self> {
        if !period_ns.is_finite() || period_ns <= 0.0 {
            return Err(invalid("invalid GPU timestamp period"));
        }
        let bits = period_ns.to_bits();
        let biased = ((bits >> 23) & 0xff).cast_signed();
        let fraction = bits & 0x7f_ffff;
        let (significand, exponent) = if biased == 0 {
            (fraction, -149)
        } else {
            (fraction | (1 << 23), biased - 150)
        };
        Ok(Self {
            significand,
            exponent,
        })
    }

    /// Convert a relative unsigned tick interval to integer nanoseconds,
    /// saturating only when the rounded result exceeds the output range.
    #[must_use = "Use the converted timestamp interval"]
    pub fn ticks_to_ns(self, ticks: u64) -> u64 {
        u64::try_from(self.rounded_ns(ticks)).unwrap_or(u64::MAX)
    }

    /// Convert a signed relative nanosecond offset to device ticks.
    /// The rounded result saturates at the signed output limits.
    #[must_use = "Use the converted device-clock offset"]
    pub fn ns_to_ticks(self, ns: i64) -> i64 {
        let magnitude = u128::from(ns.unsigned_abs());
        let significand = u128::from(self.significand);
        let rounded = if magnitude == 0 {
            0
        } else if self.exponent >= 0 {
            // The largest finite binary32 value fits into u128.
            rounded_div(magnitude, significand << self.exponent.unsigned_abs())
        } else {
            // A numerator that exceeds u128, even divided by the largest
            // 24-bit significand, exceeds the entire signed tick domain.
            shift_left(magnitude, self.exponent.unsigned_abs())
                .map_or(u128::MAX, |numerator| rounded_div(numerator, significand))
        };
        if ns < 0 {
            // The magnitude 2^63 is representable only on the negative side.
            i64::try_from(rounded).map_or(i64::MIN, |magnitude| -magnitude)
        } else {
            i64::try_from(rounded).unwrap_or(i64::MAX)
        }
    }

    /// Convert a relative tick interval to a duration, retaining the entire
    /// representable seconds range rather than limiting it to u64 nanoseconds.
    ///
    /// # Errors
    /// The rounded duration exceeds the representable range.
    pub fn duration(self, ticks: u64) -> io::Result<std::time::Duration> {
        let ns = self.rounded_ns(ticks);
        let seconds = u64::try_from(ns / 1_000_000_000)
            .map_err(|_| invalid("GPU duration exceeds duration range"))?;
        let nanos = u32::try_from(ns % 1_000_000_000).map_err(io::Error::other)?;
        Ok(std::time::Duration::new(seconds, nanos))
    }

    fn rounded_ns(self, ticks: u64) -> u128 {
        let product = u128::from(ticks) * u128::from(self.significand);
        if product == 0 {
            return 0;
        }
        let shift = self.exponent.unsigned_abs();
        if self.exponent >= 0 {
            shift_left(product, shift).unwrap_or(u128::MAX)
        } else {
            // The exact product has at most 88 bits. For shifts of 128 or
            // more it is strictly below half a nanosecond.
            1_u128
                .checked_shl(shift)
                .map_or(0, |denominator| rounded_div(product, denominator))
        }
    }
}

// checked_shl checks only the shift count, not the discarded high bits.
fn shift_left(value: u128, shift: u32) -> Option<u128> {
    value.checked_mul(1_u128.checked_shl(shift)?)
}

const fn rounded_div(numerator: u128, denominator: u128) -> u128 {
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder >= denominator.div_ceil(2) {
        quotient + 1
    } else {
        quotient
    }
}

/// Convert an already-subtracted GPU tick interval to milliseconds.
#[must_use = "Use the measured GPU duration"]
#[expect(
    clippy::cast_precision_loss,
    reason = "Profiling durations are reported as floating-point milliseconds."
)]
pub fn timestamp_millis(ticks: u64, period_ns: f64) -> f64 {
    ticks as f64 * period_ns * 1.0e-6
}

#[derive(Debug)]
struct Flight<M> {
    map: PendingMap,
    metadata: M,
}

#[derive(Debug)]
struct Slot<M> {
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    ticket: Arc<()>,
    flight: Option<Flight<M>>,
}

impl<M> Slot<M> {
    fn available(&self) -> bool {
        self.flight.is_none() && Arc::strong_count(&self.ticket) == 1
    }
}

/// Exclusive reservation for one contiguous group of query pairs.
///
/// Dropping it before submission releases the slot. Commands containing
/// cancelled reservations must not subsequently be submitted.
#[derive(Debug)]
pub struct TimestampReservation<M> {
    slot: usize,
    base: u32,
    ticket: Arc<()>,
    metadata: M,
    resolved: bool,
}

impl<M> TimestampReservation<M> {
    /// Index of the first timestamp in the ring's query set.
    #[must_use = "Record queries starting at this reserved index"]
    pub const fn query_base(&self) -> u32 {
        self.base
    }
}

/// Completed GPU durations associated with caller-owned metadata.
#[derive(Debug)]
pub struct TimestampSample<M> {
    /// Metadata supplied when reserving this sample.
    pub metadata: M,
    /// Durations of consecutive start/end query pairs in milliseconds.
    pub milliseconds: Vec<f64>,
}

fn decode(bytes: &[u8], pairs: u32, period_ns: f64) -> io::Result<Option<Vec<f64>>> {
    if u64::try_from(bytes.len()).ok() != Some(u64::from(pairs) * 16) {
        return Err(invalid("invalid timestamp readback length"));
    }
    let mut result = Vec::with_capacity(pairs as usize);
    for pair in bytes.as_chunks::<16>().0 {
        let start = u64::from_le_bytes(pair[..8].try_into().map_err(io::Error::other)?);
        let end = u64::from_le_bytes(pair[8..].try_into().map_err(io::Error::other)?);
        let Some(ticks) = end.checked_sub(start) else {
            // Backend timestamp width is not portable. Drop wrapped samples
            // rather than assume a counter modulus.
            return Ok(None);
        };
        result.push(timestamp_millis(ticks, period_ns));
    }
    Ok(Some(result))
}

/// Fixed-capacity timestamp ring without frame waits or retained history.
///
/// Each reservation records the same number of start/end query pairs.
/// Metadata and GPU resources remain owned until cancellation or collection.
#[derive(Debug)]
pub struct TimestampRing<M> {
    queries: wgpu::QuerySet,
    pairs: u32,
    period_ns: f64,
    slots: Vec<Slot<M>>,
    next: usize,
    missed: u64,
    wrapped: u64,
}

impl<M> TimestampRing<M> {
    /// Create a ring of fixed query-pair groups.
    ///
    /// # Errors
    /// Rejects zero or excessive capacity, invalid timestamp periods and
    /// devices without timestamp support.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slots: u32,
        pairs: u32,
        label: &str,
    ) -> io::Result<Self> {
        let count = pairs
            .checked_mul(2)
            .and_then(|n| n.checked_mul(slots))
            .ok_or_else(|| invalid("timestamp ring query count overflow"))?;
        validate_queries(device, count)?;
        let period_ns = f64::from(queue.get_timestamp_period());
        if !period_ns.is_finite() || period_ns <= 0.0 {
            return Err(invalid("invalid GPU timestamp period"));
        }
        let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some(label),
            ty: wgpu::QueryType::Timestamp,
            count,
        });
        let slots = (0..slots)
            .map(|_| {
                let (resolve, readback) = buffers(device, pairs * 2, label);
                Slot {
                    resolve,
                    readback,
                    ticket: Arc::new(()),
                    flight: None,
                }
            })
            .collect();
        Ok(Self {
            queries,
            pairs,
            period_ns,
            slots,
            next: 0,
            missed: 0,
            wrapped: 0,
        })
    }

    /// The common query set. Record only indices held by a live reservation.
    #[must_use = "Record timestamp pairs in this set"]
    pub const fn query_set(&self) -> &wgpu::QuerySet {
        &self.queries
    }

    /// Reserve a slot without waiting. Full rings drop new samples.
    #[must_use = "Resolve and submit the reservation or drop it to cancel"]
    pub fn reserve(&mut self, metadata: M) -> Option<TimestampReservation<M>> {
        for _ in 0..self.slots.len() {
            let slot = self.next;
            self.next = (slot + 1) % self.slots.len();
            if self.slots[slot].available() {
                return Some(TimestampReservation {
                    slot,
                    base: u32::try_from(slot).ok()? * self.pairs * 2,
                    ticket: Arc::clone(&self.slots[slot].ticket),
                    metadata,
                    resolved: false,
                });
            }
        }
        self.missed = self.missed.saturating_add(1);
        None
    }

    fn validate(&self, token: &TimestampReservation<M>) -> io::Result<()> {
        if self
            .slots
            .get(token.slot)
            .is_some_and(|slot| Arc::ptr_eq(&slot.ticket, &token.ticket) && slot.flight.is_none())
        {
            Ok(())
        } else {
            Err(invalid(
                "timestamp reservation does not belong to this ring",
            ))
        }
    }

    /// Encode resolution and the readback copy after recording all pairs.
    ///
    /// # Errors
    /// Rejects foreign or already-resolved reservations.
    pub fn resolve(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        token: &mut TimestampReservation<M>,
    ) -> io::Result<()> {
        self.validate(token)?;
        if token.resolved {
            return Err(invalid("timestamp reservation already resolved"));
        }
        let slot = &self.slots[token.slot];
        encoder.resolve_query_set(
            &self.queries,
            token.base..token.base + self.pairs * 2,
            &slot.resolve,
            0,
        );
        encoder.copy_buffer_to_buffer(&slot.resolve, 0, &slot.readback, 0, slot.readback.size());
        token.resolved = true;
        Ok(())
    }

    /// Begin asynchronous mapping after submitting the recorded commands.
    ///
    /// # Errors
    /// Rejects foreign/unresolved tokens or invalid staging buffers.
    pub fn submitted(&mut self, token: TimestampReservation<M>) -> io::Result<()> {
        self.validate(&token)?;
        if !token.resolved {
            return Err(invalid("timestamp reservation not resolved"));
        }
        let slot = &mut self.slots[token.slot];
        let map = PendingMap::begin(&slot.readback, 0..slot.readback.size())?;
        slot.flight = Some(Flight {
            map,
            metadata: token.metadata,
        });
        Ok(())
    }

    /// Consume completed samples without waiting, releasing staging slots.
    ///
    /// Poll the device externally. Mapping failures are returned after the
    /// failed slot is released; wrapped samples are counted and discarded.
    /// # Errors
    /// Reports mapping or timestamp decoding errors.
    pub fn collect(&mut self, mut emit: impl FnMut(TimestampSample<M>)) -> io::Result<()> {
        for slot in &mut self.slots {
            let Some(flight) = slot.flight.as_mut() else {
                continue;
            };
            let result = flight
                .map
                .try_read(|bytes| decode(bytes, self.pairs, self.period_ns));
            match result {
                Ok(None) => {}
                Ok(Some(decoded)) => {
                    let flight = slot
                        .flight
                        .take()
                        .ok_or_else(|| invalid("timestamp sample already consumed"))?;
                    if let Some(milliseconds) = decoded? {
                        emit(TimestampSample {
                            metadata: flight.metadata,
                            milliseconds,
                        });
                    } else {
                        self.wrapped = self.wrapped.saturating_add(1);
                    }
                }
                Err(error) => {
                    slot.flight = None;
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Drain submitted diagnostic work on native targets.
    ///
    /// # Errors
    /// Reports outstanding unsubmitted reservations, device or map errors.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish(
        &mut self,
        device: &wgpu::Device,
        emit: impl FnMut(TimestampSample<M>),
    ) -> io::Result<()> {
        if self
            .slots
            .iter()
            .any(|slot| Arc::strong_count(&slot.ticket) != 1)
        {
            return Err(invalid("unsubmitted timestamp reservations remain"));
        }
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(io::Error::other)?;
        self.collect(emit)?;
        if self.slots.iter().any(|slot| slot.flight.is_some()) {
            return Err(io::Error::other("timestamp readback callbacks unfinished"));
        }
        Ok(())
    }

    /// Timestamp period in nanoseconds.
    #[must_use = "Use the period when reporting timing measurements"]
    pub const fn period_ns(&self) -> f64 {
        self.period_ns
    }

    /// Number of reservations rejected because all slots were busy.
    #[must_use = "Report dropped timing samples"]
    pub const fn missed(&self) -> u64 {
        self.missed
    }

    /// Number of samples discarded because a counter wrapped.
    #[must_use = "Report wrapped timing samples separately"]
    pub const fn wrapped(&self) -> u64 {
        self.wrapped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_period_keeps_full_integer_domain() -> io::Result<()> {
        let unit = TimestampPeriod::new(1.0)?;
        for ticks in [0, 1, (1 << 53) + 1, u64::MAX] {
            assert_eq!(
                unit.ticks_to_ns(ticks),
                ticks,
                "unit calibration preserves every tick"
            );
        }
        for ns in [
            i64::MIN,
            i64::MIN + 1,
            -(1 << 53) - 1,
            0,
            (1 << 53) + 1,
            i64::MAX,
        ] {
            assert_eq!(
                unit.ns_to_ticks(ns),
                ns,
                "unit calibration preserves every signed offset"
            );
        }
        let half = TimestampPeriod::new(0.5)?;
        assert_eq!(half.ticks_to_ns(u64::MAX), 1 << 63, "halfway rounds up");
        assert_eq!(
            half.ticks_to_ns((1 << 53) + 1),
            (1 << 52) + 1,
            "no double rounding"
        );
        assert_eq!(
            half.ns_to_ticks(i64::MAX),
            i64::MAX,
            "positive overflow saturates"
        );
        assert_eq!(
            half.ns_to_ticks(i64::MIN),
            i64::MIN,
            "negative overflow saturates"
        );
        let two = TimestampPeriod::new(2.0)?;
        assert_eq!(
            two.ns_to_ticks(-3),
            -2,
            "negative halfway rounds away from zero"
        );
        assert_eq!(
            two.ns_to_ticks(3),
            2,
            "positive halfway rounds away from zero"
        );
        assert_eq!(
            two.ticks_to_ns(u64::MAX),
            u64::MAX,
            "duration overflow saturates"
        );
        let three_halves = TimestampPeriod::new(1.5)?;
        assert_eq!(three_halves.ns_to_ticks(7), 5, "round rational quotient");
        assert_eq!(
            three_halves.ns_to_ticks(-7),
            -5,
            "round signed rational quotient"
        );
        assert_eq!(three_halves.ticks_to_ns(3), 5, "round rational product");
        Ok(())
    }

    #[test]
    fn extreme_periods_and_duration_range() -> io::Result<()> {
        for invalid in [0.0, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(
                TimestampPeriod::new(invalid).is_err(),
                "reject invalid calibration {invalid}"
            );
        }
        let tiny = TimestampPeriod::new(f32::from_bits(1))?;
        assert_eq!(
            tiny.ticks_to_ns(u64::MAX),
            0,
            "subnormal duration rounds to zero"
        );
        assert_eq!(tiny.ns_to_ticks(0), 0, "zero remains zero");
        assert_eq!(tiny.ns_to_ticks(1), i64::MAX, "subnormal inverse saturates");
        assert_eq!(
            tiny.ns_to_ticks(-1),
            i64::MIN,
            "signed subnormal inverse saturates"
        );
        let huge = TimestampPeriod::new(f32::MAX)?;
        assert_eq!(huge.ticks_to_ns(0), 0, "zero remains zero");
        assert_eq!(huge.ticks_to_ns(1), u64::MAX, "large product saturates");
        assert_eq!(
            huge.ns_to_ticks(i64::MAX),
            0,
            "large inverse rounds to zero"
        );
        assert!(huge.duration(1).is_err(), "duration overflow is reported");
        let seconds = TimestampPeriod::new(1_000_000_000.0)?;
        assert_eq!(
            seconds.duration(u64::MAX)?,
            std::time::Duration::from_secs(u64::MAX),
            "full duration range"
        );
        Ok(())
    }

    #[test]
    fn decode_pairs_before_converting_absolute_ticks() -> io::Result<()> {
        let ticks = [u64::MAX - 100, u64::MAX - 90, 0, 25];
        let bytes: Vec<_> = ticks.into_iter().flat_map(u64::to_le_bytes).collect();
        let durations = decode(&bytes, 2, 1_000_000.0)?.expect("nonwrapping pairs");
        assert_eq!(
            durations,
            vec![10.0, 25.0],
            "subtraction must precede floating-point conversion"
        );
        let wrapped: Vec<_> = [10_u64, 5].into_iter().flat_map(u64::to_le_bytes).collect();
        assert!(
            decode(&wrapped, 1, 1.0)?.is_none(),
            "discard wrapping interval"
        );
        assert!(decode(&bytes, 1, 1.0).is_err(), "reject wrong length");
        Ok(())
    }
}
