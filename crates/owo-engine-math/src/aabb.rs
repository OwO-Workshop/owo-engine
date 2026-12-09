//! Axis-aligned bounding box (`FxAabb`, `I16F16`).

use crate::{Fixed, FxVec3, saturate_i64_to_i32};

/// Axis-aligned bounding box in local [`FxVec3`] (`I16F16`) coordinates.
///
/// Constructors like [`FxAabb::from_min_max`] normalize inverted bounds automatically.
/// Even if an inverted box is constructed via [`FxAabb::from_raw`] or direct field mutation,
/// all query methods remain total (zero panics, zero overflow).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FxAabb {
    pub min: FxVec3,
    pub max: FxVec3,
}

impl FxAabb {
    /// Construct an AABB from two corners, normalizing per-axis so `min <= max`.
    #[inline]
    pub const fn from_min_max(a: FxVec3, b: FxVec3) -> Self {
        Self {
            min: a.min(b),
            max: a.max(b),
        }
    }

    /// Construct an AABB without normalizing (useful for deserialization/validation).
    #[inline]
    pub const fn from_raw(min: FxVec3, max: FxVec3) -> Self {
        Self { min, max }
    }

    /// Construct a degenerate zero-volume AABB containing a single point.
    #[inline]
    pub const fn from_point(p: FxVec3) -> Self {
        Self { min: p, max: p }
    }

    /// Construct from `center` and `half_extents` (takes `abs(half_extents)`, saturating).
    #[inline]
    pub const fn from_center_half_extents(center: FxVec3, half_extents: FxVec3) -> Self {
        let he = half_extents.saturating_abs();
        Self::from_min_max(center.saturating_sub(he), center.saturating_add(he))
    }

    /// Returns `true` iff `min <= max` along all three axes.
    #[inline]
    pub const fn is_valid(self) -> bool {
        self.min.x.to_bits() <= self.max.x.to_bits()
            && self.min.y.to_bits() <= self.max.y.to_bits()
            && self.min.z.to_bits() <= self.max.z.to_bits()
    }

    /// Return a valid AABB with per-axis `min <= max`.
    #[inline]
    pub const fn normalized(self) -> Self {
        Self::from_min_max(self.min, self.max)
    }

    /// Overflow-safe midpoint `(min + max) / 2` computed in `i64`.
    #[inline]
    pub const fn center(self) -> FxVec3 {
        let b = self.normalized();
        FxVec3::new(
            midpoint_fixed(b.min.x, b.max.x),
            midpoint_fixed(b.min.y, b.max.y),
            midpoint_fixed(b.min.z, b.max.z),
        )
    }

    /// Full extent `max - min` along each axis (saturating, on normalized bounds).
    #[inline]
    pub const fn size(self) -> FxVec3 {
        let b = self.normalized();
        b.max.saturating_sub(b.min)
    }

    /// Overflow-safe half-extent `(max - min) / 2` computed in `i64`.
    #[inline]
    pub const fn half_extents(self) -> FxVec3 {
        let b = self.normalized();
        FxVec3::new(
            half_diff_fixed(b.min.x, b.max.x),
            half_diff_fixed(b.min.y, b.max.y),
            half_diff_fixed(b.min.z, b.max.z),
        )
    }

    /// Closed-interval point containment check (`min <= p <= max`, normalized).
    #[inline]
    pub const fn contains_point(self, p: FxVec3) -> bool {
        let b = self.normalized();
        p.x.to_bits() >= b.min.x.to_bits()
            && p.x.to_bits() <= b.max.x.to_bits()
            && p.y.to_bits() >= b.min.y.to_bits()
            && p.y.to_bits() <= b.max.y.to_bits()
            && p.z.to_bits() >= b.min.z.to_bits()
            && p.z.to_bits() <= b.max.z.to_bits()
    }

    /// Closed-interval AABB overlap test (normalizes both boxes first).
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        let a = self.normalized();
        let b = other.normalized();
        a.min.x.to_bits() <= b.max.x.to_bits()
            && a.max.x.to_bits() >= b.min.x.to_bits()
            && a.min.y.to_bits() <= b.max.y.to_bits()
            && a.max.y.to_bits() >= b.min.y.to_bits()
            && a.min.z.to_bits() <= b.max.z.to_bits()
            && a.max.z.to_bits() >= b.min.z.to_bits()
    }

    /// Smallest AABB enclosing both `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        let a = self.normalized();
        let b = other.normalized();
        Self {
            min: a.min.min(b.min),
            max: a.max.max(b.max),
        }
    }

    /// Overlapping region of `self` and `other`, or `None` if disjoint.
    #[inline]
    pub const fn intersection(self, other: Self) -> Option<Self> {
        let a = self.normalized();
        let b = other.normalized();
        let min = a.min.max(b.min);
        let max = a.max.min(b.max);
        let candidate = Self { min, max };
        if candidate.is_valid() {
            Some(candidate)
        } else {
            None
        }
    }

    /// Expand this AABB to include `p`.
    #[inline]
    pub const fn expand_to_include(self, p: FxVec3) -> Self {
        let b = self.normalized();
        Self {
            min: b.min.min(p),
            max: b.max.max(p),
        }
    }

    /// Expand (or shrink if `margin < 0`) each face by `margin`, normalizing if shrunk past center.
    #[inline]
    pub const fn expand_by(self, margin: Fixed) -> Self {
        let b = self.normalized();
        let m = FxVec3::splat(margin);
        Self::from_min_max(b.min.saturating_sub(m), b.max.saturating_add(m))
    }

    /// Translate both corners by `offset` (saturating, preserving validity).
    #[inline]
    pub const fn translate(self, offset: FxVec3) -> Self {
        let b = self.normalized();
        Self::from_min_max(b.min.saturating_add(offset), b.max.saturating_add(offset))
    }

    /// Closest point in this AABB to `p` (component-wise clamp onto normalized bounds).
    #[inline]
    pub const fn closest_point(self, p: FxVec3) -> FxVec3 {
        let b = self.normalized();
        p.clamp(b.min, b.max)
    }
}

#[inline]
const fn midpoint_fixed(lo: Fixed, hi: Fixed) -> Fixed {
    let mid = ((lo.to_bits() as i64) + (hi.to_bits() as i64)) >> 1;
    Fixed::from_bits(saturate_i64_to_i32(mid))
}

#[inline]
const fn half_diff_fixed(lo: Fixed, hi: Fixed) -> Fixed {
    let half = ((hi.to_bits() as i64) - (lo.to_bits() as i64)) >> 1;
    Fixed::from_bits(saturate_i64_to_i32(half))
}
