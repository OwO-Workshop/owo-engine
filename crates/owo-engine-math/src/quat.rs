//! High-precision unit quaternion (`FxQuat`, `I2F30`).

use core::ops::{Mul, MulAssign};

use crate::{
    Angle, Fixed, FxMat3, FxVec3, UnitFixed, UnitVec3, isqrt_u64, saturate_i64_to_i32, sin_cos,
};

/// Unit rotation quaternion with [`UnitFixed`] (`I2F30`) components.
///
/// Fields are private so every `FxQuat` maintains its unit-length invariant (`|q|^2 ≈ 1.0`).
/// Zero-length inputs normalize to [`FxQuat::IDENTITY`] (total, zero panics).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FxQuat {
    x: UnitFixed,
    y: UnitFixed,
    z: UnitFixed,
    w: UnitFixed,
}

impl Default for FxQuat {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl FxQuat {
    pub const IDENTITY: Self = Self {
        x: UnitFixed::ZERO,
        y: UnitFixed::ZERO,
        z: UnitFixed::ZERO,
        w: UnitFixed::ONE,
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

    #[inline]
    pub const fn w(self) -> UnitFixed {
        self.w
    }

    /// Normalize four `i64` components into a unit `I2F30` quaternion (`(0,0,0,0) -> IDENTITY`).
    #[inline]
    pub(crate) const fn normalize_xyzw_i64(x: i64, y: i64, z: i64, w: i64) -> Self {
        let ax = x.unsigned_abs();
        let ay = y.unsigned_abs();
        let az = z.unsigned_abs();
        let aw = w.unsigned_abs();

        let m_xy = if ax >= ay { ax } else { ay };
        let m_zw = if az >= aw { az } else { aw };
        let max_mag = if m_xy >= m_zw { m_xy } else { m_zw };
        if max_mag == 0 {
            return Self::IDENTITY;
        }

        // Scale so max component sits in [2^29, 2^30 - 1] (leading_zeros == 34):
        // 4 * (2^30 - 1)^2 < 2^62 < u64::MAX, and |s| << 30 <= 2^60 < i64::MAX.
        let lz = max_mag.leading_zeros();
        let (sx, sy, sz, sw) = if lz > 34 {
            let shift = lz - 34;
            (x << shift, y << shift, z << shift, w << shift)
        } else if lz < 34 {
            let shift = 34 - lz;
            (x >> shift, y >> shift, z >> shift, w >> shift)
        } else {
            (x, y, z, w)
        };

        let sum_sq = sx.unsigned_abs() * sx.unsigned_abs()
            + sy.unsigned_abs() * sy.unsigned_abs()
            + sz.unsigned_abs() * sz.unsigned_abs()
            + sw.unsigned_abs() * sw.unsigned_abs();
        let len = isqrt_u64(sum_sq) as i64;
        if len == 0 {
            return Self::IDENTITY;
        }

        let half = len >> 1;
        let nx = div_round_i64(sx << UnitFixed::FRAC_BITS, len, half);
        let ny = div_round_i64(sy << UnitFixed::FRAC_BITS, len, half);
        let nz = div_round_i64(sz << UnitFixed::FRAC_BITS, len, half);
        let nw = div_round_i64(sw << UnitFixed::FRAC_BITS, len, half);

        Self {
            x: UnitFixed::from_bits(saturate_i64_to_i32(nx)).clamp_unit(),
            y: UnitFixed::from_bits(saturate_i64_to_i32(ny)).clamp_unit(),
            z: UnitFixed::from_bits(saturate_i64_to_i32(nz)).clamp_unit(),
            w: UnitFixed::from_bits(saturate_i64_to_i32(nw)).clamp_unit(),
        }
    }

    /// Construct from arbitrary [`UnitFixed`] components, normalizing to unit length (`0 -> IDENTITY`).
    #[inline]
    pub const fn from_xyzw_normalized(
        x: UnitFixed,
        y: UnitFixed,
        z: UnitFixed,
        w: UnitFixed,
    ) -> Self {
        Self::normalize_xyzw_i64(
            x.to_bits() as i64,
            y.to_bits() as i64,
            z.to_bits() as i64,
            w.to_bits() as i64,
        )
    }

    /// Rotation around `axis` by `angle`.
    #[inline]
    pub const fn from_axis_angle(axis: UnitVec3, angle: Angle) -> Self {
        let half = Angle::from_bits(angle.to_bits() >> 1);
        let (s, c) = sin_cos(half);
        let sb = s.to_bits() as i64;
        let x = ((axis.x().to_bits() as i64) * sb) >> UnitFixed::FRAC_BITS;
        let y = ((axis.y().to_bits() as i64) * sb) >> UnitFixed::FRAC_BITS;
        let z = ((axis.z().to_bits() as i64) * sb) >> UnitFixed::FRAC_BITS;
        Self::normalize_xyzw_i64(x, y, z, c.to_bits() as i64)
    }

    #[inline]
    pub const fn from_rotation_x(angle: Angle) -> Self {
        Self::from_axis_angle(UnitVec3::X, angle)
    }

    #[inline]
    pub const fn from_rotation_y(angle: Angle) -> Self {
        Self::from_axis_angle(UnitVec3::Y, angle)
    }

    #[inline]
    pub const fn from_rotation_z(angle: Angle) -> Self {
        Self::from_axis_angle(UnitVec3::Z, angle)
    }

    /// Shortest-arc rotation taking `from` to `to`.
    ///
    /// Handles both collinear (`dot ≈ +1 -> IDENTITY`) and antiparallel (`dot ≈ -1 -> 180°`
    /// around a deterministic orthogonal axis) inputs with zero panics.
    #[inline]
    pub const fn from_rotation_arc(from: UnitVec3, to: UnitVec3) -> Self {
        let d = from.dot(to).to_bits();
        if d >= UnitFixed::SCALE - 256 {
            return Self::IDENTITY;
        }
        if d <= -UnitFixed::SCALE + 256 {
            let ortho = from.any_orthogonal();
            return Self {
                x: ortho.x(),
                y: ortho.y(),
                z: ortho.z(),
                w: UnitFixed::ZERO,
            };
        }

        let ax = from.x().to_bits() as i64;
        let ay = from.y().to_bits() as i64;
        let az = from.z().to_bits() as i64;
        let bx = to.x().to_bits() as i64;
        let by = to.y().to_bits() as i64;
        let bz = to.z().to_bits() as i64;

        let cx = ((ay * bz) >> UnitFixed::FRAC_BITS) - ((az * by) >> UnitFixed::FRAC_BITS);
        let cy = ((az * bx) >> UnitFixed::FRAC_BITS) - ((ax * bz) >> UnitFixed::FRAC_BITS);
        let cz = ((ax * by) >> UnitFixed::FRAC_BITS) - ((ay * bx) >> UnitFixed::FRAC_BITS);
        let cw = (UnitFixed::SCALE as i64) + (d as i64);

        Self::normalize_xyzw_i64(cx, cy, cz, cw)
    }

    /// Quaternion conjugate (equals inverse for unit quaternions).
    #[inline]
    pub const fn conjugate(self) -> Self {
        Self {
            x: self.x.saturating_neg(),
            y: self.y.saturating_neg(),
            z: self.z.saturating_neg(),
            w: self.w,
        }
    }

    /// Renormalize to unit length (`I2F30`).
    #[inline]
    pub const fn normalized(self) -> Self {
        Self::from_xyzw_normalized(self.x, self.y, self.z, self.w)
    }

    /// Dot product in [`UnitFixed`] (`I2F30`), clamped to `[-1.0, +1.0]`.
    #[inline]
    pub const fn dot(self, rhs: Self) -> UnitFixed {
        let px = ((self.x.to_bits() as i64) * (rhs.x.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        let py = ((self.y.to_bits() as i64) * (rhs.y.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        let pz = ((self.z.to_bits() as i64) * (rhs.z.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        let pw = ((self.w.to_bits() as i64) * (rhs.w.to_bits() as i64)) >> UnitFixed::FRAC_BITS;
        UnitFixed::from_bits(saturate_i64_to_i32(px + py + pz + pw)).clamp_unit()
    }

    /// Squared norm in [`UnitFixed`] (`I2F30`), which is `≈ UnitFixed::ONE`.
    #[inline]
    pub const fn norm_sq(self) -> UnitFixed {
        self.dot(self)
    }

    /// Hamilton product `self * rhs`, renormalized to prevent drift.
    #[inline]
    pub const fn mul(self, rhs: Self) -> Self {
        let ax = self.x.to_bits() as i64;
        let ay = self.y.to_bits() as i64;
        let az = self.z.to_bits() as i64;
        let aw = self.w.to_bits() as i64;

        let bx = rhs.x.to_bits() as i64;
        let by = rhs.y.to_bits() as i64;
        let bz = rhs.z.to_bits() as i64;
        let bw = rhs.w.to_bits() as i64;

        let rx = ((aw * bx) >> 30) + ((ax * bw) >> 30) + ((ay * bz) >> 30) - ((az * by) >> 30);
        let ry = ((aw * by) >> 30) - ((ax * bz) >> 30) + ((ay * bw) >> 30) + ((az * bx) >> 30);
        let rz = ((aw * bz) >> 30) + ((ax * by) >> 30) - ((ay * bx) >> 30) + ((az * bw) >> 30);
        let rw = ((aw * bw) >> 30) - ((ax * bx) >> 30) - ((ay * by) >> 30) - ((az * bz) >> 30);

        Self::normalize_xyzw_i64(rx, ry, rz, rw)
    }

    /// Rotate a local [`FxVec3`] by this unit quaternion using `i64` intermediates.
    #[inline]
    pub const fn rotate_vec3(self, v: FxVec3) -> FxVec3 {
        let qx = self.x.to_bits() as i64;
        let qy = self.y.to_bits() as i64;
        let qz = self.z.to_bits() as i64;
        let qw = self.w.to_bits() as i64;

        let vx = v.x.to_bits() as i64;
        let vy = v.y.to_bits() as i64;
        let vz = v.z.to_bits() as i64;

        // half_t = cross(q.xyz, v) in I16F16 bits
        let hx = ((qy * vz) - (qz * vy)) >> 30;
        let hy = ((qz * vx) - (qx * vz)) >> 30;
        let hz = ((qx * vy) - (qy * vx)) >> 30;

        // v' = v + 2 * (q.w * half_t + cross(q.xyz, half_t))
        let dx = ((qw * hx).saturating_add((qy * hz).saturating_sub(qz * hy))) >> 29;
        let dy = ((qw * hy).saturating_add((qz * hx).saturating_sub(qx * hz))) >> 29;
        let dz = ((qw * hz).saturating_add((qx * hy).saturating_sub(qy * hx))) >> 29;

        FxVec3::new(
            Fixed::from_bits(saturate_i64_to_i32(vx.saturating_add(dx))),
            Fixed::from_bits(saturate_i64_to_i32(vy.saturating_add(dy))),
            Fixed::from_bits(saturate_i64_to_i32(vz.saturating_add(dz))),
        )
    }

    /// Rotate a [`UnitVec3`] by this unit quaternion, preserving full `I2F30` precision.
    #[inline]
    pub const fn rotate_unit_vec3(self, v: UnitVec3) -> UnitVec3 {
        let qx = self.x.to_bits() as i64;
        let qy = self.y.to_bits() as i64;
        let qz = self.z.to_bits() as i64;
        let qw = self.w.to_bits() as i64;

        let vx = v.x().to_bits() as i64;
        let vy = v.y().to_bits() as i64;
        let vz = v.z().to_bits() as i64;

        let hx = ((qy * vz) - (qz * vy)) >> 30;
        let hy = ((qz * vx) - (qx * vz)) >> 30;
        let hz = ((qx * vy) - (qy * vx)) >> 30;

        let dx = ((qw * hx).saturating_add((qy * hz).saturating_sub(qz * hy))) >> 29;
        let dy = ((qw * hy).saturating_add((qz * hx).saturating_sub(qx * hz))) >> 29;
        let dz = ((qw * hz).saturating_add((qx * hy).saturating_sub(qy * hx))) >> 29;

        let rx = saturate_i64_to_i32(vx.saturating_add(dx));
        let ry = saturate_i64_to_i32(vy.saturating_add(dy));
        let rz = saturate_i64_to_i32(vz.saturating_add(dz));

        match UnitVec3::normalize_raw_i32(rx, ry, rz) {
            Some(u) => u,
            None => v,
        }
    }

    /// Shortest-path normalized linear interpolation (nlerp) between `self` and `other`.
    #[inline]
    pub const fn nlerp(self, other: Self, t: UnitFixed) -> Self {
        let sign: i64 = if self.dot(other).to_bits() < 0 { -1 } else { 1 };
        let tb = t.to_bits() as i64;
        let one_minus_t = (UnitFixed::SCALE as i64) - tb;

        let rx = (((self.x.to_bits() as i64) * one_minus_t) >> 30)
            + (((other.x.to_bits() as i64) * sign * tb) >> 30);
        let ry = (((self.y.to_bits() as i64) * one_minus_t) >> 30)
            + (((other.y.to_bits() as i64) * sign * tb) >> 30);
        let rz = (((self.z.to_bits() as i64) * one_minus_t) >> 30)
            + (((other.z.to_bits() as i64) * sign * tb) >> 30);
        let rw = (((self.w.to_bits() as i64) * one_minus_t) >> 30)
            + (((other.w.to_bits() as i64) * sign * tb) >> 30);

        Self::normalize_xyzw_i64(rx, ry, rz, rw)
    }

    /// Convert this unit quaternion to a column-major 3×3 rotation matrix ([`FxMat3`]).
    #[inline]
    pub const fn to_mat3(self) -> FxMat3 {
        FxMat3::from_quat(self)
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

impl Mul for FxQuat {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        FxQuat::mul(self, rhs)
    }
}

impl MulAssign for FxQuat {
    #[inline]
    fn mul_assign(&mut self, rhs: Self) {
        *self = FxQuat::mul(*self, rhs);
    }
}
