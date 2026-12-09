//! Large-world 3D position vector (`WorldVec3`, `I48F16`) — add/sub and rebasing only.

use core::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use crate::{FxVec3, WorldCoord};

/// Large-world 3D coordinate backed by [`WorldCoord`] (`I48F16`, `i64`).
///
/// Mirrors [`WorldCoord`]'s compile-time invariant: **add, sub, and local rebasing only**
/// (no multiplication or division, so `i128` intermediates are never needed).
///
/// ```compile_fail
/// use owo_engine_math::WorldVec3;
/// let a = WorldVec3::from_ints(1, 2, 3);
/// let b = WorldVec3::from_ints(4, 5, 6);
/// let _ = a * b;
/// ```
///
/// ```compile_fail
/// use owo_engine_math::WorldVec3;
/// let a = WorldVec3::from_ints(1, 2, 3);
/// let b = WorldVec3::from_ints(4, 5, 6);
/// let _ = a / b;
/// ```
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct WorldVec3 {
    pub x: WorldCoord,
    pub y: WorldCoord,
    pub z: WorldCoord,
}

impl WorldVec3 {
    pub const ZERO: Self = Self::new(WorldCoord::ZERO, WorldCoord::ZERO, WorldCoord::ZERO);

    #[inline]
    pub const fn new(x: WorldCoord, y: WorldCoord, z: WorldCoord) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn from_ints(x: i32, y: i32, z: i32) -> Self {
        Self {
            x: WorldCoord::from_int(x),
            y: WorldCoord::from_int(y),
            z: WorldCoord::from_int(z),
        }
    }

    #[inline]
    pub const fn from_fx_vec3(v: FxVec3) -> Self {
        Self {
            x: WorldCoord::from_fixed(v.x),
            y: WorldCoord::from_fixed(v.y),
            z: WorldCoord::from_fixed(v.z),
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
    pub const fn saturating_add_fixed(self, offset: FxVec3) -> Self {
        Self {
            x: self.x.saturating_add_fixed(offset.x),
            y: self.y.saturating_add_fixed(offset.y),
            z: self.z.saturating_add_fixed(offset.z),
        }
    }

    #[inline]
    pub const fn saturating_sub_fixed(self, offset: FxVec3) -> Self {
        Self {
            x: self.x.saturating_sub_fixed(offset.x),
            y: self.y.saturating_sub_fixed(offset.y),
            z: self.z.saturating_sub_fixed(offset.z),
        }
    }

    /// Rebase `self - origin` into a local [`FxVec3`] (`I16F16`), saturating per axis.
    #[inline]
    pub const fn rebase_to_fixed(self, origin: Self) -> FxVec3 {
        FxVec3::new(
            self.x.rebase_to_fixed(origin.x),
            self.y.rebase_to_fixed(origin.y),
            self.z.rebase_to_fixed(origin.z),
        )
    }

    /// Checked rebase of `self - origin` into a local [`FxVec3`].
    #[inline]
    pub const fn checked_rebase_to_fixed(self, origin: Self) -> Option<FxVec3> {
        let Some(x) = self.x.checked_rebase_to_fixed(origin.x) else {
            return None;
        };
        let Some(y) = self.y.checked_rebase_to_fixed(origin.y) else {
            return None;
        };
        let Some(z) = self.z.checked_rebase_to_fixed(origin.z) else {
            return None;
        };
        Some(FxVec3::new(x, y, z))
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
}

impl From<FxVec3> for WorldVec3 {
    #[inline]
    fn from(v: FxVec3) -> Self {
        Self::from_fx_vec3(v)
    }
}

impl Add for WorldVec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self.saturating_add(rhs)
    }
}

impl AddAssign for WorldVec3 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = self.saturating_add(rhs);
    }
}

impl Sub for WorldVec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.saturating_sub(rhs)
    }
}

impl SubAssign for WorldVec3 {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = self.saturating_sub(rhs);
    }
}

impl Neg for WorldVec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        self.saturating_neg()
    }
}
