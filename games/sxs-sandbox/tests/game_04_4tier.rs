//! 4-tier verification suite (`RULE-030`) for `GAME-04`:
//! - Tier 1 (Unit, `< 1 s`): Preset switching (`rock_crawler.rhai` <-> `dune_runner.rhai`),
//!   deterministic suspension/drivetrain updates, and fail-closed tuning safety clamping.
//! - Tier 2 (Integration, `1–5 s`): Live file hot-reload of `rock_crawler.rhai` in `< 5 ms`
//!   (release), sandbox modes (`Checkpoint`, `Jump`, `RockCrawl`), and read-only `Int32Array`
//!   HUD telemetry synchronization.
//! - Tier 4 (Agent Fuzzing): Syntax-broken preset edits and rapid mid-jump preset/mode
//!   switching verifying LKG AST retention and zero HUD/sim desync.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, WorldCoord, WorldVec3};
use owo_engine_script::{CommandValue, FileHotReloader, ReloadStageOutcome, ScriptErrorCode};
use owo_engine_sim::{DrivetrainMode, StaticBvh, SurfaceTag, SxsConfig, Triangle};
use sxs_sandbox::{
    BiomeId, DEFAULT_SPAWN_Y, DUNE_RUNNER_RHAI, ROCK_CRAWLER_RHAI, SXS_HUD_FLAG_AIRBORNE,
    SXS_HUD_SCHEMA_VERSION, SXS_HUD_SLOT_COUNT, SandboxCheckpoint, SandboxMode, SxsHudUserSlot,
    SxsInput, SxsPreset, SxsSandboxSession, apply_sxs_tuning_payload, build_flat_ground_bvh,
    build_washboard_course,
};

fn assert_hud_matches_sim(session: &SxsSandboxSession) {
    let world = session.world();
    let hud = session.hud();
    assert_eq!(hud.as_slice().len(), SXS_HUD_SLOT_COUNT);
    assert_eq!(hud.as_slice()[0], SXS_HUD_SCHEMA_VERSION);
    assert_eq!(hud.tick(), world.sxs.header.tick_count);
    assert_eq!(hud.chain_hash(), session.driver().chain_hash());
    assert_eq!(hud.score(), world.sandbox.total_score());
    assert_eq!(hud.lap(), i32::from(world.sandbox.lap_count));
    assert_eq!(hud.checkpoint(), i32::from(world.sandbox.checkpoint_index));
    assert_eq!(
        hud.user(SxsHudUserSlot::SandboxMode),
        i32::from(world.sandbox.mode)
    );
    assert_eq!(
        hud.user(SxsHudUserSlot::PresetId),
        i32::from(world.sandbox.active_preset)
    );
    assert_eq!(
        hud.user(SxsHudUserSlot::DrivetrainMode),
        i32::from(world.sxs.drivetrain_mode)
    );
    assert_eq!(
        hud.user(SxsHudUserSlot::BiomeId),
        i32::from(world.sandbox.active_biome)
    );
    assert_eq!(
        hud.user(SxsHudUserSlot::AirTicks),
        i32::try_from(world.sandbox.current_air_ticks).unwrap_or(i32::MAX)
    );
    assert_eq!(
        hud.user(SxsHudUserSlot::BestJumpDistMm),
        world.sandbox.best_jump_dist_mm
    );
    assert_eq!(
        hud.user(SxsHudUserSlot::TuningGeneration),
        i32::try_from(world.sandbox.tuning_generation).unwrap_or(i32::MAX)
    );
    let airborne_flag = (hud.flags() & SXS_HUD_FLAG_AIRBORNE) != 0;
    assert_eq!(airborne_flag, world.sandbox.airborne != 0);
}

fn build_jump_ramp_bvh() -> Arc<StaticBvh> {
    let half_w = Fixed::from_int(24);
    let mut tris = Vec::with_capacity(8);
    let mut push_strip = |z0: Fixed, y0: Fixed, z1: Fixed, y1: Fixed| {
        let bl = FxVec3::new(half_w.saturating_neg(), y0, z0);
        let br = FxVec3::new(half_w, y0, z0);
        let tl = FxVec3::new(half_w.saturating_neg(), y1, z1);
        let tr = FxVec3::new(half_w, y1, z1);
        tris.push(Triangle::new(bl, tl, tr, SurfaceTag::Ground));
        tris.push(Triangle::new(bl, tr, br, SurfaceTag::Ground));
    };
    // Elevated launch mesa (y = 4) -> kicker lip (y = 5) -> drop to flat landing apron (y = 0).
    push_strip(
        Fixed::from_int(-20),
        Fixed::from_int(4),
        Fixed::from_int(6),
        Fixed::from_int(4),
    );
    push_strip(
        Fixed::from_int(6),
        Fixed::from_int(4),
        Fixed::from_int(10),
        Fixed::from_int(5),
    );
    push_strip(
        Fixed::from_int(10),
        Fixed::ZERO,
        Fixed::from_int(160),
        Fixed::ZERO,
    );
    Arc::new(StaticBvh::build(&tris).expect("jump ramp BVH"))
}

// ============================================================================
// Tier 1 (Unit, < 1 s)
// ============================================================================

#[test]
fn tier1_preset_switching_updates_suspension_and_drivetrain_deterministically() {
    let bvh = Arc::new(build_flat_ground_bvh(SurfaceTag::Rock));
    let map_hash = *blake3::hash(b"tier1-preset-map").as_bytes();

    let mut s1 = SxsSandboxSession::new(
        0xA11C_E001,
        map_hash,
        SxsPreset::RockCrawler,
        Arc::clone(&bvh),
    )
    .expect("session 1");
    let mut s2 = SxsSandboxSession::new(
        0xA11C_E001,
        map_hash,
        SxsPreset::RockCrawler,
        Arc::clone(&bvh),
    )
    .expect("session 2");

    // Verify rock_crawler.rhai initial tuning applied cleanly.
    assert_eq!(s1.world().sxs.drivetrain_mode(), DrivetrainMode::DiffLock);
    assert_eq!(s1.world().sandbox.preset(), SxsPreset::RockCrawler);
    assert_eq!(
        s1.config().spring_stiffness,
        Fixed::saturating_from_ratio(8, 1_000)
    );
    assert_eq!(
        s1.config().front_anti_roll,
        Fixed::saturating_from_ratio(1, 1_000)
    );
    assert_eq!(s1.hud().user(SxsHudUserSlot::ScriptCustom0), 101);
    assert_hud_matches_sim(&s1);

    let drive = SxsInput {
        throttle: 700,
        brake: 0,
        steer: 0,
        handbrake: 0,
        input_ref_yaw: Angle::ZERO,
    };

    for _ in 0..20 {
        s1.step_tick(drive, Arc::clone(&bvh)).expect("s1 tick");
        s2.step_tick(drive, Arc::clone(&bvh)).expect("s2 tick");
    }

    // Switch both sessions to dune_runner.rhai and verify suspension & drivetrain update.
    let rc1 = s1.switch_preset(SxsPreset::DuneRunner).expect("switch s1");
    let rc2 = s2.switch_preset(SxsPreset::DuneRunner).expect("switch s2");
    assert!(matches!(rc1, ReloadStageOutcome::Staged { .. }));
    assert!(matches!(rc2, ReloadStageOutcome::Staged { .. }));

    assert_eq!(
        s1.config().spring_stiffness,
        Fixed::saturating_from_ratio(14, 1_000)
    );
    assert_eq!(
        s1.config().front_anti_roll,
        Fixed::saturating_from_ratio(7, 1_000)
    );
    assert!(s1.config().max_wheel_omega > Fixed::from_int(5));

    for _ in 0..20 {
        s1.step_tick(drive, Arc::clone(&bvh)).expect("s1 dune tick");
        s2.step_tick(drive, Arc::clone(&bvh)).expect("s2 dune tick");
        assert_hud_matches_sim(&s1);
    }

    assert_eq!(s1.world().sxs.drivetrain_mode(), DrivetrainMode::TwoWd);
    assert_eq!(s1.world().sandbox.preset(), SxsPreset::DuneRunner);
    assert_eq!(s1.hud().user(SxsHudUserSlot::ScriptCustom0), 202);
    assert_eq!(s1.driver().state_hash(), s2.driver().state_hash());
    assert_eq!(s1.driver().chain_hash(), s2.driver().chain_hash());
    assert_eq!(s1.hud().as_slice(), s2.hud().as_slice());

    // Switch back to rock_crawler.rhai (AST cache hit!).
    let back = s1
        .switch_preset(SxsPreset::RockCrawler)
        .expect("switch back");
    assert!(matches!(
        back,
        ReloadStageOutcome::Staged {
            cache_hit: true,
            ..
        }
    ));
    s1.step_tick(drive, Arc::clone(&bvh)).expect("back tick");
    assert_eq!(s1.world().sxs.drivetrain_mode(), DrivetrainMode::DiffLock);
    assert_hud_matches_sim(&s1);

    // Switching to SxsPreset::Default must reset SxsConfig back to canonical defaults.
    let def = s1
        .switch_preset(SxsPreset::Default)
        .expect("switch default");
    assert!(matches!(def, ReloadStageOutcome::Staged { .. }));
    assert_eq!(*s1.config(), SxsConfig::default());
    s1.step_tick(drive, Arc::clone(&bvh)).expect("default tick");
    assert_eq!(s1.world().sxs.drivetrain_mode(), DrivetrainMode::FourWd);
    assert_eq!(s1.world().sandbox.preset(), SxsPreset::Default);
    assert_hud_matches_sim(&s1);
}

#[test]
fn tier1_tuning_payload_clamps_extreme_or_inverted_script_values() {
    let mut cfg = SxsConfig::default();
    let mut payload = BTreeMap::new();
    payload.insert(
        "rest_length".into(),
        CommandValue::Fixed(Fixed::from_int(-5)),
    );
    payload.insert(
        "max_compression".into(),
        CommandValue::Fixed(Fixed::from_int(10)),
    );
    payload.insert(
        "bump_stop_start".into(),
        CommandValue::Fixed(Fixed::from_int(20)),
    );
    payload.insert(
        "spring_stiffness".into(),
        CommandValue::Fixed(Fixed::from_int(-100)),
    );
    payload.insert("max_steer_angle_deg".into(), CommandValue::Int(999));

    let updated = apply_sxs_tuning_payload(&payload, &mut cfg);
    assert!(updated);
    assert!(cfg.rest_length > Fixed::ZERO);
    assert!(cfg.max_compression < cfg.rest_length);
    assert!(cfg.bump_stop_start < cfg.max_compression);
    assert!(cfg.spring_stiffness > Fixed::ZERO);
}

// ============================================================================
// Tier 2 (Integration, 1-5 s): <5 ms live hot-reload + sandbox modes + HUD
// ============================================================================

fn temp_test_dir(tag: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    base.join("game-04-tests")
        .join(format!("{tag}_{}", std::process::id()))
}

struct DirGuard(PathBuf);

impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
#[test]
fn tier2_live_hot_reload_swaps_under_5ms_and_updates_modes_and_hud() {
    let dir = temp_test_dir("live_hot_reload");
    std::fs::create_dir_all(&dir).expect("create test dir");
    let _guard = DirGuard(dir.clone());

    let preset_path = dir.join("rock_crawler.rhai");
    std::fs::write(&preset_path, ROCK_CRAWLER_RHAI).expect("write rock_crawler.rhai");

    let ramp_bvh = build_jump_ramp_bvh();
    let washboard_bvh = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let map_hash = *blake3::hash(b"tier2-hot-reload-map").as_bytes();
    let checkpoints = vec![
        SandboxCheckpoint {
            id: 0,
            x_m: 0,
            z_m: 6,
            radius_m: 6,
            biome: BiomeId::RedRockCanyon,
        },
        SandboxCheckpoint {
            id: 1,
            x_m: 0,
            z_m: 16,
            radius_m: 6,
            biome: BiomeId::DesertDunes,
        },
    ];

    let mesa_spawn = WorldVec3::new(
        WorldCoord::ZERO,
        WorldCoord::from_int(4).saturating_add(DEFAULT_SPAWN_Y),
        WorldCoord::ZERO,
    );
    let mut session = SxsSandboxSession::with_spawn_and_checkpoints(
        0x40_0002,
        map_hash,
        mesa_spawn,
        FxQuat::IDENTITY,
        SxsPreset::RockCrawler,
        checkpoints,
        Arc::clone(&ramp_bvh),
    )
    .expect("session");

    let mut reloader = FileHotReloader::new(&dir).expect("file hot reloader");
    reloader
        .watch_file(session.preset_script_id().clone(), "rock_crawler.rhai")
        .expect("watch rock_crawler.rhai");

    // Initial poll sees identical source (no swap needed).
    let init_poll = session
        .poll_file_reloader(&mut reloader)
        .expect("init poll");
    assert!(init_poll.applied.is_empty());

    // Live-edit rock_crawler.rhai: stiffen springs, bump custom HUD slot to 777, switch to Checkpoint mode.
    let edited = ROCK_CRAWLER_RHAI
        .replace("sxs_fixed_milli(8)", "sxs_fixed_milli(11)")
        .replace("value: 101", "value: 777");
    std::fs::write(&preset_path, &edited).expect("write edited rock_crawler.rhai");

    let t0 = std::time::Instant::now();
    let reload_rep = session
        .poll_file_reloader(&mut reloader)
        .expect("live reload");
    let elapsed = t0.elapsed();

    assert_eq!(reload_rep.applied.len(), 1);
    #[cfg(not(debug_assertions))]
    let budget = std::time::Duration::from_millis(5);
    #[cfg(debug_assertions)]
    let budget = std::time::Duration::from_millis(50);
    assert!(
        elapsed < budget,
        "rock_crawler.rhai hot-reload took {elapsed:?}, exceeding {budget:?} budget"
    );
    assert_eq!(
        session.config().spring_stiffness,
        Fixed::saturating_from_ratio(11, 1_000)
    );

    // 1. Exercise Checkpoint mode and verify checkpoint crossing + HUD telemetry update.
    session.set_mode(SandboxMode::Checkpoint);
    let drive_fast = SxsInput {
        throttle: 1_000,
        brake: 0,
        steer: 0,
        handbrake: 0,
        input_ref_yaw: Angle::ZERO,
    };
    let mut crossed_any = false;
    for _ in 0..80 {
        let rep = session
            .step_tick(drive_fast, Arc::clone(&ramp_bvh))
            .expect("cp tick");
        if rep.checkpoint_crossed {
            crossed_any = true;
        }
        assert_hud_matches_sim(&session);
    }
    assert!(crossed_any, "vehicle must cross at least one checkpoint");
    assert!(session.hud().score() >= 500);
    assert_eq!(session.hud().user(SxsHudUserSlot::ScriptCustom0), 777);
    assert!(session.hud().user(SxsHudUserSlot::LastSplitTicks) > 0);

    // Switching out of Checkpoint mode after crossing a checkpoint must NOT spuriously trigger
    // `checkpoint_crossed` or award another `on_checkpoint` bonus.
    session.set_mode(SandboxMode::FreeRoam);
    let sw_rep = session
        .step_tick(drive_fast, Arc::clone(&ramp_bvh))
        .expect("mode switch tick");
    assert!(
        !sw_rep.checkpoint_crossed,
        "mode switch must not report a false checkpoint crossing"
    );
    let score_after_switch = session.hud().score();
    session
        .step_tick(drive_fast, Arc::clone(&ramp_bvh))
        .expect("post-switch tick");
    assert_eq!(
        session.hud().score(),
        score_after_switch,
        "mode switch must not fire spurious on_checkpoint bonus"
    );

    // 2. Exercise Jump mode: launch off mesa kicker and verify air_ticks / best_jump_mm.
    let mut jump_session = SxsSandboxSession::with_spawn_and_checkpoints(
        0x40_0003,
        map_hash,
        mesa_spawn,
        FxQuat::IDENTITY,
        SxsPreset::DuneRunner,
        Vec::new(),
        Arc::clone(&ramp_bvh),
    )
    .expect("jump session");
    jump_session.set_mode(SandboxMode::Jump);
    let mut saw_airborne = false;
    for _ in 0..260 {
        jump_session
            .step_tick(drive_fast, Arc::clone(&ramp_bvh))
            .expect("jump tick");
        if jump_session.hud().user(SxsHudUserSlot::AirTicks) > 0 {
            saw_airborne = true;
        }
        assert_hud_matches_sim(&jump_session);
    }
    assert!(saw_airborne, "dune runner must go airborne off jump ramp");
    assert!(
        jump_session.hud().user(SxsHudUserSlot::BestJumpDistMm) > 0,
        "landing must record positive jump distance"
    );

    // 3. Exercise RockCrawl mode on washboard course.
    let mut crawl_session = SxsSandboxSession::new(
        0x40_0004,
        map_hash,
        SxsPreset::RockCrawler,
        Arc::clone(&washboard_bvh),
    )
    .expect("crawl session");
    crawl_session.set_mode(SandboxMode::RockCrawl);
    let crawl_input = SxsInput {
        throttle: 500,
        brake: 0,
        steer: 0,
        handbrake: 0,
        input_ref_yaw: Angle::ZERO,
    };
    for _ in 0..90 {
        crawl_session
            .step_tick(crawl_input, Arc::clone(&washboard_bvh))
            .expect("crawl tick");
        assert_hud_matches_sim(&crawl_session);
    }
    assert!(crawl_session.hud().user(SxsHudUserSlot::RockCrawlGates) >= 2);
    assert!(crawl_session.hud().score() > 0);
}

// ============================================================================
// Tier 4 (Agent Fuzzing): broken preset edits + rapid mid-jump switching
// ============================================================================

#[test]
fn tier4_fuzz_broken_preset_edits_and_rapid_mid_jump_switching() {
    let ramp_bvh = build_jump_ramp_bvh();
    let map_hash = *blake3::hash(b"tier4-fuzz-map").as_bytes();
    let mesa_spawn = WorldVec3::new(
        WorldCoord::ZERO,
        WorldCoord::from_int(4).saturating_add(DEFAULT_SPAWN_Y),
        WorldCoord::ZERO,
    );
    let mut session = SxsSandboxSession::with_spawn_and_checkpoints(
        0xF022_0040,
        map_hash,
        mesa_spawn,
        FxQuat::IDENTITY,
        SxsPreset::DuneRunner,
        Vec::new(),
        Arc::clone(&ramp_bvh),
    )
    .expect("fuzz session");
    session.set_mode(SandboxMode::Jump);

    let full_throttle = SxsInput {
        throttle: 1_000,
        brake: 0,
        steer: 0,
        handbrake: 0,
        input_ref_yaw: Angle::ZERO,
    };

    let broken_edits: [&str; 6] = [
        "fn on_init(q, cmds) { cmds.emit(\"sxs.set_tuning\", #{ spring: ??? }); }",
        "fn on_init(q, cmds) { let bad_float = 1.25; }",
        "fn on_tick(q, cmds) { let x = 1 / 0; }",
        "fn on_init(q, cmds) { while true {} }",
        "fn on_init(q, cmds) { let unclosed = \"oops",
        "fn on_init(q, cmds) { cmds.emit(12345, #{}); }",
    ];

    let modes = [
        SandboxMode::Jump,
        SandboxMode::Checkpoint,
        SandboxMode::RockCrawl,
        SandboxMode::FreeRoam,
    ];

    // Deterministic xorshift64 PRNG (zero OS entropy).
    let mut rng: u64 = 0xDEAD_BEEF_CAFE_0040;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    let mut saw_mid_jump_switch = false;
    let mut rejected_broken_count = 0_usize;

    for tick in 0..180_usize {
        let is_airborne = session.world().sandbox.airborne != 0;
        let roll = next_u64() % 10;

        if roll < 3 {
            // Attempt a broken edit and verify LKG AST hash is strictly preserved.
            let before_hash = session
                .runtime()
                .script_hash(session.preset_script_id())
                .expect("preset registered");
            let broken = broken_edits[(next_u64() as usize) % broken_edits.len()];
            let outcome = session
                .stage_preset_reload(broken)
                .expect("stage_reload returns Ok(RejectedPreservedLkg) on broken source");

            if matches!(
                outcome,
                ReloadStageOutcome::RejectedPreservedLkg(ref d)
                    if matches!(
                        d.error.code(),
                        ScriptErrorCode::ParseError
                            | ScriptErrorCode::FloatLiteralForbidden
                            | ScriptErrorCode::OpLimitExceeded
                            | ScriptErrorCode::RuntimeError
                    )
            ) {
                rejected_broken_count += 1;
                let after_hash = session
                    .runtime()
                    .script_hash(session.preset_script_id())
                    .expect("preset still registered");
                assert_eq!(before_hash, after_hash, "LKG AST hash must not change");
            } else {
                // Runtime-faulting scripts (e.g. div-by-zero inside `on_tick`) stage cleanly
                // and are deterministically quarantined on tick without crashing SIM.
                let _ = session
                    .apply_pending_reloads()
                    .expect("quarantine policy must not abort reload apply");
            }
        } else if roll < 7 {
            // Rapid preset switch (rock_crawler <-> dune_runner) even mid-jump!
            let next_preset = if tick.is_multiple_of(2) {
                SxsPreset::RockCrawler
            } else {
                SxsPreset::DuneRunner
            };
            let _ = session
                .switch_preset(next_preset)
                .expect("valid preset switch");
            if is_airborne {
                saw_mid_jump_switch = true;
            }
        }

        // Rapid sandbox mode switch.
        if roll.is_multiple_of(2) {
            let next_mode = modes[(next_u64() as usize) % modes.len()];
            session.set_mode(next_mode);
        }

        session
            .step_tick(full_throttle, Arc::clone(&ramp_bvh))
            .expect("fuzz tick must never fail SIM");
        assert_hud_matches_sim(&session);

        // Verify scripts can never corrupt sim-owned preset/mode/drivetrain bounds.
        assert!(session.config().rest_length > Fixed::ZERO);
        assert!(session.config().max_compression < session.config().rest_length);
        assert!(session.config().bump_stop_start < session.config().max_compression);
    }

    assert!(
        rejected_broken_count >= 5,
        "fuzz loop must exercise multiple LKG-preserving broken-edit rejections"
    );
    assert!(
        saw_mid_jump_switch,
        "fuzz loop must exercise preset switching mid-jump"
    );

    // Recover cleanly to DuneRunner after fuzzing and verify active preset & HUD sync.
    let _ = session
        .stage_preset_reload(DUNE_RUNNER_RHAI)
        .expect("recover");
    let _ = session.apply_pending_reloads().expect("apply recover");
    session
        .step_tick(full_throttle, Arc::clone(&ramp_bvh))
        .expect("post-fuzz tick");
    assert_eq!(session.world().sandbox.preset(), SxsPreset::DuneRunner);
    assert_hud_matches_sim(&session);
}
