//! Zero-float, zero-`i128` fixed-point math core for OwO Engine (`no_std`).
//!
//! Provides deterministic scalar types shared across native (`aarch64-apple-darwin`,
//! `x86_64-unknown-linux-gnu`) and `wasm32-unknown-unknown`:
//!
//! - [`Fixed`] (`I16F16`, `i32`): local offsets, velocities, and narrowphase math.
//! - [`WorldCoord`] (`I48F16`, `i64`): large-world positions (**add/sub and rebasing only**).
//! - [`UnitFixed`] (`I2F30`, `i32`): high-precision unit normals and quaternions.
//! - [`Angle`] (`u32` BAM): wrapping Binary Angle Measurement where `2^32` = 1 full turn.
//! - Zero-`libm` transcendentals: [`isqrt_u64`], ~2 KB quarter-wave [`sin`]/[`cos`]/[`sin_cos`]
//!   LUT, and CORDIC [`atan2_fixed`]/[`atan2_unit`]/[`atan2_i64`].
//! - Spatial types: [`FxVec3`], [`WorldVec3`], [`UnitVec3`], [`FxQuat`], [`FxMat3`], [`FxAabb`].
#![no_std]
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

macro_rules! impl_signed_additive_ops {
    ($ty:ident, $raw:ty) => {
        impl $ty {
            #[inline]
            pub const fn from_bits(bits: $raw) -> Self {
                Self(bits)
            }

            #[inline]
            pub const fn to_bits(self) -> $raw {
                self.0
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

        impl core::ops::Add for $ty {
            type Output = Self;
            #[inline]
            fn add(self, rhs: Self) -> Self {
                self.saturating_add(rhs)
            }
        }

        impl core::ops::AddAssign for $ty {
            #[inline]
            fn add_assign(&mut self, rhs: Self) {
                *self = self.saturating_add(rhs);
            }
        }

        impl core::ops::Sub for $ty {
            type Output = Self;
            #[inline]
            fn sub(self, rhs: Self) -> Self {
                self.saturating_sub(rhs)
            }
        }

        impl core::ops::SubAssign for $ty {
            #[inline]
            fn sub_assign(&mut self, rhs: Self) {
                *self = self.saturating_sub(rhs);
            }
        }

        impl core::ops::Neg for $ty {
            type Output = Self;
            #[inline]
            fn neg(self) -> Self {
                self.saturating_neg()
            }
        }
    };
}

macro_rules! impl_saturating_mul_div_traits {
    ($ty:ident) => {
        impl core::ops::Mul for $ty {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                self.saturating_mul(rhs)
            }
        }

        impl core::ops::MulAssign for $ty {
            #[inline]
            fn mul_assign(&mut self, rhs: Self) {
                *self = self.saturating_mul(rhs);
            }
        }

        impl core::ops::Div for $ty {
            type Output = Self;
            #[inline]
            fn div(self, rhs: Self) -> Self {
                self.saturating_div(rhs)
            }
        }

        impl core::ops::DivAssign for $ty {
            #[inline]
            fn div_assign(&mut self, rhs: Self) {
                *self = self.saturating_div(rhs);
            }
        }
    };
}

mod aabb;
mod angle;
mod fixed;
mod mat3;
mod quat;
mod transcendentals;
mod unit_fixed;
mod unit_vec3;
mod vec3;
mod world_coord;
mod world_vec3;

pub use aabb::FxAabb;
pub use angle::Angle;
pub use fixed::Fixed;
pub use mat3::FxMat3;
pub use quat::FxQuat;
pub use transcendentals::{atan2_fixed, atan2_i64, atan2_unit, cos, isqrt_u64, sin, sin_cos};
pub use unit_fixed::UnitFixed;
pub use unit_vec3::UnitVec3;
pub use vec3::FxVec3;
pub use world_coord::WorldCoord;
pub use world_vec3::WorldVec3;

/// Narrow an `i64` to its low 32 bits in two's-complement form without `as` truncation.
#[inline]
pub(crate) const fn truncate_i64_to_i32(v: i64) -> i32 {
    let b = v.to_le_bytes();
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Narrow an `i64` to its low 32 bits as `u32` (two's-complement wrap) without `as` truncation.
#[inline]
pub(crate) const fn truncate_i64_to_u32(v: i64) -> u32 {
    let b = v.to_le_bytes();
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Saturate an `i64` into `i32::MIN..=i32::MAX` without `as` truncation.
#[inline]
pub(crate) const fn saturate_i64_to_i32(v: i64) -> i32 {
    let clamped = if v > i32::MAX as i64 {
        i32::MAX as i64
    } else if v < i32::MIN as i64 {
        i32::MIN as i64
    } else {
        v
    };
    truncate_i64_to_i32(clamped)
}

/// Narrow a `u64` to its low 32 bits without `as` truncation.
#[inline]
pub(crate) const fn truncate_u64_to_u32(v: u64) -> u32 {
    let b = v.to_le_bytes();
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Sign-preserving saturation for division by zero (`0 / 0 -> 0`).
#[inline]
pub(crate) const fn div_zero_sat_i32(num: i32) -> i32 {
    if num > 0 {
        i32::MAX
    } else if num < 0 {
        i32::MIN
    } else {
        0
    }
}

/// Round-half-away-from-zero signed division by a positive denominator (`den > 0`).
#[inline]
pub(crate) const fn div_round_i64(num: i64, den: i64) -> i64 {
    let half = den >> 1;
    if num >= 0 {
        (num + half) / den
    } else {
        (num - half) / den
    }
}
