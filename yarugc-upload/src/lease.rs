// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Bounded rotating host-write buffers on the application's own GPU device.
//!
//! On shared memory the published buffer is itself the GPU resource. On a
//! discrete or browser device it is the source of an encoded transfer. A slot
//! becomes writable again only after asynchronous remapping completes.

use anyhow::{Context, Result, ensure};
use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

const READY: u8 = 0;
const HOST: u8 = 1;
const DEVICE: u8 = 2;
const MAPPING: u8 = 3;
const FAILED: u8 = 4;

/// Placement of a CPU-written resource after publication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeasePlacement {
    /// Keep a GPU-readable primary buffer in shared memory.
    Shared,
    /// Copy the published range to a device-local resource.
    Staging,
}

impl LeasePlacement {
    /// Request this optional feature at device creation on integrated GPUs.
    /// No feature is required for the portable staging path.
    #[must_use = "Include supported features when requesting the host device"]
    pub fn optional_features(adapter: &wgpu::Adapter) -> wgpu::Features {
        if adapter.get_info().device_type == wgpu::DeviceType::IntegratedGpu {
            adapter.features() & wgpu::Features::MAPPABLE_PRIMARY_BUFFERS
        } else {
            wgpu::Features::empty()
        }
    }

    /// Select placement using the actual adapter and enabled device features.
    #[must_use = "Use the selected buffer placement"]
    pub fn for_device(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        let feature = Self::optional_features(adapter);
        if !feature.is_empty() && device.features().contains(feature) {
            Self::Shared
        } else {
            Self::Staging
        }
    }

    fn usage(self, primary: wgpu::BufferUsages) -> wgpu::BufferUsages {
        let base = wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC;
        match self {
            Self::Shared => base | primary,
            Self::Staging => base,
        }
    }
}

#[derive(Debug)]
struct Slot {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
}

/// A fixed-capacity ring of independently mapped buffers.
///
/// Acquire on the producer thread, write directly into the mapped allocation,
/// then send the published lease to the render thread. Retain shared leases
/// for as long as their data is visible; retire staging leases immediately
/// after their last copy submission. No additional device or queue is owned.
///
/// A ring never grows or waits when exhausted. Its owner may replace it
/// explicitly when the workload's allocation budget changes.
#[derive(Debug)]
pub struct WriteRing {
    slots: Vec<Slot>,
    next: usize,
    capacity: usize,
    placement: LeasePlacement,
}

impl WriteRing {
    /// Allocate the ring once, with every slot initially writable.
    ///
    /// The caller sets both the per-slot size and total number of slots. Use
    /// three slots for an ordinary streaming staging workload, or enough
    /// shared slots to cover the required retention and in-flight work.
    ///
    /// # Errors
    /// Rejects unsupported placement, usage, unaligned sizes and limits.
    pub fn new(
        device: &wgpu::Device,
        label: &str,
        placement: LeasePlacement,
        primary_usage: wgpu::BufferUsages,
        capacity: usize,
        slots: NonZeroUsize,
    ) -> Result<Self> {
        ensure!(
            !primary_usage.intersects(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::MAP_WRITE),
            "lease owns the mapping usage"
        );
        let size = u64::try_from(capacity)?;
        ensure!(
            size > 0
                && size.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
                && size <= device.limits().max_buffer_size,
            "invalid write ring slot size"
        );
        ensure!(
            capacity.checked_mul(slots.get()).is_some(),
            "write ring allocation size overflow"
        );
        if placement == LeasePlacement::Shared {
            ensure!(
                device
                    .features()
                    .contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS),
                "shared primary mapping not enabled on device"
            );
            ensure!(
                !primary_usage.contains(wgpu::BufferUsages::STORAGE)
                    || size <= device.limits().max_storage_buffer_binding_size,
                "write ring exceeds storage binding limit"
            );
            ensure!(
                !primary_usage.contains(wgpu::BufferUsages::UNIFORM)
                    || size <= device.limits().max_uniform_buffer_binding_size,
                "write ring exceeds uniform binding limit"
            );
        }
        let usage = placement.usage(primary_usage);
        let mut buffers = Vec::new();
        buffers.try_reserve_exact(slots.get())?;
        for _ in 0..slots.get() {
            buffers.push(Slot {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size,
                    usage,
                    mapped_at_creation: true,
                }),
                state: Arc::new(AtomicU8::new(READY)),
            });
        }
        Ok(Self {
            slots: buffers,
            next: 0,
            capacity,
            placement,
        })
    }

    /// Actual bounded buffer capacity (excluding driver allocation overhead).
    #[must_use = "Account for the ring allocation"]
    pub const fn allocated_bytes(&self) -> usize {
        self.capacity * self.slots.len()
    }

    /// Number of unusable slots, e.g. after a failed device map.
    #[must_use = "Observe mapping failures and abandoned published leases"]
    pub fn failed_slots(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.state.load(Ordering::Acquire) == FAILED)
            .count()
    }

    /// Try to acquire an already mapped slot without waiting or allocating.
    ///
    /// A busy ring returns None. A slot with a failed mapping is never reused.
    /// The host's existing device polling is responsible for callback progress.
    ///
    /// # Errors
    /// Reports an unexpected mapping failure.
    pub fn try_acquire(&mut self) -> Result<Option<HostWriteLease>> {
        for _ in 0..self.slots.len() {
            let slot = &self.slots[self.next];
            self.next = (self.next + 1) % self.slots.len();
            if slot.state.load(Ordering::Acquire) != READY {
                continue;
            }
            slot.state.store(HOST, Ordering::Release);
            let view = match slot.buffer.get_mapped_range_mut(..) {
                Ok(view) => view,
                Err(error) => {
                    slot.state.store(FAILED, Ordering::Release);
                    return Err(error).context("acquire mapped write ring slot");
                }
            };
            return Ok(Some(HostWriteLease {
                view: Some(view),
                buffer: slot.buffer.clone(),
                state: Arc::clone(&slot.state),
                written: 0,
                placement: self.placement,
            }));
        }
        Ok(None)
    }
}

/// Exclusive host ownership of one mapped slot.
///
/// The cursor is ordinary thread-local state: appending records does not
/// allocate, take a lock or perform an atomic operation. Dropping an
/// unpublished lease returns its still-mapped slot to the ring.
#[derive(Debug)]
#[must_use = "Publish or discard the host write lease"]
pub struct HostWriteLease {
    view: Option<wgpu::BufferViewMut>,
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    written: usize,
    placement: LeasePlacement,
}

impl HostWriteLease {
    /// Logical bytes already written.
    #[must_use = "Use the written byte count"]
    pub const fn len(&self) -> usize {
        self.written
    }

    /// Whether no data has been appended.
    #[must_use = "Avoid publishing empty buffers"]
    pub const fn is_empty(&self) -> bool {
        self.written == 0
    }

    /// Append directly to the mapped allocation, returning false if full.
    /// A failed append leaves the cursor and data unchanged.
    #[must_use = "Handle a full write slot"]
    pub fn append(&mut self, bytes: &[u8]) -> bool {
        let Some(view) = self.view.as_mut() else {
            return false;
        };
        let Some(end) = self.written.checked_add(bytes.len()) else {
            return false;
        };
        if end > view.len() {
            return false;
        }
        view.slice(self.written..end).copy_from_slice(bytes);
        self.written = end;
        true
    }

    /// Append a fixed-layout GPU record without creating a temporary allocation.
    #[must_use = "Handle a full write slot"]
    pub fn push<T: bytemuck::Pod>(&mut self, record: &T) -> bool {
        self.append(bytemuck::bytes_of(record))
    }

    /// Release host access and publish the resource to the device.
    ///
    /// A partial final copy word is zero-padded. Empty leases are simply
    /// returned to the ring and do not require a GPU handoff.
    #[must_use = "Retain the published lease through its final GPU submission"]
    #[track_caller]
    pub fn publish(mut self) -> Option<PublishedLease> {
        if self.is_empty() {
            return None;
        }
        // Ring capacity is copy-aligned and bounds were checked by append.
        let aligned = self
            .written
            .next_multiple_of(usize::try_from(wgpu::COPY_BUFFER_ALIGNMENT).ok()?);
        let mut view = self.view.take()?;
        if aligned != self.written {
            view.slice(self.written..aligned)
                .copy_from_slice(&[0; 3][..aligned - self.written]);
        }
        drop(view);
        self.buffer.unmap();
        self.state.store(DEVICE, Ordering::Release);
        let kind = match self.placement {
            LeasePlacement::Shared => crate::UploadKind::MappedShared,
            LeasePlacement::Staging => crate::UploadKind::MappedStaging,
        };
        crate::record(
            crate::UploadSource::at(std::panic::Location::caller(), kind),
            self.written as u64,
            None,
        );
        Some(PublishedLease {
            buffer: self.buffer.clone(),
            state: Arc::clone(&self.state),
            len: self.written as u64,
            copy_size: aligned as u64,
            placement: self.placement,
            retired: false,
        })
    }
}

impl Drop for HostWriteLease {
    fn drop(&mut self) {
        if let Some(view) = self.view.take() {
            drop(view);
            self.state.store(READY, Ordering::Release);
        }
    }
}

/// Device ownership of a published slot. The buffer must remain unmapped
/// until every command that references it has been submitted.
#[derive(Debug)]
#[must_use = "Retain and retire the device lease after its last submission"]
pub struct PublishedLease {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    len: u64,
    copy_size: u64,
    placement: LeasePlacement,
    retired: bool,
}

impl PublishedLease {
    /// Underlying buffer for GPU binding or transfer. Do not retain or use a
    /// clone after retiring this lease.
    #[must_use = "Bind or copy the published buffer"]
    pub const fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    /// Logical payload size, excluding any copy-alignment padding.
    #[must_use = "Use only the published logical range"]
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Published leases are always nonempty.
    #[must_use = "Check the logical payload size"]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Placement of this buffer.
    #[must_use = "Select direct binding or staging copy"]
    pub const fn placement(&self) -> LeasePlacement {
        self.placement
    }

    /// Encode one exact, copy-aligned transfer into a resident destination.
    ///
    /// # Errors
    /// Rejects invalid destination usage, alignment and extent.
    pub fn copy_to(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        destination: &wgpu::Buffer,
        offset: u64,
    ) -> Result<()> {
        ensure!(
            destination.usage().contains(wgpu::BufferUsages::COPY_DST)
                && destination != &self.buffer
                && offset.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
                && offset
                    .checked_add(self.copy_size)
                    .is_some_and(|end| end <= destination.size()),
            "invalid write lease copy destination"
        );
        encoder.copy_buffer_to_buffer(&self.buffer, 0, destination, offset, self.copy_size);
        Ok(())
    }

    /// Return the slot to its producer asynchronously. Call only AFTER
    /// submitting its final GPU use, not merely after encoding that use.
    /// A subsequent successful map callback is the ownership handoff.
    pub fn retire(mut self) {
        // Disarm before scheduling the callback: the producer can already
        // have acquired and published this slot again when our Drop runs.
        self.retired = true;
        self.state.store(MAPPING, Ordering::Release);
        let state = Arc::clone(&self.state);
        self.buffer
            .map_async(wgpu::MapMode::Write, .., move |result| {
                state.store(
                    if result.is_ok() { READY } else { FAILED },
                    Ordering::Release,
                );
            });
    }
}

impl Drop for PublishedLease {
    fn drop(&mut self) {
        // A dropped published lease without a final submission boundary
        // cannot safely be remapped. Quarantine it until the ring is dropped.
        if !self.retired {
            self.state.store(FAILED, Ordering::Release);
        }
    }
}
