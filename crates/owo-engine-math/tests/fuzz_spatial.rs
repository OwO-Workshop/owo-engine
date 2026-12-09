//! Tier 4 adversarial fuzzing for `owo-engine-math` transcendentals & spatial types.
//!
//! Exercises degenerate vectors (zero-length, `MIN`/`MAX` near-overflow), collinear/antiparallel/
//! zero quaternions, singular/extreme matrices, and inverted/extreme AABBs to prove total
//! functions with zero panics and zero division-by-zero.

use owo_engine_math::{
    Angle, Fixed, FxAabb, FxMat3, FxQuat, FxVec3, UnitFixed, UnitVec3, WorldCoord, WorldVec3,
    atan2_fixed, atan2_i64, atan2_unit, isqrt_u64, sin_cos,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_i32(&mut self) -> i32 {
        let b = self.next_u64().to_le_bytes();
        i32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn next_u32(&mut self) -> u32 {
        let b = self.next_u64().to_le_bytes();
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn next_fixed_vec3(&mut self) -> FxVec3 {
        FxVec3::new(
            Fixed::from_bits(self.next_i32()),
            Fixed::from_bits(self.next_i32()),
            Fixed::from_bits(self.next_i32()),
        )
    }
}

#[test]
fn fuzz_degenerate_vectors_and_world_coords() {
    let special_scalars: [Fixed; 9] = [
        Fixed::MIN,
        Fixed::from_bits(i32::MIN + 1),
        Fixed::NEG_ONE,
        Fixed::from_bits(-1),
        Fixed::ZERO,
        Fixed::EPSILON,
        Fixed::ONE,
        Fixed::from_bits(i32::MAX - 1),
        Fixed::MAX,
    ];

    // Exhaustive degenerate corner combinations.
    for &x in &special_scalars {
        for &y in &special_scalars {
            for &z in &special_scalars {
                let v = FxVec3::new(x, y, z);
                let _ = v.saturating_neg();
                let _ = v.saturating_abs();
                let _ = v.saturating_div_scalar(Fixed::ZERO);
                let _ = v.saturating_mul_scalar(Fixed::MAX);
                let _ = v.length_sq();
                let _ = v.length();
                let _ = v.distance(FxVec3::splat(Fixed::MIN));
                let _ = v.distance(FxVec3::splat(Fixed::MAX));
                let _ = v.normalize_or_zero();
                if let Some(u) = v.try_normalize() {
                    let err = (u.length_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
                    assert!(err <= 64, "UnitVec3 drift {err} for {v:?}");
                    let ortho = u.any_orthogonal();
                    assert!(
                        ortho.dot(u).to_bits().abs() <= 64,
                        "any_orthogonal not perpendicular for {u:?}"
                    );
                }
            }
        }
    }

    // Randomized vector & world-coord soak.
    let mut rng = SplitMix64(0xC0DE_0002_CAFE_BEEF);
    for _ in 0..20_000 {
        let a = rng.next_fixed_vec3();
        let b = rng.next_fixed_vec3();
        let _ = a + b;
        let _ = a - b;
        let _ = a.dot(b);
        let _ = a.cross(b);
        let _ = a.distance(b);
        let _ = a.lerp(b, UnitFixed::from_bits(rng.next_i32()));
        let _ = atan2_fixed(a.y, a.x);
        let _ = atan2_unit(
            UnitFixed::from_bits(rng.next_i32()),
            UnitFixed::from_bits(rng.next_i32()),
        );
        let _ = atan2_i64(rng.next_u64().cast_signed(), rng.next_u64().cast_signed());
        let _ = isqrt_u64(rng.next_u64());
        let _ = sin_cos(Angle::from_bits(rng.next_u32()));

        let wa = WorldVec3::new(
            WorldCoord::from_bits(rng.next_u64().cast_signed()),
            WorldCoord::from_bits(rng.next_u64().cast_signed()),
            WorldCoord::from_bits(rng.next_u64().cast_signed()),
        );
        let wb = WorldVec3::new(
            WorldCoord::from_bits(rng.next_u64().cast_signed()),
            WorldCoord::from_bits(rng.next_u64().cast_signed()),
            WorldCoord::from_bits(rng.next_u64().cast_signed()),
        );
        let _ = wa + wb;
        let _ = wa - wb;
        let _ = wa.rebase_to_fixed(wb);
        let _ = wa.checked_rebase_to_fixed(wb);
    }
}

#[test]
fn fuzz_degenerate_quaternions_and_matrices() {
    let mut rng = SplitMix64(0xF00D_FACE_1234_5678);

    // Extreme raw component combinations including all-MIN, all-MAX, all-zero.
    let raw_edges: [UnitFixed; 5] = [
        UnitFixed::MIN,
        UnitFixed::NEG_ONE,
        UnitFixed::ZERO,
        UnitFixed::ONE,
        UnitFixed::MAX,
    ];
    for &x in &raw_edges {
        for &y in &raw_edges {
            for &z in &raw_edges {
                for &w in &raw_edges {
                    let q = FxQuat::from_xyzw_normalized(x, y, z, w);
                    let err = (q.norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
                    assert!(
                        err <= 64,
                        "FxQuat norm drift {err} for ({x:?},{y:?},{z:?},{w:?})"
                    );
                    let _ = q.rotate_vec3(FxVec3::splat(Fixed::MIN));
                    let _ = q.rotate_vec3(FxVec3::splat(Fixed::MAX));
                    let _ = q.to_mat3().determinant();
                }
            }
        }
    }

    // Randomized collinear, antiparallel, and arbitrary arcs + nlerp + mat3.
    for _ in 0..10_000 {
        let va = rng.next_fixed_vec3();
        let vb = rng.next_fixed_vec3();
        let ua = va.normalize_or(UnitVec3::X);
        let ub = vb.normalize_or(UnitVec3::Y);

        for q in [
            FxQuat::from_rotation_arc(ua, ua),
            FxQuat::from_rotation_arc(ua, -ua),
            FxQuat::from_rotation_arc(ua, ub),
            FxQuat::from_axis_angle(ua, Angle::from_bits(rng.next_u32())),
        ] {
            let err = (q.norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
            assert!(err <= 64, "FxQuat norm drift {err}");
            let _ = q.rotate_vec3(vb);
            let _ = q.rotate_unit_vec3(ub);
            let _ = q.nlerp(FxQuat::IDENTITY, UnitFixed::from_bits(rng.next_i32()));
            let m = q.to_mat3();
            let _ = m * va;
            let _ = m * m.transpose();
        }

        let m_rand = FxMat3::from_cols(va, vb, rng.next_fixed_vec3());
        let _ = m_rand.determinant();
        let _ = m_rand.trace();
        let _ = m_rand * va;
    }
}

#[test]
fn fuzz_inverted_and_extreme_aabbs() {
    let mut rng = SplitMix64(0xAABB_CCDD_EEFF_0011);

    let extremes = [
        FxAabb::from_raw(FxVec3::splat(Fixed::MAX), FxVec3::splat(Fixed::MIN)),
        FxAabb::from_raw(FxVec3::splat(Fixed::MIN), FxVec3::splat(Fixed::MAX)),
        FxAabb::from_raw(FxVec3::ZERO, FxVec3::ZERO),
        FxAabb::from_center_half_extents(FxVec3::splat(Fixed::MAX), FxVec3::splat(Fixed::MIN)),
    ];
    for &b in &extremes {
        assert!(b.normalized().is_valid());
        let _ = b.center();
        let _ = b.size();
        let _ = b.half_extents();
        let _ = b.expand_by(Fixed::MIN);
        let _ = b.expand_by(Fixed::MAX);
        let _ = b.translate(FxVec3::splat(Fixed::MAX));
        let _ = b.closest_point(FxVec3::splat(Fixed::MIN));
    }

    for _ in 0..10_000 {
        let a = FxAabb::from_raw(rng.next_fixed_vec3(), rng.next_fixed_vec3());
        let b = FxAabb::from_raw(rng.next_fixed_vec3(), rng.next_fixed_vec3());
        let p = rng.next_fixed_vec3();

        assert!(a.normalized().is_valid());
        let _ = a.center();
        let _ = a.size();
        let _ = a.half_extents();
        let _ = a.contains_point(p);
        let intersects = a.intersects(b);
        let inter = a.intersection(b);
        assert_eq!(intersects, inter.is_some());
        let uni = a.union(b);
        assert!(uni.is_valid());
        assert!(uni.intersects(a));
        assert!(uni.intersects(b));
        let exp = a.expand_to_include(p);
        assert!(exp.contains_point(p));
        let _ = a.expand_by(Fixed::from_bits(rng.next_i32()));
        let _ = a.translate(p);
        let cp = a.closest_point(p);
        assert!(a.contains_point(cp));
    }
}
