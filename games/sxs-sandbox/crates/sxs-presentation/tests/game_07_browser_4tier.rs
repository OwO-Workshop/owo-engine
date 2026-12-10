//! 4-Tier verification suite (`RULE-030`) for `GAME-07`:
//! Playable, scriptable, and agent-drivable SxS browser runtime & zero-import WASM C-ABI.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;

use owo_engine_math::{FxQuat, WorldCoord, WorldVec3};
use owo_engine_sim::hex_encode_32;
use owo_engine_web::WasmBackendKind;
use sxs_presentation::{
    AUDIO_FRAME_SAMPLES, BROWSER_MAP_HASH, FB_BYTE_LEN, INPUT_BIT_BRAKE, INPUT_BIT_HANDBRAKE,
    INPUT_BIT_REVERSE, INPUT_BIT_STEER_LEFT, INPUT_BIT_STEER_RIGHT, INPUT_BIT_THROTTLE, IO_BUF_CAP,
    SxsBrowserRuntime, decode_input_bits, wasm_abi,
};
use sxs_sandbox::{
    DEFAULT_SPAWN_Y, DRIVER_BOT_RHAI, GhostStreamState, SANDBOX_WORLD_SEED,
    SXS_HUD_FLAG_GHOST_ACTIVE, SandboxMode, SxsPreset, SxsSandboxSession, build_four_biome_bvh,
    four_biome_loop_checkpoints,
};

#[test]
fn tier1_input_bitmask_decoding_and_bounds() {
    let idle = decode_input_bits(0);
    assert_eq!(idle.throttle, 0);
    assert_eq!(idle.brake, 0);
    assert_eq!(idle.steer, 0);
    assert_eq!(idle.handbrake, 0);

    let gas_left = decode_input_bits(INPUT_BIT_THROTTLE | INPUT_BIT_STEER_LEFT);
    assert_eq!(gas_left.throttle, 1_000);
    assert_eq!(gas_left.steer, -1_000);
    assert_eq!(gas_left.brake, 0);

    let brake_right_hb =
        decode_input_bits(INPUT_BIT_BRAKE | INPUT_BIT_STEER_RIGHT | INPUT_BIT_HANDBRAKE);
    assert_eq!(brake_right_hb.brake, 1_000);
    assert_eq!(brake_right_hb.steer, 1_000);
    assert_eq!(brake_right_hb.handbrake, 1);

    // Opposite steering keys cancel cleanly.
    let cancel_steer = decode_input_bits(INPUT_BIT_STEER_LEFT | INPUT_BIT_STEER_RIGHT);
    assert_eq!(cancel_steer.steer, 0);

    let rev = decode_input_bits(INPUT_BIT_REVERSE);
    assert_eq!(rev.throttle, -800);
    assert_eq!(rev.brake, 0);
}

#[test]
fn tier1_renderer_determinism_rhai_lkg_and_tape_roundtrip() {
    let mut rt_a = SxsBrowserRuntime::new(WasmBackendKind::WebGpu).expect("rt_a");
    let mut rt_b = SxsBrowserRuntime::new(WasmBackendKind::WebGpu).expect("rt_b");

    // 1. Framebuffer bounds, non-empty varied RGBA pixels, and bit-exact determinism.
    assert_eq!(rt_a.fb_bytes().len(), FB_BYTE_LEN);
    assert_eq!(rt_a.fb_bytes(), rt_b.fb_bytes());
    let mut distinct_rgb = std::collections::BTreeSet::new();
    for px in rt_a.fb_bytes().as_chunks::<4>().0 {
        assert_eq!(px[3], 255, "all framebuffer pixels must have opaque alpha");
        distinct_rgb.insert([px[0], px[1], px[2]]);
    }
    assert!(
        distinct_rgb.len() > 20,
        "3D rasterizer should render sky, terrain, checkpoints, and SxS with varied colors (got {})",
        distinct_rgb.len()
    );

    // 2. Step 30 ticks with throttle and verify audio PCM + #tape= export/reload.
    for _ in 0..30 {
        rt_a.step_bits(INPUT_BIT_THROTTLE).expect("step");
    }
    assert_eq!(rt_a.audio_pcm().len(), AUDIO_FRAME_SAMPLES);
    assert!(
        rt_a.audio_pcm()
            .iter()
            .all(|s| s.is_finite() && s.abs() <= 1.0),
        "all audio PCM samples must be finite and in [-1.0, 1.0]"
    );

    let tape_frag = rt_a.export_tape_fragment().expect("export #tape=");
    assert!(tape_frag.starts_with("#tape="));

    // Load exported #tape= into fresh runtime as synchronized ghost racer.
    let ghost_ticks = rt_b.load_tape_fragment(&tape_frag).expect("load #tape=");
    assert_eq!(ghost_ticks, 30);
    assert_eq!(rt_b.ghost_state(), GhostStreamState::Syncing);
    assert_ne!(rt_b.hud_slice()[8] & SXS_HUD_FLAG_GHOST_ACTIVE, 0);

    // 3. Rhai hot-eval applies valid scripts and retains LKG AST on syntax error.
    let valid_custom = r#"
        fn on_init(q, cmds) {
            cmds.emit("sxs.hud_user", #{ slot: 12, value: 777 });
        }
        fn on_tick(q, cmds) {
            cmds.emit("sxs.hud_user", #{ slot: 12, value: 777 });
        }
    "#;
    rt_a.eval_rhai(valid_custom).expect("valid custom Rhai");
    rt_a.step_bits(0).expect("step after valid rhai");
    assert_eq!(rt_a.hud_slice()[24 + 12], 777);

    // Broken syntax must fail closed, record error, and retain LKG slot=777 behavior.
    let err = rt_a
        .eval_rhai("fn on_tick(q, cmds) { let broken = 1.5 + ;;; }")
        .expect_err("syntax error must be rejected");
    assert!(!err.is_empty());
    assert!(!rt_a.last_error().is_empty());
    rt_a.step_bits(0).expect("step after rejected rhai");
    assert_eq!(
        rt_a.hud_slice()[24 + 12],
        777,
        "LKG AST must remain active after rejected Rhai hot-eval"
    );

    // 4. Play bridge observe/act/rewind round-trip.
    let tick_before = rt_a.tick_count();
    let hash_before = rt_a.chain_hash_hex();
    let obs_after = rt_a.play_act(0, 0, 32_767, 15).expect("play_act");
    assert!(obs_after.contains("\"topic\":\"engine.play.tick\""));
    assert_eq!(rt_a.tick_count(), tick_before + 15);
    let _obs_rewound = rt_a.play_rewind(tick_before).expect("play_rewind");
    assert_eq!(rt_a.tick_count(), tick_before);
    assert_eq!(rt_a.chain_hash_hex(), hash_before);
}

#[test]
fn tier3_sim_driver_bot_parity_with_native_sxs_sandbox() {
    let ticks = 180u64;

    // 1. Browser runtime running driver_bot.rhai cleanly from tick 0.
    let mut rt = SxsBrowserRuntime::new(WasmBackendKind::WebGpu).expect("browser rt");
    rt.set_bot(true).expect("enable driver_bot");
    rt.reset().expect("reset at tick 0 with driver_bot");
    for _ in 0..ticks {
        rt.step_bits(0).expect("bot step");
    }

    // 2. Native SxsSandboxSession with identical seed, map_hash, checkpoints, mode, and DRIVER_BOT_RHAI.
    let bvh = Arc::new(build_four_biome_bvh());
    let mut native = SxsSandboxSession::with_script_source(
        SANDBOX_WORLD_SEED,
        BROWSER_MAP_HASH,
        WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::ZERO),
        FxQuat::IDENTITY,
        DRIVER_BOT_RHAI,
        four_biome_loop_checkpoints(),
        Arc::clone(&bvh),
    )
    .expect("native session");
    native.set_mode(SandboxMode::Checkpoint);
    for _ in 0..ticks {
        let _ = native
            .step_bot_tick(Arc::clone(&bvh))
            .expect("native bot step");
    }

    assert_eq!(
        rt.state_hash_hex(),
        "48dd7a0c9f39ba7632b329d1210a4d7a48780130fece11b725d2b18f5d31ab10"
    );
    assert_eq!(
        rt.chain_hash_hex(),
        "26f31306a63ed3d20279d7a7d72f20b332d5f0443472f14bb251827b5d96d1c9"
    );
    assert_eq!(
        rt.state_hash_hex(),
        hex_encode_32(&native.driver().state_hash()),
        "browser runtime state_hash must match native sxs-sandbox bit-for-bit"
    );
    assert_eq!(
        rt.chain_hash_hex(),
        hex_encode_32(&native.driver().chain_hash()),
        "browser runtime chain_hash must match native sxs-sandbox bit-for-bit"
    );
}

#[test]
fn tier4_fuzz_malformed_scripts_corrupt_tapes_oob_wasm_args_and_rapid_toggles() {
    assert_eq!(wasm_abi::sxs_init(1), 1);
    assert_eq!(wasm_abi::sxs_fb_width(), 320);
    assert_eq!(wasm_abi::sxs_fb_height(), 180);
    assert_eq!(wasm_abi::sxs_fb_len(), FB_BYTE_LEN as u32);
    assert_eq!(wasm_abi::sxs_hud_len(), 40);
    assert_eq!(wasm_abi::sxs_io_buf_cap(), IO_BUF_CAP as u32);

    // Out-of-range io_buf lengths must fail closed with -1 (zero panics/traps).
    assert_eq!(wasm_abi::sxs_eval_rhai(u32::MAX), -1);
    assert_eq!(wasm_abi::sxs_eval_rhai((IO_BUF_CAP + 1) as u32), -1);
    assert_eq!(wasm_abi::sxs_load_tape(u32::MAX), -1);
    assert_eq!(wasm_abi::sxs_load_tape((IO_BUF_CAP + 1) as u32), -1);

    // Invalid preset / mode / rewind arguments must fail closed.
    assert_eq!(wasm_abi::sxs_set_preset(99), 0);
    assert_eq!(wasm_abi::sxs_set_preset(u32::MAX), 0);
    assert_eq!(wasm_abi::sxs_set_mode(99), 0);
    assert_eq!(wasm_abi::sxs_set_mode(u32::MAX), 0);
    assert_eq!(wasm_abi::sxs_play_rewind(999_999), -1);
    assert!(
        wasm_abi::sxs_get_last_error() > 0,
        "sxs_play_rewind error must be recorded in last_error"
    );

    // Fuzz malformed Rhai scripts, corrupt #tape= fragments, and rapid toggles on SxsBrowserRuntime.
    let mut rt = SxsBrowserRuntime::new(WasmBackendKind::WebGl2).expect("rt");
    let bad_scripts = [
        "",
        "   ",
        "fn on_tick( { broken",
        "let x = 3.14159;",
        "while true { }",
        "\0\x01\x02invalid",
        "fn on_init(q, c) { undefined_fn(); }",
    ];
    for src in bad_scripts {
        let _ = rt.eval_rhai(src);
        rt.step_bits(INPUT_BIT_THROTTLE)
            .expect("sim stays healthy after bad script");
    }

    let bad_tapes = [
        "",
        "#tape=",
        "#tape=!!!not-base64!!!",
        "#tape=AAAA\0BBBB",
        "#tape=AAAAAAAAAA",
        "https://example.invalid/#tape=corrupt",
    ];
    for frag in bad_tapes {
        assert!(rt.load_tape_fragment(frag).is_err());
        rt.step_bits(INPUT_BIT_STEER_LEFT)
            .expect("sim stays healthy after bad tape");
    }

    // Rapid preset / mode / bot / rewind / reset churn.
    let presets = [
        SxsPreset::Default,
        SxsPreset::RockCrawler,
        SxsPreset::DuneRunner,
    ];
    let modes = [
        SandboxMode::FreeRoam,
        SandboxMode::Checkpoint,
        SandboxMode::Jump,
        SandboxMode::RockCrawl,
    ];
    for i in 0..40usize {
        rt.set_preset(presets[i % presets.len()]).expect("preset");
        rt.set_mode(modes[i % modes.len()]);
        rt.set_bot(i % 3 == 0).expect("bot");
        rt.step_bits((i as u32) & 0x1F).expect("step");
        rt.render();
        if i % 10 == 9 {
            let target = rt.tick_count().saturating_sub(3);
            let _ = rt.play_rewind(target);
        }
        if i == 25 {
            rt.reset().expect("reset");
        }
    }
    assert!(rt.tick_count() > 0);
    assert_eq!(wasm_abi::sxs_reset(), 1);
}
