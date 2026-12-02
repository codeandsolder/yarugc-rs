// Copyright 2023 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

pub(crate) struct VecSplice<'v, 's, T> {
    v: &'v mut Vec<T>,
    scratch: &'s mut Vec<T>,
    ix: usize,
}

impl<'v, 's, T> VecSplice<'v, 's, T> {
    pub(crate) const fn new(v: &'v mut Vec<T>, scratch: &'s mut Vec<T>) -> Self {
        Self { v, scratch, ix: 0 }
    }

    pub(crate) fn skip(&mut self, n: usize) {
        let Some(new_ix) = self.ix.checked_add(n) else {
            wasm_bindgen::throw_str("Splice index overflow");
        };
        let v_len = self.v.len();
        if v_len < new_ix {
            let Some(new_scratch_len) = self.scratch.len().checked_sub(new_ix - v_len) else {
                wasm_bindgen::throw_str("Element splice skipped beyond remaining children");
            };
            self.v.extend(self.scratch.drain(new_scratch_len..).rev());
        }
        self.ix = new_ix;
    }

    pub(crate) const fn index(&self) -> usize {
        self.ix
    }

    pub(crate) fn delete_next(&mut self) -> Option<T> {
        self.clear_tail();
        self.scratch.pop()
    }

    pub(crate) fn insert(&mut self, value: T) {
        self.clear_tail();
        self.v.push(value);
        self.ix += 1;
    }

    pub(crate) fn peek(&self) -> Option<&T> {
        self.v.get(self.ix).or_else(|| self.scratch.last())
    }

    pub(crate) fn mutate(&mut self) -> Option<&mut T> {
        if self.v.len() == self.ix {
            self.v.push(self.scratch.pop()?);
        }
        let item = self.v.get_mut(self.ix)?;
        self.ix += 1;
        Some(item)
    }

    fn clear_tail(&mut self) {
        if self.v.len() > self.ix {
            self.scratch.extend(self.v.drain(self.ix..).rev());
        }
    }
}

impl<T> Drop for VecSplice<'_, '_, T> {
    fn drop(&mut self) {
        // A message may edit just part of a child sequence. Retain the untouched
        // suffix in the original vector rather than leaking it into the next splice.
        self.v.extend(self.scratch.drain(..).rev());
    }
}

#[cfg(test)]
mod tests {
    use super::VecSplice;

    #[test]
    fn mixed_inserts_skips_mutations_and_deletes_keep_order() {
        let mut children = vec![1, 2, 3, 4, 5];
        let mut scratch = Vec::new();
        let mut splice = VecSplice::new(&mut children, &mut scratch);
        assert_eq!(
            splice.peek(),
            Some(&1),
            "first child is the initial splice target"
        );
        splice.skip(1);
        splice.insert(10);
        assert_eq!(
            splice.peek(),
            Some(&2),
            "insertion does not advance over existing children"
        );
        splice.skip(2);
        assert_eq!(
            splice.mutate(),
            Some(&mut 4),
            "skip preserves the next unmodified child"
        );
        assert_eq!(
            splice.delete_next(),
            Some(5),
            "delete removes the next existing child"
        );
        assert_eq!(
            splice.delete_next(),
            None,
            "deleting at the end returns absence"
        );
        drop(splice);
        assert_eq!(
            children,
            [1, 10, 2, 3, 4],
            "all retained children remain in DOM order"
        );
        assert!(
            scratch.is_empty(),
            "scratch must be reusable after a splice"
        );
    }

    #[test]
    fn partial_edit_restores_suffix_before_reusing_scratch() {
        let mut children = vec![1, 2, 3, 4, 5];
        let mut scratch = Vec::new();
        {
            let mut splice = VecSplice::new(&mut children, &mut scratch);
            splice.skip(1);
            splice.insert(10);
            assert_eq!(splice.index(), 2, "one skipped and one inserted child");
            assert_eq!(
                splice.delete_next(),
                Some(2),
                "delete affects only the next child"
            );
            assert_eq!(
                splice.peek(),
                Some(&3),
                "unconsumed suffix starts at the next child"
            );
        }
        assert_eq!(
            children,
            [1, 10, 3, 4, 5],
            "dropping a partial splice restores the untouched suffix"
        );
        assert!(
            scratch.is_empty(),
            "scratch must not own children between operations"
        );
        {
            let mut splice = VecSplice::new(&mut children, &mut scratch);
            splice.skip(4);
            assert_eq!(
                splice.mutate(),
                Some(&mut 5),
                "new splice sees the entire retained sequence"
            );
            assert_eq!(splice.mutate(), None, "mutation beyond the end is absent");
            assert_eq!(
                splice.index(),
                5,
                "failed mutation cannot advance the cursor"
            );
        }
        assert_eq!(
            children,
            [1, 10, 3, 4, 5],
            "second splice leaves the sequence intact"
        );
        assert!(scratch.is_empty(), "scratch remains empty");
    }
}
