// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Fixed-width arithmetic for exact binary64 and signed-integer grid operations.

/// Exact unsigned binary significand times a power of two.
// A binary64 significand times an i64 magnitude fits in 117 bits.
#[derive(Clone, Copy)]
pub(super) struct BinaryMagnitude {
    significand: u128,
    exponent: i32,
}

impl BinaryMagnitude {
    /// Decompose a finite binary64 value, ignoring its sign.
    pub(super) fn of(value: f64) -> Self {
        let bits = value.to_bits();
        let bytes = bits.to_le_bytes();
        let biased = i32::from(u16::from_le_bytes([bytes[6], bytes[7]]) >> 4 & 0x7ff);
        let fraction = bits & ((1_u64 << 52) - 1);
        let (significand, exponent) = if biased == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1 << 52), biased - 1075)
        };
        Self {
            significand: u128::from(significand),
            exponent,
        }
    }

    /// Return the saturated integer ceiling.
    pub(super) fn ceil_to_u64(self) -> u64 {
        AlignedMagnitude {
            whole: self.significand,
            sticky: false,
        }
        .ceil_div(
            self.exponent,
            Self {
                significand: 1,
                exponent: 0,
            },
        )
    }

    /// Multiply a binary64 significand by an exact integer magnitude.
    pub(super) fn multiply(self, count: u64) -> Self {
        Self {
            significand: self.significand * u128::from(count),
            exponent: self.exponent,
        }
    }

    const fn top_bit(self) -> i32 {
        if self.significand == 0 {
            return i32::MIN;
        }
        self.exponent + self.significand.ilog2().cast_signed()
    }

    /// Align and add or subtract two magnitudes, returning exponent and sign.
    pub(super) fn sum(
        self,
        other: Self,
        negative: bool,
        other_negative: bool,
    ) -> (AlignedMagnitude, i32, bool) {
        let common = self
            .exponent
            .min(other.exponent)
            .max(self.top_bit().max(other.top_bit()).saturating_sub(126));
        let a = self.align(common);
        let b = other.align(common);
        if negative == other_negative {
            (a.add(b), common, negative)
        } else if a >= b {
            (a.subtract(b), common, negative)
        } else {
            (b.subtract(a), common, other_negative)
        }
    }

    fn align(self, exponent: i32) -> AlignedMagnitude {
        if self.significand == 0 {
            return AlignedMagnitude::default();
        }
        let shift = self.exponent - exponent;
        if shift >= 0 {
            AlignedMagnitude {
                whole: self.significand << shift,
                sticky: false,
            }
        } else {
            let discarded = shift.unsigned_abs();
            let whole = self.significand.checked_shr(discarded).unwrap_or_default();
            AlignedMagnitude {
                whole,
                sticky: whole.checked_shl(discarded) != Some(self.significand),
            }
        }
    }
}

/// Common-scale magnitude with a sticky fractional bit.
// Both original significands fit in 127 bits at
// comparable exponents; only a much smaller operand can lose low bits.
// Its sticky bit preserves the direction of any residual at a rounding tie.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct AlignedMagnitude {
    whole: u128,
    sticky: bool,
}

impl AlignedMagnitude {
    const fn add(self, other: Self) -> Self {
        Self {
            whole: self.whole + other.whole,
            sticky: self.sticky || other.sticky,
        }
    }

    fn subtract(self, other: Self) -> Self {
        // At most one operand has a fractional part. Borrow one whole
        // unit when subtracting it, leaving a positive fractional residue.
        Self {
            whole: self.whole - other.whole - u128::from(other.sticky),
            sticky: self.sticky || other.sticky,
        }
    }

    // The true numerator is whole + an optional positive fractional part.
    // If the numerator must be shifted left to match the divisor's scale,
    // a sticky bit is impossible for a quotient fitting u64: the truncated
    // case has at least 125 leading bits at this scale, while a binary64
    // divisor has at most 53. Such a quotient necessarily saturates.
    /// Return the saturated ceiling of the exact quotient.
    pub(super) fn ceil_div(self, exponent: i32, divisor: BinaryMagnitude) -> u64 {
        if self.whole == 0 {
            return u64::from(self.sticky);
        }
        let shift = divisor.exponent - exponent;
        let (numerator, denominator) = if shift >= 0 {
            let shift = shift.cast_unsigned();
            // The denominator exceeds any aligned numerator if it
            // cannot be shifted into the available integer width.
            if shift > divisor.significand.leading_zeros() {
                return 1;
            }
            (self.whole, divisor.significand << shift)
        } else {
            let shift = shift.unsigned_abs();
            if shift > self.whole.leading_zeros() || self.sticky {
                return u64::MAX;
            }
            (self.whole << shift, divisor.significand)
        };
        let quotient = numerator / denominator;
        let remainder = numerator % denominator != 0 || self.sticky;
        u64::try_from(quotient.saturating_add(u128::from(remainder))).unwrap_or(u64::MAX)
    }

    // Round the aligned integer to a binary64 significand, ties to even.
    // The exponent cannot be below -1074, so a subnormal result is exact.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "The rounded significand has at most 54 bits, including carry."
    )]
    /// Round to nearest binary64, ties to even.
    pub(super) fn round(self, exponent: i32, negative: bool) -> f64 {
        if self.whole == 0 {
            return 0.0;
        }
        let shift = (128 - self.whole.leading_zeros()).saturating_sub(53);
        let mut significand = self.whole >> shift;
        if shift > 0 {
            let half = 1_u128 << (shift - 1);
            let low = self.whole & ((half << 1) - 1);
            if low > half || (low == half && (self.sticky || significand & 1 != 0)) {
                significand += 1;
            }
        }
        let significand = significand as u64;
        let exponent = exponent + shift.cast_signed();
        let top = significand.ilog2().cast_signed();
        let unbiased = exponent + top;
        let sign = u64::from(negative) << 63;
        let bits = if unbiased > 1023 {
            f64::INFINITY.to_bits()
        } else if unbiased < -1022 {
            significand << (exponent + 1074)
        } else {
            let normalized = if top > 52 {
                significand >> (top - 52)
            } else {
                significand << (52 - top)
            };
            (u64::from((unbiased + 1023).cast_unsigned()) << 52) | (normalized & ((1 << 52) - 1))
        };
        f64::from_bits(sign | bits)
    }
}
