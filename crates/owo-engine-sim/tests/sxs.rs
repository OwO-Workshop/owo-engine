//! Tier 1 (Unit), Tier 2 (Integration), and Tier 4 (Agent Fuzzing) tests for `PHYS-05`:
//! 4-wheel SxS swept-sphere suspension, Pacejka-lite biome tire LUT, `2WD / 4WD / DiffLock`
//! drivetrain, `PHYS-04` chassis integration, and read-only derived visual articulation.

use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, UnitFixed, WorldCoord, WorldVec3};
use owo_engine_sim::{
    DrivetrainMode, DualBroadphase, SimDriver, SimHeader, StaticBvh, SurfaceTag, SxsConfig,
    SxsInput, SxsState, Triangle, WHEEL_FL, WHEEL_FR, WHEEL_RL, WHEEL_RR, World,
    compute_anti_roll_forces, compute_drivetrain_torque_split, compute_suspension_force,
    pacejka_lite_curve, pacejka_lite_grip, step_sxs, tire_surface_profile,
};

fn flat_ground(surface: SurfaceTag) -> StaticBvh {
    let s = Fixed::from_int(128);
    let y = Fixed::ZERO;
    let tris = [
        Triangle::new(
            FxVec3::new(-s, y, -s),
            FxVec3::new(s, y, s),
            FxVec3::new(s, y, -s),
            surface,
        ),
        Triangle::new(
            FxVec3::new(-s, y, -s),
            FxVec3::new(-s, y, s),
            FxVec3::new(s, y, s),
            surface,
        ),
    ];
    StaticBvh::build(&tris).expect("build flat ground BVH")
}

// ============================================================================
// Tier 1 (Unit): Suspension, Bump Stops, Anti-Roll Bars, Drivetrain, Pacejka LUT
// ============================================================================

#[test]
fn tier1_suspension_spring_damper_and_bump_stop_clamping() {
    let cfg = SxsConfig::default();

    // Tensionless clamp: zero compression + extending velocity must clamp to 0 (never pulls ground).
    let f_tensionless = compute_suspension_force(Fixed::ZERO, Fixed::from_bits(4_096), &cfg);
    assert_eq!(f_tensionless, Fixed::ZERO);

    // Static compression at 0.20 m with zero velocity yields k * comp.
    let comp_eq = Fixed::from_bits(13_107);
    let f_static = compute_suspension_force(comp_eq, Fixed::ZERO, &cfg);
    assert!(f_static > Fixed::ZERO);
    // 4 wheels at static equilibrium should match chassis gravity (~524 raw bits).
    let total_static = f_static.to_bits() * 4;
    let grav = cfg.chassis.gravity.to_bits();
    assert!(
        (total_static - grav).abs() <= 8,
        "4 * f_static ({total_static}) should match gravity ({grav})"
    );

    // Compressing (vel < 0) adds positive damping force; extending (vel > 0) reduces it.
    let f_compressing = compute_suspension_force(comp_eq, Fixed::from_bits(-1_024), &cfg);
    let f_extending = compute_suspension_force(comp_eq, Fixed::from_bits(1_024), &cfg);
    assert!(f_compressing > f_static);
    assert!(f_extending < f_static);

    // Bump stop engages above bump_stop_start and rises sharply, but hard-clamps at max_suspension_force.
    let below_bump = compute_suspension_force(cfg.bump_stop_start, Fixed::ZERO, &cfg);
    let into_bump = compute_suspension_force(
        cfg.bump_stop_start.saturating_add(Fixed::from_bits(4_096)),
        Fixed::ZERO,
        &cfg,
    );
    assert!(into_bump > below_bump);

    let extreme = compute_suspension_force(Fixed::MAX, Fixed::MIN, &cfg);
    assert_eq!(extreme, cfg.max_suspension_force);
}

#[test]
fn tier1_anti_roll_bar_transfers_load_and_clamps() {
    let cfg = SxsConfig::default();

    // Symmetric compression => zero ARB transfer.
    let (arb_l0, arb_r0) = compute_anti_roll_forces(
        Fixed::from_bits(13_107),
        Fixed::from_bits(13_107),
        cfg.front_anti_roll,
        cfg.max_anti_roll_force,
    );
    assert_eq!(arb_l0, Fixed::ZERO);
    assert_eq!(arb_r0, Fixed::ZERO);

    // Left compressed more than right => positive restoring force on left, equal negative on right.
    let (arb_l, arb_r) = compute_anti_roll_forces(
        Fixed::from_bits(26_214),
        Fixed::from_bits(6_554),
        cfg.front_anti_roll,
        cfg.max_anti_roll_force,
    );
    assert!(arb_l > Fixed::ZERO);
    assert_eq!(arb_r, arb_l.saturating_neg());

    // Extreme compression difference clamps cleanly to +/- max_anti_roll_force without overflow.
    let (arb_clamped_l, arb_clamped_r) = compute_anti_roll_forces(
        Fixed::MAX,
        Fixed::ZERO,
        cfg.front_anti_roll,
        cfg.max_anti_roll_force,
    );
    assert_eq!(arb_clamped_l, cfg.max_anti_roll_force);
    assert_eq!(arb_clamped_r, cfg.max_anti_roll_force.saturating_neg());
}

#[test]
fn tier1_drivetrain_2wd_4wd_difflock_torque_split() {
    let torque = Fixed::from_bits(4_096);
    let zero_speeds = [Fixed::ZERO; 4];
    let all_grounded = [true; 4];

    // 2WD (RWD): front wheels receive zero torque; rear wheels split 50/50.
    let split_2wd =
        compute_drivetrain_torque_split(DrivetrainMode::TwoWd, torque, zero_speeds, all_grounded);
    assert_eq!(split_2wd[WHEEL_FL], Fixed::ZERO);
    assert_eq!(split_2wd[WHEEL_FR], Fixed::ZERO);
    assert_eq!(split_2wd[WHEEL_RL], Fixed::from_bits(2_048));
    assert_eq!(split_2wd[WHEEL_RR], Fixed::from_bits(2_048));

    // 4WD: all four wheels receive equal base share (25% each).
    let split_4wd =
        compute_drivetrain_torque_split(DrivetrainMode::FourWd, torque, zero_speeds, all_grounded);
    for w in split_4wd {
        assert_eq!(w, Fixed::from_bits(1_024));
    }

    // DiffLock with 2 wheels airborne transfers all torque to the 2 grounded wheels.
    let two_grounded = [true, false, false, true];
    let split_lock_air = compute_drivetrain_torque_split(
        DrivetrainMode::DiffLock,
        torque,
        zero_speeds,
        two_grounded,
    );
    assert_eq!(split_lock_air[WHEEL_FL], Fixed::from_bits(2_048));
    assert_eq!(split_lock_air[WHEEL_FR], Fixed::ZERO);
    assert_eq!(split_lock_air[WHEEL_RL], Fixed::ZERO);
    assert_eq!(split_lock_air[WHEEL_RR], Fixed::from_bits(2_048));

    // DiffLock with one wheel spinning fast transfers lock torque toward slower wheels.
    let uneven_speeds = [Fixed::from_int(2), Fixed::ZERO, Fixed::ZERO, Fixed::ZERO];
    let split_lock_spin = compute_drivetrain_torque_split(
        DrivetrainMode::DiffLock,
        torque,
        uneven_speeds,
        all_grounded,
    );
    assert!(
        split_lock_spin[WHEEL_FL] < split_lock_spin[WHEEL_FR],
        "DiffLock must reduce torque on overspinning wheel FL ({:?}) vs FR ({:?})",
        split_lock_spin[WHEEL_FL],
        split_lock_spin[WHEEL_FR]
    );
}

#[test]
fn tier1_pacejka_lite_biome_lut_monotonicity_and_ordering() {
    // Curve starts at 0, peaks at 1.0, and decays smoothly to a positive slide plateau.
    assert_eq!(pacejka_lite_curve(Fixed::ZERO), UnitFixed::ZERO);
    let mut peak = UnitFixed::ZERO;
    let mut peak_slip = Fixed::ZERO;
    for i in 1..=64 {
        let slip = Fixed::from_bits(i * 1_024);
        let val = pacejka_lite_curve(slip);
        assert!(val > UnitFixed::ZERO);
        if val > peak {
            peak = val;
            peak_slip = slip;
        }
    }
    assert_eq!(peak, UnitFixed::ONE);
    assert!(peak_slip > Fixed::ZERO && peak_slip < Fixed::HALF);

    let tail = pacejka_lite_curve(Fixed::ONE);
    assert!(tail < UnitFixed::ONE && tail > UnitFixed::HALF);
    // Saturates cleanly above 1.0 and handles negative slip symmetrically.
    assert_eq!(pacejka_lite_curve(Fixed::from_int(10)), tail);
    assert_eq!(
        pacejka_lite_curve(Fixed::from_bits(-16_384)),
        pacejka_lite_curve(Fixed::from_bits(16_384))
    );

    // Biome ordering: Rock > Ground > Wood > Sand > Snow > Mud > Ice.
    let order = [
        SurfaceTag::Rock,
        SurfaceTag::Ground,
        SurfaceTag::Wood,
        SurfaceTag::Sand,
        SurfaceTag::Snow,
        SurfaceTag::Mud,
        SurfaceTag::Ice,
    ];
    let test_slip = Fixed::from_bits(16_384); // 0.25
    for pair in order.windows(2) {
        let p_hi = tire_surface_profile(pair[0]);
        let p_lo = tire_surface_profile(pair[1]);
        assert!(
            p_hi.peak_grip > p_lo.peak_grip,
            "{:?} peak grip should exceed {:?}",
            pair[0],
            pair[1]
        );
        assert!(
            pacejka_lite_grip(pair[0], test_slip) > pacejka_lite_grip(pair[1], test_slip),
            "{:?} Pacejka grip should exceed {:?}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn tier1_static_sag_equilibrium_on_flat_ground() {
    let bvh = flat_ground(SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = SxsConfig::default();

    let mut state = SxsState::at(
        WorldVec3::new(
            WorldCoord::ZERO,
            WorldCoord::from_bits(85_197), // ~1.30 m above ground
            WorldCoord::ZERO,
        ),
        FxQuat::IDENTITY,
    );

    for _ in 0..300 {
        step_sxs(&mut state, &cfg, &SxsInput::ZERO, &bp);
    }

    // All 4 wheels grounded, equal compression, chassis settled and upright above hull bottom.
    for w in state.wheels {
        assert_eq!(w.grounded, 1, "wheel should be grounded at equilibrium");
        assert!(
            w.compression > 0 && w.compression < cfg.bump_stop_start.to_bits(),
            "static sag compression {} should sit in (0, bump_stop_start)",
            w.compression
        );
    }
    assert!(
        (state.wheels[WHEEL_FL].compression - state.wheels[WHEEL_FR].compression).abs() <= 4,
        "FL={} FR={} RL={} RR={} pos={:?} rot={:?}",
        state.wheels[WHEEL_FL].compression,
        state.wheels[WHEEL_FR].compression,
        state.wheels[WHEEL_RL].compression,
        state.wheels[WHEEL_RR].compression,
        state.chassis.position(),
        state.chassis.orientation(),
    );
    assert!((state.wheels[WHEEL_RL].compression - state.wheels[WHEEL_RR].compression).abs() <= 4);
    assert!(
        state.chassis.velocity().length() < Fixed::from_bits(256),
        "chassis should settle to rest: vel={:?}",
        state.chassis.velocity()
    );
    assert!(
        state.chassis.position().y.to_fixed_saturating() > Fixed::ONE,
        "chassis should ride on suspension above hull bottom"
    );
    assert!(
        !state.chassis.in_contact(),
        "hull should not bottom out at static sag"
    );
}

// ============================================================================
// Tier 2 (Integration): Chassis Dynamics + Read-Only Visual Articulation
// ============================================================================

#[test]
fn tier2_sxs_integrates_with_chassis_and_exposes_readonly_visual_articulation() {
    let bvh = flat_ground(SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = SxsConfig::default();

    let mut state = SxsState::at(
        WorldVec3::new(
            WorldCoord::ZERO,
            WorldCoord::from_bits(78_643), // ~1.20 m
            WorldCoord::ZERO,
        ),
        FxQuat::IDENTITY,
    );

    // Let suspension settle briefly.
    for _ in 0..60 {
        step_sxs(&mut state, &cfg, &SxsInput::ZERO, &bp);
    }

    // Apply throttle + steering in 4WD.
    let drive_input = SxsInput::new(
        Fixed::ONE,
        Fixed::ZERO,
        Fixed::HALF,
        DrivetrainMode::FourWd,
        false,
    );
    let mut last_report = None;
    for _ in 0..120 {
        last_report = Some(step_sxs(&mut state, &cfg, &drive_input, &bp));
    }
    let report = last_report.expect("stepped 120 ticks");
    assert_eq!(report.grounded_wheels, 4);
    assert!(
        state.chassis.position().z.to_fixed_saturating() > Fixed::from_int(2),
        "vehicle should accelerate forward along +Z: pos={:?}",
        state.chassis.position()
    );
    assert!(
        state
            .chassis
            .position()
            .x
            .to_fixed_saturating()
            .saturating_abs()
            > Fixed::HALF,
        "steering should produce lateral displacement: pos={:?}",
        state.chassis.position()
    );

    // Verify read-only visual articulation readout does not mutate sim state.
    let before = state;
    let readout = state.visual_readout();
    assert_eq!(state, before, "visual_readout must be strictly read-only");
    assert_eq!(readout, report.visual_readout);

    // Front wheels steer; rear wheels stay at zero yaw; all wheels accumulated spin & valid travel.
    assert_ne!(readout.wheels[WHEEL_FL].steer_yaw, Angle::ZERO);
    assert_ne!(readout.wheels[WHEEL_FR].steer_yaw, Angle::ZERO);
    assert_eq!(readout.wheels[WHEEL_RL].steer_yaw, Angle::ZERO);
    assert_eq!(readout.wheels[WHEEL_RR].steer_yaw, Angle::ZERO);
    for w in readout.wheels {
        assert_ne!(w.spin_angle, Angle::ZERO, "driven wheels must spin");
        assert!(
            w.hub_travel >= Fixed::ZERO && w.hub_travel <= cfg.rest_length,
            "hub_travel {:?} out of [0, rest_length]",
            w.hub_travel
        );
    }
}

#[test]
fn tier2_pod_world_embedding_and_sim_driver_determinism() {
    #[repr(C)]
    #[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
    struct SxsWorld {
        header: SimHeader,
        sxs: SxsState,
    }

    struct SxsWorldInput {
        bvh: StaticBvh,
        cfg: SxsConfig,
        ctrl: SxsInput,
    }

    impl World for SxsWorld {
        type Input = SxsWorldInput;
        fn header(&self) -> &SimHeader {
            &self.header
        }
        fn header_mut(&mut self) -> &mut SimHeader {
            &mut self.header
        }
        fn step(&mut self, input: &Self::Input) {
            self.header.tick_count += 1;
            let bp = DualBroadphase::static_only(&input.bvh);
            let _ = step_sxs(&mut self.sxs, &input.cfg, &input.ctrl, &bp);
        }
    }

    let run = || {
        let world = SxsWorld {
            header: SimHeader::new(0x5048_5953_0005_0001, [0x55; 32]),
            sxs: SxsState::at(
                WorldVec3::new(
                    WorldCoord::ZERO,
                    WorldCoord::from_bits(78_643),
                    WorldCoord::ZERO,
                ),
                FxQuat::IDENTITY,
            ),
        };
        let input = SxsWorldInput {
            bvh: flat_ground(SurfaceTag::Rock),
            cfg: SxsConfig::default(),
            ctrl: SxsInput::new(
                Fixed::ONE,
                Fixed::ZERO,
                Fixed::from_bits(-16_384),
                DrivetrainMode::DiffLock,
                false,
            ),
        };
        let mut driver = SimDriver::new(world, input).expect("init SimDriver");
        let mut receipt = None;
        for _ in 0..90 {
            receipt = Some(driver.tick());
        }
        (receipt.expect("ran").chain_hash, driver.world().sxs)
    };

    let (h1, s1) = run();
    let (h2, s2) = run();
    assert_eq!(h1, h2);
    assert_eq!(s1, s2);
}

// ============================================================================
// Tier 4 (Agent Fuzzing): Rapid Drivetrain Toggling, Full-Lock Peak Speed, Violent Impacts
// ============================================================================

#[test]
fn tier4_fuzz_rapid_drivetrain_toggle_full_lock_and_violent_impacts() {
    let mut tris = Vec::new();
    let s = Fixed::from_int(128);
    // Floor + jagged rock ridges + steep walls to trigger violent suspension/hull impacts.
    tris.push(Triangle::new(
        FxVec3::new(-s, Fixed::ZERO, -s),
        FxVec3::new(s, Fixed::ZERO, s),
        FxVec3::new(s, Fixed::ZERO, -s),
        SurfaceTag::Ground,
    ));
    tris.push(Triangle::new(
        FxVec3::new(-s, Fixed::ZERO, -s),
        FxVec3::new(-s, Fixed::ZERO, s),
        FxVec3::new(s, Fixed::ZERO, s),
        SurfaceTag::Ground,
    ));
    for i in 0i16..6 {
        let z0 = Fixed::from_int(8 + i * 10);
        let z1 = Fixed::from_int(11 + i * 10);
        let z2 = Fixed::from_int(14 + i * 10);
        let h = Fixed::from_bits(45_875 + i32::from(i) * 8_192);
        let w = Fixed::from_int(24);
        let surf = if i % 2 == 0 {
            SurfaceTag::Rock
        } else {
            SurfaceTag::Ice
        };
        tris.push(Triangle::new(
            FxVec3::new(-w, Fixed::ZERO, z0),
            FxVec3::new(w, Fixed::ZERO, z0),
            FxVec3::new(w, h, z1),
            surf,
        ));
        tris.push(Triangle::new(
            FxVec3::new(-w, Fixed::ZERO, z0),
            FxVec3::new(w, h, z1),
            FxVec3::new(-w, h, z1),
            surf,
        ));
        tris.push(Triangle::new(
            FxVec3::new(-w, h, z1),
            FxVec3::new(w, h, z1),
            FxVec3::new(w, Fixed::ZERO, z2),
            surf,
        ));
        tris.push(Triangle::new(
            FxVec3::new(-w, h, z1),
            FxVec3::new(w, Fixed::ZERO, z2),
            FxVec3::new(-w, Fixed::ZERO, z2),
            surf,
        ));
    }
    let bvh = StaticBvh::build(&tris).expect("build fuzz terrain BVH");
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = SxsConfig::default();

    // Deterministic xorshift64 fuzz loop over 12 scenarios x 200 ticks = 2,400 stress ticks.
    let mut rng: u64 = 0x5048_5953_0005_F022;
    let mut next_u64 = || -> u64 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for scenario in 0..12 {
        let mut state = SxsState::at(
            WorldVec3::new(
                WorldCoord::from_int((scenario % 3) - 1),
                WorldCoord::from_int(2 + (scenario % 4) * 3), // drops up to 11 m
                WorldCoord::from_int(scenario * 2),
            ),
            FxQuat::IDENTITY,
        );
        // Launch at peak chassis speed into terrain with full-lock steering.
        state.chassis.set_velocity(FxVec3::new(
            Fixed::ZERO,
            Fixed::from_bits(-32_768),
            cfg.chassis.max_linear_speed,
        ));

        for tick in 0..200 {
            let r = next_u64();
            let mode = match (tick + (r as usize)) % 3 {
                0 => DrivetrainMode::TwoWd,
                1 => DrivetrainMode::FourWd,
                _ => DrivetrainMode::DiffLock,
            };
            let steer = if (r & 1) == 0 {
                Fixed::ONE
            } else {
                Fixed::ONE.saturating_neg()
            };
            let throttle = if (r & 2) == 0 {
                Fixed::ONE
            } else {
                Fixed::ONE.saturating_neg()
            };
            let brake = if (r & 4) == 0 {
                Fixed::ONE
            } else {
                Fixed::ZERO
            };
            let handbrake = (r & 8) != 0;

            let input = SxsInput::new(throttle, brake, steer, mode, handbrake);
            let report = step_sxs(&mut state, &cfg, &input, &bp);

            // Invariant 1: Unit quaternion norm stays bounded.
            let norm_err =
                (state.chassis.orientation().norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
            assert!(
                norm_err <= 128,
                "scenario {scenario} tick {tick}: quaternion norm drift {norm_err}"
            );

            // Invariant 2: No floor tunneling.
            assert!(
                state.chassis.position().y.to_fixed_saturating() > Fixed::from_int(-1),
                "scenario {scenario} tick {tick}: chassis tunneled below floor: {:?}",
                state.chassis.position()
            );

            // Invariant 3: Suspension normal loads strictly in [0, max_suspension_force].
            for (wi, w) in state.wheels.iter().enumerate() {
                assert!(
                    w.normal_load >= 0 && w.normal_load <= cfg.max_suspension_force.to_bits(),
                    "scenario {scenario} tick {tick} wheel {wi}: normal_load {} out of bounds",
                    w.normal_load
                );
                assert!(
                    w.hub_travel >= 0 && w.hub_travel <= cfg.rest_length.to_bits(),
                    "scenario {scenario} tick {tick} wheel {wi}: hub_travel {} out of bounds",
                    w.hub_travel
                );
            }

            // Invariant 4: Velocities bounded by chassis ceilings (no Fixed overflow/explosion).
            assert!(
                state.chassis.velocity().length()
                    <= cfg
                        .chassis
                        .max_linear_speed
                        .saturating_add(Fixed::from_bits(64)),
                "scenario {scenario} tick {tick}: linear velocity blew up: {:?}",
                state.chassis.velocity()
            );
            assert!(
                state.chassis.angular_velocity().length()
                    <= cfg
                        .chassis
                        .max_angular_speed
                        .saturating_add(Fixed::from_bits(64)),
                "scenario {scenario} tick {tick}: angular velocity blew up: {:?}",
                state.chassis.angular_velocity()
            );
            assert!(report.grounded_wheels <= 4);
        }
    }
}
