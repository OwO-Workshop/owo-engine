//! Fixed-point analytical collision primitives, surface dot-tags, and unified
//! swept-sphere-vs-triangle kernel (`i64` squared distance + `u64::isqrt`, zero floats, zero `i128`).

use owo_engine_math::{Fixed, FxAabb, FxVec3, UnitFixed, UnitVec3, isqrt_u64};

/// Axis-aligned bounding box in local `I16F16` coordinates (re-exported from `owo-engine-math`).
pub type Aabb = FxAabb;

/// Canonical terrain and material surface dot-tags carried by collision triangles.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SurfaceTag {
    #[default]
    Ground = 0,
    Rock = 1,
    Sand = 2,
    Mud = 3,
    Snow = 4,
    Ice = 5,
    Wood = 6,
}

impl SurfaceTag {
    /// All canonical surface dot-tags in discriminant order.
    pub const ALL: [Self; 7] = [
        Self::Ground,
        Self::Rock,
        Self::Sand,
        Self::Mud,
        Self::Snow,
        Self::Ice,
        Self::Wood,
    ];

    /// Return the canonical dot-tag string (e.g. `".ground"`, `".rock"`).
    #[inline]
    pub const fn as_dot_tag(self) -> &'static str {
        match self {
            Self::Ground => ".ground",
            Self::Rock => ".rock",
            Self::Sand => ".sand",
            Self::Mud => ".mud",
            Self::Snow => ".snow",
            Self::Ice => ".ice",
            Self::Wood => ".wood",
        }
    }

    /// Parse a canonical dot-tag string into a [`SurfaceTag`].
    #[inline]
    pub fn from_dot_tag(tag: &str) -> Option<Self> {
        match tag {
            ".ground" => Some(Self::Ground),
            ".rock" => Some(Self::Rock),
            ".sand" => Some(Self::Sand),
            ".mud" => Some(Self::Mud),
            ".snow" => Some(Self::Snow),
            ".ice" => Some(Self::Ice),
            ".wood" => Some(Self::Wood),
            _ => None,
        }
    }

    /// Numeric discriminant (`0..=6`).
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Construct from a numeric discriminant (`0..=6`), returning `None` if out of range.
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Ground),
            1 => Some(Self::Rock),
            2 => Some(Self::Sand),
            3 => Some(Self::Mud),
            4 => Some(Self::Snow),
            5 => Some(Self::Ice),
            6 => Some(Self::Wood),
            _ => None,
        }
    }
}

/// Analytical fixed-point sphere (`center`, `radius`).
///
/// Negative radii are treated as `Fixed::ZERO` by all queries so every method is total.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sphere {
    pub center: FxVec3,
    pub radius: Fixed,
}

impl Sphere {
    #[inline]
    pub const fn new(center: FxVec3, radius: Fixed) -> Self {
        Self {
            center,
            radius: radius.max(Fixed::ZERO),
        }
    }

    /// Non-negative radius used by all collision queries.
    #[inline]
    pub const fn effective_radius(self) -> Fixed {
        self.radius.max(Fixed::ZERO)
    }

    /// Tight bounding [`Aabb`] enclosing this sphere.
    #[inline]
    pub const fn aabb(self) -> Aabb {
        let r = FxVec3::splat(self.effective_radius());
        Aabb::from_min_max(self.center.saturating_sub(r), self.center.saturating_add(r))
    }

    /// Returns `true` iff `p` lies on or inside this sphere.
    #[inline]
    pub const fn contains_point(self, p: FxVec3) -> bool {
        let r = self.effective_radius().to_bits().cast_unsigned() as u64;
        dist_le_u64(self.center, p, r)
    }

    /// Closest point on or inside this sphere to `p`.
    #[inline]
    pub const fn closest_point(self, p: FxVec3) -> FxVec3 {
        let r = self.effective_radius();
        if self.contains_point(p) {
            return p;
        }
        let diff = Vec3I64::from_fx(p).sub(Vec3I64::from_fx(self.center));
        match diff.normalize_to_unit() {
            Some(dir) => self.center.saturating_add(dir.scale(r)),
            None => self.center,
        }
    }

    /// Analytical sphere-vs-sphere overlap test.
    #[inline]
    pub const fn intersects_sphere(self, other: Self) -> bool {
        let r_sum = (self.effective_radius().to_bits().cast_unsigned() as u64)
            + (other.effective_radius().to_bits().cast_unsigned() as u64);
        dist_le_u64(self.center, other.center, r_sum)
    }

    /// Analytical sphere-vs-AABB overlap test.
    #[inline]
    pub const fn intersects_aabb(self, aabb: Aabb) -> bool {
        let closest = aabb.closest_point(self.center);
        self.contains_point(closest)
    }

    /// Analytical sphere-vs-capsule overlap test.
    #[inline]
    pub const fn intersects_capsule(self, capsule: Capsule) -> bool {
        capsule.intersects_sphere(self)
    }

    /// Analytical sphere-vs-triangle overlap test.
    #[inline]
    pub const fn intersects_triangle(self, tri: Triangle) -> bool {
        let closest = tri.closest_point(self.center);
        self.contains_point(closest)
    }
}

/// Analytical fixed-point capsule (swept sphere of `radius` along segment `a -> b`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Capsule {
    pub a: FxVec3,
    pub b: FxVec3,
    pub radius: Fixed,
}

impl Capsule {
    #[inline]
    pub const fn new(a: FxVec3, b: FxVec3, radius: Fixed) -> Self {
        Self {
            a,
            b,
            radius: radius.max(Fixed::ZERO),
        }
    }

    /// Non-negative radius used by all collision queries.
    #[inline]
    pub const fn effective_radius(self) -> Fixed {
        self.radius.max(Fixed::ZERO)
    }

    /// Tight bounding [`Aabb`] enclosing this capsule.
    #[inline]
    pub const fn aabb(self) -> Aabb {
        Aabb::from_min_max(self.a, self.b).expand_by(self.effective_radius())
    }

    /// Closest point on the capsule's spine segment `(a, b)` to `p`.
    #[inline]
    pub const fn closest_point_on_segment(self, p: FxVec3) -> FxVec3 {
        closest_point_on_segment(self.a, self.b, p)
    }

    /// Returns `true` iff `p` lies on or inside this capsule.
    #[inline]
    pub const fn contains_point(self, p: FxVec3) -> bool {
        let q = self.closest_point_on_segment(p);
        let r = self.effective_radius().to_bits().cast_unsigned() as u64;
        dist_le_u64(q, p, r)
    }

    /// Analytical capsule-vs-sphere overlap test.
    #[inline]
    pub const fn intersects_sphere(self, sphere: Sphere) -> bool {
        let q = self.closest_point_on_segment(sphere.center);
        let r_sum = (self.effective_radius().to_bits().cast_unsigned() as u64)
            + (sphere.effective_radius().to_bits().cast_unsigned() as u64);
        dist_le_u64(q, sphere.center, r_sum)
    }

    /// Analytical capsule-vs-capsule overlap test via closest points between spine segments.
    #[inline]
    pub const fn intersects_capsule(self, other: Self) -> bool {
        let (c1, c2) = closest_points_segments(self.a, self.b, other.a, other.b);
        let r_sum = (self.effective_radius().to_bits().cast_unsigned() as u64)
            + (other.effective_radius().to_bits().cast_unsigned() as u64);
        dist_le_u64(c1, c2, r_sum)
    }

    /// Analytical capsule-vs-triangle overlap test via the unified swept-sphere kernel.
    #[inline]
    pub const fn intersects_triangle(self, tri: Triangle) -> bool {
        let r = self.effective_radius();
        if Sphere::new(self.a, r).intersects_triangle(tri) {
            return true;
        }
        let delta = Vec3I64::from_fx(self.b).sub(Vec3I64::from_fx(self.a));
        sweep_sphere_triangle_i64(self.a, r, delta, tri).is_some()
    }

    /// Exact analytical capsule-vs-AABB overlap test (containment + 12 AABB face triangles).
    pub const fn intersects_aabb(self, aabb: Aabb) -> bool {
        let b = aabb.normalized();
        if !self.aabb().intersects(b) {
            return false;
        }
        let r = self.effective_radius();
        if Sphere::new(self.a, r).intersects_aabb(b) || Sphere::new(self.b, r).intersects_aabb(b) {
            return true;
        }
        let v000 = FxVec3::new(b.min.x, b.min.y, b.min.z);
        let v100 = FxVec3::new(b.max.x, b.min.y, b.min.z);
        let v010 = FxVec3::new(b.min.x, b.max.y, b.min.z);
        let v110 = FxVec3::new(b.max.x, b.max.y, b.min.z);
        let v001 = FxVec3::new(b.min.x, b.min.y, b.max.z);
        let v101 = FxVec3::new(b.max.x, b.min.y, b.max.z);
        let v011 = FxVec3::new(b.min.x, b.max.y, b.max.z);
        let v111 = FxVec3::new(b.max.x, b.max.y, b.max.z);

        let faces = [
            (v000, v010, v110),
            (v000, v110, v100),
            (v001, v101, v111),
            (v001, v111, v011),
            (v000, v100, v101),
            (v000, v101, v001),
            (v010, v011, v111),
            (v010, v111, v110),
            (v000, v001, v011),
            (v000, v011, v010),
            (v100, v110, v111),
            (v100, v111, v101),
        ];

        let delta = Vec3I64::from_fx(self.b).sub(Vec3I64::from_fx(self.a));
        let mut i = 0;
        while i < faces.len() {
            let (ta, tb, tc) = faces[i];
            let tri = Triangle::new(ta, tb, tc, SurfaceTag::Ground);
            if sweep_sphere_triangle_i64(self.a, r, delta, tri).is_some() {
                return true;
            }
            i += 1;
        }
        false
    }
}

/// Analytical fixed-point triangle carrying a [`SurfaceTag`].
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Triangle {
    pub a: FxVec3,
    pub b: FxVec3,
    pub c: FxVec3,
    pub surface: SurfaceTag,
}

impl Triangle {
    #[inline]
    pub const fn new(a: FxVec3, b: FxVec3, c: FxVec3, surface: SurfaceTag) -> Self {
        Self { a, b, c, surface }
    }

    /// Tight bounding [`Aabb`] enclosing the three vertices.
    #[inline]
    pub const fn aabb(self) -> Aabb {
        Aabb::from_min_max(self.a, self.b).expand_to_include(self.c)
    }

    /// Right-handed geometric unit normal `normalize((b - a) x (c - a))`, or `None` if degenerate.
    #[inline]
    pub const fn normal(self) -> Option<UnitVec3> {
        let va = Vec3I64::from_fx(self.a);
        let ab = Vec3I64::from_fx(self.b).sub(va);
        let ac = Vec3I64::from_fx(self.c).sub(va);
        let shift = shift_for_max(max_u64(ab.max_abs(), ac.max_abs()), 28);
        ab.shr(shift).cross(ac.shr(shift)).normalize_to_unit()
    }

    /// Returns `true` iff the triangle has zero area (collinear or coincident vertices).
    #[inline]
    pub const fn is_degenerate(self) -> bool {
        self.normal().is_none()
    }

    /// Closest point on (or inside) this triangle to `p` (Ericson Voronoi regions, pure `i64`).
    pub const fn closest_point(self, p: FxVec3) -> FxVec3 {
        let va = Vec3I64::from_fx(self.a);
        let vb = Vec3I64::from_fx(self.b);
        let vc = Vec3I64::from_fx(self.c);
        let vp = Vec3I64::from_fx(p);

        let ab_raw = vb.sub(va);
        let ac_raw = vc.sub(va);
        let ap_raw = vp.sub(va);
        let bp_raw = vp.sub(vb);
        let cp_raw = vp.sub(vc);

        let m = max_u64(
            max_u64(ab_raw.max_abs(), ac_raw.max_abs()),
            max_u64(
                ap_raw.max_abs(),
                max_u64(bp_raw.max_abs(), cp_raw.max_abs()),
            ),
        );
        let shift = shift_for_max(m, 28);
        let ab = ab_raw.shr(shift);
        let ac = ac_raw.shr(shift);
        let ap = ap_raw.shr(shift);
        let bp = bp_raw.shr(shift);
        let cp = cp_raw.shr(shift);

        let d1 = ab.dot(ap);
        let d2 = ac.dot(ap);
        if d1 <= 0 && d2 <= 0 {
            return self.a;
        }

        let d3 = ab.dot(bp);
        let d4 = ac.dot(bp);
        if d3 >= 0 && d4 <= d3 {
            return self.b;
        }

        let d5 = ab.dot(cp);
        let d6 = ac.dot(cp);
        if d6 >= 0 && d5 <= d6 {
            return self.c;
        }

        // Normalize all six dot products to <= 2^30 so 2x2 determinants never overflow i64.
        let dm = max_u64(
            max_u64(d1.unsigned_abs(), d2.unsigned_abs()),
            max_u64(
                max_u64(d3.unsigned_abs(), d4.unsigned_abs()),
                max_u64(d5.unsigned_abs(), d6.unsigned_abs()),
            ),
        );
        let ds = shift_for_max(dm, 30);
        let s1 = d1 >> ds;
        let s2 = d2 >> ds;
        let s3 = d3 >> ds;
        let s4 = d4 >> ds;
        let s5 = d5 >> ds;
        let s6 = d6 >> ds;

        let vc_det = s1 * s4 - s3 * s2;
        if vc_det <= 0 && d1 >= 0 && d3 <= 0 {
            let t = ratio_to_unit_fixed(d1, d1 - d3);
            return self.a.lerp(self.b, t);
        }

        let vb_det = s5 * s2 - s1 * s6;
        if vb_det <= 0 && d2 >= 0 && d6 <= 0 {
            let t = ratio_to_unit_fixed(d2, d2 - d6);
            return self.a.lerp(self.c, t);
        }

        let va_det = s3 * s6 - s5 * s4;
        if va_det <= 0 && (d4 - d3) >= 0 && (d5 - d6) >= 0 {
            let num = d4 - d3;
            let den = num + (d5 - d6);
            let t = ratio_to_unit_fixed(num, den);
            return self.b.lerp(self.c, t);
        }

        let denom = va_det + vb_det + vc_det;
        if denom <= 0 {
            // Degenerate/collinear triangle: fall back to closest point among the 3 edges.
            let q_ab = closest_point_on_segment(self.a, self.b, p);
            let q_bc = closest_point_on_segment(self.b, self.c, p);
            let q_ca = closest_point_on_segment(self.c, self.a, p);
            let mut best = q_ab;
            let mut best_d = dist_sq_scaled_key(best, p);
            let d_bc = dist_sq_scaled_key(q_bc, p);
            if d_bc < best_d {
                best = q_bc;
                best_d = d_bc;
            }
            let d_ca = dist_sq_scaled_key(q_ca, p);
            if d_ca < best_d {
                best = q_ca;
            }
            return best;
        }

        let v = ratio_to_unit_fixed(vb_det, denom);
        let w = ratio_to_unit_fixed(vc_det, denom);
        let px = va.x
            + mul_shift_round_q30(ab_raw.x, v.to_bits() as i64)
            + mul_shift_round_q30(ac_raw.x, w.to_bits() as i64);
        let py = va.y
            + mul_shift_round_q30(ab_raw.y, v.to_bits() as i64)
            + mul_shift_round_q30(ac_raw.y, w.to_bits() as i64);
        let pz = va.z
            + mul_shift_round_q30(ab_raw.z, v.to_bits() as i64)
            + mul_shift_round_q30(ac_raw.z, w.to_bits() as i64);
        FxVec3::new(
            Fixed::from_bits(saturate_i64_to_i32(px)),
            Fixed::from_bits(saturate_i64_to_i32(py)),
            Fixed::from_bits(saturate_i64_to_i32(pz)),
        )
    }

    /// Analytical triangle-vs-sphere overlap test.
    #[inline]
    pub const fn intersects_sphere(self, sphere: Sphere) -> bool {
        sphere.intersects_triangle(self)
    }

    /// Analytical triangle-vs-capsule overlap test.
    #[inline]
    pub const fn intersects_capsule(self, capsule: Capsule) -> bool {
        capsule.intersects_triangle(self)
    }

    /// Analytical 13-axis SAT triangle-vs-AABB overlap test (Akenine-Möller, pure `i64`).
    pub const fn intersects_aabb(self, aabb: Aabb) -> bool {
        let b = aabb.normalized();
        if !self.aabb().intersects(b) {
            return false;
        }

        // Work in doubled coordinates (2*p - (min + max)) so center & half-extents are exact.
        let bmin = Vec3I64::from_fx(b.min);
        let bmax = Vec3I64::from_fx(b.max);
        let c2 = Vec3I64::new(bmin.x + bmax.x, bmin.y + bmax.y, bmin.z + bmax.z);
        let e = Vec3I64::new(bmax.x - bmin.x, bmax.y - bmin.y, bmax.z - bmin.z);

        let v0_raw = Vec3I64::from_fx(self.a).shl1().sub(c2);
        let v1_raw = Vec3I64::from_fx(self.b).shl1().sub(c2);
        let v2_raw = Vec3I64::from_fx(self.c).shl1().sub(c2);
        let f0_raw = v1_raw.sub(v0_raw);
        let f1_raw = v2_raw.sub(v1_raw);
        let f2_raw = v0_raw.sub(v2_raw);

        let m = max_u64(
            max_u64(e.max_abs(), max_u64(v0_raw.max_abs(), v1_raw.max_abs())),
            max_u64(
                v2_raw.max_abs(),
                max_u64(
                    f0_raw.max_abs(),
                    max_u64(f1_raw.max_abs(), f2_raw.max_abs()),
                ),
            ),
        );
        let s = shift_for_max(m, 28);
        let v0 = v0_raw.shr(s);
        let v1 = v1_raw.shr(s);
        let v2 = v2_raw.shr(s);
        // Round half-extents up and add +1 slack when s > 0 to cover floor-shift rounding of v0/v1/v2.
        let he = if s == 0 {
            e
        } else {
            let round = (1i64 << s) - 1;
            Vec3I64::new(
                ((e.x + round) >> s) + 1,
                ((e.y + round) >> s) + 1,
                ((e.z + round) >> s) + 1,
            )
        };
        let f0 = f0_raw.shr(s);
        let f1 = f1_raw.shr(s);
        let f2 = f2_raw.shr(s);

        // 9 edge x cardinal-axis separating axes.
        let edges = [f0, f1, f2];
        let mut i = 0;
        while i < 3 {
            let f = edges[i];
            if sat_axis_separates(Vec3I64::new(0, -f.z, f.y), v0, v1, v2, he)
                || sat_axis_separates(Vec3I64::new(f.z, 0, -f.x), v0, v1, v2, he)
                || sat_axis_separates(Vec3I64::new(-f.y, f.x, 0), v0, v1, v2, he)
            {
                return false;
            }
            i += 1;
        }

        // Triangle face normal axis.
        let n_raw = f0.cross(f1);
        let ns = shift_for_max(n_raw.max_abs(), 28);
        let n = n_raw.shr(ns);
        if n.max_abs() > 0 && sat_axis_separates(n, v0, v1, v2, he) {
            return false;
        }

        true
    }
}

/// Which geometric feature of a triangle was contacted by [`sweep_sphere_triangle`].
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ContactFeature {
    Face = 0,
    Edge = 1,
    Vertex = 2,
    Embedded = 3,
}

/// Deterministic contact result produced by [`sweep_sphere_triangle`].
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SweepHit {
    /// Time of impact in `[0, 1]` (`UnitFixed`, `I2F30`).
    pub toi: UnitFixed,
    /// Contact point on the triangle surface.
    pub point: FxVec3,
    /// Unit contact normal pointing from the triangle surface toward the sphere center.
    pub normal: UnitVec3,
    /// Initial penetration depth at `t = 0` (`Fixed::ZERO` for non-embedded impacts).
    pub penetration: Fixed,
    /// Surface dot-tag of the contacted triangle.
    pub surface: SurfaceTag,
    /// Triangle feature that produced the earliest contact.
    pub feature: ContactFeature,
}

/// Unified analytical swept-sphere-vs-triangle kernel (`i64` squared distance + `u64::isqrt`).
///
/// Sweeps `sphere` linearly along `delta` for `t in [0, 1]` against `tri` (double-sided).
/// Total on all inputs (degenerate/sliver triangles, zero-radius sweeps, extreme `Fixed`
/// coordinates/velocities, embedded starts, grazing and coplanar impacts).
#[inline]
pub const fn sweep_sphere_triangle(
    sphere: Sphere,
    delta: FxVec3,
    tri: Triangle,
) -> Option<SweepHit> {
    sweep_sphere_triangle_i64(
        sphere.center,
        sphere.effective_radius(),
        Vec3I64::from_fx(delta),
        tri,
    )
}

const fn sweep_sphere_triangle_i64(
    center: FxVec3,
    radius: Fixed,
    delta_raw: Vec3I64,
    tri: Triangle,
) -> Option<SweepHit> {
    let r = radius.max(Fixed::ZERO);
    let r_bits = r.to_bits() as i64;
    let r_u64 = r_bits.cast_unsigned();

    // Step 0: Check embedded / already-touching contact at t = 0.
    let closest0 = tri.closest_point(center);
    let diff0 = Vec3I64::from_fx(center).sub(Vec3I64::from_fx(closest0));
    let dist0_u64 = vec_len_u64(diff0);
    if dist0_u64 <= r_u64 {
        let normal = match diff0.normalize_to_unit() {
            Some(n) => n,
            None => match tri.normal() {
                Some(tn) => {
                    if dot_unit_vec_i64(tn, delta_raw) > 0 {
                        tn.neg()
                    } else {
                        tn
                    }
                }
                None => match delta_raw.neg().normalize_to_unit() {
                    Some(dn) => dn,
                    None => UnitVec3::Y,
                },
            },
        };

        if dist0_u64 < r_u64 {
            let pen_u64 = r_u64 - dist0_u64;
            let pen = Fixed::from_bits(saturate_u64_to_i32(pen_u64));
            return Some(SweepHit {
                toi: UnitFixed::ZERO,
                point: closest0,
                normal,
                penetration: pen,
                surface: tri.surface,
                feature: ContactFeature::Embedded,
            });
        }

        // Exactly touching at t = 0: report contact unless moving strictly away.
        if dot_unit_vec_i64(normal, delta_raw) <= 0 {
            return Some(SweepHit {
                toi: UnitFixed::ZERO,
                point: closest0,
                normal,
                penetration: Fixed::ZERO,
                surface: tri.surface,
                feature: ContactFeature::Embedded,
            });
        }
        return None;
    }

    // Stationary sphere outside triangle cannot collide.
    if delta_raw.max_abs() == 0 {
        return None;
    }

    // Shift origin to sphere.center and scale all local vectors to <= 2^28 so every dot/cross
    // product fits comfortably in i64 with zero overflow even at Fixed::MIN/MAX extents.
    let c0 = Vec3I64::from_fx(center);
    let va_raw = Vec3I64::from_fx(tri.a).sub(c0);
    let vb_raw = Vec3I64::from_fx(tri.b).sub(c0);
    let vc_raw = Vec3I64::from_fx(tri.c).sub(c0);
    let e0_raw = vb_raw.sub(va_raw);
    let e1_raw = vc_raw.sub(vb_raw);
    let e2_raw = va_raw.sub(vc_raw);

    let max_coord = max_u64(
        max_u64(
            max_u64(va_raw.max_abs(), vb_raw.max_abs()),
            max_u64(vc_raw.max_abs(), delta_raw.max_abs()),
        ),
        max_u64(
            max_u64(e0_raw.max_abs(), e1_raw.max_abs()),
            max_u64(e2_raw.max_abs(), r_u64),
        ),
    );
    let shift = shift_for_max(max_coord, 28);

    let va = va_raw.shr(shift);
    let vb = vb_raw.shr(shift);
    let vc = vc_raw.shr(shift);
    let d = delta_raw.shr(shift);
    let r_s = r_bits >> shift;
    let r_sq = r_s * r_s;

    // Step 1: Plane / Face interior sweep.
    let tri_n_unflipped = vb.sub(va).cross(vc.sub(va)).normalize_to_unit();
    if let Some(n_raw) = tri_n_unflipped {
        let mut n = n_raw;
        // Signed distance from sphere center (0) to plane through va: dot(n, -va) in Q30 * scaled.
        let mut sd0 = dot_unit_vec_i64(n, va.neg());
        let mut nd = dot_unit_vec_i64(n, d);
        if sd0 < 0 {
            n = n.neg();
            sd0 = -sd0;
            nd = -nd;
        }
        let r_q30 = r_s << UnitFixed::FRAC_BITS;

        if sd0 > r_q30 {
            // Must cross the +r plane slab within t in [0, 1] to hit ANY feature of the triangle.
            let gap = sd0 - r_q30;
            if nd >= 0 || gap > -nd {
                return None;
            }
            let t_plane = ratio_to_unit_fixed(gap, -nd);
            let p_plane = Vec3I64::new(
                ((d.x * (t_plane.to_bits() as i64)) >> UnitFixed::FRAC_BITS)
                    - (((n.x().to_bits() as i64) * r_s) >> UnitFixed::FRAC_BITS),
                ((d.y * (t_plane.to_bits() as i64)) >> UnitFixed::FRAC_BITS)
                    - (((n.y().to_bits() as i64) * r_s) >> UnitFixed::FRAC_BITS),
                ((d.z * (t_plane.to_bits() as i64)) >> UnitFixed::FRAC_BITS)
                    - (((n.z().to_bits() as i64) * r_s) >> UnitFixed::FRAC_BITS),
            );

            if point_in_triangle_i64(p_plane, va, vb, vc, n_raw) {
                let contact_center = eval_center_at_toi(center, delta_raw, t_plane);
                let point = contact_center.saturating_sub(n.scale(r));
                return Some(SweepHit {
                    toi: t_plane,
                    point,
                    normal: n,
                    penetration: Fixed::ZERO,
                    surface: tri.surface,
                    feature: ContactFeature::Face,
                });
            }
        }
    }

    // Track earliest edge/vertex hit in [0, 1].
    let mut best: Option<SweepHit> = None;

    // Step 2: Swept sphere vs the 3 vertices.
    let verts_s = [va, vb, vc];
    let verts_fx = [tri.a, tri.b, tri.c];
    let d_sq = d.dot(d);
    let mut vi = 0;
    while vi < 3 {
        let v = verts_s[vi];
        let b_q = -d.dot(v);
        let c_q = v.dot(v) - r_sq;
        if let Some(t) = solve_earliest_root_01(d_sq, b_q, c_q, r_s == 0) {
            let is_better = match best {
                Some(prev) => t.to_bits() < prev.toi.to_bits(),
                None => true,
            };
            if is_better {
                let c_at_t = eval_center_at_toi(center, delta_raw, t);
                let normal = match Vec3I64::from_fx(c_at_t)
                    .sub(Vec3I64::from_fx(verts_fx[vi]))
                    .normalize_to_unit()
                {
                    Some(n) => n,
                    None => match d.neg().normalize_to_unit() {
                        Some(dn) => dn,
                        None => UnitVec3::Y,
                    },
                };
                best = Some(SweepHit {
                    toi: t,
                    point: verts_fx[vi],
                    normal,
                    penetration: Fixed::ZERO,
                    surface: tri.surface,
                    feature: ContactFeature::Vertex,
                });
            }
        }
        vi += 1;
    }

    // Step 3: Swept sphere vs the 3 edges (using orthogonal projection onto edge direction e_hat).
    let edge_pairs = [(0usize, 1usize), (1usize, 2usize), (2usize, 0usize)];
    let mut ei = 0;
    while ei < 3 {
        let (i0, i1) = edge_pairs[ei];
        let p0 = verts_s[i0];
        let p1 = verts_s[i1];
        let e = p1.sub(p0);
        let e_len = isqrt_u64(e.len_sq_u64()) as i64;
        if e_len > 0
            && let Some(e_hat) = e.normalize_to_unit()
        {
            let m = p0.neg(); // sphere center (0) relative to p0
            let d_par = dot_unit_vec_i64(e_hat, d) >> UnitFixed::FRAC_BITS;
            let m_par = dot_unit_vec_i64(e_hat, m) >> UnitFixed::FRAC_BITS;

            let d_perp = Vec3I64::new(
                d.x - ((d_par * (e_hat.x().to_bits() as i64)) >> UnitFixed::FRAC_BITS),
                d.y - ((d_par * (e_hat.y().to_bits() as i64)) >> UnitFixed::FRAC_BITS),
                d.z - ((d_par * (e_hat.z().to_bits() as i64)) >> UnitFixed::FRAC_BITS),
            );
            let m_perp = Vec3I64::new(
                m.x - ((m_par * (e_hat.x().to_bits() as i64)) >> UnitFixed::FRAC_BITS),
                m.y - ((m_par * (e_hat.y().to_bits() as i64)) >> UnitFixed::FRAC_BITS),
                m.z - ((m_par * (e_hat.z().to_bits() as i64)) >> UnitFixed::FRAC_BITS),
            );

            let a_q = d_perp.dot(d_perp);
            let b_q = d_perp.dot(m_perp);
            let c_q = m_perp.dot(m_perp) - r_sq;

            if let Some(t) = solve_earliest_root_01(a_q, b_q, c_q, r_s == 0) {
                let proj = m_par + ((d_par * (t.to_bits() as i64)) >> UnitFixed::FRAC_BITS);
                if proj >= 0 && proj <= e_len {
                    let is_better = match best {
                        Some(prev) => t.to_bits() < prev.toi.to_bits(),
                        None => true,
                    };
                    if is_better {
                        let edge_frac = ratio_to_unit_fixed(proj, e_len);
                        let point = verts_fx[i0].lerp(verts_fx[i1], edge_frac);
                        let c_at_t = eval_center_at_toi(center, delta_raw, t);
                        let normal = match Vec3I64::from_fx(c_at_t)
                            .sub(Vec3I64::from_fx(point))
                            .normalize_to_unit()
                        {
                            Some(n) => n,
                            None => match d_perp.neg().normalize_to_unit() {
                                Some(pn) => pn,
                                None => match d.neg().normalize_to_unit() {
                                    Some(dn) => dn,
                                    None => UnitVec3::Y,
                                },
                            },
                        };
                        best = Some(SweepHit {
                            toi: t,
                            point,
                            normal,
                            penetration: Fixed::ZERO,
                            surface: tri.surface,
                            feature: ContactFeature::Edge,
                        });
                    }
                }
            }
        }
        ei += 1;
    }

    best
}

// ---------------------------------------------------------------------------
// Internal overflow-safe i64/u64 geometry helpers (zero floats, zero i128)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone)]
struct Vec3I64 {
    x: i64,
    y: i64,
    z: i64,
}

impl Vec3I64 {
    #[inline]
    const fn new(x: i64, y: i64, z: i64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    const fn from_fx(v: FxVec3) -> Self {
        Self {
            x: v.x.to_bits() as i64,
            y: v.y.to_bits() as i64,
            z: v.z.to_bits() as i64,
        }
    }

    #[inline]
    const fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
            z: self.z - rhs.z,
        }
    }

    #[inline]
    const fn neg(self) -> Self {
        Self {
            x: -self.x,
            y: -self.y,
            z: -self.z,
        }
    }

    #[inline]
    const fn shl1(self) -> Self {
        Self {
            x: self.x << 1,
            y: self.y << 1,
            z: self.z << 1,
        }
    }

    #[inline]
    const fn shr(self, s: u32) -> Self {
        Self {
            x: self.x >> s,
            y: self.y >> s,
            z: self.z >> s,
        }
    }

    #[inline]
    const fn max_abs(self) -> u64 {
        max_u64(
            self.x.unsigned_abs(),
            max_u64(self.y.unsigned_abs(), self.z.unsigned_abs()),
        )
    }

    #[inline]
    const fn dot(self, rhs: Self) -> i64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    const fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    const fn len_sq_u64(self) -> u64 {
        let ax = self.x.unsigned_abs();
        let ay = self.y.unsigned_abs();
        let az = self.z.unsigned_abs();
        ax * ax + ay * ay + az * az
    }

    #[inline]
    const fn normalize_to_unit(self) -> Option<UnitVec3> {
        let m = self.max_abs();
        if m == 0 {
            return None;
        }
        let s = shift_for_max(m, 30);
        let scaled = self.shr(s);
        UnitVec3::from_unit_components(
            UnitFixed::from_bits(saturate_i64_to_i32(scaled.x)),
            UnitFixed::from_bits(saturate_i64_to_i32(scaled.y)),
            UnitFixed::from_bits(saturate_i64_to_i32(scaled.z)),
        )
    }
}

#[inline]
const fn max_u64(a: u64, b: u64) -> u64 {
    if a >= b { a } else { b }
}

/// Right-shift count so `val >> shift < (1 << target_bits)`.
#[inline]
const fn shift_for_max(val: u64, target_bits: u32) -> u32 {
    let used = 64 - val.leading_zeros();
    used.saturating_sub(target_bits)
}

#[inline]
const fn truncate_i64_to_i32(v: i64) -> i32 {
    let b = v.to_le_bytes();
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
const fn saturate_i64_to_i32(v: i64) -> i32 {
    let clamped = if v > i32::MAX as i64 {
        i32::MAX as i64
    } else if v < i32::MIN as i64 {
        i32::MIN as i64
    } else {
        v
    };
    truncate_i64_to_i32(clamped)
}

#[inline]
const fn saturate_u64_to_i32(v: u64) -> i32 {
    if v >= i32::MAX as u64 {
        i32::MAX
    } else {
        truncate_i64_to_i32(v.cast_signed())
    }
}

#[inline]
const fn dot_unit_vec_i64(u: UnitVec3, v: Vec3I64) -> i64 {
    // Shift v down if needed so 3 * 2^30 * |v| < i64::MAX (safe for |v| <= 2^31).
    let s = shift_for_max(v.max_abs(), 31);
    let vs = v.shr(s);
    let dot = (u.x().to_bits() as i64) * vs.x
        + (u.y().to_bits() as i64) * vs.y
        + (u.z().to_bits() as i64) * vs.z;
    dot << s
}

/// Exact integer length `isqrt(|v|^2)` for `v` with components in `[-2^32, 2^32]`.
#[inline]
const fn vec_len_u64(v: Vec3I64) -> u64 {
    let m = v.max_abs();
    if m == 0 {
        return 0;
    }
    let s = shift_for_max(m, 30);
    let vs = v.shr(s);
    (isqrt_u64(vs.len_sq_u64()) as u64) << s
}

/// Exact `distance(a, b) <= limit` check in raw `2^-16` units without `i64`/`u64` overflow.
#[inline]
const fn dist_le_u64(a: FxVec3, b: FxVec3, limit: u64) -> bool {
    let diff = Vec3I64::from_fx(a).sub(Vec3I64::from_fx(b));
    let m = diff.max_abs();
    if m > limit {
        return false;
    }
    if limit < (1u64 << 31) {
        diff.len_sq_u64() <= limit * limit
    } else {
        let d2 = diff.shr(1);
        let l2 = limit >> 1;
        d2.len_sq_u64() <= l2 * l2
    }
}

/// Monotonic distance-squared comparison key for choosing the closest of several candidates.
#[inline]
const fn dist_sq_scaled_key(a: FxVec3, b: FxVec3) -> u64 {
    let diff = Vec3I64::from_fx(a).sub(Vec3I64::from_fx(b));
    // Shift by 2 so max component <= 2^30 -> 3 * (2^30)^2 < u64::MAX.
    diff.shr(2).len_sq_u64()
}

/// Convert a ratio `num / den` (`den > 0`) into a clamped `UnitFixed` in `[0, 1]`.
#[inline]
const fn ratio_to_unit_fixed(num: i64, den: i64) -> UnitFixed {
    if den <= 0 || num <= 0 {
        return UnitFixed::ZERO;
    }
    if num >= den {
        return UnitFixed::ONE;
    }
    let nu = num.cast_unsigned();
    let du = den.cast_unsigned();
    let s = shift_for_max(du, 33);
    let ns = nu >> s;
    let ds = du >> s;
    if ds == 0 {
        return UnitFixed::ZERO;
    }
    let q = ((ns << UnitFixed::FRAC_BITS) + (ds >> 1)) / ds;
    UnitFixed::from_bits(saturate_u64_to_i32(q)).clamp_unit()
}

/// Multiply `a * b_q30` and round-to-nearest while shifting right by 30 bits.
#[inline]
const fn mul_shift_round_q30(a: i64, b_q30: i64) -> i64 {
    let prod = a * b_q30;
    let half = 1i64 << (UnitFixed::FRAC_BITS - 1);
    (prod + half) >> UnitFixed::FRAC_BITS
}

/// Evaluate `center + toi * delta_raw` without saturating intermediate `delta`.
#[inline]
const fn eval_center_at_toi(center: FxVec3, delta_raw: Vec3I64, toi: UnitFixed) -> FxVec3 {
    let t = toi.to_bits() as i64;
    let dx = (delta_raw.x * t) >> UnitFixed::FRAC_BITS;
    let dy = (delta_raw.y * t) >> UnitFixed::FRAC_BITS;
    let dz = (delta_raw.z * t) >> UnitFixed::FRAC_BITS;
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32((center.x.to_bits() as i64) + dx)),
        Fixed::from_bits(saturate_i64_to_i32((center.y.to_bits() as i64) + dy)),
        Fixed::from_bits(saturate_i64_to_i32((center.z.to_bits() as i64) + dz)),
    )
}

/// Solve `a * t^2 + 2 * b * t + c = 0` for the smallest root `t in [0, 1]` where `a > 0`.
///
/// Scales `(a, b, c)` into `<= 31` bits so `b^2 - a*c` fits in `u64` without `i128`, then
/// uses Citardauq's cancellation-free root `t = c / (|b| + isqrt(b^2 - a*c))`.
const fn solve_earliest_root_01(a: i64, b: i64, c: i64, zero_radius: bool) -> Option<UnitFixed> {
    if a <= 0 {
        return None;
    }
    if c <= 0 {
        return if b <= 0 { Some(UnitFixed::ZERO) } else { None };
    }
    // Approaching root requires b < 0.
    if b >= 0 {
        return None;
    }
    let abs_b = b.unsigned_abs();
    let au = a.cast_unsigned();
    let cu = c.cast_unsigned();

    let m = max_u64(au, max_u64(abs_b, cu));
    let k = shift_for_max(m, 31);
    let a_s = au >> k;
    // Round |b| up by 1 LSB when shifting so grazing contacts never miss due to floor rounding.
    let b_s = if k == 0 {
        abs_b
    } else {
        (abs_b + ((1u64 << k) - 1)) >> k
    };
    let c_s = cu >> k;

    if a_s == 0 {
        return None;
    }

    let b_sq = b_s * b_s;
    let ac = a_s * c_s;

    if b_sq < ac {
        if zero_radius {
            // For zero-radius coplanar edge/vertex sweeps, allow 1-LSB projection residual
            // at closest approach `t* = |b| / a` if `t* in [0, 1]`.
            if abs_b <= au && (ac - b_sq) <= a_s {
                return Some(ratio_to_unit_fixed(abs_b.cast_signed(), a));
            }
        }
        return None;
    }

    let sqrt_disc = isqrt_u64(b_sq - ac) as u64;
    let denom = b_s + sqrt_disc;
    if denom == 0 || c_s > denom {
        return None;
    }
    let t_q30 = (c_s << UnitFixed::FRAC_BITS) / denom;
    Some(UnitFixed::from_bits(saturate_u64_to_i32(t_q30)))
}

/// Same-side point-in-triangle test in scaled `i64` coordinates against unflipped `tri_normal`.
const fn point_in_triangle_i64(
    p: Vec3I64,
    a: Vec3I64,
    b: Vec3I64,
    c: Vec3I64,
    tri_normal: UnitVec3,
) -> bool {
    let c0 = b.sub(a).cross(p.sub(a));
    let c1 = c.sub(b).cross(p.sub(b));
    let c2 = a.sub(c).cross(p.sub(c));
    dot_unit_vec_scaled_sign(tri_normal, c0) >= 0
        && dot_unit_vec_scaled_sign(tri_normal, c1) >= 0
        && dot_unit_vec_scaled_sign(tri_normal, c2) >= 0
}

#[inline]
const fn dot_unit_vec_scaled_sign(u: UnitVec3, v: Vec3I64) -> i64 {
    let s = shift_for_max(v.max_abs(), 30);
    let vs = v.shr(s);
    (u.x().to_bits() as i64) * vs.x
        + (u.y().to_bits() as i64) * vs.y
        + (u.z().to_bits() as i64) * vs.z
}

#[inline]
const fn lerp_round_fx(a: FxVec3, b: FxVec3, t: UnitFixed) -> FxVec3 {
    let va = Vec3I64::from_fx(a);
    let diff = Vec3I64::from_fx(b).sub(va);
    let tb = t.to_bits() as i64;
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(va.x + mul_shift_round_q30(diff.x, tb))),
        Fixed::from_bits(saturate_i64_to_i32(va.y + mul_shift_round_q30(diff.y, tb))),
        Fixed::from_bits(saturate_i64_to_i32(va.z + mul_shift_round_q30(diff.z, tb))),
    )
}

#[inline]
const fn closest_point_on_segment(a: FxVec3, b: FxVec3, p: FxVec3) -> FxVec3 {
    let va = Vec3I64::from_fx(a);
    let ab_raw = Vec3I64::from_fx(b).sub(va);
    let ap_raw = Vec3I64::from_fx(p).sub(va);
    let s = shift_for_max(max_u64(ab_raw.max_abs(), ap_raw.max_abs()), 28);
    let ab = ab_raw.shr(s);
    let ap = ap_raw.shr(s);
    let ab_sq = ab.dot(ab);
    if ab_sq == 0 {
        return a;
    }
    let t_num = ap.dot(ab);
    if t_num <= 0 {
        return a;
    }
    if t_num >= ab_sq {
        return b;
    }
    lerp_round_fx(a, b, ratio_to_unit_fixed(t_num, ab_sq))
}

/// Closest points between two line segments `(p1, q1)` and `(p2, q2)` (Ericson 5.1.9, pure `i64`).
const fn closest_points_segments(
    p1: FxVec3,
    q1: FxVec3,
    p2: FxVec3,
    q2: FxVec3,
) -> (FxVec3, FxVec3) {
    let d1_raw = Vec3I64::from_fx(q1).sub(Vec3I64::from_fx(p1));
    let d2_raw = Vec3I64::from_fx(q2).sub(Vec3I64::from_fx(p2));
    let r_raw = Vec3I64::from_fx(p1).sub(Vec3I64::from_fx(p2));

    let shift = shift_for_max(
        max_u64(d1_raw.max_abs(), max_u64(d2_raw.max_abs(), r_raw.max_abs())),
        28,
    );
    let d1 = d1_raw.shr(shift);
    let d2 = d2_raw.shr(shift);
    let r = r_raw.shr(shift);

    let a = d1.dot(d1);
    let e = d2.dot(d2);
    if a == 0 && e == 0 {
        return (p1, p2);
    }
    if a == 0 {
        return (p1, closest_point_on_segment(p2, q2, p1));
    }
    if e == 0 {
        return (closest_point_on_segment(p1, q1, p2), p2);
    }

    let c = d1.dot(r);
    let b = d1.dot(d2);
    let f = d2.dot(r);

    let m = max_u64(
        max_u64(a.unsigned_abs(), e.unsigned_abs()),
        max_u64(
            b.unsigned_abs(),
            max_u64(c.unsigned_abs(), f.unsigned_abs()),
        ),
    );
    let k = shift_for_max(m, 30);
    let sa = a >> k;
    let sb = b >> k;
    let sc = c >> k;
    let se = e >> k;
    let sf = f >> k;

    let denom = sa * se - sb * sb;
    let mut s_u = if denom > 0 {
        ratio_to_unit_fixed(sb * sf - sc * se, denom)
    } else {
        UnitFixed::ZERO
    };

    // t = (b * s + f) / e; pre-shift b by kb <= 27 so (b >> kb) * s_u never overflows i64.
    let kb = shift_for_max(b.unsigned_abs(), 31);
    let bs = ((b >> kb) * (s_u.to_bits() as i64)) >> (UnitFixed::FRAC_BITS - kb);
    let t_num = bs + f;
    let t_u = if t_num <= 0 {
        s_u = ratio_to_unit_fixed(-c, a);
        UnitFixed::ZERO
    } else if t_num >= e {
        s_u = ratio_to_unit_fixed(b - c, a);
        UnitFixed::ONE
    } else {
        ratio_to_unit_fixed(t_num, e)
    };

    (lerp_round_fx(p1, q1, s_u), lerp_round_fx(p2, q2, t_u))
}

#[inline]
const fn sat_axis_separates(
    axis: Vec3I64,
    v0: Vec3I64,
    v1: Vec3I64,
    v2: Vec3I64,
    he: Vec3I64,
) -> bool {
    let p0 = axis.dot(v0);
    let p1 = axis.dot(v1);
    let p2 = axis.dot(v2);
    let min_p = if p0 <= p1 {
        if p0 <= p2 { p0 } else { p2 }
    } else if p1 <= p2 {
        p1
    } else {
        p2
    };
    let max_p = if p0 >= p1 {
        if p0 >= p2 { p0 } else { p2 }
    } else if p1 >= p2 {
        p1
    } else {
        p2
    };
    let r = (axis.x.unsigned_abs() * he.x.unsigned_abs()
        + axis.y.unsigned_abs() * he.y.unsigned_abs()
        + axis.z.unsigned_abs() * he.z.unsigned_abs())
    .cast_signed();
    min_p > r || max_p < -r
}
