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
    /// Raw start/end ticks in the device clock; use a calibrated mapping for a CPU timeline.
    pub ticks: Vec<[u64; 2]>,
}

fn decode(bytes: &[u8], pairs: u32) -> io::Result<Option<Vec<[u64; 2]>>> {
    if u64::try_from(bytes.len()).ok() != Some(u64::from(pairs) * 16) {
        return Err(invalid("invalid timestamp readback length"));
    }
    let mut result = Vec::with_capacity(pairs as usize);
    for pair in bytes.as_chunks::<16>().0 {
        let start = u64::from_le_bytes(pair[..8].try_into().map_err(io::Error::other)?);
        let end = u64::from_le_bytes(pair[8..].try_into().map_err(io::Error::other)?);
        if end < start {
            // Backend timestamp width is not portable. Drop wrapped samples
            // rather than assume a counter modulus.
            return Ok(None);
        }
        result.push([start, end]);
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
            let result = flight.map.try_read(|bytes| decode(bytes, self.pairs));
            match result {
                Ok(None) => {}
                Ok(Some(decoded)) => {
                    let flight = slot
                        .flight
                        .take()
                        .ok_or_else(|| invalid("timestamp sample already consumed"))?;
                    if let Some(ticks) = decoded? {
                        let milliseconds = ticks
                            .iter()
                            .map(|[start, end]| timestamp_millis(end - start, self.period_ns))
                            .collect();
                        emit(TimestampSample {
                            metadata: flight.metadata,
                            milliseconds,
                            ticks,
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
    fn decode_pairs_before_converting_absolute_ticks() -> io::Result<()> {
        let ticks = [u64::MAX - 100, u64::MAX - 90, 0, 25];
        let bytes: Vec<_> = ticks.into_iter().flat_map(u64::to_le_bytes).collect();
        let pairs = decode(&bytes, 2)?.expect("nonwrapping pairs");
        assert_eq!(
            pairs,
            [[u64::MAX - 100, u64::MAX - 90], [0, 25]],
            "raw ticks preserved"
        );
        let durations: Vec<_> = pairs
            .iter()
            .map(|[a, b]| timestamp_millis(b - a, 1_000_000.0))
            .collect();
        assert_eq!(
            durations,
            vec![10.0, 25.0],
            "subtraction must precede floating-point conversion"
        );
        let wrapped: Vec<_> = [10_u64, 5].into_iter().flat_map(u64::to_le_bytes).collect();
        assert!(decode(&wrapped, 1)?.is_none(), "discard wrapping interval");
        assert!(decode(&bytes, 1).is_err(), "reject wrong length");
        Ok(())
    }
}
