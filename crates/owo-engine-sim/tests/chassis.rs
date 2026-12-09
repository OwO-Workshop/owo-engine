//! Tier 1 (Unit), Tier 2 (Integration), and Tier 4 (Agent Fuzzing) tests for `PHYS-04`:
//! Single-rigid-body chassis dynamics & hull rollover depenetration.

use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, UnitFixed, WorldCoord, WorldVec3};
use owo_engine_sim::{
    ChassisConfig, ChassisHull, ChassisState, ChassisWrench, DualBroadphase, HullSphere,
    MAX_DEPENETRATION_ITERS, StaticBvh, SurfaceTag, Triangle, apply_world_inv_inertia,
    compute_gyroscopic_delta, integrate_orientation, step_chassis, step_chassis_with_origin,
};

fn fx(num: i16, den: i16) -> Fixed {
    Fixed::from_int(num) / Fixed::from_int(den)
}

fn flat_floor_bvh(y: Fixed, half_size: Fixed, surface: SurfaceTag) -> StaticBvh {
    let a = FxVec3::new(-half_size, y, -half_size);
    let b = FxVec3::new(half_size, y, -half_size);
    let c = FxVec3::new(half_size, y, half_size);
    let d = FxVec3::new(-half_size, y, half_size);
    StaticBvh::build(&[
        Triangle::new(a, c, b, surface),
        Triangle::new(a, d, c, surface),
    ])
    .expect("build flat floor BVH")
}

fn wedge_corridor_bvh(floor_y: Fixed, ceiling_y: Fixed, half_width: Fixed) -> StaticBvh {
    let s = Fixed::from_int(32);
    let tris = [
        // Floor (normal +Y)
        Triangle::new(
            FxVec3::new(-s, floor_y, -s),
            FxVec3::new(s, floor_y, s),
            FxVec3::new(s, floor_y, -s),
            SurfaceTag::Rock,
        ),
        Triangle::new(
            FxVec3::new(-s, floor_y, -s),
            FxVec3::new(-s, floor_y, s),
            FxVec3::new(s, floor_y, s),
            SurfaceTag::Rock,
        ),
        // Ceiling (normal -Y)
        Triangle::new(
            FxVec3::new(-s, ceiling_y, -s),
            FxVec3::new(s, ceiling_y, -s),
            FxVec3::new(s, ceiling_y, s),
            SurfaceTag::Rock,
        ),
        Triangle::new(
            FxVec3::new(-s, ceiling_y, -s),
            FxVec3::new(s, ceiling_y, s),
            FxVec3::new(-s, ceiling_y, s),
            SurfaceTag::Rock,
        ),
        // Left wall at x = -half_width
        Triangle::new(
            FxVec3::new(-half_width, floor_y, -s),
            FxVec3::new(-half_width, ceiling_y, -s),
            FxVec3::new(-half_width, ceiling_y, s),
            SurfaceTag::Rock,
        ),
        Triangle::new(
            FxVec3::new(-half_width, floor_y, -s),
            FxVec3::new(-half_width, ceiling_y, s),
            FxVec3::new(-half_width, floor_y, s),
            SurfaceTag::Rock,
        ),
        // Right wall at x = +half_width
        Triangle::new(
            FxVec3::new(half_width, floor_y, -s),
            FxVec3::new(half_width, ceiling_y, s),
            FxVec3::new(half_width, ceiling_y, -s),
            SurfaceTag::Rock,
        ),
        Triangle::new(
            FxVec3::new(half_width, floor_y, -s),
            FxVec3::new(half_width, floor_y, s),
            FxVec3::new(half_width, ceiling_y, s),
            SurfaceTag::Rock,
        ),
    ];
    StaticBvh::build(&tris).expect("build wedge corridor BVH")
}

// -----------------------------------------------------------------------------
// Tier 1 (Unit): Energy-damping stability, gyroscopic bounds, diagonal inverse
// inertia, and inverted-rollover depenetration
// -----------------------------------------------------------------------------

#[test]
fn unit_energy_damping_monotonically_decays_to_zero() {
    let empty_bvh = StaticBvh::empty();
    let bp = DualBroadphase::static_only(&empty_bvh);
    let cfg = ChassisConfig {
        gravity: Fixed::ZERO,
        ..Default::default()
    };

    let mut state = ChassisState::at(WorldVec3::ZERO, FxQuat::IDENTITY);
    state.set_velocity(FxVec3::new(fx(3, 5), fx(-2, 5), fx(1, 2)));
    state.set_angular_velocity(FxVec3::new(fx(1, 4), fx(-1, 5), fx(3, 10)));

    let mut prev_energy = state.kinetic_energy_scaled(&cfg);
    assert!(prev_energy > 0, "initial kinetic energy must be positive");

    for tick in 0..600 {
        step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
        let energy = state.kinetic_energy_scaled(&cfg);
        assert!(
            energy <= prev_energy,
            "kinetic energy increased at tick {tick}: {energy} > {prev_energy}"
        );
        prev_energy = energy;
    }

    assert!(
        state.velocity().length() < fx(1, 16),
        "linear velocity should decay near zero, got {:?}",
        state.velocity()
    );
    assert!(
        state.angular_velocity().length() < fx(1, 16),
        "angular velocity should decay near zero, got {:?}",
        state.angular_velocity()
    );
}

#[test]
fn unit_gyroscopic_torque_is_bounded_and_energy_stable() {
    let empty_bvh = StaticBvh::empty();
    let bp = DualBroadphase::static_only(&empty_bvh);
    let cfg = ChassisConfig {
        gravity: Fixed::ZERO,
        linear_damping: UnitFixed::ZERO,
        angular_damping: UnitFixed::ZERO,
        inv_inertia_local: FxVec3::new(fx(1, 1), fx(2, 5), fx(3, 2)), // asymmetric Ix != Iy != Iz
        max_gyro_accel: fx(1, 16),
        ..Default::default()
    };

    // 1. Direct gyroscopic delta is strictly bounded by max_gyro_accel even for huge omega.
    let huge_omega = FxVec3::new(
        Fixed::from_int(50),
        Fixed::from_int(-40),
        Fixed::from_int(30),
    );
    let delta = compute_gyroscopic_delta(
        FxQuat::IDENTITY,
        huge_omega,
        cfg.inv_inertia_local,
        cfg.max_gyro_accel,
    );
    assert!(
        delta.length() <= cfg.max_gyro_accel.saturating_add(Fixed::from_bits(2)),
        "gyroscopic delta {:?} (len {:?}) exceeded max_gyro_accel {:?}",
        delta,
        delta.length(),
        cfg.max_gyro_accel
    );

    // 2. Principal-axis spin produces zero gyroscopic torque.
    let single_axis = compute_gyroscopic_delta(
        FxQuat::IDENTITY,
        FxVec3::new(Fixed::ZERO, Fixed::ONE, Fixed::ZERO),
        cfg.inv_inertia_local,
        cfg.max_gyro_accel,
    );
    assert_eq!(
        single_axis,
        FxVec3::ZERO,
        "principal-axis spin must have zero gyro delta"
    );

    // 3. Symmetric body (Ix == Iy == Iz) produces zero gyroscopic torque.
    let sym_delta = compute_gyroscopic_delta(
        FxQuat::IDENTITY,
        FxVec3::new(fx(1, 2), fx(1, 3), fx(1, 4)),
        FxVec3::splat(Fixed::ONE),
        cfg.max_gyro_accel,
    );
    assert_eq!(
        sym_delta,
        FxVec3::ZERO,
        "spherical inertia must have zero gyro delta"
    );

    // 4. Undamped off-axis free tumble must never explode rotational kinetic energy.
    let mut state = ChassisState::at(WorldVec3::ZERO, FxQuat::IDENTITY);
    state.set_angular_velocity(FxVec3::new(fx(1, 4), fx(3, 10), fx(-1, 5)));
    let initial_energy = state.kinetic_energy_scaled(&cfg);
    assert!(initial_energy > 0);

    for tick in 0..300 {
        let report = step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
        assert!(
            report.gyro_delta_mag <= cfg.max_gyro_accel.saturating_add(Fixed::from_bits(2)),
            "tick {tick}: gyro_delta_mag {:?} exceeded cap {:?}",
            report.gyro_delta_mag,
            cfg.max_gyro_accel
        );
        let energy = state.kinetic_energy_scaled(&cfg);
        assert!(
            energy <= initial_energy,
            "tick {tick}: undamped gyroscopic spin injected energy ({energy} > {initial_energy})"
        );
    }
}

#[test]
fn unit_constant_diagonal_local_inverse_inertia_transforms_without_matrix_inversion() {
    let inv_i =
        ChassisConfig::box_inv_inertia(Fixed::ONE, FxVec3::new(Fixed::ONE, fx(7, 10), fx(7, 4)));
    assert!(inv_i.x > Fixed::ZERO && inv_i.y > Fixed::ZERO && inv_i.z > Fixed::ZERO);
    // Longest axis is Z (half-extent 1.75), shortest is Y (0.7) -> Ix, Iz, Iy ordering:
    // Ix ~ 1/(hy^2+hz^2), Iy ~ 1/(hx^2+hz^2), Iz ~ 1/(hx^2+hy^2) => Iz > Ix > Iy.
    assert!(
        inv_i.z > inv_i.x && inv_i.x > inv_i.y,
        "unexpected box inertia ordering: {inv_i:?}"
    );

    // At identity orientation, apply_world_inv_inertia matches exact diagonal scaling.
    let v = FxVec3::new(Fixed::from_int(2), Fixed::from_int(-3), Fixed::from_int(4));
    let out_id = apply_world_inv_inertia(FxQuat::IDENTITY, inv_i, v);
    assert_eq!(out_id.x, v.x.saturating_mul(inv_i.x));
    assert_eq!(out_id.y, v.y.saturating_mul(inv_i.y));
    assert_eq!(out_id.z, v.z.saturating_mul(inv_i.z));

    // At 90-degree yaw (around Y), world X maps to local +Z (or -Z) and world Z maps to local -X (+X),
    // so applying torque along world X scales by inv_i.z instead of inv_i.x.
    let q_yaw90 = FxQuat::from_rotation_y(Angle::QUARTER_TURN);
    let out_yaw90 = apply_world_inv_inertia(q_yaw90, inv_i, FxVec3::X);
    let diff = (out_yaw90.x - inv_i.z).saturating_abs();
    assert!(
        diff <= Fixed::from_bits(8),
        "90-deg yaw world-X inv inertia should equal inv_i.z ({:?}), got {:?}",
        inv_i.z,
        out_yaw90
    );
    assert!(out_yaw90.y.saturating_abs() <= Fixed::from_bits(8));
    assert!(out_yaw90.z.saturating_abs() <= Fixed::from_bits(8));
}

#[test]
fn unit_inverted_rollover_depenetration_lifts_chassis_cleanly() {
    let bvh = flat_floor_bvh(Fixed::ZERO, Fixed::from_int(32), SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = ChassisConfig::default();

    // Roll 180 degrees around Z so the chassis roof is facing down (-Y), and embed it into y = 0.
    let q_inverted = FxQuat::from_rotation_z(Angle::HALF_TURN);
    let mut state = ChassisState::at(
        WorldVec3::new(
            WorldCoord::ZERO,
            WorldCoord::from_fixed(fx(2, 5)),
            WorldCoord::ZERO,
        ),
        q_inverted,
    );

    let report = step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
    assert!(
        report.is_inverted,
        "180-deg rolled chassis must report inverted"
    );
    assert!(state.is_inverted(), "state must record FLAG_INVERTED");
    assert!(
        report.depenetrated,
        "embedded inverted chassis must depenetrate"
    );
    assert!(
        report.contact_count > 0,
        "inverted roof spheres must register floor contacts"
    );

    // Step several ticks so chassis settles cleanly on its roof without sinking below y = 0.
    for _ in 0..60 {
        step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
    }

    let pos_y = state.position().y.to_fixed_saturating();
    assert!(
        pos_y >= fx(65, 100),
        "inverted chassis roof (half-height ~0.70) must rest above floor, got y={pos_y:?}"
    );
    assert!(
        state.is_inverted(),
        "chassis resting on roof should remain inverted"
    );
    assert!(
        state.in_contact(),
        "chassis resting on roof must remain in contact"
    );
}

// -----------------------------------------------------------------------------
// Tier 2 (Integration): PHYS-02 StaticBvh impulses & CORE-02 I2F30 quat renorm
// -----------------------------------------------------------------------------

#[test]
fn integration_static_bvh_impulses_and_i2f30_quaternion_renormalization() {
    let bvh = flat_floor_bvh(Fixed::ZERO, Fixed::from_int(64), SurfaceTag::Rock);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = ChassisConfig::default();

    // Drop chassis tilted at 35 degrees with forward velocity and spin onto StaticBvh floor.
    let q_init = FxQuat::from_rotation_x(Angle::from_bits(0x1900_0000))
        * FxQuat::from_rotation_z(Angle::from_bits(0x1400_0000));
    let mut state = ChassisState::at(
        WorldVec3::new(WorldCoord::ZERO, WorldCoord::from_int(4), WorldCoord::ZERO),
        q_init,
    );
    state.set_velocity(FxVec3::new(fx(1, 5), Fixed::ZERO, fx(1, 4)));
    state.set_angular_velocity(FxVec3::new(fx(1, 10), fx(1, 12), fx(-1, 8)));

    let mut saw_contact = false;
    for tick in 0..300 {
        let report = step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
        if report.contact_count > 0 {
            saw_contact = true;
        }

        // Verify I2F30 quaternion stays tightly normalized on every single tick.
        let q = state.orientation();
        let norm_err = (q.norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
        assert!(
            norm_err <= 64,
            "tick {tick}: I2F30 quaternion norm_sq drifted ({:?}, err={norm_err})",
            q.norm_sq()
        );

        // Verify hull never tunnels below floor.
        let pos_y = state.position().y.to_fixed_saturating();
        assert!(
            pos_y > Fixed::ZERO,
            "tick {tick}: chassis tunneled through StaticBvh floor (y={pos_y:?})"
        );
    }

    assert!(saw_contact, "dropped chassis must impact StaticBvh floor");
    assert!(
        state.velocity().length() < fx(1, 16) && state.angular_velocity().length() < fx(1, 16),
        "chassis should settle after tumbling, vel={:?}, ang_vel={:?}",
        state.velocity(),
        state.angular_velocity()
    );
}

#[test]
fn integration_large_world_i48f16_position_rebases_cleanly() {
    let bvh = flat_floor_bvh(Fixed::ZERO, Fixed::from_int(32), SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = ChassisConfig::default();

    // Place both BVH origin and chassis at 1,000,000 units away (far beyond I16F16 max 32767!).
    let origin = WorldVec3::from_ints(1_000_000, 500_000, -1_000_000);
    let mut state = ChassisState::at(
        origin.saturating_add(WorldVec3::from_ints(0, 3, 0)),
        FxQuat::IDENTITY,
    );

    let mut landed = false;
    for _ in 0..180 {
        let rep = step_chassis_with_origin(&mut state, &cfg, &ChassisWrench::ZERO, &bp, origin);
        if rep.contact_count > 0 {
            landed = true;
        }
    }
    assert!(
        landed,
        "chassis at I48F16 1M offset must collide with rebased StaticBvh"
    );
    let local_y = state.position().y.rebase_to_fixed(origin.y);
    assert!(
        local_y >= fx(65, 100) && local_y <= Fixed::ONE,
        "rebased chassis must rest on floor at y~0.70, got local_y={local_y:?}"
    );
}

#[test]
fn unit_integrate_orientation_handles_large_angular_velocity() {
    let q = integrate_orientation(
        FxQuat::IDENTITY,
        FxVec3::new(
            Fixed::from_int(100),
            Fixed::from_int(-200),
            Fixed::from_int(150),
        ),
    );
    let norm_err = (q.norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
    assert!(
        norm_err <= 64,
        "extreme omega integration lost unit norm: err={norm_err}"
    );
}

#[test]
fn unit_single_sphere_contact_lever_arm_induces_rolling_friction_torque() {
    let bvh = flat_floor_bvh(Fixed::ZERO, Fixed::from_int(32), SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = ChassisConfig {
        hull: ChassisHull::new(&[HullSphere::new(FxVec3::ZERO, Fixed::HALF)]),
        inv_inertia_local: FxVec3::splat(Fixed::ONE),
        linear_damping: UnitFixed::ZERO,
        angular_damping: UnitFixed::ZERO,
        ..Default::default()
    };

    // Centered single sphere sliding along +X while descending onto y = 0 floor.
    let mut state = ChassisState::at(
        WorldVec3::new(
            WorldCoord::ZERO,
            WorldCoord::from_fixed(fx(1, 2)),
            WorldCoord::ZERO,
        ),
        FxQuat::IDENTITY,
    );
    state.set_velocity(FxVec3::new(fx(1, 4), fx(-1, 8), Fixed::ZERO));

    let rep = step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
    assert!(rep.contact_count > 0);
    // Friction opposes +X at bottom of sphere (lever_arm = (0, -0.5, 0)), inducing negative Z spin
    // (rolling forward along +X: r × J_t = (0, -0.5, 0) × (-Jt, 0, 0) = (0, 0, -0.5*Jt)).
    assert!(
        state.angular_velocity().z < Fixed::ZERO,
        "surface lever arm must induce forward rolling torque (-Z), got {:?}",
        state.angular_velocity()
    );
}

#[test]
fn unit_slow_angular_velocity_gyro_does_not_underflow_to_zero() {
    let empty_bvh = StaticBvh::empty();
    let bp = DualBroadphase::static_only(&empty_bvh);
    let cfg = ChassisConfig {
        gravity: Fixed::ZERO,
        linear_damping: UnitFixed::ZERO,
        angular_damping: UnitFixed::ZERO,
        inv_inertia_local: FxVec3::new(fx(1, 1), fx(2, 5), fx(3, 2)),
        ..Default::default()
    };

    // Sub-1/64 rad/tick angular velocity (1020 raw bits < 1024).
    let mut state = ChassisState::at(WorldVec3::ZERO, FxQuat::IDENTITY);
    state.set_angular_velocity(FxVec3::new(
        Fixed::from_bits(1_020),
        Fixed::from_bits(1_020),
        Fixed::from_bits(1_020),
    ));

    step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
    assert!(
        state.angular_velocity().length() > Fixed::from_bits(1_000),
        "slow angular velocity must not be wiped by gyro energy guard: {:?}",
        state.angular_velocity()
    );
}

#[test]
fn unit_embedded_sphere_moving_outward_does_not_overshoot_depenetration() {
    let bvh = flat_floor_bvh(Fixed::ZERO, Fixed::from_int(32), SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = ChassisConfig {
        gravity: Fixed::ZERO,
        linear_damping: UnitFixed::ZERO,
        angular_damping: UnitFixed::ZERO,
        skin_width: Fixed::ZERO,
        hull: ChassisHull::new(&[HullSphere::new(FxVec3::ZERO, Fixed::HALF)]),
        ..Default::default()
    };

    // Sphere radius 0.50 starts at y = 0.30 (embedded by 0.20) and moves upward by +0.15 -> y = 0.45.
    // Remaining penetration at y = 0.45 is only 0.05, so final y must be 0.50 (not 0.65).
    let mut state = ChassisState::at(
        WorldVec3::new(
            WorldCoord::ZERO,
            WorldCoord::from_fixed(fx(3, 10)),
            WorldCoord::ZERO,
        ),
        FxQuat::IDENTITY,
    );
    state.set_velocity(FxVec3::new(Fixed::ZERO, fx(3, 20), Fixed::ZERO));

    step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
    let y = state.position().y.to_fixed_saturating();
    assert!(
        (y - Fixed::HALF).saturating_abs() <= Fixed::from_bits(32),
        "embedded sphere moving outward overshot surface: expected ~0.50, got {y:?}"
    );
}

#[test]
fn unit_immovable_chassis_is_not_translated_by_depenetration() {
    let bvh = flat_floor_bvh(Fixed::ZERO, Fixed::from_int(32), SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = ChassisConfig {
        inv_mass: Fixed::ZERO,
        inv_inertia_local: FxVec3::ZERO,
        ..Default::default()
    };

    let start = WorldVec3::new(
        WorldCoord::ZERO,
        WorldCoord::from_fixed(fx(2, 10)),
        WorldCoord::ZERO,
    );
    let mut state = ChassisState::at(start, FxQuat::IDENTITY);
    let rep = step_chassis(&mut state, &cfg, &ChassisWrench::ZERO, &bp);
    assert!(
        rep.contact_count > 0,
        "immovable chassis still reports hull contact"
    );
    assert!(!rep.depenetrated, "immovable chassis must not depenetrate");
    assert_eq!(
        state.position(),
        start,
        "immovable chassis position must not change"
    );
}

// -----------------------------------------------------------------------------
// Tier 4 (Agent Fuzzing): Extreme velocities & wedged hull collisions
// -----------------------------------------------------------------------------

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range_fixed(&mut self, max_abs_bits: i32) -> Fixed {
        let span = (i64::from(max_abs_bits) * 2) + 1;
        let r = (self.next_u64() % span.cast_unsigned()).cast_signed();
        Fixed::from_bits((r - i64::from(max_abs_bits)) as i32)
    }
}

#[test]
fn fuzz_extreme_velocities_and_wedged_hull_zero_explosion_or_panic() {
    let wedge_bvh = wedge_corridor_bvh(Fixed::ZERO, fx(9, 10), fx(8, 10));
    let bp = DualBroadphase::static_only(&wedge_bvh);
    let cfg = ChassisConfig::default();

    let mut rng = SplitMix64(0x5048_5953_0004_F022);

    // 1. Fuzz 64 extreme velocity + extreme angular velocity launches into the wedged corridor.
    for case in 0..64 {
        let q = FxQuat::from_xyzw_normalized(
            UnitFixed::from_bits((rng.next_u64() as i32) >> 1),
            UnitFixed::from_bits((rng.next_u64() as i32) >> 1),
            UnitFixed::from_bits((rng.next_u64() as i32) >> 1),
            UnitFixed::from_bits((rng.next_u64() as i32) >> 1),
        );
        // Spawn wedged inside the tight corridor (height 0.9 < chassis 1.4, width 1.6 < chassis 2.0).
        let mut state = ChassisState::at(
            WorldVec3::new(
                WorldCoord::from_fixed(rng.range_fixed(Fixed::HALF.to_bits())),
                WorldCoord::from_fixed(fx(45, 100)),
                WorldCoord::from_fixed(rng.range_fixed(Fixed::from_int(4).to_bits())),
            ),
            q,
        );
        // Extreme initial velocities (up to ±16000 in I16F16, way beyond max_linear_speed).
        state.set_velocity(FxVec3::new(
            rng.range_fixed(1_000_000_000),
            rng.range_fixed(1_000_000_000),
            rng.range_fixed(1_000_000_000),
        ));
        state.set_angular_velocity(FxVec3::new(
            rng.range_fixed(1_000_000_000),
            rng.range_fixed(1_000_000_000),
            rng.range_fixed(1_000_000_000),
        ));

        let max_total_depen = cfg
            .max_depenetration_per_iter
            .saturating_mul(Fixed::from_int(i16::from(MAX_DEPENETRATION_ITERS)))
            .saturating_add(Fixed::from_bits(16));

        for tick in 0..24 {
            let wrench = ChassisWrench::new(
                FxVec3::new(
                    rng.range_fixed(1_000_000),
                    rng.range_fixed(1_000_000),
                    rng.range_fixed(1_000_000),
                ),
                FxVec3::new(
                    rng.range_fixed(1_000_000),
                    rng.range_fixed(1_000_000),
                    rng.range_fixed(1_000_000),
                ),
            );
            let report = step_chassis(&mut state, &cfg, &wrench, &bp);

            assert!(
                report.depenetration_iters <= MAX_DEPENETRATION_ITERS,
                "case {case} tick {tick}: exceeded MAX_DEPENETRATION_ITERS"
            );
            assert!(
                report.total_depenetration <= max_total_depen,
                "case {case} tick {tick}: unbounded depenetration {:?} > {:?}",
                report.total_depenetration,
                max_total_depen
            );
            assert!(
                state.velocity().length()
                    <= cfg.max_linear_speed.saturating_add(Fixed::from_bits(4)),
                "case {case} tick {tick}: linear velocity exploded: {:?}",
                state.velocity()
            );
            assert!(
                state.angular_velocity().length()
                    <= cfg.max_angular_speed.saturating_add(Fixed::from_bits(4)),
                "case {case} tick {tick}: angular velocity exploded: {:?}",
                state.angular_velocity()
            );
            let norm_err =
                (state.orientation().norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
            assert!(
                norm_err <= 64,
                "case {case} tick {tick}: orientation lost unit norm: err={norm_err}"
            );
        }
    }

    // 2. Verify zero energy explosion under repeated wedged ticks with zero external wrench.
    let mut wedged = ChassisState::at(
        WorldVec3::new(
            WorldCoord::ZERO,
            WorldCoord::from_fixed(fx(45, 100)),
            WorldCoord::ZERO,
        ),
        FxQuat::from_rotation_z(Angle::from_bits(0x3000_0000)),
    );
    let mut cfg_no_grav = cfg;
    cfg_no_grav.gravity = Fixed::ZERO;
    for tick in 0..40 {
        step_chassis(&mut wedged, &cfg_no_grav, &ChassisWrench::ZERO, &bp);
        assert_eq!(
            wedged.kinetic_energy_scaled(&cfg_no_grav),
            0,
            "tick {tick}: wedged depenetration must never inject kinetic energy"
        );
    }

    // 3. Degenerate configs (zero inv_mass, zero inertia, empty hull) never panic.
    let degenerate_cfg = ChassisConfig {
        inv_mass: Fixed::ZERO,
        inv_inertia_local: FxVec3::ZERO,
        hull: ChassisHull::new(&[]),
        ..Default::default()
    };
    let mut deg_state = ChassisState::at(WorldVec3::ZERO, FxQuat::IDENTITY);
    let rep = step_chassis(&mut deg_state, &degenerate_cfg, &ChassisWrench::ZERO, &bp);
    assert_eq!(rep.contact_count, 0);

    // Custom single-sphere hull also works cleanly.
    let single_cfg = ChassisConfig {
        hull: ChassisHull::new(&[HullSphere::new(FxVec3::ZERO, Fixed::HALF)]),
        ..Default::default()
    };
    let mut single_state = ChassisState::at(WorldVec3::ZERO, FxQuat::IDENTITY);
    let _ = step_chassis(&mut single_state, &single_cfg, &ChassisWrench::ZERO, &bp);
}
