// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Thread-local scope guards and bounded lane publication.

use super::{
    ACTIVE_TOKEN, Interval, LaneInfo, RecorderConfig, RecordingState, SESSION, Shared, TraceChunk,
    lock, now_ns, register_site,
};
use crate::upload::{HostWriteLease, WriteRing};
use anyhow::Result;
use std::{
    cell::RefCell,
    marker::PhantomData,
    sync::{Arc, Mutex, OnceLock, TryLockError, Weak, atomic::Ordering},
};

#[derive(Debug)]
pub(super) struct SealedChunk {
    epoch: u64,
    lane: u32,
    max_depth: u32,
    bounds: [u64; 2],
    lease: HostWriteLease,
}

impl SealedChunk {
    pub(super) fn publish(self) -> Option<TraceChunk> {
        let lease = self.lease.publish()?;
        // Admission validates records_per_slot fits in u32.
        let records = u32::try_from(lease.len() / size_of::<Interval>() as u64).unwrap_or(u32::MAX);
        Some(TraceChunk {
            epoch: self.epoch,
            lane: self.lane,
            max_depth: self.max_depth,
            bounds: self.bounds,
            records,
            lease,
        })
    }
}

// A small write combiner, not a second trace history. Mapped GPU memory
// may be write-combined: a locked instruction after every 24-byte write
// forces a partial write-buffer drain. Six cache lines of contiguous records
// amortize that cost. The frame boundary flushes the remaining partial batch.
const WRITE_BATCH_RECORDS: usize = 16;

#[derive(Debug)]
struct Writer {
    ring: Option<WriteRing>,
    current: Option<HostWriteLease>,
    pending: [Interval; WRITE_BATCH_RECORDS],
    pending_len: usize,
    capacity: usize,
    remaining: usize,
    sealed: Vec<SealedChunk>,
    epoch: u64,
    max_depth: u32,
    bounds: [u64; 2],
    blocked: bool,
}

impl Writer {
    fn advance(&mut self, lane: u32, epoch: u64) {
        if self.epoch == epoch {
            return;
        }
        self.flush();
        if let Some(lease) = self.current.take()
            && !lease.is_empty()
        {
            // Moving a mapped lease does not call the driver. Its actual
            // unmap is performed outside the producer critical section.
            self.sealed.push(SealedChunk {
                epoch: self.epoch,
                lane,
                max_depth: self.max_depth,
                bounds: self.bounds,
                lease,
            });
        }
        self.epoch = epoch;
        self.max_depth = 0;
        self.bounds = [u64::MAX, 0];
        self.blocked = false;
        self.remaining = self.capacity;
    }

    fn flush(&mut self) {
        if self.pending_len == 0 {
            return;
        }
        // Every accepted record reserved its place in the exclusive lease
        // before entering this combiner. No other writer can consume it.
        assert!(
            self.current.as_mut().is_some_and(|lease| {
                lease.append(bytemuck::cast_slice(&self.pending[..self.pending_len]))
            }),
            "reserved trace batch must fit its owned lease"
        );
        self.pending_len = 0;
    }

    fn append(&mut self, record: &Interval) -> bool {
        if self.blocked {
            return false;
        }
        if self.current.is_none() {
            self.current = self
                .ring
                .as_mut()
                .and_then(|ring| ring.try_acquire().ok().flatten());
        }
        if self.current.is_none() || self.remaining == 0 {
            self.blocked = true;
            return false;
        }
        self.pending[self.pending_len] = *record;
        self.pending_len += 1;
        self.remaining -= 1;
        if self.pending_len == WRITE_BATCH_RECORDS {
            self.flush();
        }
        self.max_depth = self.max_depth.max(record.depth);
        self.bounds[0] = self.bounds[0].min(record.start_ns);
        self.bounds[1] = self.bounds[1].max(record.end_ns);
        true
    }
}

#[derive(Debug)]
pub(super) struct Lane {
    pub(super) info: LaneInfo,
    state: Arc<RecordingState>,
    writer: Mutex<Writer>,
}

impl Lane {
    pub(super) fn new(
        device: &wgpu::Device,
        config: RecorderConfig,
        state: Arc<RecordingState>,
        id: u32,
    ) -> Result<Self> {
        let ring = WriteRing::new(
            device,
            "CPU trace frame",
            config.placement,
            wgpu::BufferUsages::STORAGE,
            config.slot_bytes()?,
            config.slots_per_lane,
        )?;
        let mut sealed = Vec::new();
        // One descriptor per owned ring slot; no per-frame descriptor allocation.
        sealed.try_reserve_exact(config.slots_per_lane.get())?;
        let epoch = state.epoch.load(Ordering::Acquire);
        Ok(Self {
            info: LaneInfo {
                id,
                name: std::thread::current().name().unwrap_or_default().into(),
            },
            state,
            writer: Mutex::new(Writer {
                ring: Some(ring),
                current: None,
                pending: [<Interval as bytemuck::Zeroable>::zeroed(); WRITE_BATCH_RECORDS],
                pending_len: 0,
                capacity: config.records_per_slot.get(),
                remaining: config.records_per_slot.get(),
                sealed,
                epoch,
                max_depth: 0,
                bounds: [u64::MAX, 0],
                blocked: false,
            }),
        })
    }

    fn record(&self, token: u64, record: &Interval) {
        if self.state.token.load(Ordering::Acquire) != token {
            return;
        }
        // Only this producer and the frame boundary can touch this lane.
        // No global scope lock, and neither path waits for the other.
        let mut writer = match self.writer.try_lock() {
            Ok(writer) => writer,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.state.omit();
                return;
            }
        };
        if self.state.token.load(Ordering::Acquire) != token {
            return;
        }
        writer.advance(self.info.id, self.state.epoch.load(Ordering::Acquire));
        if !writer.append(record) {
            self.state.omit();
        }
    }

    pub(super) fn seal(&self, epoch: u64, completed: &mut Vec<SealedChunk>, final_boundary: bool) {
        let mut writer = if final_boundary {
            // Recording is already disabled. Wait only for an in-flight
            // producer to finish its bounded write, never for a GPU fence.
            lock(&self.writer)
        } else {
            match self.writer.try_lock() {
                Ok(writer) => writer,
                Err(TryLockError::Poisoned(error)) => error.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            }
        };
        // A producer can have observed this boundary already. Do not close
        // its new frame allocation prematurely.
        writer.advance(self.info.id, epoch);
        completed.append(&mut writer.sealed);
        drop(writer);
    }

    pub(super) fn close(&self) {
        let mut writer = lock(&self.writer);
        writer.current = None;
        writer.pending_len = 0;
        writer.sealed.clear();
        writer.ring = None;
    }
}

struct ThreadState {
    token: u64,
    depth: u32,
    state: Option<Arc<RecordingState>>,
    lane: Option<Arc<Lane>>,
}

impl ThreadState {
    const fn new() -> Self {
        Self {
            token: 0,
            depth: 0,
            state: None,
            lane: None,
        }
    }

    fn prepare(&mut self, token: u64) -> bool {
        if token == 0 {
            return false;
        }
        if self.token != token {
            self.token = token;
            self.depth = 0;
            let shared = lock(&SESSION).as_ref().and_then(Weak::upgrade);
            self.configure(shared.as_deref(), token);
        }
        self.lane.is_some()
    }

    fn configure(&mut self, shared: Option<&Shared>, token: u64) {
        let Some(shared) =
            shared.filter(|shared| shared.state.token.load(Ordering::Acquire) == token)
        else {
            self.lane = None;
            self.state = None;
            return;
        };
        if self
            .state
            .as_ref()
            .is_none_or(|state| !Arc::ptr_eq(state, &shared.state))
        {
            self.lane = None;
        }
        self.state = Some(Arc::clone(&shared.state));
        if self.lane.is_none() {
            self.lane = shared.register_lane(token);
        }
    }

    fn omit(&self) {
        if let Some(state) = &self.state {
            state.omit();
        }
    }

    fn enter(&mut self, token: u64) -> Option<u32> {
        if !self.prepare(token) {
            self.omit();
            return None;
        }
        let depth = self.depth;
        self.depth = self.depth.checked_add(1)?;
        Some(depth)
    }
}

thread_local! {
    static THREAD: RefCell<ThreadState> = const { RefCell::new(ThreadState::new()) };
}

pub(super) fn prepare_current_thread(token: u64) -> bool {
    THREAD
        .try_with(|thread| thread.borrow_mut().prepare(token))
        .unwrap_or(false)
}

/// One lazily registered static instrumentation site.
#[derive(Debug, Default)]
pub struct ScopeSite {
    id: OnceLock<Option<u32>>,
}

impl ScopeSite {
    /// Create a callsite for use in a static variable.
    #[must_use = "Retain the callsite across invocations"]
    pub const fn new() -> Self {
        Self {
            id: OnceLock::new(),
        }
    }

    /// Open an optional same-thread scope. Disabled instrumentation does not
    /// evaluate the name, access TLS, or read the clock.
    #[inline]
    #[must_use = "Keep the guard alive for the measured scope"]
    pub fn enter(
        &'static self,
        name: impl FnOnce() -> &'static str,
        file: &'static str,
        line: u32,
    ) -> Option<TraceScope> {
        let token = ACTIVE_TOKEN.load(Ordering::Acquire);
        if token == 0 {
            return None;
        }
        let scope_id = (*self.id.get_or_init(|| register_site(name(), file, line)))?;
        let depth = THREAD
            .try_with(|thread| thread.borrow_mut().enter(token))
            .ok()??;
        Some(TraceScope {
            start_ns: now_ns(),
            scope_id,
            depth,
            token,
            not_send: PhantomData,
        })
    }
}

/// Lexically nested same-thread interval guard. No heap allocation or global
/// registration lock is required after the first invocation of a callsite.
#[derive(Debug)]
#[must_use = "Keep the guard alive for the measured scope"]
pub struct TraceScope {
    start_ns: u64,
    scope_id: u32,
    depth: u32,
    token: u64,
    not_send: PhantomData<*const ()>,
}

impl Drop for TraceScope {
    fn drop(&mut self) {
        let end_ns = now_ns();
        let _ = THREAD.try_with(|thread| {
            let mut thread = thread.borrow_mut();
            if thread.token != self.token {
                return;
            }
            thread.depth = thread.depth.saturating_sub(1);
            if let Some(lane) = &thread.lane {
                lane.record(
                    self.token,
                    &Interval {
                        start_ns: self.start_ns,
                        end_ns,
                        scope_id: self.scope_id,
                        depth: self.depth,
                    },
                );
            }
            drop(thread);
        });
    }
}
