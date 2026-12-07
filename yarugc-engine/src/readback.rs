// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Queue-ordered GPU-to-host snapshots and exclusive staging-buffer maps.
//!
//! Mapping does not allocate another CPU copy. Decode directly from the
//! mapped bytes, then release the buffer even if the decoder fails.

mod texture;
pub use texture::{PendingTextureReadback, TextureReadback, TextureRows};

use crate::gpu_work::{Recording, SubmissionStamp, SubmissionState};
use futures_channel::oneshot;
use std::{io, marker::PhantomData, ops::Range};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn validate_range(size: u64, range: &Range<u64>) -> io::Result<()> {
    if range.start >= range.end
        || range.end > size
        || !range.start.is_multiple_of(wgpu::MAP_ALIGNMENT)
        || !(range.end - range.start).is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
    {
        return Err(invalid("invalid GPU readback range"));
    }
    Ok(())
}

#[derive(Debug)]
struct MapLease {
    buffer: wgpu::Buffer,
    range: Range<u64>,
}

impl MapLease {
    fn decode<R>(self, decode: impl FnOnce(&[u8]) -> R) -> io::Result<R> {
        let mapped = self
            .buffer
            .slice(self.range.clone())
            .get_mapped_range()
            .map_err(io::Error::other)?;
        Ok(decode(&mapped))
    }
}

impl Drop for MapLease {
    fn drop(&mut self) {
        self.buffer.unmap();
    }
}

#[derive(Debug)]
struct InFlight {
    lease: MapLease,
    receiver: oneshot::Receiver<Result<(), wgpu::BufferAsyncError>>,
}

/// Exclusive asynchronous mapping of an existing staging buffer.
///
/// The caller must not map or use the buffer independently until this
/// object is consumed or dropped. Dropping it cancels a pending map.
#[derive(Debug)]
pub struct PendingMap {
    in_flight: Option<InFlight>,
}

impl PendingMap {
    /// Map an existing staging range after its GPU submission.
    ///
    /// # Errors
    /// Rejects missing mapping usage and invalid byte ranges.
    pub fn begin(buffer: &wgpu::Buffer, range: Range<u64>) -> io::Result<Self> {
        if !buffer.usage().contains(wgpu::BufferUsages::MAP_READ) {
            return Err(invalid("GPU staging buffer lacks MAP_READ"));
        }
        validate_range(buffer.size(), &range)?;
        Ok(Self::start(buffer.clone(), range))
    }

    fn start(buffer: wgpu::Buffer, range: Range<u64>) -> Self {
        let (sender, receiver) = oneshot::channel();
        buffer
            .slice(range.clone())
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        Self {
            in_flight: Some(InFlight {
                lease: MapLease { buffer, range },
                receiver,
            }),
        }
    }

    /// Probe completion and decode mapped bytes without a temporary copy.
    ///
    /// The caller polls the device externally. A successful callback is
    /// consumed exactly once, including if decoding returns an error.
    ///
    /// # Errors
    /// Reports mapping failure, disconnection, or repeated consumption.
    pub fn try_read<R>(&mut self, decode: impl FnOnce(&[u8]) -> R) -> io::Result<Option<R>> {
        let flight = self
            .in_flight
            .as_mut()
            .ok_or_else(|| invalid("GPU readback already consumed"))?;
        let result = match flight.receiver.try_recv() {
            Ok(Some(result)) => result.map_err(io::Error::other),
            Ok(None) => return Ok(None),
            Err(error) => Err(io::Error::other(error)),
        };
        let flight = self
            .in_flight
            .take()
            .ok_or_else(|| invalid("GPU readback already consumed"))?;
        result?;
        flight.lease.decode(decode).map(Some)
    }

    /// Await completion without blocking a browser event loop. Native callers
    /// must continue polling the device from their runtime.
    ///
    /// # Errors
    /// Reports mapping failure, disconnection, or repeated consumption.
    #[cfg_attr(
        target_arch = "wasm32",
        expect(
            clippy::future_not_send,
            reason = "WebGPU mapped buffers are local to the JavaScript thread."
        )
    )]
    pub async fn read<R>(
        mut self,
        decode: impl FnOnce(&[u8]) -> io::Result<R> + Send,
    ) -> io::Result<R> {
        let InFlight { lease, receiver } = self
            .in_flight
            .take()
            .ok_or_else(|| invalid("GPU readback already consumed"))?;
        receiver
            .await
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
        lease.decode(decode)?
    }

    /// Wait for a diagnostic map on native targets, then decode its bytes.
    ///
    /// Interactive frame processing should use the nonblocking probe.
    ///
    /// # Errors
    /// Reports polling, mapping, or incomplete callback errors.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait<R>(
        mut self,
        device: &wgpu::Device,
        decode: impl FnOnce(&[u8]) -> R,
    ) -> io::Result<R> {
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(io::Error::other)?;
        self.try_read(decode)?
            .ok_or_else(|| io::Error::other("GPU readback callback unfinished"))
    }
}

/// An encoded copy awaiting submission and asynchronous mapping.
#[derive(Debug)]
pub struct RecordedReadback<T> {
    submission: SubmissionStamp,
    staging: wgpu::Buffer,
    marker: PhantomData<T>,
}

impl<T: bytemuck::Pod> RecordedReadback<T> {
    pub(crate) fn copy(
        device: &wgpu::Device,
        encoder: &mut Recording,
        source: &wgpu::Buffer,
        offset: u64,
        size: u64,
    ) -> Self {
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("GPU state snapshot"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder
            .encoder()
            .copy_buffer_to_buffer(source, offset, &staging, 0, size);
        Self {
            submission: encoder.submission().stamp(),
            staging,
            marker: PhantomData,
        }
    }

    /// Begin asynchronous mapping after the producing recording has been submitted.
    ///
    /// # Errors
    /// Rejects snapshots whose producing recording is pending or abandoned.
    pub fn begin(self) -> io::Result<PendingReadback<T>> {
        match self.submission.state() {
            SubmissionState::Recording => {
                return Err(invalid("GPU snapshot has not been submitted"));
            }
            SubmissionState::Abandoned => {
                return Err(invalid("GPU snapshot recording was abandoned"));
            }
            SubmissionState::Submitted => {}
        }
        let size = self.staging.size();
        Ok(PendingReadback {
            map: PendingMap::start(self.staging, 0..size),
            marker: PhantomData,
        })
    }
}

/// A submitted typed snapshot awaiting mapping completion.
#[derive(Debug)]
pub struct PendingReadback<T> {
    map: PendingMap,
    marker: PhantomData<T>,
}

impl<T: bytemuck::Pod> PendingReadback<T> {
    /// Nonblocking completion probe. Poll the device externally.
    ///
    /// # Errors
    /// Reports failed mapping, invalid data or repeated consumption.
    pub fn try_take(&mut self) -> io::Result<Option<Vec<T>>> {
        self.map
            .try_read(|bytes| {
                bytemuck::try_cast_slice::<u8, T>(bytes)
                    .map(<[T]>::to_vec)
                    .map_err(|error| io::Error::other(error.to_string()))
            })?
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_range_checks_alignment_and_bounds() {
        assert!(
            validate_range(32, &(8..20)).is_ok(),
            "aligned subrange must be accepted"
        );
        assert!(
            validate_range(32, &(0..32)).is_ok(),
            "whole buffer must be accepted"
        );
        for (start, end) in [(0, 0), (8, 4), (4, 8), (8, 13), (24, 36)] {
            let range = start..end;
            assert!(
                validate_range(32, &range).is_err(),
                "invalid range {range:?} accepted"
            );
        }
    }
}
