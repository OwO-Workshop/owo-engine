//! `I48F16` large-world coordinate scalar (`WorldCoord`) — add/sub and rebasing only.

use crate::{Fixed, saturate_i64_to_i32, truncate_i64_to_i32};

/// Signed `I48F16` world-space coordinate backed by `i64`.
///
/// - Range: `±1.4 × 10^14 m`, resolution `2^-16 m` (~0.015 mm).
/// - **Add / Sub ONLY:** Multiplication and division are intentionally unimplemented so
///   `i128` intermediates are never needed. Rebase to local [`Fixed`] (`I16F16`) via
///   [`WorldCoord::rebase_to_fixed`] before local physics or rendering.
///
/// ```compile_fail
/// use owo_engine_math::WorldCoord;
/// let a = WorldCoord::from_int(10);
/// let b = WorldCoord::from_int(20);
/// let _ = a * b;
/// ```
///
/// ```compile_fail
/// use owo_engine_math::WorldCoord;
/// let a = WorldCoord::from_int(10);
/// let b = WorldCoord::from_int(2);
/// let _ = a / b;
/// ```
///
/// ```compile_fail
/// use owo_engine_math::WorldCoord;
/// let _ = WorldCoord::from(1_i128);
/// ```
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldCoord(i64);

impl_signed_additive_ops!(WorldCoord, i64);

impl WorldCoord {
    /// Number of fractional bits.
    pub const FRAC_BITS: u32 = 16;
    /// Raw scale factor (`1.0`).
    pub const SCALE: i64 = 1 << Self::FRAC_BITS;

    const MAX_INT: i64 = (1i64 << 47) - 1;
    const MIN_INT: i64 = -(1i64 << 47);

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
    /// Minimum representable coordinate (`-2^47`).
    pub const MIN: Self = Self(i64::MIN);
    /// Maximum representable coordinate (`2^47 - 2^-16`).
    pub const MAX: Self = Self(i64::MAX);

    /// Lossless conversion from `i32`.
    #[inline]
    pub const fn from_int(v: i32) -> Self {
        Self((v as i64) << Self::FRAC_BITS)
    }

    /// Saturating conversion from `i64`.
    #[inline]
    pub const fn saturating_from_int(v: i64) -> Self {
        if v > Self::MAX_INT {
            Self::MAX
        } else if v < Self::MIN_INT {
            Self::MIN
        } else {
            Self(v << Self::FRAC_BITS)
        }
    }

    /// Lossless widening from local [`Fixed`] (`I16F16`) to `WorldCoord` (`I48F16`).
    #[inline]
    pub const fn from_fixed(v: Fixed) -> Self {
        Self(v.to_bits() as i64)
    }

    /// Floor to integer (towards `-infinity`).
    #[inline]
    pub const fn to_int_floor(self) -> i64 {
        self.0 >> Self::FRAC_BITS
    }

    /// Truncate fractional bits (towards `0`).
    #[inline]
    pub const fn to_int_trunc(self) -> i64 {
        self.0 / Self::SCALE
    }

    /// Offset this world coordinate by a local [`Fixed`] displacement (saturating).
    #[inline]
    pub const fn saturating_add_fixed(self, offset: Fixed) -> Self {
        Self(self.0.saturating_add(offset.to_bits() as i64))
    }

    /// Subtract a local [`Fixed`] displacement from this world coordinate (saturating).
    #[inline]
    pub const fn saturating_sub_fixed(self, offset: Fixed) -> Self {
        Self(self.0.saturating_sub(offset.to_bits() as i64))
    }

    /// Rebase `self - origin` into local [`Fixed`] (`I16F16`), saturating if out of range.
    #[inline]
    pub const fn rebase_to_fixed(self, origin: Self) -> Fixed {
        let diff = self.0.saturating_sub(origin.0);
        Fixed::from_bits(saturate_i64_to_i32(diff))
    }

    /// Checked rebase of `self - origin` into local [`Fixed`] (`I16F16`).
    #[inline]
    pub const fn checked_rebase_to_fixed(self, origin: Self) -> Option<Fixed> {
        let Some(diff) = self.0.checked_sub(origin.0) else {
            return None;
        };
        if diff < i32::MIN as i64 || diff > i32::MAX as i64 {
            None
        } else {
            Some(Fixed::from_bits(truncate_i64_to_i32(diff)))
        }
    }

    /// Narrow directly to [`Fixed`] with saturation.
    #[inline]
    pub const fn to_fixed_saturating(self) -> Fixed {
        Fixed::from_bits(saturate_i64_to_i32(self.0))
    }

    /// Checked narrowing to [`Fixed`].
    #[inline]
    pub const fn checked_to_fixed(self) -> Option<Fixed> {
        if self.0 < i32::MIN as i64 || self.0 > i32::MAX as i64 {
            None
        } else {
            Some(Fixed::from_bits(truncate_i64_to_i32(self.0)))
        }
    }
}

impl From<Fixed> for WorldCoord {
    #[inline]
    fn from(v: Fixed) -> Self {
        Self::from_fixed(v)
    }
}

impl From<i32> for WorldCoord {
    #[inline]
    fn from(v: i32) -> Self {
        Self::from_int(v)
    }
}
