// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared resident terrain payloads and exact local dependency snapshots.

use crate::{
    buffer::changed_upload_span,
    gpu_work::{Submission, SubmissionStamp, SubmissionState},
};
use anyhow::{Context, Result, ensure};
use bytemuck::Pod;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};
use yarugc_upload::QueueUploadExt;

/// Immutable source geometry with its independent GPU anchor record.
#[derive(Clone, Debug)]
pub struct SlotPayload<K, A> {
    /// Logical terrain identity, independent of physical slot.
    pub identity: K,
    /// Application-defined fixed GPU anchor record.
    pub anchor: A,
    /// Source vertex data, shared with the producing cut.
    pub bytes: Arc<[u8]>,
}

/// Raw GPU refinement and already-packed CPU geometry have different
/// invalidation contracts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadMode {
    /// Refine on source allocation identity changes, even for equal bytes.
    RawSource,
    /// Compare content and upload just the changed aligned span.
    Packed,
}

/// Prevalidated upload for one physical slot.
#[derive(Debug)]
pub struct SlotUpload<K, A> {
    /// Physical slot.
    pub slot: u32,
    /// Next immutable source payload.
    pub payload: SlotPayload<K, A>,
    /// Source bytes to upload, if any.
    pub vertices: Option<Range<usize>>,
    /// Whether the anchor must be uploaded.
    pub anchor: bool,
}

/// Device-to-device preservation traffic during an arena fork.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyStats {
    /// Retained final vertex bytes copied from the old arena.
    pub vertex_bytes: usize,
    /// Retained anchor bytes copied from the old arena.
    pub anchor_bytes: usize,
    /// Number of coalesced GPU copy commands.
    pub commands: usize,
}

/// Host uploads and device preservation traffic for a validated cut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadStats {
    /// Slots with changed vertices or anchors.
    pub slots: usize,
    /// Vertex bytes written, including alignment padding.
    pub vertex_bytes: usize,
    /// Anchor bytes written.
    pub anchor_bytes: usize,
    /// Device preservation traffic, zero for in-place updates.
    pub copies: CopyStats,
}

/// An immutable plan based on one published cut revision.
#[derive(Debug)]
pub struct SlotPlan<K, A> {
    base: Arc<()>,
    mode: UploadMode,
    capacity: u32,
    stride: usize,
    uploads: Vec<SlotUpload<K, A>>,
    geometry: HashSet<u32>,
}

impl<K, A> SlotPlan<K, A> {
    pub(super) const fn mode(&self) -> UploadMode {
        self.mode
    }

    /// Ordered, validated source uploads.
    #[must_use = "Encode the planned uploads before publishing"]
    pub fn uploads(&self) -> &[SlotUpload<K, A>] {
        &self.uploads
    }

    /// All changed raw geometry or anchor slots.
    #[must_use = "Use source changes as inputs to derived geometry invalidation"]
    pub const fn geometry(&self) -> &HashSet<u32> {
        &self.geometry
    }
}

impl<K, A: Pod> SlotPlan<K, A> {
    /// Execute all planned GPU source writes with the shared layout.
    ///
    /// The caller chooses raw or packed destination vertices. All buffer
    /// size and usage checks precede any writes. Queue writes become
    /// visible before the caller's next GPU command submission.
    /// # Errors
    /// Rejects insufficient or non-copy-destination buffers.
    fn write_sources(
        &self,
        queue: &wgpu::Queue,
        vertices: &wgpu::Buffer,
        anchors: &wgpu::Buffer,
    ) -> Result<UploadStats> {
        let stride = u64::try_from(self.stride)?;
        let anchor_stride = u64::try_from(size_of::<A>())?;
        let capacity = u64::from(self.capacity);
        let vertex_extent = capacity
            .checked_mul(stride)
            .context("terrain vertex buffer extent overflow")?;
        let anchor_extent = capacity
            .checked_mul(anchor_stride)
            .context("terrain anchor buffer extent overflow")?;
        ensure!(
            vertices.size() >= vertex_extent && anchors.size() >= anchor_extent,
            "terrain upload buffer too small"
        );
        ensure!(
            vertices.usage().contains(wgpu::BufferUsages::COPY_DST)
                && anchors.usage().contains(wgpu::BufferUsages::COPY_DST),
            "terrain upload target lacks COPY_DST"
        );
        let mut stats = UploadStats::default();
        for entry in &self.uploads {
            if let Some(span) = &entry.vertices {
                queue.upload_buffer(
                    vertices,
                    u64::from(entry.slot) * stride + u64::try_from(span.start)?,
                    &entry.payload.bytes[span.clone()],
                );
                stats.vertex_bytes += span.len();
            }
            if entry.anchor {
                queue.upload_buffer(
                    anchors,
                    u64::from(entry.slot) * anchor_stride,
                    bytemuck::bytes_of(&entry.payload.anchor),
                );
                stats.anchor_bytes += size_of::<A>();
            }
            stats.slots += usize::from(entry.vertices.is_some() || entry.anchor);
        }
        Ok(stats)
    }
}

#[derive(Clone, Debug)]
struct Resident<K, A> {
    payload: SlotPayload<K, A>,
    version: Arc<()>,
}

/// Resident slot ownership, source uploads and local dependency identity.
///
/// Versions are opaque allocation identities, not numeric frame counters.
/// Cloning a cut retains the identities of common slots; subsequent
/// changes get independent identities even on diverging cut branches.
#[derive(Clone, Debug)]
pub struct SlotCut<K, A> {
    capacity: u32,
    stride: usize,
    revision: Arc<()>,
    resident: HashMap<u32, Resident<K, A>>,
    recording: Option<SubmissionStamp>,
}

impl<K, A> SlotCut<K, A> {
    /// Whether all derived slot contents have been submitted.
    #[must_use = "Do not reuse unsubmitted cut contents in another recording"]
    pub fn is_submitted(&self) -> bool {
        self.recording
            .as_ref()
            .is_none_or(SubmissionStamp::is_submitted)
    }

    /// Whether this cut's commands were discarded.
    #[must_use = "Rebuild an abandoned cut rather than reusing its contents"]
    pub fn is_abandoned(&self) -> bool {
        self.recording
            .as_ref()
            .is_some_and(|stamp| stamp.state() == SubmissionState::Abandoned)
    }

    /// Whether this cut may be consumed in the supplied recording.
    #[must_use = "Keep recorded-only geometry within its producing encoder"]
    pub fn available_in(&self, submission: &Submission) -> bool {
        self.recording
            .as_ref()
            .is_none_or(|stamp| stamp.available_in(submission))
    }

    pub(super) fn record(&mut self, submission: &Submission) {
        self.recording = Some(submission.stamp());
    }
}

impl<K: Copy + Eq, A: Pod + Copy> SlotCut<K, A> {
    /// Construct a fixed-capacity GPU source cut.
    ///
    /// # Errors
    /// Rejects zero or unaligned dimensions.
    pub fn new(capacity: u32, stride: usize) -> Result<Self> {
        ensure!(
            capacity > 0 && stride > 0 && stride.is_multiple_of(4),
            "invalid terrain slot dimensions"
        );
        ensure!(
            size_of::<A>() > 0 && size_of::<A>().is_multiple_of(4),
            "invalid GPU anchor layout"
        );
        let count = usize::try_from(capacity)?;
        ensure!(
            count.checked_mul(stride).is_some() && count.checked_mul(size_of::<A>()).is_some(),
            "terrain source extent exceeds host address space"
        );
        Ok(Self {
            capacity,
            stride,
            revision: Arc::new(()),
            resident: HashMap::new(),
            recording: None,
        })
    }

    pub(super) const fn revision(&self) -> &Arc<()> {
        &self.revision
    }

    pub(super) fn is_empty(&self) -> bool {
        self.resident.is_empty() || self.is_abandoned()
    }

    pub(super) fn owns(&self, plan: &SlotPlan<K, A>) -> bool {
        Arc::ptr_eq(&self.revision, &plan.base)
    }

    /// Current source payload, if still resident.
    #[must_use = "Use the current physical slot owner"]
    pub fn get(&self, slot: u32) -> Option<&SlotPayload<K, A>> {
        if self.is_abandoned() {
            return None;
        }
        self.resident.get(&slot).map(|entry| &entry.payload)
    }

    /// Retire all payloads and outstanding plan identities.
    pub fn clear(&mut self) {
        self.resident.clear();
        self.revision = Arc::new(());
        self.recording = None;
    }

    /// Validate the complete cut before any GPU buffer writes.
    ///
    /// # Errors
    /// Rejects duplicate, out-of-range or malformed slot payloads.
    pub fn plan(
        &self,
        inputs: impl IntoIterator<Item = (u32, SlotPayload<K, A>)>,
        mode: UploadMode,
    ) -> Result<SlotPlan<K, A>> {
        self.plan_with_baseline(inputs, mode, !self.is_abandoned())
    }

    pub(super) fn plan_with_baseline(
        &self,
        inputs: impl IntoIterator<Item = (u32, SlotPayload<K, A>)>,
        mode: UploadMode,
        reuse: bool,
    ) -> Result<SlotPlan<K, A>> {
        ensure!(
            self.recording
                .as_ref()
                .is_none_or(|stamp| stamp.state() != SubmissionState::Recording),
            "previous terrain cut is still recording"
        );
        let mut uploads = Vec::new();
        let mut geometry = HashSet::new();
        let mut seen = HashSet::new();
        for (slot, payload) in inputs {
            ensure!(
                slot < self.capacity && seen.insert(slot),
                "invalid or duplicate terrain slot"
            );
            ensure!(
                payload.bytes.len() == self.stride,
                "invalid terrain slot payload extent"
            );
            let old = self
                .get(slot)
                .filter(|old| reuse && old.identity == payload.identity);
            let vertices = if let Some(old) = old {
                if Arc::ptr_eq(&old.bytes, &payload.bytes) {
                    None
                } else {
                    match mode {
                        UploadMode::RawSource => Some(0..self.stride),
                        UploadMode::Packed => changed_upload_span(&old.bytes, &payload.bytes)?,
                    }
                }
            } else {
                Some(0..self.stride)
            };
            let anchor = old.is_none_or(|old| {
                bytemuck::bytes_of(&old.anchor) != bytemuck::bytes_of(&payload.anchor)
            });
            if vertices.is_some() || anchor {
                geometry.insert(slot);
            }
            uploads.push(SlotUpload {
                slot,
                payload,
                vertices,
                anchor,
            });
        }
        Ok(SlotPlan {
            base: Arc::clone(&self.revision),
            mode,
            capacity: self.capacity,
            stride: self.stride,
            uploads,
            geometry,
        })
    }

    /// Execute an encoded cut's source writes and publish its ownership.
    ///
    /// All stale-plan, dependency and GPU destination checks precede any
    /// writes. Unchanged slots retain their identities; omitted slots
    /// release their payload immediately.
    /// # Errors
    /// Rejects obsolete plans, invisible derived changes and invalid buffers.
    pub fn upload(
        &mut self,
        plan: SlotPlan<K, A>,
        derived: impl IntoIterator<Item = u32>,
        queue: &wgpu::Queue,
        vertices: &wgpu::Buffer,
        anchors: &wgpu::Buffer,
    ) -> Result<UploadStats> {
        let geometry = self.validate(&plan, derived)?;
        let stats = plan.write_sources(queue, vertices, anchors)?;
        self.commit(plan, &geometry);
        Ok(stats)
    }

    fn validate(
        &self,
        plan: &SlotPlan<K, A>,
        derived: impl IntoIterator<Item = u32>,
    ) -> Result<HashSet<u32>> {
        ensure!(
            Arc::ptr_eq(&self.revision, &plan.base),
            "stale terrain upload plan"
        );
        let mut geometry = plan.geometry.clone();
        let visible = plan
            .uploads
            .iter()
            .map(|entry| entry.slot)
            .collect::<HashSet<_>>();
        for slot in derived {
            ensure!(
                visible.contains(&slot),
                "derived change references invisible terrain slot"
            );
            geometry.insert(slot);
        }
        Ok(geometry)
    }

    #[cfg(test)]
    fn publish(
        &mut self,
        plan: SlotPlan<K, A>,
        derived: impl IntoIterator<Item = u32>,
    ) -> Result<()> {
        let geometry = self.validate(&plan, derived)?;
        self.commit(plan, &geometry);
        Ok(())
    }

    fn commit(&mut self, plan: SlotPlan<K, A>, geometry: &HashSet<u32>) {
        let uploads = plan.uploads;
        let version = Arc::new(());
        let mut next = HashMap::with_capacity(uploads.len());
        for upload in uploads {
            let previous = self.resident.remove(&upload.slot);
            let identity = if geometry.contains(&upload.slot) {
                Arc::clone(&version)
            } else {
                previous.map_or_else(|| Arc::clone(&version), |entry| entry.version)
            };
            next.insert(
                upload.slot,
                Resident {
                    payload: upload.payload,
                    version: identity,
                },
            );
        }
        self.resident = next;
        self.revision = Arc::new(());
        self.recording = None;
    }

    /// Capture the exact versions of a nonempty local dependency set.
    ///
    /// # Errors
    /// Rejects empty or nonresident dependencies.
    pub fn capture(&self, slots: impl IntoIterator<Item = u32>) -> Result<SlotSnapshot> {
        ensure!(
            self.is_submitted(),
            "terrain snapshot requires submitted contents"
        );
        let versions = slots
            .into_iter()
            .map(|slot| {
                let entry = self
                    .resident
                    .get(&slot)
                    .context("terrain snapshot source not resident")?;
                Ok((slot, Arc::clone(&entry.version)))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        ensure!(!versions.is_empty(), "empty terrain slot snapshot");
        Ok(SlotSnapshot { versions })
    }
}

/// Exact versions of the physical slots needed by a local mesh or contact
/// resource. A snapshot retains identities, not geometry buffers.
#[derive(Clone, Debug)]
pub struct SlotSnapshot {
    versions: HashMap<u32, Arc<()>>,
}

impl SlotSnapshot {
    /// Whether all captured slot versions still match this cut.
    #[must_use = "Reject stale local dependencies before publishing"]
    pub fn matches<K, A>(&self, cut: &SlotCut<K, A>) -> bool {
        cut.is_submitted() && self.matches_versions(cut)
    }

    /// Whether captured versions remain available within this recording.
    #[must_use = "Retain only available local dependencies"]
    pub fn matches_in<K, A>(&self, cut: &SlotCut<K, A>, submission: &Submission) -> bool {
        cut.available_in(submission) && self.matches_versions(cut)
    }

    fn matches_versions<K, A>(&self, cut: &SlotCut<K, A>) -> bool {
        self.versions.iter().all(|(slot, version)| {
            cut.resident
                .get(slot)
                .is_some_and(|entry| Arc::ptr_eq(&entry.version, version))
        })
    }

    /// Whether this snapshot depends on the physical slot.
    #[must_use = "Check whether a slot is part of the local replacement"]
    pub fn contains(&self, slot: u32) -> bool {
        self.versions.contains_key(&slot)
    }

    /// Whether a prospective cut removes or changes any dependency.
    #[must_use = "Retain old support until all affected dependencies are replaced"]
    pub fn invalidated(&self, visible: &HashSet<u32>, changed: &HashSet<u32>) -> bool {
        self.versions
            .keys()
            .any(|slot| !visible.contains(slot) || changed.contains(slot))
    }

    /// Whether two local dependency sets are independent.
    #[must_use = "Reject overlapping local replacements"]
    pub fn disjoint(&self, other: &Self) -> bool {
        self.versions.keys().all(|&slot| !other.contains(slot))
    }

    /// Number of dependent slots.
    #[must_use = "Report local dependency extent"]
    pub fn slot_count(&self) -> usize {
        self.versions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn payload(identity: u32, anchor: u32, bytes: Arc<[u8]>) -> SlotPayload<u32, u32> {
        SlotPayload {
            identity,
            anchor,
            bytes,
        }
    }

    #[test]
    fn versions_are_unique_across_forks_and_recycled_slots() -> Result<()> {
        let mut cut = SlotCut::new(4, 8)?;
        let data: Arc<[u8]> = Arc::from([0; 8]);
        let inputs = || {
            [
                (0, payload(0, 0, Arc::clone(&data))),
                (1, payload(1, 0, Arc::clone(&data))),
            ]
        };
        cut.publish(cut.plan(inputs(), UploadMode::Packed)?, [])?;
        let old = cut.capture([0])?;
        let retained = cut.capture([1])?;
        let mut fork = cut.clone();
        let plan = cut.plan(inputs(), UploadMode::Packed)?;
        cut.publish(plan, [0])?;
        fork.publish(fork.plan(inputs(), UploadMode::Packed)?, [0])?;
        assert!(
            !old.matches(&cut) && !old.matches(&fork),
            "both forks changed slot zero"
        );
        assert!(
            retained.matches(&cut) && retained.matches(&fork),
            "unrelated slot stays valid"
        );
        assert!(
            !cut.capture([0])?.matches(&fork),
            "divergent cut versions never alias"
        );
        cut.publish(
            cut.plan([(1, payload(1, 0, Arc::clone(&data)))], UploadMode::Packed)?,
            [],
        )?;
        assert!(cut.get(0).is_none(), "retired payload released");
        cut.publish(cut.plan(inputs(), UploadMode::Packed)?, [])?;
        assert!(
            !old.matches(&cut),
            "recycled identity cannot resurrect old snapshot"
        );
        Ok(())
    }

    #[test]
    fn validate_before_upload_and_reject_stale_plans() -> Result<()> {
        let mut cut = SlotCut::new(2, 8)?;
        let data: Arc<[u8]> = Arc::from([0; 8]);
        let inputs = || [(0, payload(0, 0, Arc::clone(&data)))];
        cut.publish(cut.plan(inputs(), UploadMode::Packed)?, [])?;
        let version = cut.capture([0])?;
        let stale = cut.plan(inputs(), UploadMode::Packed)?;
        assert!(
            cut.plan(
                [
                    (0, payload(0, 0, Arc::clone(&data))),
                    (0, payload(1, 0, Arc::clone(&data)))
                ],
                UploadMode::Packed
            )
            .is_err(),
            "duplicate rejected"
        );
        assert!(
            cut.publish(cut.plan(inputs(), UploadMode::Packed)?, [1])
                .is_err(),
            "invisible derived change rejected"
        );
        assert!(
            version.matches(&cut),
            "failed validation preserves ownership"
        );
        cut.publish(cut.plan(inputs(), UploadMode::Packed)?, [])?;
        assert!(
            cut.publish(stale, []).is_err(),
            "old plan cannot overwrite newer cut"
        );
        assert!(version.matches(&cut), "unchanged resource retains version");
        Ok(())
    }

    #[test]
    fn raw_and_packed_upload_contracts() -> Result<()> {
        let mut cut = SlotCut::new(2, 16)?;
        cut.publish(
            cut.plan([(0, payload(0, 0, Arc::from([0; 16])))], UploadMode::Packed)?,
            [],
        )?;
        let equal = || [(0, payload(0, 0, Arc::from([0; 16])))];
        assert!(
            cut.plan(equal(), UploadMode::Packed)?.geometry().is_empty(),
            "equal packed payload no upload"
        );
        assert_eq!(
            cut.plan(equal(), UploadMode::RawSource)?.uploads()[0].vertices,
            Some(0..16),
            "new raw allocation needs refinement"
        );
        let mut bytes = [0; 16];
        bytes[5] = 1;
        bytes[10] = 1;
        let plan = cut.plan([(0, payload(0, 42, Arc::from(bytes)))], UploadMode::Packed)?;
        assert_eq!(
            plan.uploads()[0].vertices,
            Some(4..12),
            "minimal aligned changed span"
        );
        assert!(plan.uploads()[0].anchor, "anchor independently changed");
        assert!(
            changed_upload_span(&[0; 3], &[0; 4]).is_err(),
            "unaligned source rejected"
        );
        Ok(())
    }
}
