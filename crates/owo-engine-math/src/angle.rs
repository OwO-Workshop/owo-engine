//! Binary Angle Measurement (`Angle(u32)` BAM).

use core::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use crate::{Fixed, UnitFixed, truncate_i64_to_u32, truncate_u64_to_u32};

/// Binary Angle Measurement (BAM) backed by `u32`.
///
/// - Full turn (`360°`) = `2^32`, so wrapping `u32` arithmetic is exact modulo 1 turn
///   with zero wrap branches.
/// - Resolution: `360° / 2^32` (~`8.38 × 10^-8` deg).
/// - Top 3 bits (`octant()`) index CORDIC/LUT octants `0..=7` directly.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Angle(pub u32);

impl Angle {
    /// `0°`
    pub const ZERO: Self = Self(0);
    /// `45°` (1/8 turn)
    pub const OCTANT: Self = Self(0x2000_0000);
    /// `90°` (1/4 turn)
    pub const QUARTER_TURN: Self = Self(0x4000_0000);
    /// `180°` (1/2 turn)
    pub const HALF_TURN: Self = Self(0x8000_0000);
    /// `270°` (3/4 turn)
    pub const THREE_QUARTER_TURN: Self = Self(0xC000_0000);

    #[inline]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn to_bits(self) -> u32 {
        self.0
    }

    /// Top 3 bits indexing octant `0..=7` directly.
    #[inline]
    pub const fn octant(self) -> u8 {
        self.0.to_le_bytes()[3] >> 5
    }

    /// Top 2 bits indexing quadrant `0..=3` directly.
    #[inline]
    pub const fn quadrant(self) -> u8 {
        self.0.to_le_bytes()[3] >> 6
    }

    /// Convert integer degrees (any `i32`, wrapped modulo `360°`) to BAM, rounded to nearest tick.
    #[inline]
    pub const fn from_degrees_int(deg: i32) -> Self {
        let rem = deg.rem_euclid(360).unsigned_abs() as u64;
        let raw = ((rem << 32) + 180) / 360;
        Self(truncate_u64_to_u32(raw))
    }

    /// Convert [`Fixed`] (`I16F16`) degrees (wrapped modulo `360°`) to BAM, rounded to nearest tick.
    #[inline]
    pub const fn from_degrees_fixed(deg: Fixed) -> Self {
        const FULL_TURN_FIXED: i64 = 360 * (Fixed::SCALE as i64);
        let rem = (deg.to_bits() as i64)
            .rem_euclid(FULL_TURN_FIXED)
            .unsigned_abs();
        let raw = ((rem << 16) + 180) / 360;
        Self(truncate_u64_to_u32(raw))
    }

    /// Convert BAM `[0, 2^32)` to [`Fixed`] (`I16F16`) degrees in `[0°, 360°)`,
    /// rounded to the nearest `I16F16` tick (wrapping `360°` back to `0°`).
    #[inline]
    pub const fn to_degrees_fixed(self) -> Fixed {
        const FULL_TURN_FIXED: u64 = 360 * (Fixed::SCALE as u64);
        let rounded = (((self.0 as u64) * 360) + (1 << 15)) >> 16;
        let bits = if rounded >= FULL_TURN_FIXED {
            0
        } else {
            rounded
        };
        Fixed::from_bits(truncate_u64_to_u32(bits).cast_signed())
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

    /// Modular integer multiple of this angle (exact mod 1 turn).
    #[inline]
    pub const fn wrapping_mul_int(self, k: i32) -> Self {
        Self(self.0.wrapping_mul(k.cast_unsigned()))
    }

    /// Shortest signed angular delta `self - other` in BAM ticks (`[-180°, +180°)`).
    #[inline]
    pub const fn signed_diff(self, other: Self) -> i32 {
        self.0.wrapping_sub(other.0).cast_signed()
    }

    /// Shortest unsigned angular distance between `self` and `other` (`[0°, 180°]`).
    #[inline]
    pub const fn abs_diff(self, other: Self) -> u32 {
        let d = self.0.wrapping_sub(other.0);
        let inv = d.wrapping_neg();
        if d <= inv { d } else { inv }
    }

    /// Interpolate along the shortest arc from `self` toward `target` by `t` (`I2F30`).
    #[inline]
    pub const fn lerp_shortest(self, target: Self, t: UnitFixed) -> Self {
        let diff = target.signed_diff(self) as i64;
        let step = (diff * (t.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        Self(self.0.wrapping_add(truncate_i64_to_u32(step)))
    }

    /// Quarter-wave LUT `(sin(self), cos(self))` in `I2F30`.
    #[inline]
    pub const fn sin_cos(self) -> (UnitFixed, UnitFixed) {
        crate::sin_cos(self)
    }

    /// Quarter-wave LUT `sin(self)` in `I2F30`.
    #[inline]
    pub const fn sin(self) -> UnitFixed {
        crate::sin(self)
    }

    /// Quarter-wave LUT `cos(self)` in `I2F30`.
    #[inline]
    pub const fn cos(self) -> UnitFixed {
        crate::cos(self)
    }
}

impl Add for Angle {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
}

impl AddAssign for Angle {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = self.wrapping_add(rhs);
    }
}

impl Sub for Angle {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl SubAssign for Angle {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = self.wrapping_sub(rhs);
    }
}

impl Neg for Angle {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        self.wrapping_neg()
    }
}
