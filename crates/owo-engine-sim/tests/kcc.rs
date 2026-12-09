//! 4-tier verification suite for `PHYS-03` Deterministic Kinematic Character Controller (KCC):
//! - Tier 1 (Unit): corner wedge, acute crease, stair step-up & ceiling clearance, `I2F30` slope
//!   threshold, and `.ground` contact-vs-grip split.
//! - Tier 2 (Integration): `PHYS-02` `DualBroadphase` + `CORE-04` `SimDriver` + canonical
//!   `InputSnapshot` (including snapshot/rewind determinism).
//! - Tier 4 (Agent Fuzzing): rapid oscillating movement inputs against acute crevices, moving
//!   steps (`SpatialHash`), and `.ice`/`.mud`/`.ground` transitions verifying bounded slide
//!   iterations and zero stuck states.

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Fixed, FxVec3, UnitFixed, UnitVec3};
use owo_engine_sim::{
    Aabb, DEFAULT_MAX_SLOPE_COS, DualBroadphase, InputSnapshot, KccConfig, KccState, PoolHandle,
    SimDriver, SimHeader, SnapshotRing, SpatialHash, StaticBvh, SurfaceTag, Triangle, World,
    is_walkable_normal, move_and_slide, step_kcc, surface_traction,
};

fn push_quad(
    tris: &mut Vec<Triangle>,
    a: FxVec3,
    b: FxVec3,
    c: FxVec3,
    d: FxVec3,
    surface: SurfaceTag,
) {
    tris.push(Triangle::new(a, b, c, surface));
    tris.push(Triangle::new(a, c, d, surface));
}

fn push_box(tris: &mut Vec<Triangle>, min: FxVec3, max: FxVec3, surface: SurfaceTag) {
    let v000 = FxVec3::new(min.x, min.y, min.z);
    let v100 = FxVec3::new(max.x, min.y, min.z);
    let v010 = FxVec3::new(min.x, max.y, min.z);
    let v110 = FxVec3::new(max.x, max.y, min.z);
    let v001 = FxVec3::new(min.x, min.y, max.z);
    let v101 = FxVec3::new(max.x, min.y, max.z);
    let v011 = FxVec3::new(min.x, max.y, max.z);
    let v111 = FxVec3::new(max.x, max.y, max.z);

    push_quad(tris, v010, v011, v111, v110, surface);
    push_quad(tris, v000, v010, v110, v100, surface);
    push_quad(tris, v101, v111, v011, v001, surface);
    push_quad(tris, v001, v011, v010, v000, surface);
    push_quad(tris, v100, v110, v111, v101, surface);
}

fn flat_floor_bvh(surface: SurfaceTag) -> StaticBvh {
    let mut tris = Vec::new();
    let f = |n: i16| Fixed::from_int(n);
    push_quad(
        &mut tris,
        FxVec3::new(f(-20), f(0), f(-20)),
        FxVec3::new(f(-20), f(0), f(20)),
        FxVec3::new(f(20), f(0), f(20)),
        FxVec3::new(f(20), f(0), f(-20)),
        surface,
    );
    StaticBvh::build(&tris).expect("valid floor BVH")
}

// ---------------------------------------------------------------------------
// Tier 1: Unit tests
// ---------------------------------------------------------------------------

#[test]
fn tier1_corner_wedge_and_acute_crease_bounded_no_penetration() {
    let config = KccConfig::default();
    let f = |n: i16| Fixed::from_int(n);

    // 1. 90-degree corner wedge: walls at x = 2 and z = 2.
    let mut corner_tris = Vec::new();
    push_quad(
        &mut corner_tris,
        FxVec3::new(f(2), f(-2), f(-4)),
        FxVec3::new(f(2), f(4), f(-4)),
        FxVec3::new(f(2), f(4), f(4)),
        FxVec3::new(f(2), f(-2), f(4)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut corner_tris,
        FxVec3::new(f(-4), f(-2), f(2)),
        FxVec3::new(f(-4), f(4), f(2)),
        FxVec3::new(f(4), f(4), f(2)),
        FxVec3::new(f(4), f(-2), f(2)),
        SurfaceTag::Rock,
    );
    let corner_bvh = StaticBvh::build(&corner_tris).expect("corner BVH");
    let corner_bp = DualBroadphase::static_only(&corner_bvh);

    let mut pos = FxVec3::new(
        Fixed::from_bits(Fixed::SCALE),
        Fixed::ONE,
        Fixed::from_bits(Fixed::SCALE),
    );
    for _ in 0..40 {
        let out = move_and_slide(
            pos,
            FxVec3::new(
                Fixed::from_bits(16_384),
                Fixed::ZERO,
                Fixed::from_bits(16_384),
            ),
            &config,
            &corner_bp,
        );
        assert!(
            out.iterations <= config.max_slide_iterations,
            "corner wedge exceeded max slide iterations: {}",
            out.iterations
        );
        pos = out.position;
        // Sphere center must never penetrate within `radius` of either wall (x = 2, z = 2).
        let max_allowed = f(2).saturating_sub(config.radius);
        assert!(
            pos.x <= max_allowed,
            "penetrated x=2 wall in 90-deg corner: x={} > max={}",
            pos.x.to_bits(),
            max_allowed.to_bits()
        );
        assert!(
            pos.z <= max_allowed,
            "penetrated z=2 wall in 90-deg corner: z={} > max={}",
            pos.z.to_bits(),
            max_allowed.to_bits()
        );
    }

    // 2. Acute ~28-degree crease converging at apex (x = 4, z = 0).
    let mut acute_tris = Vec::new();
    push_quad(
        &mut acute_tris,
        FxVec3::new(f(0), f(-2), f(1)),
        FxVec3::new(f(0), f(4), f(1)),
        FxVec3::new(f(4), f(4), f(0)),
        FxVec3::new(f(4), f(-2), f(0)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut acute_tris,
        FxVec3::new(f(4), f(-2), f(0)),
        FxVec3::new(f(4), f(4), f(0)),
        FxVec3::new(f(0), f(4), f(-1)),
        FxVec3::new(f(0), f(-2), f(-1)),
        SurfaceTag::Rock,
    );
    let acute_bvh = StaticBvh::build(&acute_tris).expect("acute BVH");
    let acute_bp = DualBroadphase::static_only(&acute_bvh);

    let mut acute_pos = FxVec3::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO);
    for _ in 0..60 {
        let out = move_and_slide(
            acute_pos,
            FxVec3::new(Fixed::from_bits(16_384), Fixed::ZERO, Fixed::ZERO),
            &config,
            &acute_bp,
        );
        assert!(
            out.iterations <= config.max_slide_iterations,
            "acute crease exceeded max slide iterations: {}",
            out.iterations
        );
        acute_pos = out.position;
        // Must stop well before the apex x = 4 (at half-width 0.4, x <= 2.5).
        assert!(
            acute_pos.x < f(3),
            "tunneled into acute crease apex: x={}",
            acute_pos.x.to_bits()
        );
    }

    // Must be able to back out cleanly (not stuck in acute crease).
    let back_out = move_and_slide(
        acute_pos,
        FxVec3::new(Fixed::from_bits(-16_384), Fixed::ZERO, Fixed::ZERO),
        &config,
        &acute_bp,
    );
    assert!(
        back_out.position.x < acute_pos.x,
        "stuck in acute crease when reversing input"
    );
}

#[test]
fn tier1_stair_step_up_clearance_and_rejections() {
    let config = KccConfig::default();
    let f = |n: i16| Fixed::from_int(n);

    // 1. Climbable step: height 0.35 <= step_height (0.5).
    let mut climb_tris = Vec::new();
    push_quad(
        &mut climb_tris,
        FxVec3::new(f(-10), f(0), f(-10)),
        FxVec3::new(f(-10), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(-10)),
        SurfaceTag::Ground,
    );
    let step_h = Fixed::from_bits(22_938); // ~0.35
    push_box(
        &mut climb_tris,
        FxVec3::new(f(1), f(0), f(-4)),
        FxVec3::new(f(5), step_h, f(4)),
        SurfaceTag::Ground,
    );
    let climb_bvh = StaticBvh::build(&climb_tris).expect("climb BVH");
    let climb_bp = DualBroadphase::static_only(&climb_bvh);

    let mut state = KccState::at(FxVec3::new(
        Fixed::ZERO,
        config.radius.saturating_add(config.skin_width),
        Fixed::ZERO,
    ));
    let mut ever_stepped = false;
    let forward = InputSnapshot::new(0, 32_767, 0);
    for _ in 0..35 {
        let rep = step_kcc(&mut state, &config, &forward, &climb_bp);
        if rep.stepped_up {
            ever_stepped = true;
        }
    }
    assert!(ever_stepped, "expected KCC to step up 0.35-unit stair");
    assert!(
        state.position().x > f(1),
        "expected KCC to climb onto stair platform, got x={}",
        state.position().x.to_bits()
    );
    assert!(
        state.position().y
            >= step_h
                .saturating_add(config.radius)
                .saturating_sub(Fixed::from_bits(2_048)),
        "expected KCC center on top of stair, got y={}",
        state.position().y.to_bits()
    );

    // 2. Too-tall wall: height 0.90 > step_height (0.5) must NOT step up.
    let mut tall_tris = Vec::new();
    push_quad(
        &mut tall_tris,
        FxVec3::new(f(-10), f(0), f(-10)),
        FxVec3::new(f(-10), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(-10)),
        SurfaceTag::Ground,
    );
    push_box(
        &mut tall_tris,
        FxVec3::new(f(1), f(0), f(-4)),
        FxVec3::new(f(5), Fixed::from_bits(58_982), f(4)), // ~0.90
        SurfaceTag::Ground,
    );
    let tall_bvh = StaticBvh::build(&tall_tris).expect("tall BVH");
    let tall_bp = DualBroadphase::static_only(&tall_bvh);

    let mut tall_state = KccState::at(FxVec3::new(
        Fixed::ZERO,
        config.radius.saturating_add(config.skin_width),
        Fixed::ZERO,
    ));
    for _ in 0..35 {
        let rep = step_kcc(&mut tall_state, &config, &forward, &tall_bp);
        assert!(!rep.stepped_up, "should not step up 0.90-unit wall");
    }
    assert!(
        tall_state.position().x < f(1),
        "should remain blocked before tall wall, got x={}",
        tall_state.position().x.to_bits()
    );

    // 3. Low ceiling above climbable step blocks step-up clearance.
    let mut ceil_tris = climb_tris;
    let low_ceil_y = config
        .radius
        .saturating_mul(Fixed::from_int(2))
        .saturating_add(Fixed::from_bits(4_096));
    push_quad(
        &mut ceil_tris,
        FxVec3::new(f(-4), low_ceil_y, f(-4)),
        FxVec3::new(f(6), low_ceil_y, f(-4)),
        FxVec3::new(f(6), low_ceil_y, f(4)),
        FxVec3::new(f(-4), low_ceil_y, f(4)),
        SurfaceTag::Rock,
    );
    let ceil_bvh = StaticBvh::build(&ceil_tris).expect("ceil BVH");
    let ceil_bp = DualBroadphase::static_only(&ceil_bvh);

    let mut ceil_state = KccState::at(FxVec3::new(
        Fixed::ZERO,
        config.radius.saturating_add(config.skin_width),
        Fixed::ZERO,
    ));
    for _ in 0..35 {
        let rep = step_kcc(&mut ceil_state, &config, &forward, &ceil_bp);
        assert!(
            !rep.stepped_up,
            "low ceiling must block stair step-up clearance"
        );
    }
    assert!(
        ceil_state.position().x < f(1),
        "low ceiling should prevent stepping onto stair, got x={}",
        ceil_state.position().x.to_bits()
    );
}

#[test]
fn tier1_i2f30_slope_threshold_walkable_vs_steep() {
    // Direct I2F30 threshold check.
    assert!(is_walkable_normal(UnitVec3::Y, DEFAULT_MAX_SLOPE_COS));
    let gentle_n = UnitVec3::from_fx_vec3(FxVec3::new(
        Fixed::from_int(-1),
        Fixed::from_int(2),
        Fixed::ZERO,
    ))
    .expect("gentle normal"); // ~26.56 deg (cos ~0.894 > 0.707)
    let steep_n = UnitVec3::from_fx_vec3(FxVec3::new(
        Fixed::from_int(-2),
        Fixed::from_int(1),
        Fixed::ZERO,
    ))
    .expect("steep normal"); // ~63.43 deg (cos ~0.447 < 0.707)
    assert!(is_walkable_normal(gentle_n, DEFAULT_MAX_SLOPE_COS));
    assert!(!is_walkable_normal(steep_n, DEFAULT_MAX_SLOPE_COS));

    let config = KccConfig::default();
    let f = |n: i16| Fixed::from_int(n);

    // 1. Gentle ~26.5-deg .ground ramp: character stays in_contact + has_grip and holds position.
    let mut gentle_tris = Vec::new();
    push_quad(
        &mut gentle_tris,
        FxVec3::new(f(-4), f(0), f(-4)),
        FxVec3::new(f(-4), f(0), f(4)),
        FxVec3::new(f(4), f(4), f(4)),
        FxVec3::new(f(4), f(4), f(-4)),
        SurfaceTag::Ground,
    );
    let gentle_bvh = StaticBvh::build(&gentle_tris).expect("gentle ramp BVH");
    let gentle_bp = DualBroadphase::static_only(&gentle_bvh);

    let mut gentle_state = KccState::at(FxVec3::new(f(0), f(3), f(0)));
    let idle = InputSnapshot::default();
    for _ in 0..50 {
        step_kcc(&mut gentle_state, &config, &idle, &gentle_bp);
    }
    assert!(
        gentle_state.in_contact(),
        "must be in contact on 26.5-deg ramp"
    );
    assert!(
        gentle_state.has_grip(),
        "must have grip on 26.5-deg .ground ramp"
    );
    let settled_x = gentle_state.position().x;
    for _ in 0..30 {
        step_kcc(&mut gentle_state, &config, &idle, &gentle_bp);
    }
    assert_eq!(
        gentle_state.position().x,
        settled_x,
        "must not slide downhill on walkable .ground ramp with grip"
    );

    // 2. Steep ~63.4-deg .ground ramp: character has NO ground contact, NO grip, and slides downhill.
    let mut steep_tris = Vec::new();
    push_quad(
        &mut steep_tris,
        FxVec3::new(f(-2), f(0), f(-4)),
        FxVec3::new(f(-2), f(0), f(4)),
        FxVec3::new(f(2), f(8), f(4)),
        FxVec3::new(f(2), f(8), f(-4)),
        SurfaceTag::Ground,
    );
    let steep_bvh = StaticBvh::build(&steep_tris).expect("steep ramp BVH");
    let steep_bp = DualBroadphase::static_only(&steep_bvh);

    let mut steep_state = KccState::at(FxVec3::new(f(0), f(5), f(0)));
    for _ in 0..40 {
        step_kcc(&mut steep_state, &config, &idle, &steep_bp);
    }
    assert!(
        !steep_state.in_contact(),
        "steep 63.4-deg slope must NOT grant walkable contact"
    );
    assert!(
        !steep_state.has_grip(),
        "steep 63.4-deg slope must NOT grant grip"
    );
    assert!(
        steep_state.position().x < f(0),
        "character must slide downhill (-X) on steep slope, got x={}",
        steep_state.position().x.to_bits()
    );
}

#[test]
fn tier1_ground_contact_vs_grip_split_by_surface_dot_tag() {
    assert_eq!(surface_traction(SurfaceTag::Ground), UnitFixed::ONE);
    assert!(surface_traction(SurfaceTag::Ground) > surface_traction(SurfaceTag::Mud));
    assert!(surface_traction(SurfaceTag::Mud) > surface_traction(SurfaceTag::Ice));

    let config = KccConfig::default();
    let ground_bvh = flat_floor_bvh(SurfaceTag::Ground);
    let ice_bvh = flat_floor_bvh(SurfaceTag::Ice);
    let mud_bvh = flat_floor_bvh(SurfaceTag::Mud);

    let ground_bp = DualBroadphase::static_only(&ground_bvh);
    let ice_bp = DualBroadphase::static_only(&ice_bvh);
    let mud_bp = DualBroadphase::static_only(&mud_bvh);

    let start = FxVec3::new(
        Fixed::ZERO,
        config.radius.saturating_add(config.skin_width),
        Fixed::ZERO,
    );
    let idle = InputSnapshot::default();
    let push_x = InputSnapshot::new(0, 32_767, 0);

    // Settle on each surface.
    let mut s_ground = KccState::at(start);
    let mut s_ice = KccState::at(start);
    let mut s_mud = KccState::at(start);
    for _ in 0..5 {
        step_kcc(&mut s_ground, &config, &idle, &ground_bp);
        step_kcc(&mut s_ice, &config, &idle, &ice_bp);
        step_kcc(&mut s_mud, &config, &idle, &mud_bp);
    }

    // Contact-vs-grip split assertions:
    // All 3 are in geometric contact, ONLY .ground has grip!
    assert!(s_ground.in_contact() && s_ground.has_grip());
    assert_eq!(s_ground.contact_surface(), Some(SurfaceTag::Ground));
    assert!(s_ice.in_contact() && !s_ice.has_grip());
    assert_eq!(s_ice.contact_surface(), Some(SurfaceTag::Ice));
    assert!(s_mud.in_contact() && !s_mud.has_grip());
    assert_eq!(s_mud.contact_surface(), Some(SurfaceTag::Mud));

    // Give identical initial horizontal velocity, then release input: .ground stops fast, .ice glides!
    let init_vel = FxVec3::new(config.max_speed, Fixed::ZERO, Fixed::ZERO);
    s_ground.set_velocity(init_vel);
    s_ice.set_velocity(init_vel);
    for _ in 0..10 {
        step_kcc(&mut s_ground, &config, &idle, &ground_bp);
        step_kcc(&mut s_ice, &config, &idle, &ice_bp);
    }
    assert_eq!(
        s_ground.velocity().x,
        Fixed::ZERO,
        ".ground with grip must brake cleanly to zero"
    );
    assert!(
        s_ice.velocity().x > Fixed::from_bits(4_000),
        ".ice without grip must preserve significant glide momentum, got vx={}",
        s_ice.velocity().x.to_bits()
    );
    assert!(
        s_ice.position().x > s_ground.position().x,
        ".ice must glide farther than .ground"
    );

    // Acceleration from rest: .ground accelerates faster than .mud, which accelerates faster than .ice.
    let mut a_ground = KccState::at(start);
    let mut a_mud = KccState::at(start);
    let mut a_ice = KccState::at(start);
    step_kcc(&mut a_ground, &config, &idle, &ground_bp);
    step_kcc(&mut a_mud, &config, &idle, &mud_bp);
    step_kcc(&mut a_ice, &config, &idle, &ice_bp);

    step_kcc(&mut a_ground, &config, &push_x, &ground_bp);
    step_kcc(&mut a_mud, &config, &push_x, &mud_bp);
    step_kcc(&mut a_ice, &config, &push_x, &ice_bp);
    assert!(a_ground.velocity().x > a_mud.velocity().x);
    assert!(a_mud.velocity().x > a_ice.velocity().x);
}

#[test]
fn tier1_exact_tangency_wall_flush_contact_and_extreme_velocity_regressions() {
    let config = KccConfig::default();
    let f = |n: i16| Fixed::from_int(n);

    // 1. Exact-tangency spawn at y == config.radius on y == 0 floor must NOT stall horizontal motion.
    let floor_bvh = flat_floor_bvh(SurfaceTag::Ground);
    let floor_bp = DualBroadphase::static_only(&floor_bvh);
    let mut tangent_state = KccState::at(FxVec3::new(Fixed::ZERO, config.radius, Fixed::ZERO));
    let push_x = InputSnapshot::new(0, 32_767, 0);
    for _ in 0..10 {
        step_kcc(&mut tangent_state, &config, &push_x, &floor_bp);
    }
    assert!(
        tangent_state.position().x > Fixed::from_bits(Fixed::SCALE / 4),
        "exact-tangency spawn stalled on flat floor: x={}",
        tangent_state.position().x.to_bits()
    );
    assert!(tangent_state.in_contact() && tangent_state.has_grip());

    // 2. Pressing flush against a vertical wall while grounded must NOT drop ground contact.
    let mut wall_tris = Vec::new();
    push_quad(
        &mut wall_tris,
        FxVec3::new(f(-10), f(0), f(-10)),
        FxVec3::new(f(-10), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(-10)),
        SurfaceTag::Ground,
    );
    push_quad(
        &mut wall_tris,
        FxVec3::new(f(1), f(0), f(-10)),
        FxVec3::new(f(1), f(4), f(-10)),
        FxVec3::new(f(1), f(4), f(10)),
        FxVec3::new(f(1), f(0), f(10)),
        SurfaceTag::Rock,
    );
    let wall_bvh = StaticBvh::build(&wall_tris).expect("wall BVH");
    let wall_bp = DualBroadphase::static_only(&wall_bvh);
    let mut wall_state = KccState::at(FxVec3::new(
        f(1).saturating_sub(config.radius),
        config.radius.saturating_add(config.skin_width),
        Fixed::ZERO,
    ));
    let diag = InputSnapshot::new(0, 32_767, 16_384);
    for _ in 0..20 {
        step_kcc(&mut wall_state, &config, &diag, &wall_bp);
        assert!(
            wall_state.in_contact(),
            "flush vertical wall hijacked ground probe"
        );
    }
    assert!(
        wall_state.position().z > Fixed::from_bits(Fixed::SCALE / 2),
        "expected smooth slide along wall in +Z, got z={}",
        wall_state.position().z.to_bits()
    );

    // 3. Extreme initial velocity (Fixed::MAX / Fixed::MIN) never panics or overflows in approach_xz.
    let mut extreme = KccState::at(FxVec3::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO));
    extreme.set_velocity(FxVec3::new(Fixed::MAX, Fixed::MIN, Fixed::MIN));
    let rep = step_kcc(&mut extreme, &config, &push_x, &floor_bp);
    assert!(rep.horizontal_slide_iters <= config.max_slide_iterations);
    assert!(rep.vertical_slide_iters <= config.max_slide_iterations);

    // 4. contact_normal() preserves full I2F30 precision without I16F16 truncation.
    let mut ramp_tris = Vec::new();
    push_quad(
        &mut ramp_tris,
        FxVec3::new(f(-4), f(0), f(-4)),
        FxVec3::new(f(-4), f(0), f(4)),
        FxVec3::new(f(4), f(4), f(4)),
        FxVec3::new(f(4), f(4), f(-4)),
        SurfaceTag::Ground,
    );
    let ramp_bvh = StaticBvh::build(&ramp_tris).expect("ramp BVH");
    let ramp_bp = DualBroadphase::static_only(&ramp_bvh);
    let mut ramp_state = KccState::at(FxVec3::new(f(0), f(3), f(0)));
    for _ in 0..50 {
        step_kcc(
            &mut ramp_state,
            &config,
            &InputSnapshot::default(),
            &ramp_bp,
        );
    }
    let n = ramp_state.contact_normal().expect("ramp contact normal");
    let (_, raw_y, _) = ramp_state.contact_normal_raw();
    assert!(
        (n.y().to_bits() - raw_y.to_bits()).abs() <= 2,
        "contact_normal() lost I2F30 precision: {} vs {}",
        n.y().to_bits(),
        raw_y.to_bits()
    );
}

// ---------------------------------------------------------------------------
// Tier 2: Integration with PHYS-02 DualBroadphase + CORE-04 SimDriver + InputSnapshot
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct KccSimWorld {
    header: SimHeader,
    kcc: KccState,
    platform_x: i32,
    step_ups: u32,
    tick_flags: u32,
    _pad: u32,
}

impl KccSimWorld {
    fn new(seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(seed, map_hash),
            kcc: KccState::at(FxVec3::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO)),
            platform_x: Fixed::from_int(2).to_bits(),
            step_ups: 0,
            tick_flags: 0,
            _pad: 0,
        }
    }
}

fn integration_static_bvh() -> &'static StaticBvh {
    static BVH: std::sync::OnceLock<StaticBvh> = std::sync::OnceLock::new();
    BVH.get_or_init(|| {
        let mut tris = Vec::new();
        let f = |n: i16| Fixed::from_int(n);
        push_quad(
            &mut tris,
            FxVec3::new(f(-16), f(0), f(-16)),
            FxVec3::new(f(-16), f(0), f(16)),
            FxVec3::new(f(16), f(0), f(16)),
            FxVec3::new(f(16), f(0), f(-16)),
            SurfaceTag::Ground,
        );
        push_box(
            &mut tris,
            FxVec3::new(f(1), f(0), f(-2)),
            FxVec3::new(f(3), Fixed::from_bits(19_661), f(2)), // ~0.30 climbable step
            SurfaceTag::Ground,
        );
        StaticBvh::build(&tris).expect("integration BVH")
    })
}

impl World for KccSimWorld {
    type Input = InputSnapshot;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        let bvh = integration_static_bvh();
        let mut dyn_hash = SpatialHash::with_defaults();
        // Dynamic moving block in SpatialHash (tests DualBroadphase integration).
        let px = Fixed::from_bits(self.platform_x);
        dyn_hash.insert(
            PoolHandle {
                index: 0,
                generation: 1,
            },
            Aabb::from_min_max(
                FxVec3::new(px, Fixed::ZERO, Fixed::from_int(3)),
                FxVec3::new(
                    px.saturating_add(Fixed::ONE),
                    Fixed::from_int(2),
                    Fixed::from_int(4),
                ),
            ),
            SurfaceTag::Rock,
        );
        let bp = DualBroadphase::new(bvh, &dyn_hash);
        let cfg = KccConfig::default();
        let rep = step_kcc(&mut self.kcc, &cfg, input, &bp);
        if rep.stepped_up {
            self.step_ups = self.step_ups.wrapping_add(1);
        }
        self.tick_flags = self.kcc.flags;
    }
}

#[test]
fn tier2_kcc_integrates_with_sim_driver_dual_broadphase_and_rewind() {
    let map_hash = [0xA5u8; 32];
    let world = KccSimWorld::new(0x5048_5953_0003, map_hash);
    let mut driver = SimDriver::new(world, InputSnapshot::default()).expect("SimDriver init");
    let mut ring = SnapshotRing::try_new(8).expect("SnapshotRing");

    let mut script = Vec::with_capacity(80);
    for t in 0..80u64 {
        let buttons = if t == 45 {
            InputSnapshot::BUTTON_JUMP
        } else {
            0
        };
        let mx = if t < 50 { 32_767 } else { -16_384 };
        let mz = if t >= 50 { 24_576 } else { 0 };
        script.push(InputSnapshot::new(buttons, mx, mz));
    }

    for (i, &inp) in script.iter().enumerate() {
        driver
            .set_input_for_tick((i as u64) + 1, inp)
            .expect("input tick match");
        driver.try_tick().expect("tick succeeds");
        if i == 29 {
            ring.push(driver.snapshot())
                .expect("push snapshot at tick 30");
        }
    }

    let final_state_hash = driver.state_hash();
    let final_chain_hash = driver.chain_hash();
    assert!(
        driver.world().step_ups >= 1,
        "expected KCC inside SimDriver to climb stair at least once"
    );

    // Rewind to tick 30 and replay ticks 31..=80 -> must match final hashes bit-for-bit!
    let rewound = driver
        .rewind_from_ring(&mut ring, 30)
        .expect("rewind to 30");
    assert_eq!(rewound, 30);
    for (i, &inp) in script.iter().enumerate().skip(30) {
        driver
            .set_input_for_tick((i as u64) + 1, inp)
            .expect("replay input tick match");
        driver.try_tick().expect("replay tick succeeds");
    }

    assert_eq!(driver.state_hash(), final_state_hash);
    assert_eq!(driver.chain_hash(), final_chain_hash);
}

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing — oscillating inputs, acute crevices, moving steps,
// and .ice / .mud / .ground transitions
// ---------------------------------------------------------------------------

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_i16(&mut self) -> i16 {
        let bytes = self.next_u64().to_le_bytes();
        i16::from_le_bytes([bytes[0], bytes[1]])
    }
}

#[test]
fn tier4_fuzz_oscillating_inputs_crevices_moving_steps_and_surface_transitions() {
    let f = |n: i16| Fixed::from_int(n);
    let mut tris = Vec::new();

    // Adjacent .ground -> .ice -> .mud floor patches at y = 0.
    push_quad(
        &mut tris,
        FxVec3::new(f(-10), f(0), f(-10)),
        FxVec3::new(f(-10), f(0), f(10)),
        FxVec3::new(f(-2), f(0), f(10)),
        FxVec3::new(f(-2), f(0), f(-10)),
        SurfaceTag::Ground,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(-2), f(0), f(-10)),
        FxVec3::new(f(-2), f(0), f(10)),
        FxVec3::new(f(3), f(0), f(10)),
        FxVec3::new(f(3), f(0), f(-10)),
        SurfaceTag::Ice,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(3), f(0), f(-10)),
        FxVec3::new(f(3), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(10)),
        FxVec3::new(f(10), f(0), f(-10)),
        SurfaceTag::Mud,
    );

    // Acute crevice wedge inside the fuzz arena.
    push_quad(
        &mut tris,
        FxVec3::new(f(-4), f(0), f(4)),
        FxVec3::new(f(-4), f(4), f(4)),
        FxVec3::new(f(0), f(4), f(8)),
        FxVec3::new(f(0), f(0), f(8)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(0), f(0), f(8)),
        FxVec3::new(f(0), f(4), f(8)),
        FxVec3::new(f(4), f(4), f(4)),
        FxVec3::new(f(4), f(0), f(4)),
        SurfaceTag::Rock,
    );

    // Perimeter walls at +/-10.
    push_quad(
        &mut tris,
        FxVec3::new(f(-10), f(0), f(-10)),
        FxVec3::new(f(-10), f(6), f(-10)),
        FxVec3::new(f(10), f(6), f(-10)),
        FxVec3::new(f(10), f(0), f(-10)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(10), f(0), f(10)),
        FxVec3::new(f(10), f(6), f(10)),
        FxVec3::new(f(-10), f(6), f(10)),
        FxVec3::new(f(-10), f(0), f(10)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(-10), f(0), f(10)),
        FxVec3::new(f(-10), f(6), f(10)),
        FxVec3::new(f(-10), f(6), f(-10)),
        FxVec3::new(f(-10), f(0), f(-10)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(10), f(0), f(-10)),
        FxVec3::new(f(10), f(6), f(-10)),
        FxVec3::new(f(10), f(6), f(10)),
        FxVec3::new(f(10), f(0), f(10)),
        SurfaceTag::Rock,
    );

    let bvh = StaticBvh::build(&tris).expect("fuzz BVH");
    let mut dyn_hash = SpatialHash::with_defaults();
    let config = KccConfig::default();
    let mut state = KccState::at(FxVec3::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO));
    let mut rng = XorShift64(0xCAFE_BABE_F00D_0028);

    let mut seen_ground = false;
    let mut seen_ice = false;
    let mut seen_mud = false;

    for tick in 0..4_000u32 {
        // Oscillating moving step inside SpatialHash.
        dyn_hash.clear();
        let phase_mod = i32::try_from(tick % 120).expect("fits in i32");
        let tri_wave = if phase_mod < 60 {
            phase_mod - 30
        } else {
            90 - phase_mod
        };
        let step_x = Fixed::from_bits(tri_wave * 4_096); // oscillates in [-1.875, +1.875]
        let step_surface = match (tick / 200) % 3 {
            0 => SurfaceTag::Ground,
            1 => SurfaceTag::Ice,
            _ => SurfaceTag::Mud,
        };
        dyn_hash.insert(
            PoolHandle {
                index: 0,
                generation: 1,
            },
            Aabb::from_min_max(
                FxVec3::new(step_x, Fixed::ZERO, Fixed::from_int(-2)),
                FxVec3::new(
                    step_x.saturating_add(Fixed::from_int(2)),
                    Fixed::from_bits(19_661), // ~0.30 climbable moving step
                    Fixed::from_int(1),
                ),
            ),
            step_surface,
        );

        let bp = DualBroadphase::new(&bvh, &dyn_hash);

        // Rapid oscillating inputs interleaved with directed sweeps across surfaces & into crevice.
        let input = if tick % 2 == 0 && tick < 1_000 {
            // Rapid sign-flip oscillation toward the acute crevice.
            let sign: i16 = if (tick / 2) % 2 == 0 { 32_767 } else { -32_767 };
            InputSnapshot::new(0, sign, 32_767)
        } else if tick < 2_500 {
            // Sweep across .ground -> .ice -> .mud and back.
            let dir: i16 = if (tick / 250) % 2 == 0 {
                32_767
            } else {
                -32_767
            };
            InputSnapshot::new(0, dir, 0)
        } else {
            // Pseudo-random fuzz inputs with occasional jump/sprint.
            let mx = rng.next_i16();
            let mz = rng.next_i16();
            let mut buttons = 0u32;
            if rng.next_u64().is_multiple_of(31) {
                buttons |= InputSnapshot::BUTTON_JUMP;
            }
            if rng.next_u64().is_multiple_of(3) {
                buttons |= InputSnapshot::BUTTON_SPRINT;
            }
            InputSnapshot::new(buttons, mx, mz)
        };

        let report = step_kcc(&mut state, &config, &input, &bp);
        assert!(
            report.horizontal_slide_iters <= config.max_slide_iterations,
            "fuzz tick {tick}: horizontal_slide_iters {} > {}",
            report.horizontal_slide_iters,
            config.max_slide_iterations
        );
        assert!(
            report.vertical_slide_iters <= config.max_slide_iterations,
            "fuzz tick {tick}: vertical_slide_iters {} > {}",
            report.vertical_slide_iters,
            config.max_slide_iterations
        );

        // Enforce contact-vs-grip invariant on every single fuzz tick.
        if state.has_grip() {
            assert!(
                state.in_contact(),
                "has_grip without in_contact at tick {tick}"
            );
            assert!(
                state.contact_traction().to_bits() >= config.min_grip_traction.to_bits(),
                "has_grip with traction below threshold at tick {tick}"
            );
        }

        // Zero floor/wall tunneling.
        let p = state.position();
        assert!(
            p.x.saturating_abs() <= f(11)
                && p.z.saturating_abs() <= f(11)
                && p.y >= Fixed::from_bits(-16_384),
            "fuzz tick {tick}: tunneled out of arena at ({}, {}, {})",
            p.x.to_bits(),
            p.y.to_bits(),
            p.z.to_bits()
        );

        match state.contact_surface() {
            Some(SurfaceTag::Ground) => seen_ground = true,
            Some(SurfaceTag::Ice) => seen_ice = true,
            Some(SurfaceTag::Mud) => seen_mud = true,
            _ => {}
        }
    }

    assert!(seen_ground, "fuzz run never visited .ground");
    assert!(seen_ice, "fuzz run never visited .ice");
    assert!(seen_mud, "fuzz run never visited .mud");

    // Verify character is not stuck at end of fuzz run: applying a clear direction moves it.
    let bp = DualBroadphase::static_only(&bvh);
    let before = state.position();
    let escape = InputSnapshot::new(
        InputSnapshot::BUTTON_JUMP,
        if before.x > Fixed::ZERO {
            -32_767
        } else {
            32_767
        },
        if before.z > Fixed::ZERO {
            -32_767
        } else {
            32_767
        },
    );
    for _ in 0..15 {
        step_kcc(&mut state, &config, &escape, &bp);
    }
    let after = state.position();
    assert_ne!(
        (after.x, after.z),
        (before.x, before.z),
        "character stuck after fuzz run at ({}, {}, {})",
        before.x.to_bits(),
        before.y.to_bits(),
        before.z.to_bits()
    );
}
