//! `I16F16` signed fixed-point scalar (`Fixed`).

use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

use crate::{UnitFixed, saturate_i64_to_i32, truncate_i64_to_i32};

/// Signed `I16F16` fixed-point scalar backed by `i32`.
///
/// - Range: `[-32768.0, 32767.9999847412109375]`
/// - Resolution: `2^-16` (~`0.00001526`, ~0.015 mm at 1 unit = 1 m)
/// - Operator traits (`+`, `-`, `*`, `/`, unary `-`) are **saturating** and total
///   (zero panics on overflow or division by zero). Use `wrapping_*` or `checked_*`
///   when wrapping or fallible semantics are required.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fixed(i32);

impl Fixed {
    /// Number of fractional bits.
    pub const FRAC_BITS: u32 = 16;
    /// Raw scale factor (`1.0`).
    pub const SCALE: i32 = 1 << Self::FRAC_BITS;

    /// `0.0`
    pub const ZERO: Self = Self(0);
    /// `1.0`
    pub const ONE: Self = Self(Self::SCALE);
    /// `-1.0`
    pub const NEG_ONE: Self = Self(-Self::SCALE);
    /// `0.5`
    pub const HALF: Self = Self(1 << (Self::FRAC_BITS - 1));
    /// Smallest positive representable step (`2^-16`).
    pub const EPSILON: Self = Self(1);
    /// Minimum representable value (`-32768.0`).
    pub const MIN: Self = Self(i32::MIN);
    /// Maximum representable value (`32768.0 - 2^-16`).
    pub const MAX: Self = Self(i32::MAX);

    /// Construct from raw `I16F16` bits.
    #[inline]
    pub const fn from_bits(bits: i32) -> Self {
        Self(bits)
    }

    /// Extract raw `I16F16` bits.
    #[inline]
    pub const fn to_bits(self) -> i32 {
        self.0
    }

    /// Lossless conversion from `i16`.
    #[inline]
    pub const fn from_int(v: i16) -> Self {
        Self((v as i32) << Self::FRAC_BITS)
    }

    /// Saturating conversion from `i32`.
    #[inline]
    pub const fn saturating_from_int(v: i32) -> Self {
        Self(saturate_i64_to_i32((v as i64) << Self::FRAC_BITS))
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

    /// Saturating conversion from rational `num / den`.
    ///
    /// Division by zero saturates by sign of `num` (`0 / 0 -> ZERO`).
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

    /// Floor to integer (towards `-infinity`).
    #[inline]
    pub const fn to_int_floor(self) -> i32 {
        self.0 >> Self::FRAC_BITS
    }

    /// Truncate fractional bits (towards `0`).
    #[inline]
    pub const fn to_int_trunc(self) -> i32 {
        self.0 / Self::SCALE
    }

    /// Round to nearest integer (ties away from zero).
    #[inline]
    pub const fn to_int_round(self) -> i32 {
        let v = self.0 as i64;
        let half = 1i64 << (Self::FRAC_BITS - 1);
        let biased = if v >= 0 { v + half } else { v - half };
        truncate_i64_to_i32(biased / (Self::SCALE as i64))
    }

    /// Non-negative fractional part in `[0, 1)` (`self - floor(self)`).
    #[inline]
    pub const fn fract(self) -> Self {
        Self(self.0 & (Self::SCALE - 1))
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    #[inline]
    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }

    /// Returns `ONE` for positive, `NEG_ONE` for negative, `ZERO` for zero.
    #[inline]
    pub const fn signum(self) -> Self {
        if self.0 > 0 {
            Self::ONE
        } else if self.0 < 0 {
            Self::NEG_ONE
        } else {
            Self::ZERO
        }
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

    /// Saturating multiplication by an integer scalar.
    #[inline]
    pub const fn saturating_mul_int(self, rhs: i32) -> Self {
        Self(saturate_i64_to_i32((self.0 as i64) * (rhs as i64)))
    }

    /// Saturating division by an integer scalar (`x / 0` saturates by sign, `0 / 0 = 0`).
    #[inline]
    pub const fn saturating_div_int(self, rhs: i32) -> Self {
        if rhs == 0 {
            return if self.0 > 0 {
                Self::MAX
            } else if self.0 < 0 {
                Self::MIN
            } else {
                Self::ZERO
            };
        }
        Self(saturate_i64_to_i32((self.0 as i64) / (rhs as i64)))
    }

    /// Fused `(self * mul) + add` accumulated in `i64` before saturating to `I16F16`.
    #[inline]
    pub const fn saturating_mul_add(self, mul: Self, add: Self) -> Self {
        let prod = ((self.0 as i64) * (mul.0 as i64)) >> Self::FRAC_BITS;
        Self(saturate_i64_to_i32(prod + (add.0 as i64)))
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

    /// Widening `i64` multiplication with explicit wrapping truncation to `I16F16`.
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

    /// Linear interpolation `self + (other - self) * t` with `i64` intermediate.
    #[inline]
    pub const fn lerp(self, other: Self, t: UnitFixed) -> Self {
        let diff = (other.0 as i64) - (self.0 as i64);
        let delta = (diff * (t.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        Self(saturate_i64_to_i32((self.0 as i64) + delta))
    }
}

impl From<i16> for Fixed {
    #[inline]
    fn from(v: i16) -> Self {
        Self::from_int(v)
    }
}

impl Add for Fixed {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self.saturating_add(rhs)
    }
}

impl AddAssign for Fixed {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = self.saturating_add(rhs);
    }
}

impl Sub for Fixed {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.saturating_sub(rhs)
    }
}

impl SubAssign for Fixed {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = self.saturating_sub(rhs);
    }
}

impl Neg for Fixed {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        self.saturating_neg()
    }
}

impl Mul for Fixed {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.saturating_mul(rhs)
    }
}

impl MulAssign for Fixed {
    #[inline]
    fn mul_assign(&mut self, rhs: Self) {
        *self = self.saturating_mul(rhs);
    }
}

impl Div for Fixed {
    type Output = Self;
    #[inline]
    fn div(self, rhs: Self) -> Self {
        self.saturating_div(rhs)
    }
}

impl DivAssign for Fixed {
    #[inline]
    fn div_assign(&mut self, rhs: Self) {
        *self = self.saturating_div(rhs);
    }
}
