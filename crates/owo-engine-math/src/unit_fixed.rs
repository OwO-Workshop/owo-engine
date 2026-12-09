//! `I2F30` high-precision unit fixed-point scalar (`UnitFixed`).

use crate::{Fixed, div_zero_sat_i32, saturate_i64_to_i32, truncate_i64_to_i32};

/// Signed `I2F30` fixed-point scalar backed by `i32`, for unit normals and quaternions.
///
/// - Range: `[-2.0, 2.0 - 2^-30]`
/// - Resolution: `2^-30` (~`9.31 × 10^-10`)
/// - Native `i64` multiply/divide intermediates never overflow (`(-2^31)^2 = 2^62 < i64::MAX`).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitFixed(i32);

impl_signed_additive_ops!(UnitFixed, i32);
impl_saturating_mul_div_traits!(UnitFixed);

impl UnitFixed {
    /// Number of fractional bits.
    pub const FRAC_BITS: u32 = 30;
    /// Raw scale factor (`1.0`).
    pub const SCALE: i32 = 1 << Self::FRAC_BITS;
    /// Shift delta between `I2F30` and `I16F16`.
    const SHIFT_TO_FIXED: u32 = Self::FRAC_BITS - Fixed::FRAC_BITS;

    /// `0.0`
    pub const ZERO: Self = Self(0);
    /// `1.0`
    pub const ONE: Self = Self(Self::SCALE);
    /// `-1.0`
    pub const NEG_ONE: Self = Self(-Self::SCALE);
    /// `0.5`
    pub const HALF: Self = Self(1 << (Self::FRAC_BITS - 1));
    /// Smallest positive representable step (`2^-30`).
    pub const EPSILON: Self = Self(1);
    /// Minimum representable value (`-2.0`).
    pub const MIN: Self = Self(i32::MIN);
    /// Maximum representable value (`2.0 - 2^-30`).
    pub const MAX: Self = Self(i32::MAX);

    /// Checked conversion from rational `num / den`. Returns `None` on `den == 0` or overflow.
    #[inline]
    pub const fn from_ratio(num: i32, den: i32) -> Option<Self> {
        Self(num).checked_div(Self(den))
    }

    /// Saturating conversion from rational `num / den` (`0 / 0 -> ZERO`).
    #[inline]
    pub const fn saturating_from_ratio(num: i32, den: i32) -> Self {
        Self(num).saturating_div(Self(den))
    }

    /// Convert to [`Fixed`] (`I16F16`) via arithmetic right shift.
    #[inline]
    pub const fn to_fixed(self) -> Fixed {
        Fixed::from_bits(self.0 >> Self::SHIFT_TO_FIXED)
    }

    /// Convert from [`Fixed`] (`I16F16`), saturating outside `[-2.0, 2.0)`.
    #[inline]
    pub const fn from_fixed_saturating(v: Fixed) -> Self {
        Self(saturate_i64_to_i32(
            (v.to_bits() as i64) << Self::SHIFT_TO_FIXED,
        ))
    }

    /// Clamp into the closed unit interval `[-1.0, +1.0]`.
    #[inline]
    pub const fn clamp_unit(self) -> Self {
        self.clamp(Self::NEG_ONE, Self::ONE)
    }

    /// Widening `i64` multiplication with explicit saturating shift.
    #[inline]
    pub const fn saturating_mul(self, rhs: Self) -> Self {
        let prod = ((self.0 as i64) * (rhs.0 as i64)) >> Self::FRAC_BITS;
        Self(saturate_i64_to_i32(prod))
    }

    /// Widening `i64` division with explicit saturation (`x / 0` saturates by sign, `0 / 0 = 0`).
    #[inline]
    pub const fn saturating_div(self, rhs: Self) -> Self {
        if rhs.0 == 0 {
            return Self(div_zero_sat_i32(self.0));
        }
        let q = ((self.0 as i64) << Self::FRAC_BITS) / (rhs.0 as i64);
        Self(saturate_i64_to_i32(q))
    }

    /// Scale a [`Fixed`] (`I16F16`) value by this `I2F30` factor in a single `i64` multiply.
    #[inline]
    pub const fn saturating_mul_fixed(self, rhs: Fixed) -> Fixed {
        let prod = ((self.0 as i64) * (rhs.to_bits() as i64)) >> Self::FRAC_BITS;
        Fixed::from_bits(saturate_i64_to_i32(prod))
    }

    #[inline]
    pub const fn wrapping_mul(self, rhs: Self) -> Self {
        let prod = ((self.0 as i64) * (rhs.0 as i64)) >> Self::FRAC_BITS;
        Self(truncate_i64_to_i32(prod))
    }

    #[inline]
    pub const fn checked_mul(self, rhs: Self) -> Option<Self> {
        let prod = ((self.0 as i64) * (rhs.0 as i64)) >> Self::FRAC_BITS;
        if prod < i32::MIN as i64 || prod > i32::MAX as i64 {
            None
        } else {
            Some(Self(truncate_i64_to_i32(prod)))
        }
    }

    #[inline]
    pub const fn checked_div(self, rhs: Self) -> Option<Self> {
        if rhs.0 == 0 {
            return None;
        }
        let q = ((self.0 as i64) << Self::FRAC_BITS) / (rhs.0 as i64);
        if q < i32::MIN as i64 || q > i32::MAX as i64 {
            None
        } else {
            Some(Self(truncate_i64_to_i32(q)))
        }
    }

    /// Zero-`libm` integer square root (`self <= 0 -> ZERO`, total).
    #[inline]
    pub const fn sqrt(self) -> Self {
        if self.0 <= 0 {
            return Self::ZERO;
        }
        let scaled = (self.0.cast_unsigned() as u64) << Self::FRAC_BITS;
        Self(crate::isqrt_u64(scaled).cast_signed())
    }
}
