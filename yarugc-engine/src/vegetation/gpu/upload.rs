// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared candidate upload selection and ordered publication.

use super::{CandidatePatch, GpuCompactor, INSTANCE_BYTES, PackedInstance, patch};
use crate::{
    buffer::{BufferUpdate, DenseTransfer, DenseUploadLayout, dense_transfer},
    gpu_work::{Recording, SubmissionState},
    vegetation::{Error, Result},
};
use yarugc_upload::QueueUploadExt;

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

// Keep the transfer's validated source slices together. The render-side
// validator and the upload implementation consume the same payload.
#[derive(Debug)]
enum Payload<'a> {
    Replace(&'a [PackedInstance]),
    Span {
        range: std::ops::Range<u32>,
        records: &'a [PackedInstance],
    },
    Sparse(&'a [CandidatePatch]),
    CountOnly,
}

#[derive(Debug)]
pub(in crate::vegetation) struct CandidatePlan<'a> {
    count: u32,
    changed_records: usize,
    payload: Payload<'a>,
}

impl<'a> CandidatePlan<'a> {
    fn new(
        count: u32,
        candidates: &'a [PackedInstance],
        patches: Option<&'a [CandidatePatch]>,
        transfer: DenseTransfer,
    ) -> Result<Self> {
        let changed_records = patches.map_or(candidates.len(), <[CandidatePatch]>::len);
        let payload = match transfer {
            DenseTransfer::Replace => Payload::Replace(candidates),
            DenseTransfer::Span(range) => Payload::Span {
                records: &candidates[range.start as usize..range.end as usize],
                range,
            },
            DenseTransfer::Sparse => Payload::Sparse(patches.ok_or(
                Error::InvalidConfiguration("missing sparse candidate payload"),
            )?),
            DenseTransfer::CountOnly => Payload::CountOnly,
        };
        Ok(Self {
            count,
            changed_records,
            payload,
        })
    }

    pub(in crate::vegetation) fn records(&self) -> impl Iterator<Item = &'a PackedInstance> {
        let (records, patches) = match &self.payload {
            Payload::Replace(records) | Payload::Span { records, .. } => (*records, &[][..]),
            Payload::Sparse(patches) => (&[][..], *patches),
            Payload::CountOnly => (&[][..], &[][..]),
        };
        records
            .iter()
            .chain(patches.iter().map(CandidatePatch::candidate))
    }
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

    pub(in crate::vegetation) fn plan_upload<'a>(
        &self,
        candidates: &'a [PackedInstance],
        patches: Option<&'a [CandidatePatch]>,
    ) -> Result<CandidatePlan<'a>> {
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
        let transfer = dense_transfer(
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
        )?;
        CandidatePlan::new(count, candidates, patches, transfer)
    }

    pub(in crate::vegetation) fn apply_upload(
        &mut self,
        queue: &wgpu::Queue,
        encoder: Option<&mut Recording>,
        plan: CandidatePlan<'_>,
    ) -> Result<CandidateUpdate> {
        self.ensure_not_recording()?;
        let CandidatePlan {
            count,
            changed_records,
            payload,
        } = plan;
        let previous_capacity = self.capacity;
        let mut buffer = BufferUpdate::default();
        let mut pending_sparse = None;
        let transfer = match payload {
            Payload::Replace(records) => {
                buffer.reallocated = self.reserve(count)?;
                if !records.is_empty() {
                    queue.upload_buffer(&self.input, 0, bytemuck::cast_slice(records));
                }
                buffer.uploaded_bytes = size_of_val(records);
                DenseTransfer::Replace
            }
            Payload::Span { range, records } => {
                queue.upload_buffer(
                    &self.input,
                    u64::from(range.start) * INSTANCE_BYTES,
                    bytemuck::cast_slice(records),
                );
                buffer.uploaded_bytes = size_of_val(records);
                DenseTransfer::Span(range)
            }
            Payload::Sparse(patches) => {
                let encoder = encoder.ok_or(Error::InvalidConfiguration(
                    "sparse candidate updates require a recording",
                ))?;
                self.dispatch_patches(queue, encoder.encoder(), patches)?;
                buffer.uploaded_bytes = size_of_val(patches) + size_of::<u32>();
                pending_sparse = Some(encoder.submission().stamp());
                DenseTransfer::Sparse
            }
            Payload::CountOnly => DenseTransfer::CountOnly,
        };
        if transfer != DenseTransfer::CountOnly || self.count != count {
            self.classification = None;
        }
        self.count = count;
        self.pending_sparse = pending_sparse;
        Ok(CandidateUpdate {
            transfer,
            buffer,
            changed_records,
            previous_capacity,
        })
    }

    /// Replace the resident candidate batch, growing storage if necessary.
    /// A smaller or empty batch cannot expose stale records.
    ///
    /// # Errors
    /// Rejects candidate batches beyond the device storage/dispatch limits.
    pub fn set_candidates(
        &mut self,
        queue: &wgpu::Queue,
        candidates: &[PackedInstance],
    ) -> Result<bool> {
        let plan = self.plan_upload(candidates, None)?;
        Ok(self.apply_upload(queue, None, plan)?.buffer.reallocated)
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
        encoder: &mut Recording,
        candidates: &[PackedInstance],
        patches: Option<&[CandidatePatch]>,
    ) -> Result<CandidateUpdate> {
        let plan = self.plan_upload(candidates, patches)?;
        self.apply_upload(queue, Some(encoder), plan)
    }
}

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable as _;

    use super::*;

    #[test]
    fn renderer_validates_the_exact_transfer_payload() {
        let candidates = core::array::from_fn::<_, 8, _>(|index| {
            let mut record = PackedInstance::zeroed();
            record.object_id[0] = u32::try_from(index).unwrap();
            record
        });
        let patches = [
            CandidatePatch::new(1, candidates[1]),
            CandidatePatch::new(6, candidates[6]),
        ];
        for (transfer, expected) in [
            (DenseTransfer::Replace, &[0, 1, 2, 3, 4, 5, 6, 7][..]),
            (DenseTransfer::Span(1..7), &[1, 2, 3, 4, 5, 6][..]),
            (DenseTransfer::Sparse, &[1, 6][..]),
            (DenseTransfer::CountOnly, &[][..]),
        ] {
            let plan = CandidatePlan::new(8, &candidates, Some(&patches), transfer).unwrap();
            assert_eq!(
                plan.records()
                    .map(|record| record.object_id[0])
                    .collect::<Vec<_>>(),
                expected,
                "model validation must cover exactly the records being transferred"
            );
        }
        let empty = CandidatePlan::new(0, &[], None, DenseTransfer::Replace).unwrap();
        assert_eq!(
            empty.records().count(),
            0,
            "empty full replacement validates no records"
        );
    }
}
