//! `I16F16` signed fixed-point scalar (`Fixed`).

use crate::{UnitFixed, div_zero_sat_i32, saturate_i64_to_i32, truncate_i64_to_i32};

/// Signed `I16F16` fixed-point scalar backed by `i32`.
///
/// - Range: `[-32768.0, 32767.9999847412109375]`
/// - Resolution: `2^-16` (~`0.00001526`, ~0.015 mm at 1 unit = 1 m)
/// - Operator traits (`+`, `-`, `*`, `/`, unary `-`) are **saturating** and total
///   (zero panics on overflow or division by zero). Use `wrapping_*` or `checked_*`
///   when wrapping or fallible semantics are required.
///
/// Floats and 128-bit integers are rejected at compile time:
///
/// ```compile_fail
/// use owo_engine_math::Fixed;
/// let _ = Fixed::from(1.0_f32);
/// ```
///
/// ```compile_fail
/// use owo_engine_math::Fixed;
/// let _ = Fixed::from(1.0_f64);
/// ```
///
/// ```compile_fail
/// use owo_engine_math::Fixed;
/// let _ = Fixed::from(1_i128);
/// ```
///
/// ```compile_fail
/// use owo_engine_math::Fixed;
/// let _ = Fixed::from(1_u128);
/// ```
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fixed(i32);

impl_signed_additive_ops!(Fixed, i32);
impl_saturating_mul_div_traits!(Fixed);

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
        Self(num).checked_div(Self(den))
    }

    /// Saturating conversion from rational `num / den` (`0 / 0 -> ZERO`).
    #[inline]
    pub const fn saturating_from_ratio(num: i32, den: i32) -> Self {
        Self(num).saturating_div(Self(den))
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

    /// Saturating multiplication by an integer scalar.
    #[inline]
    pub const fn saturating_mul_int(self, rhs: i32) -> Self {
        Self(saturate_i64_to_i32((self.0 as i64) * (rhs as i64)))
    }

    /// Saturating division by an integer scalar (`x / 0` saturates by sign, `0 / 0 = 0`).
    #[inline]
    pub const fn saturating_div_int(self, rhs: i32) -> Self {
        if rhs == 0 {
            return Self(div_zero_sat_i32(self.0));
        }
        Self(saturate_i64_to_i32((self.0 as i64) / (rhs as i64)))
    }

    /// Fused `(self * mul) + add` accumulated in `i64` before saturating to `I16F16`.
    #[inline]
    pub const fn saturating_mul_add(self, mul: Self, add: Self) -> Self {
        let prod = ((self.0 as i64) * (mul.0 as i64)) >> Self::FRAC_BITS;
        Self(saturate_i64_to_i32(prod + (add.0 as i64)))
    }

    /// Widening `i64` multiplication with explicit wrapping truncation to `I16F16`.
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

    /// Linear interpolation `self + (other - self) * t` with `i64` intermediate.
    #[inline]
    pub const fn lerp(self, other: Self, t: UnitFixed) -> Self {
        let diff = (other.0 as i64) - (self.0 as i64);
        let delta = (diff * (t.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        Self(saturate_i64_to_i32((self.0 as i64) + delta))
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

impl From<i16> for Fixed {
    #[inline]
    fn from(v: i16) -> Self {
        Self::from_int(v)
    }
}
