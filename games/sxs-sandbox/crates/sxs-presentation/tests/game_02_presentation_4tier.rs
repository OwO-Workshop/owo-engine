//! Tier 2 Integration & Tier 4 Audio-Burst Isolation tests for `sxs-presentation`
//! (`RNDR-02` A-arm / trailing-arm / coilover / wheel rendering + `RNDR-06` `sfxr` audio).

use std::sync::Arc;

use owo_engine_audio::{AudioBackend, AudioEventSink, AudioLimits, NullAudioBackend};
use owo_engine_math::{Angle, FxQuat, WorldCoord, WorldVec3};
use owo_engine_render::MegaBuffer;
use owo_engine_sim::{SimDriver, SurfaceTag, SxsConfig};
use sxs_presentation::{
    SXS_DRAW_INSTANCE_COUNT, SxsAudioBridge, build_sxs_draw_instances, upload_sxs_meshes,
};
use sxs_sandbox::{
    GAME_TOML_SOURCE, SxsArticulation, SxsAudioKind, SxsAudioTracker, SxsCourseInput,
    SxsCourseWorld, SxsInput, SxsWorld, build_washboard_course, parse_and_validate_game_toml,
};

// ---------------------------------------------------------------------------
// Tier 2 (Integration, 1–5 s): SxsWorld wires PHYS-05 4-wheel solver,
// RNDR-02 A-arm/trailing-arm/coilover/wheel rendering, and RNDR-06 sfxr events
// ---------------------------------------------------------------------------

#[test]
fn tier2_sxs_world_wires_phys05_rndr02_and_rndr06() {
    let game_cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE).expect("game.toml valid");
    let mut mega = MegaBuffer::with_default_capacities();
    let meshes = upload_sxs_meshes(&mut mega).expect("upload SxS procedural meshes");

    // Hero triangle budget enforced by game.toml (<= 3000 tris).
    assert!(
        meshes.total_hero_tris <= game_cfg.art.max_hero_tris,
        "SxS hero tris {} exceeds game.toml max_hero_tris {}",
        meshes.total_hero_tris,
        game_cfg.art.max_hero_tris
    );
    assert_eq!(mega.mesh_count(), 5);

    // Compile & load the 3 procedural sfxr recipes (engine, skid, bump-stop) into NullAudioBackend.
    let mut audio_backend = NullAudioBackend::new(AudioLimits::default());
    let audio_bridge =
        SxsAudioBridge::compile_and_load(&mut audio_backend).expect("compile & load sfxr recipes");
    assert_ne!(audio_bridge.engine_hash, audio_bridge.skid_hash);
    assert_ne!(audio_bridge.skid_hash, audio_bridge.bump_stop_hash);
    assert_eq!(audio_backend.stats().loaded_buffers, 3);

    // Drop the SxS onto the washboard and drive with throttle + handbrake so engine, skid,
    // and bump-stop events all fire while rendering 13 articulated DrawInstances.
    let bvh = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let cfg = SxsConfig::default();
    let spawn = WorldVec3::new(
        WorldCoord::ZERO,
        WorldCoord::from_int(3),
        WorldCoord::from_int(10),
    );
    let mut driver = SimDriver::new(
        SxsCourseWorld(SxsWorld::at(
            0x5358_5302,
            [0x22; 32],
            spawn,
            FxQuat::IDENTITY,
        )),
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("SimDriver init");

    let mut tracker = SxsAudioTracker::new();
    let mut sink = AudioEventSink::new(AudioLimits::default());
    let mut saw_engine = false;
    let mut saw_skid = false;
    let mut saw_bump = false;

    for tick in 1_u64..=180 {
        let ctrl = SxsInput {
            throttle: 1000,
            brake: 0,
            steer: if tick % 40 < 20 { 450 } else { -450 },
            handbrake: u8::from(tick > 80 && tick.is_multiple_of(12)),
            input_ref_yaw: Angle::ZERO,
        };
        driver.set_input(SxsCourseInput::new(ctrl, Arc::clone(&bvh)));
        driver.tick();

        let art = SxsArticulation::derive(&driver.world().0, &cfg);
        let instances = build_sxs_draw_instances(&art, &meshes);
        assert_eq!(instances.len(), SXS_DRAW_INSTANCE_COUNT);

        // Verify distinct mesh roles are populated (chassis, 2 A-arms, 2 trailing-arms, 4 coilovers, 4 wheels).
        assert_eq!(instances[0].mesh, meshes.chassis);
        assert_eq!(instances[1].mesh, meshes.a_arm);
        assert_eq!(instances[4].mesh, meshes.a_arm);
        assert_eq!(instances[7].mesh, meshes.trailing_arm);
        assert_eq!(instances[10].mesh, meshes.trailing_arm);
        for c in 0..4 {
            let base = 1 + c * 3;
            assert_eq!(instances[base + 1].mesh, meshes.coilover);
            assert_eq!(instances[base + 2].mesh, meshes.wheel);
            for s in instances[base + 1].scale {
                assert!(s.is_finite() && s > 0.0);
            }
        }

        let batch = tracker.observe(&driver.world().0, &cfg, &ctrl);
        for ev in batch.iter() {
            match ev.kind {
                SxsAudioKind::Engine => saw_engine = true,
                SxsAudioKind::Skid => saw_skid = true,
                SxsAudioKind::BumpStop => saw_bump = true,
            }
        }
        audio_bridge.dispatch_to_sink(&batch, &mut sink);
        sink.drain_into(&mut audio_backend);
    }

    assert!(saw_engine, "expected sfxr engine event to fire");
    assert!(saw_skid, "expected sfxr skid event to fire");
    assert!(saw_bump, "expected sfxr bump-stop event to fire");
    assert!(
        audio_backend.stats().events_accepted >= 3,
        "NullAudioBackend must accept dispatched sfxr events"
    );
}

// ---------------------------------------------------------------------------
// Tier 4 (Fuzzing): Extreme audio-queue overflow & backend voice drops never
// feed back into SxsWorld state or chain_hash
// ---------------------------------------------------------------------------

#[test]
fn tier4_audio_queue_overflow_and_render_reads_never_perturb_world_hash() {
    let bvh = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let cfg = SxsConfig::default();
    let spawn = WorldVec3::new(
        WorldCoord::ZERO,
        WorldCoord::from_int(4),
        WorldCoord::from_int(12),
    );
    let init_world = SxsCourseWorld(SxsWorld::at(
        0x5358_5304,
        [0x44; 32],
        spawn,
        FxQuat::IDENTITY,
    ));

    // Tiny audio limits force continuous voice/queue drops during rapid bursts.
    let tiny_limits = AudioLimits {
        max_buffers: 8,
        max_total_samples: 4_000_000,
        max_active_voices: 1,
        max_queued_events: 2,
    };
    let mut audio_backend = NullAudioBackend::new(tiny_limits);
    let audio_bridge =
        SxsAudioBridge::compile_and_load(&mut audio_backend).expect("compile & load sfxr");
    let mut sink = AudioEventSink::new(tiny_limits);

    let mut mega = MegaBuffer::with_default_capacities();
    let meshes = upload_sxs_meshes(&mut mega).expect("upload meshes");

    let mut driver_a = SimDriver::new(
        init_world,
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("driver A");
    let mut driver_b = SimDriver::new(
        init_world,
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("driver B");
    let mut tracker = SxsAudioTracker::new();

    for tick in 1_u64..=200 {
        let ctrl = SxsInput {
            throttle: 1000,
            brake: if tick.is_multiple_of(10) { 800 } else { 0 },
            steer: if tick.is_multiple_of(2) { 900 } else { -900 },
            handbrake: 1,
            input_ref_yaw: Angle::ZERO,
        };
        let input = SxsCourseInput::new(ctrl, Arc::clone(&bvh));

        driver_a.set_input(input.clone());
        driver_a.tick();

        driver_b.set_input(input);
        driver_b.tick();

        let art = SxsArticulation::derive(&driver_b.world().0, &cfg);
        let _instances = build_sxs_draw_instances(&art, &meshes);

        // Deliberately spam multiple batches without draining every tick to force drops.
        let batch = tracker.observe(&driver_b.world().0, &cfg, &ctrl);
        for _ in 0..4 {
            audio_bridge.dispatch_to_sink(&batch, &mut sink);
        }
        if tick.is_multiple_of(5) {
            sink.drain_into(&mut audio_backend);
        }

        assert_eq!(driver_a.state_hash(), driver_b.state_hash());
        assert_eq!(driver_a.chain_hash(), driver_b.chain_hash());
    }

    assert!(
        sink.dropped_events() > 0 || audio_backend.stats().events_dropped > 0,
        "expected forced queue/voice drops under tiny limits"
    );
}
