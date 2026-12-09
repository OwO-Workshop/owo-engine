//! 4-Tier verification suite for `PHYS-01` (`RULE-030`):
//! - Tier 1 (Unit, <1s): Face, edge, vertex, grazing, embedded-start, zero-radius, and max-Fixed
//!   extent overflow-safety tests for `sweep_sphere_triangle` and analytical primitives.
//! - Tier 2 (Integration, 1-5s): `Aabb`, `Sphere`, `Capsule`, `Triangle`, and all 7 `SurfaceTag`
//!   dot-tags (`.ground`, `.rock`, `.sand`, `.mud`, `.snow`, `.ice`, `.wood`).
//! - Tier 4 (Agent Fuzzing): Degenerate/sliver triangles, zero-radius sweeps, extreme velocities,
//!   and coplanar impacts verifying zero panics, zero overflow, and zero tunneling.

use owo_engine_math::{Fixed, FxVec3, UnitFixed, UnitVec3};
use owo_engine_sim::{
    Aabb, Capsule, ContactFeature, Sphere, SurfaceTag, Triangle, sweep_sphere_triangle,
};

fn approx_fixed(a: Fixed, b: Fixed, tol_bits: i32) -> bool {
    (i64::from(a.to_bits()) - i64::from(b.to_bits())).abs() <= i64::from(tol_bits)
}

fn approx_unit(a: UnitFixed, b: UnitFixed, tol_bits: i32) -> bool {
    (i64::from(a.to_bits()) - i64::from(b.to_bits())).abs() <= i64::from(tol_bits)
}

fn ground_tri() -> Triangle {
    Triangle::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(0, 0, 10),
        FxVec3::from_ints(10, 0, 0),
        SurfaceTag::Ground,
    )
}

// ---------------------------------------------------------------------------
// Tier 1: Unit tests (< 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_swept_sphere_face_hit_front_and_back() {
    let tri = ground_tri();
    // Sphere at y=3, r=1 moving down by dy=-4 -> hits y=0 face at y=1, so t = (3-1)/4 = 0.5.
    let sphere = Sphere::new(FxVec3::from_ints(2, 3, 2), Fixed::ONE);
    let hit = sweep_sphere_triangle(sphere, FxVec3::from_ints(0, -4, 0), tri)
        .expect("should hit triangle face from above");
    assert_eq!(hit.feature, ContactFeature::Face);
    assert_eq!(hit.surface, SurfaceTag::Ground);
    assert_eq!(hit.penetration, Fixed::ZERO);
    assert!(
        approx_unit(hit.toi, UnitFixed::HALF, 4),
        "toi={:?}",
        hit.toi
    );
    assert_eq!(hit.normal, UnitVec3::Y);
    assert!(approx_fixed(hit.point.x, Fixed::from_int(2), 4));
    assert!(approx_fixed(hit.point.y, Fixed::ZERO, 4));
    assert!(approx_fixed(hit.point.z, Fixed::from_int(2), 4));

    // Approach from back side (y=-3, r=1, dy=+4) -> double-sided face hit with normal -Y.
    let back_sphere = Sphere::new(FxVec3::from_ints(2, -3, 2), Fixed::ONE);
    let back_hit = sweep_sphere_triangle(back_sphere, FxVec3::from_ints(0, 4, 0), tri)
        .expect("should hit triangle face from below");
    assert_eq!(back_hit.feature, ContactFeature::Face);
    assert!(approx_unit(back_hit.toi, UnitFixed::HALF, 4));
    assert_eq!(back_hit.normal, UnitVec3::NEG_Y);
}

#[test]
fn tier1_swept_sphere_edge_hit() {
    // Triangle lies in y=0 with edge AB along z-axis from (0,0,0) to (0,0,10).
    let tri = Triangle::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(0, 0, 10),
        FxVec3::from_ints(10, 0, 0),
        SurfaceTag::Rock,
    );
    // Sphere starts at (-3, 0, 5), r=1, moving +X by +4 -> hits edge AB at x=-1, t = 2/4 = 0.5.
    let sphere = Sphere::new(FxVec3::from_ints(-3, 0, 5), Fixed::ONE);
    let hit =
        sweep_sphere_triangle(sphere, FxVec3::from_ints(4, 0, 0), tri).expect("should hit edge AB");
    assert_eq!(hit.feature, ContactFeature::Edge);
    assert_eq!(hit.surface, SurfaceTag::Rock);
    assert_eq!(hit.penetration, Fixed::ZERO);
    assert!(
        approx_unit(hit.toi, UnitFixed::HALF, 8),
        "toi={:?}",
        hit.toi
    );
    assert_eq!(hit.normal, UnitVec3::NEG_X);
    assert!(approx_fixed(hit.point.x, Fixed::ZERO, 4));
    assert!(approx_fixed(hit.point.y, Fixed::ZERO, 4));
    assert!(approx_fixed(hit.point.z, Fixed::from_int(5), 4));
}

#[test]
fn tier1_swept_sphere_vertex_hit() {
    let tri = Triangle::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(0, 0, 10),
        FxVec3::from_ints(10, 0, 0),
        SurfaceTag::Ice,
    );
    // Approach vertex A (0,0,0) directly along +X from (-4,0,0) with r=1 -> hits at x=-1, t=0.75.
    let sphere = Sphere::new(FxVec3::from_ints(-4, 0, 0), Fixed::ONE);
    let hit = sweep_sphere_triangle(sphere, FxVec3::from_ints(4, 0, 0), tri)
        .expect("should hit vertex A");
    assert_eq!(hit.feature, ContactFeature::Vertex);
    assert_eq!(hit.surface, SurfaceTag::Ice);
    assert_eq!(hit.penetration, Fixed::ZERO);
    let three_quarters = UnitFixed::from_bits((UnitFixed::ONE.to_bits() / 4) * 3);
    assert!(approx_unit(hit.toi, three_quarters, 8), "toi={:?}", hit.toi);
    assert_eq!(hit.normal, UnitVec3::NEG_X);
    assert_eq!(hit.point, FxVec3::ZERO);
}

#[test]
fn tier1_swept_sphere_grazing_contact() {
    let tri = Triangle::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(0, 0, 10),
        FxVec3::from_ints(10, 0, 0),
        SurfaceTag::Sand,
    );
    // Sphere of radius 1 moving horizontally at y=1 from (-2, 1, 2) to (4, 1, 2) grazes edge AB
    // at x=0, y=0, z=2 with distance == radius (1.0) at t = 2/6 = 1/3.
    let sphere = Sphere::new(FxVec3::from_ints(-2, 1, 2), Fixed::ONE);
    let hit = sweep_sphere_triangle(sphere, FxVec3::from_ints(6, 0, 0), tri)
        .expect("grazing trajectory at exact distance r should report contact");
    assert_eq!(hit.surface, SurfaceTag::Sand);
    assert_eq!(hit.penetration, Fixed::ZERO);
    let one_third = UnitFixed::from_bits(UnitFixed::ONE.to_bits() / 3);
    assert!(
        approx_unit(hit.toi, one_third, 64),
        "grazing toi={:?} expected ~{:?}",
        hit.toi,
        one_third
    );

    // Sphere at y=1 + 1/16 moving parallel above the triangle never touches it.
    let miss_sphere = Sphere::new(
        FxVec3::new(
            Fixed::from_int(-2),
            Fixed::ONE + Fixed::from_bits(4096),
            Fixed::from_int(2),
        ),
        Fixed::ONE,
    );
    assert!(
        sweep_sphere_triangle(miss_sphere, FxVec3::from_ints(6, 0, 0), tri).is_none(),
        "sphere strictly above plane by > r must miss"
    );
}

#[test]
fn tier1_swept_sphere_embedded_start() {
    let tri = Triangle::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(0, 0, 10),
        FxVec3::from_ints(10, 0, 0),
        SurfaceTag::Mud,
    );
    // Sphere starts at y=0.5 with r=1.0 (penetration = 0.5).
    let sphere = Sphere::new(
        FxVec3::new(Fixed::from_int(2), Fixed::HALF, Fixed::from_int(2)),
        Fixed::ONE,
    );
    let hit = sweep_sphere_triangle(sphere, FxVec3::from_ints(0, -2, 0), tri)
        .expect("embedded sphere must report t=0 contact");
    assert_eq!(hit.feature, ContactFeature::Embedded);
    assert_eq!(hit.surface, SurfaceTag::Mud);
    assert_eq!(hit.toi, UnitFixed::ZERO);
    assert!(
        approx_fixed(hit.penetration, Fixed::HALF, 4),
        "penetration={:?}",
        hit.penetration
    );
    assert_eq!(hit.normal, UnitVec3::Y);

    // Sphere center directly ON the triangle surface (diff == 0): must still return valid normal.
    let on_surface = Sphere::new(FxVec3::from_ints(2, 0, 2), Fixed::ONE);
    let hit_on = sweep_sphere_triangle(on_surface, FxVec3::from_ints(0, -1, 0), tri)
        .expect("center on surface must report embedded hit");
    assert_eq!(hit_on.feature, ContactFeature::Embedded);
    assert_eq!(hit_on.toi, UnitFixed::ZERO);
    assert!(approx_fixed(hit_on.penetration, Fixed::ONE, 4));
    assert_eq!(hit_on.normal, UnitVec3::Y);
}

#[test]
fn tier1_swept_sphere_zero_overflow_on_max_fixed_extents() {
    let tri_max = Triangle::new(
        FxVec3::splat(Fixed::MAX),
        FxVec3::new(Fixed::MAX, Fixed::MIN, Fixed::MAX),
        FxVec3::new(Fixed::MIN, Fixed::MAX, Fixed::MIN),
        SurfaceTag::Snow,
    );
    let sphere_min = Sphere::new(FxVec3::splat(Fixed::MIN), Fixed::MAX);
    let _ = sweep_sphere_triangle(sphere_min, FxVec3::splat(Fixed::MAX), tri_max);
    let _ = sweep_sphere_triangle(sphere_min, FxVec3::splat(Fixed::MIN), tri_max);

    // Huge triangle spanning [-32000, +32000] in X/Z at y=0, sphere at y=1000 moving down 2000.
    let huge_tri = Triangle::new(
        FxVec3::from_ints(-32_000, 0, -32_000),
        FxVec3::from_ints(-32_000, 0, 32_000),
        FxVec3::from_ints(32_000, 0, -32_000),
        SurfaceTag::Wood,
    );
    let sphere = Sphere::new(
        FxVec3::from_ints(-10_000, 1000, -10_000),
        Fixed::from_int(100),
    );
    let hit = sweep_sphere_triangle(sphere, FxVec3::from_ints(0, -2000, 0), huge_tri)
        .expect("should hit huge triangle without i64 overflow");
    assert_eq!(hit.feature, ContactFeature::Face);
    assert_eq!(hit.surface, SurfaceTag::Wood);
    // Expected t = (1000 - 100) / 2000 = 0.45
    let expected_toi =
        UnitFixed::from_bits(((i64::from(UnitFixed::ONE.to_bits()) * 45) / 100) as i32);
    assert!(
        approx_unit(hit.toi, expected_toi, 65_536),
        "toi={:?} expected~={:?}",
        hit.toi,
        expected_toi
    );
}

// ---------------------------------------------------------------------------
// Tier 2: Integration tests (1-5 s)
// ---------------------------------------------------------------------------

#[test]
fn tier2_surface_dot_tags_roundtrip_and_exhaustive() {
    let expected = [
        (SurfaceTag::Ground, ".ground"),
        (SurfaceTag::Rock, ".rock"),
        (SurfaceTag::Sand, ".sand"),
        (SurfaceTag::Mud, ".mud"),
        (SurfaceTag::Snow, ".snow"),
        (SurfaceTag::Ice, ".ice"),
        (SurfaceTag::Wood, ".wood"),
    ];
    assert_eq!(SurfaceTag::ALL.len(), expected.len());
    for (tag, dot) in expected {
        assert_eq!(tag.as_dot_tag(), dot);
        assert_eq!(SurfaceTag::from_dot_tag(dot), Some(tag));
        assert_eq!(SurfaceTag::from_u8(tag.to_u8()), Some(tag));
    }
    assert_eq!(SurfaceTag::from_dot_tag("ground"), None);
    assert_eq!(SurfaceTag::from_dot_tag(".unknown"), None);
    assert_eq!(SurfaceTag::from_u8(255), None);
}

#[test]
fn tier2_analytical_primitives_integration() {
    let aabb = Aabb::from_min_max(FxVec3::from_ints(0, 0, 0), FxVec3::from_ints(4, 4, 4));
    let s_in = Sphere::new(FxVec3::from_ints(2, 2, 2), Fixed::ONE);
    let s_touch = Sphere::new(FxVec3::from_ints(5, 2, 2), Fixed::ONE);
    let s_out = Sphere::new(FxVec3::from_ints(6, 2, 2), Fixed::ONE);

    assert!(s_in.intersects_aabb(aabb));
    assert!(s_touch.intersects_aabb(aabb));
    assert!(!s_out.intersects_aabb(aabb));
    assert!(s_in.intersects_sphere(Sphere::new(FxVec3::from_ints(3, 2, 2), Fixed::ONE)));
    assert!(!s_in.intersects_sphere(s_out));

    // Capsule vs Sphere, AABB, Capsule, Triangle
    let cap = Capsule::new(
        FxVec3::from_ints(0, 1, 0),
        FxVec3::from_ints(0, 5, 0),
        Fixed::ONE,
    );
    assert!(cap.contains_point(FxVec3::from_ints(0, 3, 0)));
    assert!(!cap.contains_point(FxVec3::from_ints(2, 3, 0)));
    assert!(cap.intersects_aabb(aabb));
    assert!(cap.intersects_sphere(Sphere::new(FxVec3::from_ints(1, 3, 0), Fixed::HALF)));
    assert!(!cap.intersects_sphere(Sphere::new(FxVec3::from_ints(4, 3, 0), Fixed::HALF)));

    let cap2 = Capsule::new(
        FxVec3::from_ints(1, 2, 0),
        FxVec3::from_ints(1, 4, 0),
        Fixed::HALF,
    );
    assert!(cap.intersects_capsule(cap2));
    let cap_far = Capsule::new(
        FxVec3::from_ints(10, 2, 0),
        FxVec3::from_ints(10, 4, 0),
        Fixed::HALF,
    );
    assert!(!cap.intersects_capsule(cap_far));

    let tri = ground_tri();
    assert!(tri.intersects_aabb(aabb));
    assert!(!tri.intersects_aabb(Aabb::from_min_max(
        FxVec3::from_ints(0, 2, 0),
        FxVec3::from_ints(4, 4, 4),
    )));
    assert!(cap.intersects_triangle(tri));
    assert!(tri.intersects_capsule(cap));
    assert!(tri.intersects_sphere(Sphere::new(FxVec3::from_ints(2, 1, 2), Fixed::ONE)));
    assert!(!tri.intersects_sphere(Sphere::new(FxVec3::from_ints(2, 3, 2), Fixed::ONE)));

    // Negative-coordinate triangle interior closest_point (guards negative mul_shift_round_q30).
    let neg_tri = Triangle::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(0, 0, -10),
        FxVec3::from_ints(-10, 0, 0),
        SurfaceTag::Rock,
    );
    let q_neg = neg_tri.closest_point(FxVec3::new(
        Fixed::from_int(-2),
        Fixed::HALF,
        Fixed::from_int(-2),
    ));
    assert_eq!(q_neg, FxVec3::from_ints(-2, 0, -2));

    // Large triangle vs tiny AABB (guards conservative half-extent rounding when shift s > 0).
    let big_tri = Triangle::new(
        FxVec3::from_ints(-20_000, 0, -20_000),
        FxVec3::from_ints(20_000, 0, -20_000),
        FxVec3::from_ints(0, 0, 20_000),
        SurfaceTag::Ground,
    );
    let tiny_box = Aabb::from_min_max(
        FxVec3::new(Fixed::ZERO, Fixed::from_bits(-1), Fixed::ZERO),
        FxVec3::new(Fixed::ZERO, Fixed::from_bits(30), Fixed::ZERO),
    );
    assert!(big_tri.intersects_aabb(tiny_box));

    // Skewed/non-parallel capsules of length >= 2 and extreme extents (guards b * s_u overflow).
    let skew_a = Capsule::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(10, 0, 0),
        Fixed::HALF,
    );
    let skew_b = Capsule::new(
        FxVec3::from_ints(1, 1, 0),
        FxVec3::from_ints(11, 1, 5),
        Fixed::HALF,
    );
    assert!(skew_a.intersects_capsule(skew_b));
    let skew_far = Capsule::new(
        FxVec3::from_ints(1, 5, 0),
        FxVec3::from_ints(11, 5, 5),
        Fixed::HALF,
    );
    assert!(!skew_a.intersects_capsule(skew_far));
    let extreme_a = Capsule::new(
        FxVec3::splat(Fixed::MIN),
        FxVec3::splat(Fixed::MAX),
        Fixed::ONE,
    );
    let extreme_b = Capsule::new(
        FxVec3::new(Fixed::MIN, Fixed::MAX, Fixed::ZERO),
        FxVec3::new(Fixed::MAX, Fixed::MIN, Fixed::ZERO),
        Fixed::ONE,
    );
    assert!(extreme_a.intersects_capsule(extreme_b));

    // Negative radius is clamped to 0 (total, never panics).
    let neg_s = Sphere::new(FxVec3::ZERO, Fixed::from_int(-5));
    assert_eq!(neg_s.effective_radius(), Fixed::ZERO);
    assert!(neg_s.contains_point(FxVec3::ZERO));
    assert!(!neg_s.contains_point(FxVec3::X));
}

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing (degenerate/sliver, zero-radius, extreme vel, coplanar)
// ---------------------------------------------------------------------------

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[test]
fn tier4_fuzz_degenerate_zero_radius_extreme_and_coplanar() {
    let mut rng: u64 = 0xdead_beef_cafe_1010;

    // 1. Degenerate & sliver triangles (collinear, zero-area point, extreme aspect ratio)
    for i in 0..2_000 {
        let a = FxVec3::new(
            Fixed::from_bits(splitmix64(&mut rng) as i32),
            Fixed::from_bits(splitmix64(&mut rng) as i32),
            Fixed::from_bits(splitmix64(&mut rng) as i32),
        );
        let (b, c) = match i % 3 {
            0 => (a, a), // point triangle
            1 => {
                // collinear triangle
                let step = FxVec3::from_ints(3, -2, 5);
                (a + step, a + step + step)
            }
            _ => {
                // needle/sliver triangle (1 LSB wide, 1000 units long)
                (
                    a + FxVec3::from_ints(1000, 0, 0),
                    a + FxVec3::new(Fixed::from_int(500), Fixed::EPSILON, Fixed::ZERO),
                )
            }
        };
        let tri = Triangle::new(a, b, c, SurfaceTag::Rock);
        let center = FxVec3::new(
            Fixed::from_bits(splitmix64(&mut rng) as i32),
            Fixed::from_bits(splitmix64(&mut rng) as i32),
            Fixed::from_bits(splitmix64(&mut rng) as i32),
        );
        let radius = Fixed::from_bits((splitmix64(&mut rng) & 0x7fff_ffff) as i32);
        let delta = FxVec3::new(
            Fixed::from_bits(splitmix64(&mut rng) as i32),
            Fixed::from_bits(splitmix64(&mut rng) as i32),
            Fixed::from_bits(splitmix64(&mut rng) as i32),
        );
        let _ = tri.closest_point(center);
        let _ = tri.normal();
        let _ = sweep_sphere_triangle(Sphere::new(center, radius), delta, tri);
    }

    // 2. Zero-radius sweeps crossing a triangle face MUST NOT tunnel!
    let floor = Triangle::new(
        FxVec3::from_ints(-100, 0, -100),
        FxVec3::from_ints(-100, 0, 100),
        FxVec3::from_ints(100, 0, -100),
        SurfaceTag::Ground,
    );
    for _ in 0..1_000 {
        // Pick random interior point (u, v) with u, v in [1..80] so (-100+u, 0, -100+v) is strictly inside
        let u = ((splitmix64(&mut rng) % 80) + 1) as i16;
        let v = ((splitmix64(&mut rng) % 80) + 1) as i16;
        let px = -100 + u;
        let pz = -100 + v;
        let start_y = ((splitmix64(&mut rng) % 500) + 1) as i16;
        let end_y = -(((splitmix64(&mut rng) % 500) + 1) as i16);
        let start = FxVec3::from_ints(px, start_y, pz);
        let delta = FxVec3::from_ints(0, end_y - start_y, 0);
        let hit = sweep_sphere_triangle(Sphere::new(start, Fixed::ZERO), delta, floor)
            .expect("zero-radius sweep crossing interior of floor must never tunnel");
        assert_eq!(hit.feature, ContactFeature::Face);
        assert!(hit.toi.to_bits() >= 0 && hit.toi.to_bits() <= UnitFixed::ONE.to_bits());
    }

    // 3. Extreme velocities crossing a triangle face with non-zero radius MUST NOT tunnel!
    for _ in 0..1_000 {
        let start_y = ((splitmix64(&mut rng) % 10_000) + 10) as i16;
        let vel_y = -(((splitmix64(&mut rng) % 20_000) + start_y as u64 + 10) as i32);
        let radius = Fixed::from_bits(((splitmix64(&mut rng) % (4 * 65_536)) + 1) as i32);
        let start = FxVec3::from_ints(-20, start_y, -20);
        let delta = FxVec3::new(Fixed::ZERO, Fixed::saturating_from_int(vel_y), Fixed::ZERO);
        let hit = sweep_sphere_triangle(Sphere::new(start, radius), delta, floor)
            .expect("high-velocity sweep crossing floor must never tunnel");
        assert!(hit.toi.to_bits() >= 0 && hit.toi.to_bits() <= UnitFixed::ONE.to_bits());
    }

    // 4. Coplanar impacts (sphere center moving strictly in y=0 plane into triangle edge)
    let tri = ground_tri();
    for i in 0..500 {
        let z = ((i % 8) + 1) as i16;
        let r = if i % 5 == 0 {
            Fixed::ZERO
        } else {
            Fixed::from_bits(((i % 4) + 1) * 16_384)
        };
        let start = FxVec3::from_ints(-5, 0, z);
        let delta = FxVec3::from_ints(10, 0, 0);
        let hit = sweep_sphere_triangle(Sphere::new(start, r), delta, tri)
            .expect("coplanar sweep into triangle edge must hit");
        assert!(hit.toi.to_bits() >= 0 && hit.toi.to_bits() <= UnitFixed::ONE.to_bits());
    }
}
