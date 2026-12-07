// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Transfer planning for dense, partially changed GPU record arrays.

use std::ops::Range;

/// Cost and limits of a GPU scatter-write representation.
#[derive(Clone, Copy, Debug)]
pub struct DenseUploadLayout {
    /// Size in bytes of a complete destination record.
    pub record_bytes: u64,
    /// Size in bytes of a sparse replacement record, including its address.
    pub patch_bytes: u64,
    /// Additional host bytes required to dispatch a sparse update.
    pub patch_overhead: u64,
    /// Maximum sparse record count supported by storage and dispatch limits.
    pub max_patches: u32,
}

/// A single selected transfer for a complete next logical population.
///
/// Queue writes require no compute dispatch. A span may include unchanged
/// records between its first and last dirty slot. Sparse writes avoid that
/// traffic when it is larger than the scatter representation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DenseTransfer {
    /// Only the logical count changes (or the population is unchanged).
    CountOnly,
    /// Replace the entire population, allocating if necessary.
    Replace,
    /// Write one contiguous range of destination records.
    Span(Range<u32>),
    /// Dispatch the sorted sparse replacement records.
    Sparse,
}

/// Invalid input to the dense transfer planner.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DenseUploadError {
    /// Record layout or existing capacity is invalid.
    #[error("invalid dense GPU upload layout")]
    Layout,
    /// Dirty slots must be sorted, unique and in range.
    #[error("dense dirty slots must be sorted, unique and in range")]
    Slots,
    /// Every newly exposed record must be initialized.
    #[error("dense growth requires every newly exposed record")]
    Growth,
}

/// Choose the lowest-byte admissible transfer, preferring a direct queue
/// write at equal cost. An absent dirty set means the previous GPU contents
/// are not known to be reusable.
///
/// # Errors
/// Rejects invalid layout, unordered or out-of-range slots and uninitialized
/// newly exposed records. All checks precede any GPU mutation.
pub fn dense_transfer<I: IntoIterator<Item = u32>>(
    old_count: u32,
    capacity: u32,
    count: u32,
    dirty: Option<I>,
    layout: DenseUploadLayout,
) -> Result<DenseTransfer, DenseUploadError> {
    if old_count > capacity
        || layout.record_bytes == 0
        || !layout.record_bytes.is_multiple_of(4)
        || layout.patch_bytes < layout.record_bytes
        || !layout.patch_bytes.is_multiple_of(4)
        || !layout.patch_overhead.is_multiple_of(4)
    {
        return Err(DenseUploadError::Layout);
    }
    let Some(dirty) = dirty else {
        return Ok(DenseTransfer::Replace);
    };
    let mut first = None;
    let mut last = None;
    let mut patches = 0_u32;
    let mut appended = 0_u32;
    for slot in dirty {
        if slot >= count || last.is_some_and(|prior| prior >= slot) {
            return Err(DenseUploadError::Slots);
        }
        first.get_or_insert(slot);
        last = Some(slot);
        patches += 1;
        appended += u32::from(slot >= old_count);
    }
    if appended != count.saturating_sub(old_count) {
        return Err(DenseUploadError::Growth);
    }
    if count > capacity {
        return Ok(DenseTransfer::Replace);
    }
    let Some((first, last)) = first.zip(last) else {
        return Ok(DenseTransfer::CountOnly);
    };
    let range = first..last + 1;
    let span_bytes = u128::from(range.end - range.start) * u128::from(layout.record_bytes);
    let sparse_bytes =
        u128::from(patches) * u128::from(layout.patch_bytes) + u128::from(layout.patch_overhead);
    if patches <= layout.max_patches && sparse_bytes < span_bytes {
        Ok(DenseTransfer::Sparse)
    } else if range.start == 0 && range.end == count {
        Ok(DenseTransfer::Replace)
    } else {
        Ok(DenseTransfer::Span(range))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    const LAYOUT: DenseUploadLayout = DenseUploadLayout {
        record_bytes: 128,
        patch_bytes: 144,
        patch_overhead: 4,
        max_patches: 16,
    };

    #[test]
    fn selects_smallest_admissible_transfer() -> Result<()> {
        let plan = |slots: Vec<u32>| dense_transfer(64, 64, 64, Some(slots), LAYOUT);
        assert_eq!(plan(vec![])?, DenseTransfer::CountOnly);
        assert_eq!(plan(vec![4])?, DenseTransfer::Span(4..5));
        assert_eq!(plan(vec![4, 5, 6])?, DenseTransfer::Span(4..7));
        assert_eq!(plan(vec![4, 63])?, DenseTransfer::Sparse);
        assert_eq!(plan((0..64).collect())?, DenseTransfer::Replace);
        let limited = DenseUploadLayout {
            max_patches: 1,
            ..LAYOUT
        };
        assert_eq!(
            dense_transfer(64, 64, 64, Some([4, 63]), limited)?,
            DenseTransfer::Span(4..64)
        );
        assert_eq!(
            dense_transfer(64, 64, 64, None::<[u32; 0]>, LAYOUT)?,
            DenseTransfer::Replace
        );
        Ok(())
    }

    #[test]
    fn validates_growth_shrink_and_bad_slots() -> Result<()> {
        assert_eq!(
            dense_transfer(4, 8, 2, Some([]), LAYOUT)?,
            DenseTransfer::CountOnly
        );
        assert_eq!(
            dense_transfer(4, 8, 8, Some(4..8), LAYOUT)?,
            DenseTransfer::Span(4..8)
        );
        assert_eq!(
            dense_transfer(4, 4, 8, Some(4..8), LAYOUT)?,
            DenseTransfer::Replace
        );
        assert!(dense_transfer(4, 8, 8, Some([4, 6, 7]), LAYOUT).is_err());
        assert!(dense_transfer(4, 8, 8, Some([4, 5, 6, 6, 7]), LAYOUT).is_err());
        assert!(dense_transfer(4, 8, 8, Some([4, 5, 7, 6]), LAYOUT).is_err());
        assert!(dense_transfer(4, 8, 8, Some([4, 5, 6, 7, 8]), LAYOUT).is_err());
        assert!(dense_transfer(9, 8, 8, Some([]), LAYOUT).is_err());
        Ok(())
    }
}
