// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared candidate upload selection and ordered publication.

use super::{CandidatePatch, GpuCompactor, INSTANCE_BYTES, PackedInstance, patch};
use crate::{
    buffer::{BufferUpdate, DenseTransfer, DenseUploadLayout, dense_transfer},
    gpu_work::{Submission, SubmissionState},
    vegetation::{Error, Result},
};

/// Transfer metrics for an adopted candidate population.
#[derive(Debug, PartialEq, Eq)]
pub struct CandidateUpdate {
    /// Selected transfer strategy.
    pub transfer: DenseTransfer,
    /// Actual host traffic and allocation change.
    pub buffer: BufferUpdate,
    /// Number of changed records (all records if prior contents were invalid).
    pub changed_records: usize,
    /// Capacity before the update.
    pub previous_capacity: u32,
}

impl GpuCompactor {
    /// Whether a previous candidate population is safe to use as an update
    /// baseline. A dropped encoder invalidates only its compute-written
    /// candidate contents, not the underlying storage or immutable geometry.
    #[must_use = "Rebuild candidates if the previous sparse recording was abandoned"]
    pub fn candidates_reusable(&self) -> bool {
        self.pending_sparse
            .as_ref()
            .is_none_or(|stamp| stamp.state() == SubmissionState::Submitted)
    }

    pub(super) fn ensure_not_recording(&self) -> Result<()> {
        if [self.pending_sparse.as_ref(), self.classification.as_ref()]
            .into_iter()
            .flatten()
            .any(|stamp| stamp.state() == SubmissionState::Recording)
        {
            return Err(Error::InvalidConfiguration(
                "previous candidate update is still recording",
            ));
        }
        Ok(())
    }

    pub(in crate::vegetation) fn plan_upload(
        &self,
        candidates: &[PackedInstance],
        patches: Option<&[CandidatePatch]>,
    ) -> Result<DenseTransfer> {
        self.ensure_not_recording()?;
        let count = u32::try_from(candidates.len()).map_err(|_| Error::IndexOverflow)?;
        let patches = patches.filter(|_| self.candidates_reusable());
        if let Some(patches) = patches {
            for patch in patches {
                let candidate =
                    candidates
                        .get(patch.slot() as usize)
                        .ok_or(Error::InvalidConfiguration(
                            "candidate patch slot outside complete population",
                        ))?;
                if bytemuck::bytes_of(candidate) != bytemuck::bytes_of(patch.candidate()) {
                    return Err(Error::InvalidConfiguration(
                        "candidate patch disagrees with complete population",
                    ));
                }
            }
        }
        Ok(dense_transfer(
            self.count,
            self.capacity,
            count,
            patches.map(|patches| patches.iter().map(CandidatePatch::slot)),
            DenseUploadLayout {
                record_bytes: INSTANCE_BYTES,
                patch_bytes: size_of::<CandidatePatch>() as u64,
                patch_overhead: size_of::<u32>() as u64,
                max_patches: patch::max_patches(&self.pipeline.device().limits()),
            },
        )?)
    }

    pub(in crate::vegetation) fn apply_upload(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        submission: &Submission,
        candidates: &[PackedInstance],
        patches: Option<&[CandidatePatch]>,
        transfer: DenseTransfer,
    ) -> Result<CandidateUpdate> {
        let count = u32::try_from(candidates.len()).map_err(|_| Error::IndexOverflow)?;
        let previous_capacity = self.capacity;
        let changed_records = patches
            .filter(|_| self.candidates_reusable())
            .map_or(candidates.len(), <[CandidatePatch]>::len);
        let mut buffer = BufferUpdate::default();
        match &transfer {
            DenseTransfer::Replace => {
                buffer.reallocated = self.set_candidates(queue, candidates)?;
                buffer.uploaded_bytes = size_of_val(candidates);
            }
            DenseTransfer::Span(range) => {
                let records = &candidates[range.start as usize..range.end as usize];
                queue.write_buffer(
                    &self.input,
                    u64::from(range.start) * INSTANCE_BYTES,
                    bytemuck::cast_slice(records),
                );
                buffer.uploaded_bytes = size_of_val(records);
            }
            DenseTransfer::Sparse => {
                let patches = patches.ok_or(Error::InvalidConfiguration(
                    "missing sparse candidate payload",
                ))?;
                self.dispatch_patches(queue, encoder, patches)?;
                buffer.uploaded_bytes = size_of_val(patches) + size_of::<u32>();
            }
            DenseTransfer::CountOnly => {}
        }
        if transfer != DenseTransfer::CountOnly || self.count != count {
            self.classification = None;
        }
        self.count = count;
        self.pending_sparse = (transfer == DenseTransfer::Sparse).then(|| submission.stamp());
        Ok(CandidateUpdate {
            transfer,
            buffer,
            changed_records,
            previous_capacity,
        })
    }

    /// Choose and apply the smallest valid candidate transfer. The complete
    /// population is always supplied, so abandoned recordings can recover
    /// without depending on a stale patch baseline. Pass None for a new
    /// population, or the exact sorted changed records for a valid baseline.
    ///
    /// For compute-written updates, retain the submission owner until its
    /// encoder is submitted; classification must be recorded after the
    /// patch in that same encoder.
    ///
    /// # Errors
    /// Rejects inconsistent patches, an unfinished recording or device limits.
    pub fn update_candidates(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        submission: &Submission,
        candidates: &[PackedInstance],
        patches: Option<&[CandidatePatch]>,
    ) -> Result<CandidateUpdate> {
        let transfer = self.plan_upload(candidates, patches)?;
        self.apply_upload(queue, encoder, submission, candidates, patches, transfer)
    }
}
