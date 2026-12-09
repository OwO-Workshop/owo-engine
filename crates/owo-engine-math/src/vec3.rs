//! Local 3D fixed-point vector (`FxVec3`, `I16F16`).

use core::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use crate::{Fixed, UnitFixed, UnitVec3, isqrt_u64, saturate_i64_to_i32, truncate_u64_to_u32};

/// Local 3D vector with [`Fixed`] (`I16F16`) components.
///
/// All arithmetic is total and saturating (zero panics on overflow or division by zero).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FxVec3 {
    pub x: Fixed,
    pub y: Fixed,
    pub z: Fixed,
}

impl FxVec3 {
    pub const ZERO: Self = Self::splat(Fixed::ZERO);
    pub const ONE: Self = Self::splat(Fixed::ONE);
    pub const X: Self = Self::new(Fixed::ONE, Fixed::ZERO, Fixed::ZERO);
    pub const Y: Self = Self::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO);
    pub const Z: Self = Self::new(Fixed::ZERO, Fixed::ZERO, Fixed::ONE);
    pub const NEG_X: Self = Self::new(Fixed::NEG_ONE, Fixed::ZERO, Fixed::ZERO);
    pub const NEG_Y: Self = Self::new(Fixed::ZERO, Fixed::NEG_ONE, Fixed::ZERO);
    pub const NEG_Z: Self = Self::new(Fixed::ZERO, Fixed::ZERO, Fixed::NEG_ONE);

    #[inline]
    pub const fn new(x: Fixed, y: Fixed, z: Fixed) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn splat(v: Fixed) -> Self {
        Self { x: v, y: v, z: v }
    }

    #[inline]
    pub const fn from_ints(x: i16, y: i16, z: i16) -> Self {
        Self {
            x: Fixed::from_int(x),
            y: Fixed::from_int(y),
            z: Fixed::from_int(z),
        }
    }

    #[inline]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self {
            x: self.x.saturating_add(rhs.x),
            y: self.y.saturating_add(rhs.y),
            z: self.z.saturating_add(rhs.z),
        }
    }

    #[inline]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self {
            x: self.x.saturating_sub(rhs.x),
            y: self.y.saturating_sub(rhs.y),
            z: self.z.saturating_sub(rhs.z),
        }
    }

    #[inline]
    pub const fn saturating_neg(self) -> Self {
        Self {
            x: self.x.saturating_neg(),
            y: self.y.saturating_neg(),
            z: self.z.saturating_neg(),
        }
    }

    #[inline]
    pub const fn saturating_abs(self) -> Self {
        Self {
            x: self.x.saturating_abs(),
            y: self.y.saturating_abs(),
            z: self.z.saturating_abs(),
        }
    }

    #[inline]
    pub const fn saturating_mul_scalar(self, s: Fixed) -> Self {
        Self {
            x: self.x.saturating_mul(s),
            y: self.y.saturating_mul(s),
            z: self.z.saturating_mul(s),
        }
    }

    #[inline]
    pub const fn saturating_div_scalar(self, s: Fixed) -> Self {
        Self {
            x: self.x.saturating_div(s),
            y: self.y.saturating_div(s),
            z: self.z.saturating_div(s),
        }
    }

    #[inline]
    pub const fn saturating_mul_unit(self, s: UnitFixed) -> Self {
        Self {
            x: s.saturating_mul_fixed(self.x),
            y: s.saturating_mul_fixed(self.y),
            z: s.saturating_mul_fixed(self.z),
        }
    }

    #[inline]
    pub const fn component_mul(self, rhs: Self) -> Self {
        Self {
            x: self.x.saturating_mul(rhs.x),
            y: self.y.saturating_mul(rhs.y),
            z: self.z.saturating_mul(rhs.z),
        }
    }

    #[inline]
    pub const fn min(self, other: Self) -> Self {
        Self {
            x: self.x.min(other.x),
            y: self.y.min(other.y),
            z: self.z.min(other.z),
        }
    }

    #[inline]
    pub const fn max(self, other: Self) -> Self {
        Self {
            x: self.x.max(other.x),
            y: self.y.max(other.y),
            z: self.z.max(other.z),
        }
    }

    #[inline]
    pub const fn clamp(self, min: Self, max: Self) -> Self {
        Self {
            x: self.x.clamp(min.x, max.x),
            y: self.y.clamp(min.y, max.y),
            z: self.z.clamp(min.z, max.z),
        }
    }

    #[inline]
    pub const fn lerp(self, other: Self, t: UnitFixed) -> Self {
        Self {
            x: self.x.lerp(other.x, t),
            y: self.y.lerp(other.y, t),
            z: self.z.lerp(other.z, t),
        }
    }

    /// Dot product accumulated in `i64` (`I16F16` scale per product: max `3 * 2^46 << i64::MAX`).
    #[inline]
    pub const fn dot(self, rhs: Self) -> Fixed {
        let px = ((self.x.to_bits() as i64) * (rhs.x.to_bits() as i64)) >> Fixed::FRAC_BITS;
        let py = ((self.y.to_bits() as i64) * (rhs.y.to_bits() as i64)) >> Fixed::FRAC_BITS;
        let pz = ((self.z.to_bits() as i64) * (rhs.z.to_bits() as i64)) >> Fixed::FRAC_BITS;
        Fixed::from_bits(saturate_i64_to_i32(px + py + pz))
    }

    /// 3D cross product accumulated in `i64` before saturating to `I16F16`.
    #[inline]
    pub const fn cross(self, rhs: Self) -> Self {
        let ax = self.x.to_bits() as i64;
        let ay = self.y.to_bits() as i64;
        let az = self.z.to_bits() as i64;
        let bx = rhs.x.to_bits() as i64;
        let by = rhs.y.to_bits() as i64;
        let bz = rhs.z.to_bits() as i64;

        let cx = ((ay * bz) >> Fixed::FRAC_BITS) - ((az * by) >> Fixed::FRAC_BITS);
        let cy = ((az * bx) >> Fixed::FRAC_BITS) - ((ax * bz) >> Fixed::FRAC_BITS);
        let cz = ((ax * by) >> Fixed::FRAC_BITS) - ((ay * bx) >> Fixed::FRAC_BITS);

        Self {
            x: Fixed::from_bits(saturate_i64_to_i32(cx)),
            y: Fixed::from_bits(saturate_i64_to_i32(cy)),
            z: Fixed::from_bits(saturate_i64_to_i32(cz)),
        }
    }

    /// Exact squared length in raw `2^-32` units (`3 * (2^31)^2 < u64::MAX`, never overflows).
    #[inline]
    pub const fn length_sq_raw(self) -> u64 {
        let ax = self.x.to_bits().unsigned_abs() as u64;
        let ay = self.y.to_bits().unsigned_abs() as u64;
        let az = self.z.to_bits().unsigned_abs() as u64;
        ax * ax + ay * ay + az * az
    }

    /// Squared Euclidean length in [`Fixed`] (`I16F16`), saturating on overflow.
    #[inline]
    pub const fn length_sq(self) -> Fixed {
        let raw = self.length_sq_raw() >> Fixed::FRAC_BITS;
        if raw > i32::MAX as u64 {
            Fixed::MAX
        } else {
            Fixed::from_bits(truncate_u64_to_u32(raw).cast_signed())
        }
    }

    /// Euclidean length in [`Fixed`] (`I16F16`) via exact `isqrt_u64`, saturating at `Fixed::MAX`.
    #[inline]
    pub const fn length(self) -> Fixed {
        let root = isqrt_u64(self.length_sq_raw());
        if root > i32::MAX as u32 {
            Fixed::MAX
        } else {
            Fixed::from_bits(root.cast_signed())
        }
    }

    /// Overflow-safe Euclidean distance between `self` and `other`, saturating at `Fixed::MAX`.
    #[inline]
    pub const fn distance(self, other: Self) -> Fixed {
        let dx = ((self.x.to_bits() as i64) - (other.x.to_bits() as i64)).unsigned_abs();
        let dy = ((self.y.to_bits() as i64) - (other.y.to_bits() as i64)).unsigned_abs();
        let dz = ((self.z.to_bits() as i64) - (other.z.to_bits() as i64)).unsigned_abs();
        let max_d = if dx >= dy {
            if dx >= dz { dx } else { dz }
        } else if dy >= dz {
            dy
        } else {
            dz
        };
        if max_d >= (1u64 << 31) {
            // Distance is at least 2^31 > i32::MAX (Fixed::MAX).
            return Fixed::MAX;
        }
        let sum_sq = dx * dx + dy * dy + dz * dz;
        let root = isqrt_u64(sum_sq);
        if root > i32::MAX as u32 {
            Fixed::MAX
        } else {
            Fixed::from_bits(root.cast_signed())
        }
    }

    /// Normalize to a high-precision [`UnitVec3`] (`I2F30`), returning `None` for the zero vector.
    #[inline]
    pub const fn try_normalize(self) -> Option<UnitVec3> {
        UnitVec3::from_fx_vec3(self)
    }

    /// Normalize to [`UnitVec3`], returning `fallback` when `self` is zero.
    #[inline]
    pub const fn normalize_or(self, fallback: UnitVec3) -> UnitVec3 {
        match UnitVec3::from_fx_vec3(self) {
            Some(u) => u,
            None => fallback,
        }
    }

    /// Normalize to a [`Fixed`] unit vector, or [`FxVec3::ZERO`] when `self` is zero.
    #[inline]
    pub const fn normalize_or_zero(self) -> Self {
        match UnitVec3::from_fx_vec3(self) {
            Some(u) => u.to_fx_vec3(),
            None => Self::ZERO,
        }
    }
}

impl Add for FxVec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self.saturating_add(rhs)
    }
}

impl AddAssign for FxVec3 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = self.saturating_add(rhs);
    }
}

impl Sub for FxVec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.saturating_sub(rhs)
    }
}

impl SubAssign for FxVec3 {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = self.saturating_sub(rhs);
    }
}

impl Neg for FxVec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        self.saturating_neg()
    }
}
