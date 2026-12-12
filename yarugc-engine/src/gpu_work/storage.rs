// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared, queue-ordered storage ownership for independently bound GPU stages.
use super::{ReaderSet, RecordedValue, Recording, Submission};
use std::panic::Location;
use std::{
    io,
    sync::{Arc, Mutex},
};
use yarugc_upload::{PreparedBufferCopy, UploadKind, UploadSource, initialize_at};

#[derive(Debug)]
struct State {
    ready: RecordedValue<bool>,
    readers: ReaderSet,
}

/// One allocation with shared recording hazards. Clones share both storage
/// and access state, so cached bind groups do not create independent owners.
#[derive(Clone, Debug)]
pub struct TrackedStorage {
    buffer: wgpu::Buffer,
    state: Arc<Mutex<State>>,
}

impl TrackedStorage {
    fn new(buffer: wgpu::Buffer, ready: bool) -> Self {
        Self {
            buffer,
            state: Arc::new(Mutex::new(State {
                ready: RecordedValue::new(ready),
                readers: ReaderSet::default(),
            })),
        }
    }

    /// Allocate initialized storage from CPU data, with a unique hazard owner.
    /// # Errors
    /// Invalid extent or unavailable mapped GPU storage.
    #[track_caller]
    pub fn from_data(
        device: &wgpu::Device,
        descriptor: &wgpu::util::BufferInitDescriptor<'_>,
    ) -> io::Result<Self> {
        Ok(Self::new(
            initialize_at(
                device,
                descriptor,
                UploadSource::at(Location::caller(), UploadKind::Initialize),
            )?,
            true,
        ))
    }

    /// Allocate storage whose first complete GPU write has yet to be recorded.
    #[must_use = "Keep the shared storage ownership handle"]
    pub fn allocate(device: &wgpu::Device, descriptor: &wgpu::BufferDescriptor<'_>) -> Self {
        Self::new(device.create_buffer(descriptor), false)
    }

    /// Allocate storage with the GPU API's guaranteed initial zero contents.
    #[must_use = "Keep the shared storage ownership handle"]
    pub fn zeroed(device: &wgpu::Device, descriptor: &wgpu::BufferDescriptor<'_>) -> Self {
        Self::new(device.create_buffer(descriptor), true)
    }

    // Only engine allocation sites may adopt freshly created raw buffers.
    pub(crate) fn from_initialized(buffer: wgpu::Buffer) -> Self {
        Self::new(buffer, true)
    }

    pub(crate) fn from_uninitialized(buffer: wgpu::Buffer) -> Self {
        Self::new(buffer, false)
    }

    /// Raw binding identity. Bind groups can be cached freely, but actual
    /// access must be reserved when its commands are encoded.
    #[must_use = "Bind the allocation without duplicating its contents"]
    pub const fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    /// Reserve a raw GPU read before opening a pass that binds this allocation.
    /// # Errors
    /// Rejects uninitialized storage or an unrelated pending write.
    pub fn reserve_read(&self, recording: &Recording) -> io::Result<()> {
        reserve(&[StorageAccess::Read(self)], recording.submission())
    }
}

/// Access to a complete allocation in one GPU stage. A write-only stage
/// initializes the entire logical allocation; partial writes require `ReadWrite`.
#[derive(Clone, Copy, Debug)]
pub enum StorageAccess<'a> {
    /// Read already initialized contents.
    Read(&'a TrackedStorage),
    /// Replace the complete contents.
    Write(&'a TrackedStorage),
    /// Read and modify already initialized contents.
    ReadWrite(&'a TrackedStorage),
}

#[derive(Clone, Copy)]
struct Mode {
    read: bool,
    write: bool,
}

impl StorageAccess<'_> {
    const fn entry(&self) -> (&TrackedStorage, Mode) {
        match self {
            Self::Read(storage) => (
                storage,
                Mode {
                    read: true,
                    write: false,
                },
            ),
            Self::Write(storage) => (
                storage,
                Mode {
                    read: false,
                    write: true,
                },
            ),
            Self::ReadWrite(storage) => (
                storage,
                Mode {
                    read: true,
                    write: true,
                },
            ),
        }
    }
}

fn coalesce<'a>(accesses: &'a [StorageAccess<'_>]) -> io::Result<Vec<(&'a TrackedStorage, Mode)>> {
    let mut entries = accesses
        .iter()
        .map(StorageAccess::entry)
        .collect::<Vec<_>>();
    // Acquire locks in stable allocation order even when callers use
    // different input/output order. Coalesce in-place reads and writes.
    entries.sort_unstable_by(|a, b| a.0.buffer().cmp(b.0.buffer()));
    let mut unique: Vec<(&TrackedStorage, Mode)> = Vec::with_capacity(entries.len());
    for (storage, mode) in entries {
        if let Some((previous, accumulated)) = unique.last_mut()
            && previous.buffer() == storage.buffer()
        {
            if !Arc::ptr_eq(&previous.state, &storage.state) {
                return Err(io::Error::other(
                    "independently tracked aliases of GPU storage",
                ));
            }
            accumulated.read |= mode.read;
            accumulated.write |= mode.write;
        } else {
            unique.push((storage, mode));
        }
    }
    Ok(unique)
}

fn reserve(accesses: &[StorageAccess<'_>], submission: &Submission) -> io::Result<()> {
    let entries = coalesce(accesses)?;
    let mut states = entries
        .iter()
        .map(|(storage, _)| {
            storage
                .state
                .lock()
                .map_err(|_| io::Error::other("poisoned GPU storage state"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    // Validate every member before reserving any. A failed stage cannot
    // publish a different output as initialized or leave a pending reader.
    for ((_, mode), state) in entries.iter().zip(&mut states) {
        let ready = state.ready.available(Some(submission))?;
        if mode.read && !ready {
            return Err(io::Error::other("GPU storage has no initialized contents"));
        }
        if mode.write {
            state.readers.prepare_write(submission)?;
        }
    }
    for ((_, mode), state) in entries.iter().zip(&mut states) {
        if mode.write {
            state.ready.record(submission, true);
        } else {
            state.readers.reserve(submission);
        }
    }
    drop(states);
    Ok(())
}

impl Recording {
    /// Reserve all inputs and outputs atomically, then encode one infallible
    /// GPU stage. Validate dispatch dimensions and bindings before calling.
    /// Only actual queue submission publishes the new contents.
    ///
    /// # Errors
    /// Rejects conflicting pending accesses, uninitialized reads or
    /// independently tracked aliases before invoking the encoding closure.
    pub fn encode_storage(
        &mut self,
        accesses: &[StorageAccess<'_>],
        encode: impl FnOnce(&mut wgpu::CommandEncoder),
    ) -> io::Result<()> {
        reserve(accesses, self.submission())?;
        encode(self.encoder());
        Ok(())
    }

    /// Upload CPU data as a discardable GPU copy, rather than a queue write.
    /// Full replacement can initialize storage; a partial update requires
    /// existing contents. The copy must satisfy WebGPU alignment.
    ///
    /// # Errors
    /// Rejects invalid ranges, missing `COPY_DST` usage, conflicting accesses,
    /// or unavailable mapped staging storage.
    #[track_caller]
    pub fn upload_storage(
        &mut self,
        device: &wgpu::Device,
        destination: &TrackedStorage,
        offset: u64,
        bytes: &[u8],
    ) -> io::Result<()> {
        let producer = UploadSource::at(Location::caller(), UploadKind::RecordedBuffer);
        // Allocate before reserving access. A failed map cannot publish a
        // write reservation or initialize a still-unwritten destination.
        let copy = PreparedBufferCopy::new(device, destination.buffer(), offset, bytes, producer)?;
        let access = if copy.replaces_destination() {
            StorageAccess::Write(destination)
        } else {
            StorageAccess::ReadWrite(destination)
        };
        self.encode_storage(&[access], |encoder| copy.encode(encoder))
    }
}
