//! High-precision unit direction vector (`UnitVec3`, `I2F30`).

use core::ops::Neg;

use crate::{Fixed, FxVec3, UnitFixed, isqrt_u64, saturate_i64_to_i32};

/// Unit-length 3D direction vector backed by [`UnitFixed`] (`I2F30`).
///
/// Fields are private so every `UnitVec3` maintains its unit-length invariant (`|v|^2 ≈ 1.0`).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct UnitVec3 {
    x: UnitFixed,
    y: UnitFixed,
    z: UnitFixed,
}

impl Default for UnitVec3 {
    #[inline]
    fn default() -> Self {
        Self::X
    }
}

impl UnitVec3 {
    pub const X: Self = Self {
        x: UnitFixed::ONE,
        y: UnitFixed::ZERO,
        z: UnitFixed::ZERO,
    };
    pub const Y: Self = Self {
        x: UnitFixed::ZERO,
        y: UnitFixed::ONE,
        z: UnitFixed::ZERO,
    };
    pub const Z: Self = Self {
        x: UnitFixed::ZERO,
        y: UnitFixed::ZERO,
        z: UnitFixed::ONE,
    };
    pub const NEG_X: Self = Self {
        x: UnitFixed::NEG_ONE,
        y: UnitFixed::ZERO,
        z: UnitFixed::ZERO,
    };
    pub const NEG_Y: Self = Self {
        x: UnitFixed::ZERO,
        y: UnitFixed::NEG_ONE,
        z: UnitFixed::ZERO,
    };
    pub const NEG_Z: Self = Self {
        x: UnitFixed::ZERO,
        y: UnitFixed::ZERO,
        z: UnitFixed::NEG_ONE,
    };

    #[inline]
    pub const fn x(self) -> UnitFixed {
        self.x
    }

    #[inline]
    pub const fn y(self) -> UnitFixed {
        self.y
    }

    #[inline]
    pub const fn z(self) -> UnitFixed {
        self.z
    }

    /// Normalize three raw `i32` components into `I2F30` unit length (returns `None` for zero).
    #[inline]
    pub(crate) const fn normalize_raw_i32(x: i32, y: i32, z: i32) -> Option<Self> {
        let ax = x.unsigned_abs() as u64;
        let ay = y.unsigned_abs() as u64;
        let az = z.unsigned_abs() as u64;
        let max_mag = if ax >= ay {
            if ax >= az { ax } else { az }
        } else if ay >= az {
            ay
        } else {
            az
        };
        if max_mag == 0 {
            return None;
        }

        // Pre-scale small vectors up so max component sits in [2^30, 2^31], giving >= 30 bits
        // of precision after isqrt while keeping 3 * (2^31)^2 < u64::MAX.
        let lz = max_mag.leading_zeros();
        let shift = lz.saturating_sub(33);
        let sx = (x as i64) << shift;
        let sy = (y as i64) << shift;
        let sz = (z as i64) << shift;

        let sum_sq = sx.unsigned_abs() * sx.unsigned_abs()
            + sy.unsigned_abs() * sy.unsigned_abs()
            + sz.unsigned_abs() * sz.unsigned_abs();
        let len = isqrt_u64(sum_sq) as i64;
        if len == 0 {
            return None;
        }

        let half = len >> 1;
        let nx = div_round_i64(sx << UnitFixed::FRAC_BITS, len, half);
        let ny = div_round_i64(sy << UnitFixed::FRAC_BITS, len, half);
        let nz = div_round_i64(sz << UnitFixed::FRAC_BITS, len, half);

        Some(Self {
            x: UnitFixed::from_bits(saturate_i64_to_i32(nx)).clamp_unit(),
            y: UnitFixed::from_bits(saturate_i64_to_i32(ny)).clamp_unit(),
            z: UnitFixed::from_bits(saturate_i64_to_i32(nz)).clamp_unit(),
        })
    }

    /// Normalize an [`FxVec3`] into a high-precision [`UnitVec3`], returning `None` if zero.
    #[inline]
    pub const fn from_fx_vec3(v: FxVec3) -> Option<Self> {
        Self::normalize_raw_i32(v.x.to_bits(), v.y.to_bits(), v.z.to_bits())
    }

    /// Normalize an [`FxVec3`], returning `fallback` if `v` is zero.
    #[inline]
    pub const fn from_fx_vec3_or(v: FxVec3, fallback: Self) -> Self {
        match Self::from_fx_vec3(v) {
            Some(u) => u,
            None => fallback,
        }
    }

    /// Normalize raw [`UnitFixed`] components into a unit vector, returning `None` if zero.
    #[inline]
    pub const fn from_unit_components(x: UnitFixed, y: UnitFixed, z: UnitFixed) -> Option<Self> {
        Self::normalize_raw_i32(x.to_bits(), y.to_bits(), z.to_bits())
    }

    /// Negate direction (`-self`).
    #[inline]
    pub const fn neg(self) -> Self {
        Self {
            x: self.x.saturating_neg(),
            y: self.y.saturating_neg(),
            z: self.z.saturating_neg(),
        }
    }

    /// Dot product in [`UnitFixed`] (`I2F30`), clamped to `[-1.0, +1.0]`.
    #[inline]
    pub const fn dot(self, rhs: Self) -> UnitFixed {
        let px = ((self.x.to_bits() as i64) * (rhs.x.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        let py = ((self.y.to_bits() as i64) * (rhs.y.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        let pz = ((self.z.to_bits() as i64) * (rhs.z.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        UnitFixed::from_bits(saturate_i64_to_i32(px + py + pz)).clamp_unit()
    }

    /// Dot product against a local [`FxVec3`] in a single `i64` accumulation.
    #[inline]
    pub const fn dot_fx(self, rhs: FxVec3) -> Fixed {
        let px = ((self.x.to_bits() as i64) * (rhs.x.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        let py = ((self.y.to_bits() as i64) * (rhs.y.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        let pz = ((self.z.to_bits() as i64) * (rhs.z.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        Fixed::from_bits(saturate_i64_to_i32(px + py + pz))
    }

    /// Cross product of two unit vectors as an [`FxVec3`] (`|a × b| <= 1.0`).
    #[inline]
    pub const fn cross_fx(self, rhs: Self) -> FxVec3 {
        let ax = self.x.to_bits() as i64;
        let ay = self.y.to_bits() as i64;
        let az = self.z.to_bits() as i64;
        let bx = rhs.x.to_bits() as i64;
        let by = rhs.y.to_bits() as i64;
        let bz = rhs.z.to_bits() as i64;

        // Products are in Q60; shift right by 44 (= 60 - 16) to land in I16F16.
        let cx = ((ay * bz) >> 30) - ((az * by) >> 30);
        let cy = ((az * bx) >> 30) - ((ax * bz) >> 30);
        let cz = ((ax * by) >> 30) - ((ay * bx) >> 30);

        FxVec3::new(
            Fixed::from_bits(saturate_i64_to_i32(cx >> 14)),
            Fixed::from_bits(saturate_i64_to_i32(cy >> 14)),
            Fixed::from_bits(saturate_i64_to_i32(cz >> 14)),
        )
    }

    /// Scale this unit direction by a [`Fixed`] length.
    #[inline]
    pub const fn scale(self, len: Fixed) -> FxVec3 {
        FxVec3::new(
            self.x.saturating_mul_fixed(len),
            self.y.saturating_mul_fixed(len),
            self.z.saturating_mul_fixed(len),
        )
    }

    /// Convert to [`FxVec3`] (`I16F16`).
    #[inline]
    pub const fn to_fx_vec3(self) -> FxVec3 {
        FxVec3::new(self.x.to_fixed(), self.y.to_fixed(), self.z.to_fixed())
    }

    /// Squared norm in [`UnitFixed`] (`I2F30`), which is `≈ UnitFixed::ONE`.
    #[inline]
    pub const fn length_sq(self) -> UnitFixed {
        self.dot(self)
    }

    /// Return any deterministic unit vector orthogonal to `self`.
    #[inline]
    pub const fn any_orthogonal(self) -> Self {
        let ax = self.x.to_bits().unsigned_abs();
        let ay = self.y.to_bits().unsigned_abs();
        let az = self.z.to_bits().unsigned_abs();
        let candidate = if ax <= ay && ax <= az {
            Self::new_cross_raw(self, 1 << 30, 0, 0)
        } else if ay <= az {
            Self::new_cross_raw(self, 0, 1 << 30, 0)
        } else {
            Self::new_cross_raw(self, 0, 0, 1 << 30)
        };
        match candidate {
            Some(u) => u,
            None => Self::X,
        }
    }

    #[inline]
    const fn new_cross_raw(self, bx: i64, by: i64, bz: i64) -> Option<Self> {
        let ax = self.x.to_bits() as i64;
        let ay = self.y.to_bits() as i64;
        let az = self.z.to_bits() as i64;
        let cx = saturate_i64_to_i32(((ay * bz) >> 30) - ((az * by) >> 30));
        let cy = saturate_i64_to_i32(((az * bx) >> 30) - ((ax * bz) >> 30));
        let cz = saturate_i64_to_i32(((ax * by) >> 30) - ((ay * bx) >> 30));
        Self::normalize_raw_i32(cx, cy, cz)
    }
}

#[inline]
const fn div_round_i64(num: i64, den: i64, half: i64) -> i64 {
    if num >= 0 {
        (num + half) / den
    } else {
        (num - half) / den
    }
}

impl Neg for UnitVec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        self.neg()
    }
}
