// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU-resident append-only geometry and mutable suffix updates.

use anyhow::{Context, Result, ensure};
use std::ops::Range;

mod dense;
pub use dense::{DenseTransfer, DenseUploadError, DenseUploadLayout, dense_transfer};

/// Minimal aligned upload span for an existing logical buffer.
///
/// A shorter buffer does not require clearing stale trailing storage.
/// # Errors
/// Rejects byte extents that are not aligned to GPU copy words.
pub fn changed_upload_span(previous: &[u8], current: &[u8]) -> Result<Option<Range<usize>>> {
    ensure!(
        previous.len().is_multiple_of(4) && current.len().is_multiple_of(4),
        "unaligned GPU upload extent"
    );
    let shared = previous.len().min(current.len());
    let (old, new) = (&previous[..shared], &current[..shared]);
    // Identical frames use the standard library's bulk equality path.
    if old == new {
        return Ok((current.len() > shared).then_some(shared..current.len()));
    }
    let words = || old.as_chunks::<4>().0.iter().zip(new.as_chunks::<4>().0);
    let first = words()
        .position(|(a, b)| a != b)
        .context("missing changed GPU word")?
        * 4;
    let last = if current.len() > shared {
        current.len()
    } else {
        (words()
            .rposition(|(a, b)| a != b)
            .context("missing changed GPU word")?
            + 1)
            * 4
    };
    Ok(Some(first..last))
}

/// Traffic emitted by one successful logical buffer update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferUpdate {
    /// Bytes written from the host, including copy alignment.
    pub uploaded_bytes: usize,
    /// Previously resident bytes copied to a new GPU allocation.
    pub copied_bytes: usize,
    /// Whether the underlying GPU buffer handle changed.
    pub reallocated: bool,
}

#[derive(Debug, Default)]
struct Image {
    prefix: Option<usize>,
    suffix: Vec<u8>,
}

impl Image {
    fn len(&self) -> usize {
        self.prefix.unwrap_or_default() + self.suffix.len()
    }

    fn write_span(&self, bytes: &[u8], prefix: usize) -> Result<Option<Range<usize>>> {
        ensure!(
            prefix <= bytes.len() && prefix.is_multiple_of(4) && bytes.len().is_multiple_of(4),
            "invalid or unaligned resident buffer prefix"
        );
        let Some(old) = self.prefix else {
            return Ok((!bytes.is_empty()).then_some(0..bytes.len()));
        };
        // Reducing the immutable range revokes the old prefix promise.
        // We cannot compare bytes for which no host shadow was retained.
        if old > prefix {
            return Ok((!bytes.is_empty()).then_some(0..bytes.len()));
        }
        Ok(changed_upload_span(&self.suffix, &bytes[old..])?
            .map(|span| old + span.start..old + span.end))
    }

    fn record(&mut self, bytes: &[u8], prefix: usize, span: Option<&Range<usize>>) {
        let suffix = &bytes[prefix..];
        if self.prefix == Some(prefix) {
            self.suffix.resize(suffix.len(), 0);
            if let Some(range) = span {
                let range = range.start - prefix..range.end - prefix;
                self.suffix[range.clone()].copy_from_slice(&suffix[range]);
            }
        } else {
            // Promotion releases the old shadow allocation as well as its
            // logical extent. Never retain a duplicate immutable asset.
            self.suffix = suffix.to_vec();
        }
        self.prefix = Some(prefix);
    }
}

fn allocation_size(required: u64, limit: u64) -> Result<u64> {
    let aligned = limit & !3;
    ensure!(
        required <= aligned,
        "resident buffer exceeds GPU allocation limit"
    );
    Ok(required
        .checked_next_power_of_two()
        .unwrap_or(aligned)
        .min(aligned))
}

/// Grow-only allocation with an append-only immutable prefix.
///
/// Only the mutable suffix has a host shadow. The caller guarantees that
/// an unchanged or extended immutable prefix retains all its prior bytes.
/// Call [`Self::invalidate`] before replacing that prefix. Reducing the
/// prefix also invalidates the old promise and writes the new image.
///
/// Updates are ordered on the supplied queue, without waiting for the
/// GPU. Call before recording draws which use the new buffer. Existing
/// command buffers may retain the prior allocation but must be submitted
/// before modifying its contents.
#[derive(Debug)]
pub struct ResidentBuffer {
    label: &'static str,
    usage: wgpu::BufferUsages,
    buffer: wgpu::Buffer,
    image: Image,
}

impl ResidentBuffer {
    /// Allocate an empty, word-aligned buffer.
    #[must_use = "Retain the resident buffer across updates"]
    pub fn new(device: &wgpu::Device, label: &'static str, usage: wgpu::BufferUsages) -> Self {
        let usage = usage | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        Self {
            label,
            usage,
            buffer: Self::allocate(device, label, usage, 4),
            image: Image::default(),
        }
    }

    fn allocate(
        device: &wgpu::Device,
        label: &str,
        usage: wgpu::BufferUsages,
        size: u64,
    ) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage,
            mapped_at_creation: false,
        })
    }

    /// The current allocation. Rebind when an update reallocates it.
    #[must_use = "Use the current GPU buffer for draw or compute bindings"]
    pub const fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    /// Current logical byte extent, excluding unused GPU capacity.
    #[must_use = "Use the logical extent, not the allocated capacity"]
    pub fn len(&self) -> usize {
        self.image.len()
    }

    /// Whether there is any published logical content.
    #[must_use = "Check whether there is content to draw"]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Revoke the immutable prefix and release the host shadow.
    /// The GPU allocation is retained for reuse.
    pub fn invalidate(&mut self) {
        self.image = Image::default();
    }

    /// Update the logical image with the minimal aligned changed span.
    ///
    /// Reallocation copies the unchanged prefix of the old image on
    /// the device, then queues only the changed aligned span. Unchanged
    /// bytes are never uploaded merely because capacity grew. Shrinking
    /// changes the logical extent without clearing unused storage.
    ///
    /// # Errors
    /// Rejects unaligned extents, an invalid prefix or an allocation that
    /// exceeds device limits, leaving the previous image intact.
    #[track_caller]
    pub fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bytes: &[u8],
        immutable_prefix: usize,
    ) -> Result<BufferUpdate> {
        let span = self.image.write_span(bytes, immutable_prefix)?;
        let needed = u64::try_from(bytes.len().max(4))?;
        let reallocated = needed > self.buffer.size();
        let mut copied_bytes = 0;
        if reallocated {
            let capacity = allocation_size(needed, device.limits().max_buffer_size)?;
            let replacement = Self::allocate(device, self.label, self.usage, capacity);
            // Growth necessarily appends bytes beyond the old logical
            // extent. The changed span ends at the new extent, so all
            // reusable bytes precede it.
            copied_bytes = span
                .as_ref()
                .map_or(self.image.len(), |range| range.start.min(self.image.len()));
            if copied_bytes > 0 {
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("preserve resident buffer prefix"),
                });
                encoder.copy_buffer_to_buffer(
                    &self.buffer,
                    0,
                    &replacement,
                    0,
                    u64::try_from(copied_bytes)?,
                );
                // Submission flushes any preceding queued writes to the
                // old allocation. New writes occur after this copy.
                let _ = yarugc_upload::submit_commands(queue, [encoder.finish()])?;
            }
            self.buffer = replacement;
        }
        let producer = yarugc_upload::UploadSource::at(
            std::panic::Location::caller(),
            yarugc_upload::UploadKind::QueueBuffer,
        );
        let uploaded_bytes = span.as_ref().map_or(0, |range| {
            yarugc_upload::write_buffer_at(
                queue,
                &self.buffer,
                range.start as u64,
                &bytes[range.clone()],
                producer,
                Some(self.label),
            );
            range.len()
        });
        self.image.record(bytes, immutable_prefix, span.as_ref());
        Ok(BufferUpdate {
            uploaded_bytes,
            copied_bytes,
            reallocated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocation_respects_unaligned_limits_and_overflow() -> Result<()> {
        assert_eq!(allocation_size(52, 100)?, 64, "geometric capacity growth");
        assert_eq!(
            allocation_size(96, 101)?,
            100,
            "cap at aligned device limit"
        );
        assert!(
            allocation_size(104, 103).is_err(),
            "reject insufficient limit"
        );
        assert_eq!(
            allocation_size(u64::MAX - 3, u64::MAX)?,
            u64::MAX - 3,
            "power-of-two overflow capped"
        );
        Ok(())
    }

    #[test]
    fn mutable_bytes_promote_to_immutable_without_reupload() -> Result<()> {
        let mut image = Image::default();
        let mut bytes = vec![7; 32];
        assert_eq!(image.write_span(&bytes, 16)?, Some(0..32), "initial upload");
        image.record(&bytes, 16, Some(&(0..32)));
        assert_eq!(image.suffix.len(), 16, "shadow only mutable bytes");
        bytes.extend([8; 12]);
        assert_eq!(
            image.write_span(&bytes, 36)?,
            Some(32..44),
            "reuse previously mutable matching bytes"
        );
        image.record(&bytes, 36, Some(&(32..44)));
        assert_eq!(image.suffix.len(), 8, "promoted bytes no longer shadowed");
        assert_eq!(
            image.suffix.capacity(),
            8,
            "promoted immutable allocation released"
        );
        assert_eq!(
            image.write_span(&bytes, 8)?,
            Some(0..44),
            "shrinking immutable prefix revokes its promise"
        );
        assert!(
            image.write_span(&bytes, 45).is_err(),
            "invalid prefix rejected"
        );
        assert_eq!(image.len(), 44, "rejected plan does not mutate prior image");
        Ok(())
    }

    #[test]
    fn aligned_span_reconstructs_arbitrary_logical_images() -> Result<()> {
        let mut state = 0x1234_5678_u32;
        for old_len in (0..=128).step_by(4) {
            for new_len in (0..=128).step_by(4) {
                let mut next = || {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    state
                };
                let old = (0..old_len)
                    .map(|_| next().to_le_bytes()[0])
                    .collect::<Vec<_>>();
                let mut new = old.clone();
                new.resize(new_len, 0);
                if new_len > 0 {
                    for _ in 0..4 {
                        let at = next() as usize % new_len;
                        new[at] ^= next().to_le_bytes()[0];
                    }
                }
                let mut simulated = old.clone();
                simulated.resize(new_len, 0xa5);
                if let Some(span) = changed_upload_span(&old, &new)? {
                    assert!(
                        span.start.is_multiple_of(4)
                            && span.len().is_multiple_of(4)
                            && span.end <= new.len(),
                        "valid GPU word span"
                    );
                    simulated[span.clone()].copy_from_slice(&new[span]);
                }
                assert_eq!(
                    simulated, new,
                    "exact image for {old_len} to {new_len} bytes"
                );
            }
        }
        assert!(
            changed_upload_span(&[0; 3], &[0; 4]).is_err(),
            "unaligned source rejected"
        );
        Ok(())
    }
}
