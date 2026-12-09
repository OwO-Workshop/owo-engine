//! Zero-float, zero-`i128` fixed-point math core for OwO Engine (`no_std`).
//!
//! Provides deterministic scalar types shared across native (`aarch64-apple-darwin`,
//! `x86_64-unknown-linux-gnu`) and `wasm32-unknown-unknown`:
//!
//! - [`Fixed`] (`I16F16`, `i32`): local offsets, velocities, and narrowphase math.
//! - [`WorldCoord`] (`I48F16`, `i64`): large-world positions (**add/sub and rebasing only**).
//! - [`UnitFixed`] (`I2F30`, `i32`): high-precision unit normals and quaternions.
//! - [`Angle`] (`u32` BAM): wrapping Binary Angle Measurement where `2^32` = 1 full turn.
#![no_std]
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

mod angle;
mod fixed;
mod unit_fixed;
mod world_coord;

pub use angle::Angle;
pub use fixed::Fixed;
pub use unit_fixed::UnitFixed;
pub use world_coord::WorldCoord;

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
