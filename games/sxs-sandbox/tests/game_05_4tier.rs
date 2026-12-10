//! 4-Tier Verification (`RULE-030`) for `GAME-05`:
//! - Tier 1 (Unit): `#tape=` ghost synchronization math, `driver_bot.rhai` steering/throttle
//!   bounds, and `owo_engine_play_*` `InputSnapshot <-> SxsInput` codec bounds.
//! - Tier 2 (Integration): Sharing a `#tape=` URL spawns an exact synchronized ghost racer;
//!   live watchable agent driving works via `SxsPlaySessionBridge` (`owo_engine_play_*`
//!   `InputSnapshot` + `SnapshotRing` rewind + `#tape=` export).
//! - Tier 4 (Agent Fuzzing): Corrupt `#tape=` URLs, disconnected ghost streams, and extreme
//!   bot steering perturbations recover gracefully with zero crashes.

use std::collections::BTreeMap;
use std::sync::Arc;

use owo_engine_math::{Angle, FxQuat, WorldCoord, WorldVec3};
use owo_engine_script::CommandValue;
use owo_engine_sim::{InputSnapshot, SurfaceTag, TapeBuilder, encode_tape_fragment};
use sxs_sandbox::{
    DEFAULT_SPAWN_Y, DRIVER_BOT_RHAI, GhostRaceError, GhostStreamState, MAX_WATCH_EVENT_BYTES,
    PLAY_BTN_HANDBRAKE, PLAY_BTN_REVERSE, SANDBOX_WORLD_SEED, SXS_TAPE_FRAME_BYTES, SandboxMode,
    SxsGhostRaceSession, SxsInput, SxsPlaySessionBridge, SxsPreset, SxsSandboxSession,
    SxsSandboxWorld, build_flat_ground_bvh, build_four_biome_bvh, compute_ghost_sync_delta,
    decode_sxs_ghost_fragment, default_sandbox_checkpoints, four_biome_loop_checkpoints,
    parse_bot_drive_payload, sxs_input_from_play_snapshot, sxs_input_to_play_snapshot,
};

// ---------------------------------------------------------------------------
// Tier 1 (Unit, < 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_ghost_sync_delta_math_ahead_behind_and_tied() {
    let map_hash = [0x51; 32];
    let mut player = SxsSandboxWorld::at(
        1,
        map_hash,
        WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::from_int(50)),
        FxQuat::IDENTITY,
        4,
    );
    let mut ghost = SxsSandboxWorld::at(
        1,
        map_hash,
        WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::from_int(42)),
        FxQuat::IDENTITY,
        4,
    );
    player.sxs.header.tick_count = 120;
    ghost.sxs.header.tick_count = 120;
    player.sandbox.checkpoints_crossed = 3;
    ghost.sandbox.checkpoints_crossed = 2;
    player.sandbox.last_split_ticks = 95;
    ghost.sandbox.last_split_ticks = 110;

    let ahead = compute_ghost_sync_delta(&player, &ghost, true);
    assert_eq!(ahead.player_tick, 120);
    assert_eq!(ahead.ghost_tick, 120);
    assert_eq!(ahead.delta_z_mm, 8_000);
    assert_eq!(ahead.delta_checkpoints, 1);
    assert_eq!(ahead.delta_split_ticks, -15);
    assert!(ahead.ghost_chain_verified);

    let behind = compute_ghost_sync_delta(&ghost, &player, false);
    assert_eq!(behind.delta_z_mm, -8_000);
    assert_eq!(behind.delta_checkpoints, -1);
    assert_eq!(behind.delta_split_ticks, 15);
    assert!(!behind.ghost_chain_verified);

    let tied = compute_ghost_sync_delta(&player, &player, true);
    assert_eq!(tied.delta_z_mm, 0);
    assert_eq!(tied.delta_checkpoints, 0);
    assert_eq!(tied.delta_split_ticks, 0);
}

#[test]
fn tier1_sxs_input_tape_frame_and_play_snapshot_bounds() {
    let raw = SxsInput {
        throttle: 9_999,
        brake: -500,
        steer: -9_999,
        handbrake: 7,
        input_ref_yaw: Angle::from_bits(0x1234_5678),
    };
    let decoded = SxsInput::from_le_bytes(raw.to_le_bytes());
    assert_eq!(decoded.throttle, 1_000);
    assert_eq!(decoded.brake, 0);
    assert_eq!(decoded.steer, -1_000);
    assert_eq!(decoded.handbrake, 1);
    assert_eq!(decoded.input_ref_yaw, Angle::from_bits(0x1234_5678));

    // Extreme InputSnapshot values clamp cleanly into SxsInput bounds.
    let fwd_snap = InputSnapshot::new(PLAY_BTN_HANDBRAKE, 32_767, 32_767);
    let fwd_sxs = sxs_input_from_play_snapshot(fwd_snap);
    assert_eq!(fwd_sxs.throttle, 1_000);
    assert_eq!(fwd_sxs.brake, 0);
    assert_eq!(fwd_sxs.steer, 1_000);
    assert_eq!(fwd_sxs.handbrake, 1);

    let brake_snap = InputSnapshot::new(0, -32_768, -32_768);
    let brake_sxs = sxs_input_from_play_snapshot(brake_snap);
    assert_eq!(brake_sxs.throttle, 0);
    assert_eq!(brake_sxs.brake, 1_000);
    assert_eq!(brake_sxs.steer, -1_000);

    let rev_snap = InputSnapshot::new(PLAY_BTN_REVERSE, 0, -16_384);
    let rev_sxs = sxs_input_from_play_snapshot(rev_snap);
    assert!(rev_sxs.throttle < 0 && rev_sxs.throttle >= -1_000);
    assert_eq!(rev_sxs.brake, 0);

    // Round-trip back to InputSnapshot preserves sign and button flags.
    let rt = sxs_input_to_play_snapshot(fwd_sxs);
    assert_eq!(rt.buttons & PLAY_BTN_HANDBRAKE, PLAY_BTN_HANDBRAKE);
    assert!(rt.move_x > 30_000 && rt.move_z > 30_000);
}

#[test]
fn tier1_driver_bot_payload_and_live_steering_throttle_bounds() {
    let mut hostile = BTreeMap::new();
    hostile.insert("throttle".into(), CommandValue::Int(i64::MAX));
    hostile.insert("brake".into(), CommandValue::Int(i64::MIN));
    hostile.insert("steer".into(), CommandValue::Int(i64::MIN));
    hostile.insert("handbrake".into(), CommandValue::Int(42));
    let clamped = parse_bot_drive_payload(&hostile);
    assert_eq!(clamped.throttle, 1_000);
    assert_eq!(clamped.brake, 0);
    assert_eq!(clamped.steer, -1_000);
    assert_eq!(clamped.handbrake, 1);

    // Run real `scripts/driver_bot.rhai` for 120 ticks and verify every emitted command stays bounded.
    let bvh = Arc::new(build_four_biome_bvh());
    let mut bot = SxsSandboxSession::with_script_source(
        SANDBOX_WORLD_SEED,
        [0x52; 32],
        WorldVec3::new(WorldCoord::from_int(-16), DEFAULT_SPAWN_Y, WorldCoord::ZERO),
        FxQuat::IDENTITY,
        DRIVER_BOT_RHAI,
        four_biome_loop_checkpoints(),
        Arc::clone(&bvh),
    )
    .expect("bot init");
    bot.set_mode(SandboxMode::Checkpoint);

    for _ in 0..120 {
        let (_, inp) = bot.step_bot_tick(Arc::clone(&bvh)).expect("bot tick");
        assert!((-1_000..=1_000).contains(&inp.throttle));
        assert!((0..=1_000).contains(&inp.brake));
        assert!((-1_000..=1_000).contains(&inp.steer));
        assert!(inp.handbrake <= 1);
    }
    assert_eq!(
        bot.runtime().last_tick_faults().len(),
        0,
        "driver_bot.rhai must run with zero script faults"
    );
}

// ---------------------------------------------------------------------------
// Tier 2 (Integration, 1–5 s)
// ---------------------------------------------------------------------------

#[test]
fn tier2_shared_tape_url_spawns_exact_synchronized_ghost_racer() {
    let bvh = Arc::new(build_flat_ground_bvh(SurfaceTag::Sand));
    let map_hash = *blake3::hash(b"game-05-ghost-sync-map").as_bytes();
    let checkpoints = default_sandbox_checkpoints();

    // Record a 90-tick reference run.
    let mut recorder_race = SxsGhostRaceSession::new(
        0x41_0001,
        map_hash,
        SxsPreset::DuneRunner,
        checkpoints.clone(),
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("recorder race");

    for tick in 0..90u16 {
        let steer = if tick < 30 {
            0
        } else if tick < 60 {
            250
        } else {
            -250
        };
        recorder_race
            .step_tick(
                SxsInput {
                    throttle: 800,
                    brake: 0,
                    steer,
                    handbrake: 0,
                    input_ref_yaw: Angle::ZERO,
                },
                Arc::clone(&bvh),
            )
            .expect("record tick");
    }
    let expected_chain = recorder_race.player().driver().chain_hash();
    let shared_url = format!(
        "https://owo-workshop.github.io/sxs-sandbox/{}",
        recorder_race
            .export_player_tape_fragment()
            .expect("export #tape=")
    );

    // Spawn a synchronized ghost from the shared URL and race a slower player against it.
    let mut live_race = SxsGhostRaceSession::new(
        0x41_0001,
        map_hash,
        SxsPreset::DuneRunner,
        checkpoints,
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("live race");
    let ghost_ticks = live_race
        .spawn_ghost_from_fragment(&shared_url, Arc::clone(&bvh))
        .expect("spawn ghost from shared URL");
    assert_eq!(ghost_ticks, 90);
    assert_eq!(live_race.ghost_state(), GhostStreamState::Syncing);

    for _ in 0..90 {
        live_race
            .step_tick(
                SxsInput {
                    throttle: 450,
                    brake: 0,
                    steer: 0,
                    handbrake: 0,
                    input_ref_yaw: Angle::ZERO,
                },
                Arc::clone(&bvh),
            )
            .expect("live tick");
    }

    assert_eq!(live_race.ghost_state(), GhostStreamState::Finished);
    let sync = live_race.sync_delta();
    assert!(
        sync.ghost_chain_verified,
        "ghost must verify bit-exact against shared #tape="
    );
    assert_eq!(
        live_race.ghost().expect("ghost").driver().chain_hash(),
        expected_chain
    );
    assert!(
        sync.delta_z_mm < 0,
        "slower player (throttle=450) should trail faster ghost (throttle=800): delta_z_mm={}",
        sync.delta_z_mm
    );
    assert!(live_race.ghost_articulation().is_some());
}

#[test]
fn tier2_live_watchable_agent_driving_via_owo_engine_play_surface() {
    let bvh = Arc::new(build_four_biome_bvh());
    let map_hash = *blake3::hash(b"game-05-play-surface-map").as_bytes();
    let checkpoints = four_biome_loop_checkpoints();

    let mut play = SxsPlaySessionBridge::start(
        SANDBOX_WORLD_SEED,
        map_hash,
        SxsPreset::DuneRunner,
        checkpoints.clone(),
        SandboxMode::Checkpoint,
        256,
        Arc::clone(&bvh),
    )
    .expect("play start");

    // Agent acts for 60 ticks forward, then 30 ticks turning right.
    let ev1 = play
        .play_act(InputSnapshot::new(0, 0, 26_000), 60, Arc::clone(&bvh))
        .expect("play_act 1");
    assert_eq!(ev1.tick, 60);
    assert!(ev1.to_compact_json().len() <= MAX_WATCH_EVENT_BYTES);

    let ev2 = play
        .play_act(InputSnapshot::new(0, 12_000, 24_000), 30, Arc::clone(&bvh))
        .expect("play_act 2");
    assert_eq!(ev2.tick, 90);

    // Rewind back to tick 60 and take an alternate steering branch.
    let rewound = play.play_rewind(60).expect("play_rewind");
    assert_eq!(rewound.tick, 60);
    assert_eq!(rewound.chain_hash_hex, ev1.chain_hash_hex);

    let branched = play
        .play_act(InputSnapshot::new(0, -12_000, 24_000), 30, Arc::clone(&bvh))
        .expect("play_act branch");
    assert_eq!(branched.tick, 90);
    assert_ne!(
        branched.chain_hash_hex, ev2.chain_hash_hex,
        "branched timeline must diverge deterministically from pre-rewind branch"
    );

    // Every emitted watchable event obeys the <= 4 KiB metadata-only ceiling.
    assert!(play.watch_events().len() >= 4);
    for ev in play.watch_events() {
        let json = ev.to_compact_json();
        assert!(json.len() <= MAX_WATCH_EVENT_BYTES);
        assert!(json.contains("\"topic\":\"engine.play.tick\""));
    }

    // Export #tape= from the live agent session and verify it spawns a bit-exact ghost racer.
    let fragment = play.export_ghost_tape_fragment().expect("export #tape=");
    let expected_chain = play.session().driver().chain_hash();

    let mut ghost_race = SxsGhostRaceSession::new(
        SANDBOX_WORLD_SEED,
        map_hash,
        SxsPreset::DuneRunner,
        checkpoints,
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("ghost race");
    let ticks = ghost_race
        .spawn_ghost_from_fragment(&fragment, Arc::clone(&bvh))
        .expect("spawn ghost from play #tape=");
    assert_eq!(ticks, 90);

    for _ in 0..90 {
        ghost_race
            .step_tick(SxsInput::default(), Arc::clone(&bvh))
            .expect("tick");
    }
    assert_eq!(ghost_race.ghost_state(), GhostStreamState::Finished);
    assert!(ghost_race.sync_delta().ghost_chain_verified);
    assert_eq!(
        ghost_race.ghost().expect("ghost").driver().chain_hash(),
        expected_chain
    );

    // Ratchet: rewinding to tick 0 preserves SandboxMode::Checkpoint and replays bit-exact.
    let mut rewind0 = SxsPlaySessionBridge::start(
        SANDBOX_WORLD_SEED,
        map_hash,
        SxsPreset::DuneRunner,
        default_sandbox_checkpoints(),
        SandboxMode::Checkpoint,
        64,
        Arc::clone(&bvh),
    )
    .expect("rewind0 start");
    let first = rewind0
        .play_act(InputSnapshot::new(0, 0, 26_000), 30, Arc::clone(&bvh))
        .expect("act 30");
    assert_eq!(
        rewind0.session().world().sandbox.sandbox_mode(),
        SandboxMode::Checkpoint
    );
    let _ = rewind0.play_rewind(0).expect("rewind to 0");
    let replayed = rewind0
        .play_act(InputSnapshot::new(0, 0, 26_000), 30, Arc::clone(&bvh))
        .expect("replay 30");
    assert_eq!(
        rewind0.session().world().sandbox.sandbox_mode(),
        SandboxMode::Checkpoint
    );
    assert_eq!(
        replayed.chain_hash_hex, first.chain_hash_hex,
        "play_rewind(0) must preserve mode and replay bit-exact chain_hash"
    );
}

// ---------------------------------------------------------------------------
// Tier 4 (Agent Fuzzing)
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_corrupt_tape_urls_disconnected_ghosts_and_extreme_bot_perturbations() {
    let bvh = Arc::new(build_four_biome_bvh());
    let map_hash = *blake3::hash(b"game-05-fuzz-map").as_bytes();
    let checkpoints = four_biome_loop_checkpoints();

    // 1. Corrupt #tape= URL corpus (control chars, oversized, bad base64, wrong width, bad checksum).
    let wrong_width_tape = {
        let mut b = TapeBuilder::new(60, 8, SANDBOX_WORLD_SEED, map_hash).expect("8-byte tape");
        b.push_frame(&[0u8; 8]).expect("frame");
        encode_tape_fragment(&b.finish([0x11; 32])).expect("encode")
    };
    let oversized = format!("#tape={}", "A".repeat(128 * 1024));
    let mut valid_for_tamper = {
        let mut b = TapeBuilder::new(
            60,
            u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap(),
            SANDBOX_WORLD_SEED,
            map_hash,
        )
        .expect("12-byte tape");
        b.push_frame(&SxsInput::default().to_le_bytes())
            .expect("frame");
        encode_tape_fragment(&b.finish([0x22; 32])).expect("encode")
    };
    // Flip a character inside the encoded payload to break the BLAKE3 checksum.
    if let Some(last) = valid_for_tamper.pop() {
        valid_for_tamper.push(if last == 'A' { 'B' } else { 'A' });
    }

    let corrupt_urls = [
        "",
        "#",
        "#other=123",
        "#tape=",
        "#tape=!!!not-base64!!!",
        "#tape=AAAA\0BBBB",
        "#tape=AAAA\nBBBB",
        "#tape=AAAA\rBBBB",
        &oversized,
        &wrong_width_tape,
        &valid_for_tamper,
    ];

    for bad_url in corrupt_urls {
        let res = decode_sxs_ghost_fragment(bad_url);
        assert!(res.is_err(), "corrupt URL must fail closed: {bad_url:?}");

        let mut race = SxsGhostRaceSession::new(
            SANDBOX_WORLD_SEED,
            map_hash,
            SxsPreset::Default,
            checkpoints.clone(),
            SandboxMode::FreeRoam,
            Arc::clone(&bvh),
        )
        .expect("race init");
        assert!(
            race.spawn_ghost_from_fragment(bad_url, Arc::clone(&bvh))
                .is_err()
        );
        assert_eq!(race.ghost_state(), GhostStreamState::InvalidTape);
        // Player still steps cleanly without panic after invalid ghost URL.
        race.step_tick(SxsInput::default(), Arc::clone(&bvh))
            .expect("player continues after invalid #tape=");
    }

    // Confirm wrong-width specifically reports InputWidthMismatch, and wrong tick rate reports TickRateMismatch.
    assert!(matches!(
        decode_sxs_ghost_fragment(&wrong_width_tape),
        Err(GhostRaceError::InputWidthMismatch {
            found: 8,
            expected: 12
        })
    ));
    let wrong_rate_tape = {
        let mut b = TapeBuilder::new(
            120,
            u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap(),
            SANDBOX_WORLD_SEED,
            map_hash,
        )
        .expect("120hz tape");
        b.push_frame(&SxsInput::default().to_le_bytes())
            .expect("frame");
        encode_tape_fragment(&b.finish([0x33; 32])).expect("encode")
    };
    assert!(matches!(
        decode_sxs_ghost_fragment(&wrong_rate_tape),
        Err(GhostRaceError::TickRateMismatch {
            found: 120,
            expected: 60
        })
    ));

    // 2. Disconnected ghost stream mid-run: graceful recovery, ghost holds pose, player continues.
    let mut rec = SxsGhostRaceSession::new(
        SANDBOX_WORLD_SEED,
        map_hash,
        SxsPreset::DuneRunner,
        checkpoints.clone(),
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("rec");
    for _ in 0..40 {
        rec.step_tick(
            SxsInput {
                throttle: 700,
                brake: 0,
                steer: 0,
                handbrake: 0,
                input_ref_yaw: Angle::ZERO,
            },
            Arc::clone(&bvh),
        )
        .expect("rec tick");
    }
    let frag = rec.export_player_tape_fragment().expect("frag");

    let mut disc_race = SxsGhostRaceSession::new(
        SANDBOX_WORLD_SEED,
        map_hash,
        SxsPreset::DuneRunner,
        checkpoints.clone(),
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("disc race");
    disc_race
        .spawn_ghost_from_fragment(&frag, Arc::clone(&bvh))
        .expect("spawn");
    for t in 0..40 {
        if t == 15 {
            disc_race.disconnect_ghost_stream();
            assert_eq!(disc_race.ghost_state(), GhostStreamState::Disconnected);
        }
        let rep = disc_race
            .step_tick(
                SxsInput {
                    throttle: 600,
                    brake: 0,
                    steer: 0,
                    handbrake: 0,
                    input_ref_yaw: Angle::ZERO,
                },
                Arc::clone(&bvh),
            )
            .expect("continue after ghost disconnect");
        if t >= 15 {
            assert_eq!(rep.ghost_state, GhostStreamState::Disconnected);
            assert_eq!(rep.sync.ghost_tick, 15, "disconnected ghost holds tick 15");
        }
    }

    // 3. Extreme bot steering/throttle perturbations across 240 ticks on 4-biome terrain.
    let mut bot = SxsSandboxSession::with_script_source(
        SANDBOX_WORLD_SEED,
        map_hash,
        WorldVec3::new(WorldCoord::from_int(-16), DEFAULT_SPAWN_Y, WorldCoord::ZERO),
        FxQuat::IDENTITY,
        DRIVER_BOT_RHAI,
        checkpoints,
        Arc::clone(&bvh),
    )
    .expect("fuzz bot");
    bot.set_mode(SandboxMode::Checkpoint);

    for tick in 0..240u32 {
        let (_, effective) = bot
            .step_bot_tick_perturbed(Arc::clone(&bvh), |mut inp| {
                match tick % 4 {
                    0 => {
                        inp.steer = i16::MAX;
                        inp.throttle = i16::MAX;
                    }
                    1 => {
                        inp.steer = i16::MIN;
                        inp.brake = i16::MAX;
                        inp.handbrake = 255;
                    }
                    2 => {
                        inp.steer = -inp.steer.saturating_mul(10);
                        inp.throttle = i16::MIN;
                    }
                    _ => {}
                }
                inp
            })
            .expect("perturbed bot tick must never panic");
        assert!((-1_000..=1_000).contains(&effective.throttle));
        assert!((0..=1_000).contains(&effective.brake));
        assert!((-1_000..=1_000).contains(&effective.steer));
        assert!(effective.handbrake <= 1);
    }
    assert_eq!(bot.driver().tick_count(), 240);
}
