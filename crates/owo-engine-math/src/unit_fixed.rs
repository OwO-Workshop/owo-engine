//! `I2F30` high-precision unit fixed-point scalar (`UnitFixed`).

use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

use crate::{Fixed, saturate_i64_to_i32, truncate_i64_to_i32};

/// Signed `I2F30` fixed-point scalar backed by `i32`, for unit normals and quaternions.
///
/// - Range: `[-2.0, 2.0 - 2^-30]`
/// - Resolution: `2^-30` (~`9.31 × 10^-10`)
/// - Native `i64` multiply/divide intermediates never overflow (`(-2^31)^2 = 2^62 < i64::MAX`).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitFixed(i32);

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

    #[inline]
    pub const fn from_bits(bits: i32) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn to_bits(self) -> i32 {
        self.0
    }

    /// Checked conversion from rational `num / den`. Returns `None` on `den == 0` or overflow.
    #[inline]
    pub const fn from_ratio(num: i32, den: i32) -> Option<Self> {
        if den == 0 {
            return None;
        }
        let q = ((num as i64) << Self::FRAC_BITS) / (den as i64);
        if q < i32::MIN as i64 || q > i32::MAX as i64 {
            None
        } else {
            Some(Self(truncate_i64_to_i32(q)))
        }
    }

    /// Saturating conversion from rational `num / den` (`0 / 0 -> ZERO`).
    #[inline]
    pub const fn saturating_from_ratio(num: i32, den: i32) -> Self {
        if den == 0 {
            return if num > 0 {
                Self::MAX
            } else if num < 0 {
                Self::MIN
            } else {
                Self::ZERO
            };
        }
        let q = ((num as i64) << Self::FRAC_BITS) / (den as i64);
        Self(saturate_i64_to_i32(q))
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

    #[inline]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    #[inline]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }

    #[inline]
    pub const fn saturating_neg(self) -> Self {
        Self(self.0.saturating_neg())
    }

    #[inline]
    pub const fn saturating_abs(self) -> Self {
        Self(self.0.saturating_abs())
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
            return if self.0 > 0 {
                Self::MAX
            } else if self.0 < 0 {
                Self::MIN
            } else {
                Self::ZERO
            };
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
    pub const fn wrapping_add(self, rhs: Self) -> Self {
        Self(self.0.wrapping_add(rhs.0))
    }

    #[inline]
    pub const fn wrapping_sub(self, rhs: Self) -> Self {
        Self(self.0.wrapping_sub(rhs.0))
    }

    #[inline]
    pub const fn wrapping_neg(self) -> Self {
        Self(self.0.wrapping_neg())
    }

    #[inline]
    pub const fn wrapping_mul(self, rhs: Self) -> Self {
        let prod = ((self.0 as i64) * (rhs.0 as i64)) >> Self::FRAC_BITS;
        Self(truncate_i64_to_i32(prod))
    }

    #[inline]
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        match self.0.checked_add(rhs.0) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    #[inline]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        match self.0.checked_sub(rhs.0) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    #[inline]
    pub const fn checked_neg(self) -> Option<Self> {
        match self.0.checked_neg() {
            Some(v) => Some(Self(v)),
            None => None,
        }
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

    #[inline]
    pub const fn min(self, other: Self) -> Self {
        if self.0 <= other.0 { self } else { other }
    }

    #[inline]
    pub const fn max(self, other: Self) -> Self {
        if self.0 >= other.0 { self } else { other }
    }

    /// Total clamp that normalizes inverted `(min, max)` bounds instead of panicking.
    #[inline]
    pub const fn clamp(self, min: Self, max: Self) -> Self {
        let (lo, hi) = if min.0 <= max.0 {
            (min, max)
        } else {
            (max, min)
        };
        if self.0 < lo.0 {
            lo
        } else if self.0 > hi.0 {
            hi
        } else {
            self
        }
    }
}

impl Add for UnitFixed {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self.saturating_add(rhs)
    }
}

impl AddAssign for UnitFixed {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = self.saturating_add(rhs);
    }
}

impl Sub for UnitFixed {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.saturating_sub(rhs)
    }
}

impl SubAssign for UnitFixed {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = self.saturating_sub(rhs);
    }
}

impl Neg for UnitFixed {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        self.saturating_neg()
    }
}

impl Mul for UnitFixed {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.saturating_mul(rhs)
    }
}

impl MulAssign for UnitFixed {
    #[inline]
    fn mul_assign(&mut self, rhs: Self) {
        *self = self.saturating_mul(rhs);
    }
}

impl Div for UnitFixed {
    type Output = Self;
    #[inline]
    fn div(self, rhs: Self) -> Self {
        self.saturating_div(rhs)
    }
}

impl DivAssign for UnitFixed {
    #[inline]
    fn div_assign(&mut self, rhs: Self) {
        *self = self.saturating_div(rhs);
    }
}
