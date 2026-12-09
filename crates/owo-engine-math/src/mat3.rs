//! Column-major 3×3 fixed-point matrix (`FxMat3`, `I16F16`).

use core::ops::Mul;

use crate::{Fixed, FxQuat, FxVec3, UnitFixed, saturate_i64_to_i32};

/// Column-major 3×3 matrix backed by three [`FxVec3`] columns.
///
/// All operations are total and saturating (`i64` intermediates, zero panics).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FxMat3 {
    pub cols: [FxVec3; 3],
}

impl Default for FxMat3 {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl FxMat3 {
    pub const ZERO: Self = Self {
        cols: [FxVec3::ZERO, FxVec3::ZERO, FxVec3::ZERO],
    };

    pub const IDENTITY: Self = Self {
        cols: [FxVec3::X, FxVec3::Y, FxVec3::Z],
    };

    #[inline]
    pub const fn from_cols(c0: FxVec3, c1: FxVec3, c2: FxVec3) -> Self {
        Self { cols: [c0, c1, c2] }
    }

    #[inline]
    pub const fn from_rows(r0: FxVec3, r1: FxVec3, r2: FxVec3) -> Self {
        Self {
            cols: [
                FxVec3::new(r0.x, r1.x, r2.x),
                FxVec3::new(r0.y, r1.y, r2.y),
                FxVec3::new(r0.z, r1.z, r2.z),
            ],
        }
    }

    #[inline]
    pub const fn from_diagonal(d: FxVec3) -> Self {
        Self {
            cols: [
                FxVec3::new(d.x, Fixed::ZERO, Fixed::ZERO),
                FxVec3::new(Fixed::ZERO, d.y, Fixed::ZERO),
                FxVec3::new(Fixed::ZERO, Fixed::ZERO, d.z),
            ],
        }
    }

    /// Build a column-major 3×3 rotation matrix from a unit [`FxQuat`].
    #[inline]
    pub const fn from_quat(q: FxQuat) -> Self {
        let x = q.x().to_bits() as i64;
        let y = q.y().to_bits() as i64;
        let z = q.z().to_bits() as i64;
        let w = q.w().to_bits() as i64;

        let one = UnitFixed::SCALE as i64;
        let xx = (x * x) >> 30;
        let yy = (y * y) >> 30;
        let zz = (z * z) >> 30;
        let xy = (x * y) >> 30;
        let xz = (x * z) >> 30;
        let yz = (y * z) >> 30;
        let wx = (w * x) >> 30;
        let wy = (w * y) >> 30;
        let wz = (w * z) >> 30;

        let c0 = FxVec3::new(
            unit_i64_to_fixed_round(one - ((yy + zz) << 1)),
            unit_i64_to_fixed_round((xy + wz) << 1),
            unit_i64_to_fixed_round((xz - wy) << 1),
        );
        let c1 = FxVec3::new(
            unit_i64_to_fixed_round((xy - wz) << 1),
            unit_i64_to_fixed_round(one - ((xx + zz) << 1)),
            unit_i64_to_fixed_round((yz + wx) << 1),
        );
        let c2 = FxVec3::new(
            unit_i64_to_fixed_round((xz + wy) << 1),
            unit_i64_to_fixed_round((yz - wx) << 1),
            unit_i64_to_fixed_round(one - ((xx + yy) << 1)),
        );
        Self::from_cols(c0, c1, c2)
    }

    #[inline]
    pub const fn row0(self) -> FxVec3 {
        FxVec3::new(self.cols[0].x, self.cols[1].x, self.cols[2].x)
    }

    #[inline]
    pub const fn row1(self) -> FxVec3 {
        FxVec3::new(self.cols[0].y, self.cols[1].y, self.cols[2].y)
    }

    #[inline]
    pub const fn row2(self) -> FxVec3 {
        FxVec3::new(self.cols[0].z, self.cols[1].z, self.cols[2].z)
    }

    #[inline]
    pub const fn transpose(self) -> Self {
        Self::from_cols(self.row0(), self.row1(), self.row2())
    }

    /// Multiply `self * v` using `i64` row dot-product intermediates.
    #[inline]
    pub const fn mul_vec3(self, v: FxVec3) -> FxVec3 {
        FxVec3::new(self.row0().dot(v), self.row1().dot(v), self.row2().dot(v))
    }

    /// Matrix-matrix product `self * rhs`.
    #[inline]
    pub const fn mul_mat3(self, rhs: Self) -> Self {
        Self::from_cols(
            self.mul_vec3(rhs.cols[0]),
            self.mul_vec3(rhs.cols[1]),
            self.mul_vec3(rhs.cols[2]),
        )
    }

    /// Trace (`m00 + m11 + m22`, saturating).
    #[inline]
    pub const fn trace(self) -> Fixed {
        self.cols[0]
            .x
            .saturating_add(self.cols[1].y)
            .saturating_add(self.cols[2].z)
    }

    /// Determinant `c0 · (c1 × c2)` in `I16F16`, saturating on overflow.
    #[inline]
    pub const fn determinant(self) -> Fixed {
        self.cols[0].dot(self.cols[1].cross(self.cols[2]))
    }
}

#[inline]
const fn unit_i64_to_fixed_round(v: i64) -> Fixed {
    const SHIFT: u32 = UnitFixed::FRAC_BITS - Fixed::FRAC_BITS;
    let half = 1i64 << (SHIFT - 1);
    let rounded = if v >= 0 {
        (v + half) >> SHIFT
    } else {
        -((-v + half) >> SHIFT)
    };
    Fixed::from_bits(saturate_i64_to_i32(rounded))
}

impl Mul<FxVec3> for FxMat3 {
    type Output = FxVec3;
    #[inline]
    fn mul(self, rhs: FxVec3) -> FxVec3 {
        self.mul_vec3(rhs)
    }
}

impl Mul<FxMat3> for FxMat3 {
    type Output = FxMat3;
    #[inline]
    fn mul(self, rhs: FxMat3) -> FxMat3 {
        self.mul_mat3(rhs)
    }
}
