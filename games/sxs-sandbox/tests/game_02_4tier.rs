//! 4-tier verification tests (`RULE-030`) for `GAME-02` (`#[repr(C)] SxsWorld`,
//! read-only visual suspension articulation, and fire-and-forget `sfxr` audio events).

use std::sync::Arc;

use owo_engine_math::{Angle, Fixed, FxQuat, WorldCoord, WorldVec3};
use owo_engine_sim::{
    DrivetrainMode, DualBroadphase, SimDriver, Snapshot, SnapshotRing, SurfaceTag, SxsConfig,
    WHEEL_COUNT, WHEEL_FL, WHEEL_FR, WHEEL_RL, WHEEL_RR, WheelState, World,
};
use sxs_sandbox::{
    ArmKind, ENGINE_CHANNEL_INDEX, SxsArticulation, SxsAudioKind, SxsAudioTracker, SxsChassis,
    SxsCourseInput, SxsCourseWorld, SxsInput, SxsWorld, build_flat_ground_bvh,
    build_washboard_course,
};

const WASHBOARD_SEED: u64 = 0x5358_5330_0002_0037;
const WASHBOARD_MAP_HASH: [u8; 32] = [0x37; 32];

fn washboard_input_for_tick(tick: u64) -> SxsInput {
    let steer = match (tick / 35) % 4 {
        0 => 0,
        1 => 220,
        2 => 0,
        _ => -220,
    };
    SxsInput {
        throttle: 900,
        brake: if tick.is_multiple_of(80) { 350 } else { 0 },
        steer,
        handbrake: u8::from(tick.is_multiple_of(95)),
        input_ref_yaw: Angle::from_degrees_int(i32::try_from((tick * 2) % 360).expect("deg")),
    }
}

// ---------------------------------------------------------------------------
// Tier 1 (Unit, < 1 s): #[repr(C)] SxsWorld layout, snapshot round-trip, and
// read-only articulation readout
// ---------------------------------------------------------------------------

#[test]
fn tier1_sxs_world_pod_layout_and_snapshot_roundtrip() {
    assert_eq!(core::mem::size_of::<SxsWorld>(), 296);
    assert_eq!(core::mem::offset_of!(SxsWorld, header), 0);
    assert_eq!(core::mem::size_of::<SxsChassis>(), 72);
    assert_eq!(core::mem::size_of::<[WheelState; WHEEL_COUNT]>(), 112);

    let mut world = SxsWorld::new(WASHBOARD_SEED, WASHBOARD_MAP_HASH);
    assert!(world.header_is_at_offset_zero());
    assert_eq!(world.drivetrain_mode(), DrivetrainMode::FourWd);

    world.set_drivetrain_mode(DrivetrainMode::DiffLock);
    assert_eq!(world.drivetrain_mode(), DrivetrainMode::DiffLock);

    // Step a few ticks on default flat ground so chassis and wheels hold non-trivial state.
    let cfg = SxsConfig::default();
    let flat = build_flat_ground_bvh(SurfaceTag::Rock);
    let bp = DualBroadphase::static_only(&flat);
    for tick in 1_u64..=30 {
        let _ =
            world.step_on_broadphase(&washboard_input_for_tick(tick), &cfg, &bp, WorldVec3::ZERO);
    }

    // Raw POD byte round-trip + SimDriver Snapshot round-trip must be bit-exact.
    let bytes_before = bytemuck::bytes_of(&world).to_vec();
    let hash_before = world.state_hash();
    let restored_pod: SxsWorld = *bytemuck::from_bytes(&bytes_before);
    assert_eq!(restored_pod, world);
    assert_eq!(restored_pod.state_hash(), hash_before);

    let mut driver = SimDriver::new(world, SxsInput::default()).expect("driver init");
    let snap: Snapshot<SxsWorld> = driver.snapshot();
    driver.set_input(washboard_input_for_tick(31));
    driver.tick();
    assert_ne!(driver.state_hash(), hash_before);
    driver.restore(&snap).expect("snapshot restore");
    assert_eq!(*driver.world(), world);
    assert_eq!(driver.state_hash(), hash_before);
}

#[test]
fn tier1_articulation_readout_is_read_only_and_geometry_consistent() {
    let mut world = SxsWorld::new(WASHBOARD_SEED, WASHBOARD_MAP_HASH);
    let cfg = SxsConfig::default();
    let flat = build_flat_ground_bvh(SurfaceTag::Ground);
    let bp = DualBroadphase::static_only(&flat);

    for _ in 0..40 {
        let input = SxsInput {
            throttle: 600,
            brake: 0,
            steer: 500,
            handbrake: 0,
            input_ref_yaw: Angle::ZERO,
        };
        let _ = world.step_on_broadphase(&input, &cfg, &bp, WorldVec3::ZERO);
    }

    let hash_before = world.state_hash();
    let bytes_before = bytemuck::bytes_of(&world).to_vec();

    let art = SxsArticulation::derive(&world, &cfg);
    let art_repeat = SxsArticulation::derive(&world, &cfg);

    // Read-only invariant: deriving articulation never alters SxsWorld bytes.
    assert_eq!(world.state_hash(), hash_before);
    assert_eq!(bytemuck::bytes_of(&world), bytes_before.as_slice());
    assert_eq!(art, art_repeat);
    assert_eq!(art.blake3_hash(), art_repeat.blake3_hash());

    // Front corners use A-arms, rear corners use trailing arms.
    assert_eq!(art.corners[WHEEL_FL].arm_kind, ArmKind::FrontAArm);
    assert_eq!(art.corners[WHEEL_FR].arm_kind, ArmKind::FrontAArm);
    assert_eq!(art.corners[WHEEL_RL].arm_kind, ArmKind::RearTrailingArm);
    assert_eq!(art.corners[WHEEL_RR].arm_kind, ArmKind::RearTrailingArm);

    for c in &art.corners {
        assert!(
            c.grounded,
            "wheel {} should be grounded after settling",
            c.wheel_index
        );
        assert!(c.coilover_length > Fixed::ZERO);
        assert!(
            c.coilover_compression_ratio > Fixed::ZERO
                && c.coilover_compression_ratio <= Fixed::ONE,
            "grounded coilover compression ratio {:?} should be in (0, 1]",
            c.coilover_compression_ratio
        );
    }
}

#[test]
fn tier1_extreme_config_bounds_and_rear_only_handbrake_skid() {
    let mut world = SxsWorld::new(WASHBOARD_SEED, WASHBOARD_MAP_HASH);
    let flat = build_flat_ground_bvh(SurfaceTag::Rock);
    let bp = DualBroadphase::static_only(&flat);
    let cfg = SxsConfig::default();

    // Build moderate forward speed on flat ground.
    for _ in 0..80 {
        let accel = SxsInput {
            throttle: 1000,
            brake: 0,
            steer: 0,
            handbrake: 0,
            input_ref_yaw: Angle::ZERO,
        };
        let _ = world.step_on_broadphase(&accel, &cfg, &bp, WorldVec3::ZERO);
    }

    // Pull handbrake with zero throttle/steer: only rear wheels (RL=2, RR=3) may emit skid events.
    let mut tracker = SxsAudioTracker::new();
    let hb_input = SxsInput {
        throttle: 0,
        brake: 0,
        steer: 0,
        handbrake: 1,
        input_ref_yaw: Angle::ZERO,
    };
    let batch = tracker.observe(&world, &cfg, &hb_input);
    let skid_wheels: Vec<u8> = batch
        .iter()
        .filter(|e| e.kind == SxsAudioKind::Skid)
        .map(|e| e.wheel_index)
        .collect();
    assert!(
        !skid_wheels.is_empty(),
        "expected rear handbrake skid events"
    );
    for wi in skid_wheels {
        assert!(
            usize::from(wi) >= WHEEL_RL,
            "front wheel {wi} must not emit handbrake skid event"
        );
    }

    // Extreme Fixed::MAX / Fixed::MIN SxsConfig values must never panic in articulation or audio.
    let extreme_cfg = SxsConfig {
        bump_stop_start: Fixed::MAX,
        max_compression: Fixed::MIN,
        rest_length: Fixed::MIN,
        ..SxsConfig::default()
    };
    let _art = SxsArticulation::derive(&world, &extreme_cfg);
    let _batch = tracker.observe(&world, &extreme_cfg, &hb_input);
}

// ---------------------------------------------------------------------------
// Tier 3 (Sim, 2–10 s): Washboard course produces bit-exact deterministic
// chassis/wheel chain_hash and articulation transforms (plus rewind parity)
// ---------------------------------------------------------------------------

fn run_washboard_sim(ticks: u64) -> ([u8; 32], [u8; 32], [u8; 32], u32) {
    let bvh = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let cfg = SxsConfig::default();
    let initial = SxsCourseWorld(SxsWorld::new(WASHBOARD_SEED, WASHBOARD_MAP_HASH));
    let mut driver = SimDriver::new(
        initial,
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("SimDriver init");

    let mut art_chain = blake3::Hasher::new();
    art_chain.update(b"sxs-sandbox/washboard-art-chain/v1");
    let mut max_compression_seen = 0_i32;

    for tick in 1_u64..=ticks {
        let ctrl = washboard_input_for_tick(tick);
        driver
            .set_input_for_tick(tick, SxsCourseInput::new(ctrl, Arc::clone(&bvh)))
            .expect("input tick match");
        let receipt = driver.try_tick().expect("tick stamp-assert");
        assert_eq!(receipt.tick, tick);

        let art = SxsArticulation::derive(&driver.world().0, &cfg);
        art_chain.update(&art.blake3_hash());
        for w in &driver.world().0.wheels {
            if w.compression > max_compression_seen {
                max_compression_seen = w.compression;
            }
        }
    }

    let art_hash = *art_chain.finalize().as_bytes();
    (
        driver.state_hash(),
        driver.chain_hash(),
        art_hash,
        max_compression_seen.unsigned_abs(),
    )
}

#[test]
fn tier3_washboard_course_is_bit_exact_deterministic_with_rewind_parity() {
    let (state_a, chain_a, art_a, max_comp_a) = run_washboard_sim(240);
    let (state_b, chain_b, art_b, max_comp_b) = run_washboard_sim(240);

    assert_eq!(state_a, state_b);
    assert_eq!(chain_a, chain_b);
    assert_eq!(art_a, art_b);
    assert_eq!(max_comp_a, max_comp_b);
    assert!(
        max_comp_a > 0,
        "washboard run must compress suspension (max_comp={max_comp_a})"
    );

    // Rewind to tick 120 via SnapshotRing and replay ticks 121..=240 -> bit-exact match.
    let bvh = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let cfg = SxsConfig::default();
    let mut driver = SimDriver::new(
        SxsCourseWorld(SxsWorld::new(WASHBOARD_SEED, WASHBOARD_MAP_HASH)),
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("SimDriver init");
    let mut ring = SnapshotRing::try_new(8).expect("ring init");
    ring.push(driver.snapshot()).expect("push tick 0");

    for tick in 1_u64..=240 {
        driver.set_input(SxsCourseInput::new(
            washboard_input_for_tick(tick),
            Arc::clone(&bvh),
        ));
        driver.tick();
        if tick == 120 {
            ring.push(driver.snapshot()).expect("push tick 120");
        }
    }
    assert_eq!(driver.state_hash(), state_a);
    assert_eq!(driver.chain_hash(), chain_a);

    let restored_tick = driver.rewind_from_ring(&mut ring, 120).expect("rewind 120");
    assert_eq!(restored_tick, 120);
    for tick in 121_u64..=240 {
        driver.set_input(SxsCourseInput::new(
            washboard_input_for_tick(tick),
            Arc::clone(&bvh),
        ));
        driver.tick();
    }
    assert_eq!(driver.state_hash(), state_a);
    assert_eq!(driver.chain_hash(), chain_a);
    let final_art_1 = SxsArticulation::derive(&driver.world().0, &cfg).blake3_hash();
    let final_art_2 = SxsArticulation::derive(&driver.world().0, &cfg).blake3_hash();
    assert_eq!(final_art_1, final_art_2);
}

// ---------------------------------------------------------------------------
// Tier 4 (Agent Fuzzing): Extreme washboard/drop landings and rapid audio-event
// bursts never panic and never feed back into SxsWorld state
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_extreme_drops_washboard_and_audio_bursts_never_feedback_into_world() {
    let bvh = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let cfg = SxsConfig::default();

    // Spawn 3.0 units high above the launch apron for a hard drop landing into the washboard.
    let spawn_pos = WorldVec3::new(WorldCoord::ZERO, WorldCoord::from_int(3), WorldCoord::ZERO);
    let world_init = SxsCourseWorld(SxsWorld::at(
        0xF022_0037_DEAD_BEEF,
        [0x73; 32],
        spawn_pos,
        FxQuat::IDENTITY,
    ));

    // Run A: pure simulation with zero articulation or audio observers.
    let mut driver_pure = SimDriver::new(
        world_init,
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("pure driver init");

    // Run B: identical simulation while hammering articulation derivation and audio tracker
    // multiple times per tick (including tracker resets to force rapid event bursts).
    let mut driver_observed = SimDriver::new(
        world_init,
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("observed driver init");
    let mut tracker = SxsAudioTracker::new();

    let mut rng: u64 = 0xCAFE_BABE_0037_1337;
    let mut next_u64 = || {
        rng = rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        rng
    };

    let mut engine_events = 0_u64;
    let mut skid_events = 0_u64;
    let mut bump_events = 0_u64;

    for tick in 1_u64..=600 {
        let r = next_u64();
        let phase = (tick / 80) % 3;
        let (throttle, brake, handbrake) = match phase {
            // High-speed full-throttle washboard charge
            0 => (1000_i16, 0_i16, 0_u8),
            // Aggressive handbrake drift + steering oscillations
            1 => (1000_i16, 0_i16, u8::from((tick % 6) < 2)),
            // Adversarial random throttle/brake/handbrake spikes
            _ => (
                i16::try_from((r % 2001) as i64 - 1000).expect("throttle"),
                i16::try_from(((r >> 12) % 1001) as i64).expect("brake"),
                u8::from(((r >> 36) & 3) == 0),
            ),
        };
        let steer = i16::try_from(((r >> 24) % 2001) as i64 - 1000).expect("steer");
        let ctrl = SxsInput {
            throttle,
            brake,
            steer,
            handbrake,
            input_ref_yaw: Angle::from_bits(u32::try_from(r & 0xFFFF_FFFF).expect("u32")),
        };

        let course_in = SxsCourseInput::new(ctrl, Arc::clone(&bvh));
        driver_pure.set_input(course_in.clone());
        driver_pure.tick();

        driver_observed.set_input(course_in);
        driver_observed.tick();

        // Hammer articulation + rapid audio-event bursts on observed driver.
        let art = SxsArticulation::derive(&driver_observed.world().0, &cfg);
        assert_ne!(art.blake3_hash(), [0_u8; 32]);

        let batch = tracker.observe(&driver_observed.world().0, &cfg, &ctrl);
        for ev in batch.iter() {
            match ev.kind {
                SxsAudioKind::Engine => {
                    assert_eq!(ev.wheel_index, ENGINE_CHANNEL_INDEX);
                    engine_events += 1;
                }
                SxsAudioKind::Skid => {
                    assert!(usize::from(ev.wheel_index) < WHEEL_COUNT);
                    skid_events += 1;
                }
                SxsAudioKind::BumpStop => {
                    assert!(usize::from(ev.wheel_index) < WHEEL_COUNT);
                    bump_events += 1;
                }
            }
        }

        // Periodically reset tracker to force worst-case rapid audio bursts.
        if tick.is_multiple_of(25) {
            tracker = SxsAudioTracker::new();
        }

        // Bit-exact isolation assertion on every tick.
        assert_eq!(driver_pure.state_hash(), driver_observed.state_hash());
        assert_eq!(driver_pure.chain_hash(), driver_observed.chain_hash());
    }

    assert!(
        engine_events > 0,
        "expected engine audio events during fuzz run"
    );
    assert!(
        skid_events > 0,
        "expected skid audio events during fuzz run"
    );
    assert!(
        bump_events > 0,
        "expected bump-stop audio events during drop landing / washboard fuzz run"
    );
}
