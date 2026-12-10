//! 4-tier verification tests (`RULE-030`) for `GAME-01` (`games/sxs-sandbox/`).

use std::path::Path;

use owo_engine_asset::{
    DEFAULT_MAX_CHUNK_VRAM_BYTES, DEFAULT_MAX_CORE_PACK_BYTES, DEFAULT_MAX_HERO_TRIS,
    DEFAULT_MAX_LOCAL_COORD, DEFAULT_MAX_PROP_TRIS, DEFAULT_MAX_SCENE_TRIS,
    DEFAULT_MAX_TEXTURE_DIM, MeshClass, TextureFilter,
};
use owo_engine_math::{Angle, Fixed};
use owo_engine_sim::{SimDriver, SnapshotRing, VisualCameraMode, World};
use sxs_sandbox::budget::{
    MAX_FIXED_TICK_HZ, MAX_FRAME_DECODE_BUDGET_MS, MAX_LRU_CACHE_MB, MIN_FIXED_TICK_HZ,
    MIN_FRAME_DECODE_BUDGET_MS, MIN_LRU_CACHE_MB,
};
use sxs_sandbox::{
    BudgetError, GAME_TOML_SOURCE, SxsInput, SxsWorld, parse_and_validate_game_toml,
};

fn replace_key(src: &str, key: &str, replacement_line: &str) -> String {
    let prefix = format!("{key} =");
    let mut replaced = false;
    let out: Vec<String> = src
        .lines()
        .map(|line| {
            if line.trim_start().starts_with(&prefix) {
                replaced = true;
                replacement_line.to_owned()
            } else {
                line.to_owned()
            }
        })
        .collect();
    assert!(replaced, "key '{key}' not found in fixture");
    out.join("\n")
}

fn check_isolated_manifest(cargo_toml: &str) -> Result<(), &'static str> {
    if !cargo_toml.lines().any(|line| line.trim() == "[workspace]") {
        return Err("missing [workspace]");
    }
    if !cargo_toml.contains("../../crates/owo-engine-math")
        || !cargo_toml.contains("../../crates/owo-engine-sim")
        || !cargo_toml.contains("../../crates/owo-engine-asset")
    {
        return Err("missing ../../crates/owo-engine-* path deps");
    }
    if cargo_toml.contains("owo-engine-daemon") {
        return Err("forbidden host-only owo-engine-daemon dependency");
    }
    Ok(())
}

fn input_for_tick(tick: u64) -> SxsInput {
    let steer = i16::try_from((tick % 21) as i64 - 10).expect("small steer");
    SxsInput {
        throttle: 1000,
        brake: if tick.is_multiple_of(15) { 400 } else { 0 },
        steer,
        handbrake: u8::from(tick.is_multiple_of(30)),
        input_ref_yaw: Angle::from_degrees_int(i32::try_from(tick * 3).expect("deg")),
    }
}

// ---------------------------------------------------------------------------
// Tier 1 (Unit): game.toml validates cleanly against PS1/N64 art & LRU schema
// ---------------------------------------------------------------------------

#[test]
fn tier1_live_game_toml_validates_against_engine_budgets() {
    let cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE)
        .expect("games/sxs-sandbox/game.toml must validate cleanly");

    assert_eq!(cfg.game.id, "sxs-sandbox");
    assert_eq!(cfg.game.fixed_tick_hz, 60);
    assert_eq!(
        cfg.game.biomes,
        vec![
            "red-rock-canyon",
            "desert-dunes",
            "alpine-mud-forest",
            "glacier-ridge"
        ]
    );

    let bake = cfg.to_bake_budgets();
    assert!(bake.max_hero_tris <= DEFAULT_MAX_HERO_TRIS);
    assert!(bake.max_prop_tris <= DEFAULT_MAX_PROP_TRIS);
    assert!(bake.max_scene_tris <= DEFAULT_MAX_SCENE_TRIS);
    assert!(bake.max_texture_dim <= DEFAULT_MAX_TEXTURE_DIM);
    assert!(bake.max_local_coord <= DEFAULT_MAX_LOCAL_COORD);
    assert!(bake.max_core_pack_bytes <= DEFAULT_MAX_CORE_PACK_BYTES);
    assert!(bake.max_chunk_vram_bytes <= DEFAULT_MAX_CHUNK_VRAM_BYTES);

    // Cross-check directly with owo_engine_asset::BakeBudgets validators.
    bake.validate_mesh_tris("sxs_hero", MeshClass::Hero, bake.max_hero_tris)
        .expect("hero ceiling must pass");
    bake.validate_mesh_tris("boulder_prop", MeshClass::Prop, bake.max_prop_tris)
        .expect("prop ceiling must pass");
    bake.validate_scene_tris(bake.max_scene_tris)
        .expect("scene ceiling must pass");
    bake.validate_texture(
        "rock_albedo",
        u32::from(bake.max_texture_dim),
        u32::from(bake.max_texture_dim),
        cfg.art.clut_bits,
        cfg.art.texture_filter,
    )
    .expect("texture ceiling must pass");
    bake.validate_fixed_coord(
        "origin",
        'x',
        Fixed::from_int(i16::try_from(bake.max_local_coord).expect("coord fits i16")),
    )
    .expect("local coord ceiling must pass");
    bake.validate_core_size(bake.max_core_pack_bytes)
        .expect("core.lpak ceiling must pass");
    bake.validate_chunk_vram("red-rock-canyon", bake.max_chunk_vram_bytes)
        .expect("chunk VRAM ceiling must pass");
}

#[test]
fn tier1_rejects_out_of_budget_art_and_memory_values() {
    let cases = [
        (
            "max_hero_tris",
            format!("max_hero_tris = {}", DEFAULT_MAX_HERO_TRIS + 1),
        ),
        (
            "max_prop_tris",
            format!("max_prop_tris = {}", DEFAULT_MAX_PROP_TRIS + 1),
        ),
        (
            "max_scene_tris",
            format!("max_scene_tris = {}", DEFAULT_MAX_SCENE_TRIS + 1),
        ),
        ("max_texture_dim", "max_texture_dim = 256".to_owned()),
        ("max_texture_dim", "max_texture_dim = 96".to_owned()),
        ("clut_bits", "clut_bits = 16".to_owned()),
        ("texture_filter", "texture_filter = \"linear\"".to_owned()),
        ("allow_pbr_maps", "allow_pbr_maps = true".to_owned()),
        (
            "max_local_coord",
            format!("max_local_coord = {}", DEFAULT_MAX_LOCAL_COORD + 1),
        ),
        (
            "max_core_pack_bytes",
            format!("max_core_pack_bytes = {}", DEFAULT_MAX_CORE_PACK_BYTES + 1),
        ),
        (
            "max_chunk_vram_bytes",
            format!(
                "max_chunk_vram_bytes = {}",
                u64::from(DEFAULT_MAX_CHUNK_VRAM_BYTES) + 1
            ),
        ),
        (
            "lru_cache_mb",
            format!("lru_cache_mb = {}", MIN_LRU_CACHE_MB - 1),
        ),
        (
            "lru_cache_mb",
            format!("lru_cache_mb = {}", MAX_LRU_CACHE_MB + 1),
        ),
        (
            "frame_decode_budget_ms",
            format!(
                "frame_decode_budget_ms = {}",
                MIN_FRAME_DECODE_BUDGET_MS - 1
            ),
        ),
        (
            "frame_decode_budget_ms",
            format!(
                "frame_decode_budget_ms = {}",
                MAX_FRAME_DECODE_BUDGET_MS + 1
            ),
        ),
        (
            "fixed_tick_hz",
            format!("fixed_tick_hz = {}", MIN_FIXED_TICK_HZ - 1),
        ),
        (
            "fixed_tick_hz",
            format!("fixed_tick_hz = {}", MAX_FIXED_TICK_HZ + 1),
        ),
    ];

    for (key, replacement) in cases {
        let mutated = replace_key(GAME_TOML_SOURCE, key, &replacement);
        let err = parse_and_validate_game_toml(&mutated)
            .expect_err(&format!("expected rejection for `{replacement}`"));
        assert!(
            matches!(
                err,
                BudgetError::OutOfBudget { .. } | BudgetError::InvalidValue { .. }
            ),
            "unexpected error kind for `{replacement}`: {err}"
        );
    }
}

#[test]
fn tier1_rejects_malformed_syntax_duplicates_controls_and_floats() {
    // Float literal must be rejected (zero-float policy).
    let float_toml = replace_key(GAME_TOML_SOURCE, "max_hero_tris", "max_hero_tris = 1500.5");
    assert!(parse_and_validate_game_toml(&float_toml).is_err());

    // Malformed integer syntax (leading zero, edge/double underscores).
    for bad_int in ["060", "_60", "60_", "6__0", "-60"] {
        let bad = replace_key(
            GAME_TOML_SOURCE,
            "fixed_tick_hz",
            &format!("fixed_tick_hz = {bad_int}"),
        );
        assert!(
            matches!(
                parse_and_validate_game_toml(&bad),
                Err(BudgetError::InvalidValue { .. })
            ),
            "expected rejection for `fixed_tick_hz = {bad_int}`"
        );
    }

    // Duplicate section header must be rejected.
    let dup_section = format!("{GAME_TOML_SOURCE}\n[game]\n");
    assert!(matches!(
        parse_and_validate_game_toml(&dup_section),
        Err(BudgetError::DuplicateSection {
            section: "game",
            ..
        })
    ));

    // NUL byte and control chars must be rejected.
    let nul_toml = format!("{GAME_TOML_SOURCE}\0");
    assert!(matches!(
        parse_and_validate_game_toml(&nul_toml),
        Err(BudgetError::Syntax { .. })
    ));
    let ctrl_title = replace_key(GAME_TOML_SOURCE, "title", "title = \"SxS\x07Sandbox\"");
    assert!(matches!(
        parse_and_validate_game_toml(&ctrl_title),
        Err(BudgetError::Syntax { .. })
    ));

    // Trailing comma in TOML string array is accepted cleanly.
    let trailing_comma = replace_key(
        GAME_TOML_SOURCE,
        "biomes",
        "biomes = [\"red-rock-canyon\",]",
    );
    assert!(parse_and_validate_game_toml(&trailing_comma).is_ok());

    // Unknown key must be rejected fail-closed.
    let unknown_key = format!("{GAME_TOML_SOURCE}\nrogue_knob = 42\n");
    assert!(matches!(
        parse_and_validate_game_toml(&unknown_key),
        Err(BudgetError::UnknownKey { .. })
    ));

    // Duplicate key must be rejected.
    let dup_key = format!("{GAME_TOML_SOURCE}\nlru_cache_mb = 64\n");
    assert!(matches!(
        parse_and_validate_game_toml(&dup_key),
        Err(BudgetError::DuplicateKey { .. })
    ));

    // Missing required key must be rejected.
    let missing_key: String = GAME_TOML_SOURCE
        .lines()
        .filter(|line| !line.trim_start().starts_with("lru_cache_mb ="))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(matches!(
        parse_and_validate_game_toml(&missing_key),
        Err(BudgetError::MissingKey {
            section: "budgets.memory",
            key: "lru_cache_mb"
        })
    ));

    // Cross-field invariant: prop tris cannot exceed hero tris.
    let inverted = replace_key(GAME_TOML_SOURCE, "max_hero_tris", "max_hero_tris = 200");
    assert!(matches!(
        parse_and_validate_game_toml(&inverted),
        Err(BudgetError::OutOfBudget { .. })
    ));
}

// ---------------------------------------------------------------------------
// Tier 2 (Integration): isolated workspace manifest & feature-unification guard
// ---------------------------------------------------------------------------

#[test]
fn tier2_workspace_manifest_is_isolated_and_host_daemon_free() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = std::fs::read_to_string(manifest_dir.join("Cargo.toml"))
        .expect("games/sxs-sandbox/Cargo.toml must be readable");

    check_isolated_manifest(&cargo_toml).expect("live Cargo.toml must pass isolation guard");
    assert!(
        manifest_dir.join("Cargo.lock").is_file(),
        "games/sxs-sandbox must own its own Cargo.lock"
    );
    let lock_contents = std::fs::read_to_string(manifest_dir.join("Cargo.lock"))
        .expect("games/sxs-sandbox/Cargo.lock must be readable");
    assert!(
        !lock_contents.contains("owo-engine-daemon"),
        "games/sxs-sandbox/Cargo.lock must exclude host-only owo-engine-daemon"
    );
    let pres_toml = std::fs::read_to_string(
        manifest_dir
            .join("crates")
            .join("sxs-presentation")
            .join("Cargo.toml"),
    )
    .expect("sxs-presentation Cargo.toml must be readable");
    assert!(
        !pres_toml.contains("owo-engine-daemon"),
        "sxs-presentation Cargo.toml must exclude host-only owo-engine-daemon"
    );
    assert!(
        manifest_dir.join("game.toml").is_file(),
        "games/sxs-sandbox/game.toml must exist on disk"
    );

    // Negative isolation checks: missing [workspace] and injected host-only daemon dep.
    let no_ws = cargo_toml.replace("[workspace]", "# removed");
    assert_eq!(check_isolated_manifest(&no_ws), Err("missing [workspace]"));
    let with_daemon = format!(
        "{cargo_toml}\nowo-engine-daemon = {{ path = \"../../crates/owo-engine-daemon\" }}\n"
    );
    assert_eq!(
        check_isolated_manifest(&with_daemon),
        Err("forbidden host-only owo-engine-daemon dependency")
    );
}

// ---------------------------------------------------------------------------
// Tier 3 (Sim): SxsWorld stub compiles for native + wasm32 & baseline parity
// ---------------------------------------------------------------------------

fn drive_baseline_sequence() -> (u64, [u8; 32], [u8; 32]) {
    let world = SxsWorld::new(0x5358_5330_0000_0001, [0xA5; 32]);
    assert!(world.header_is_at_offset_zero());
    let mut driver = SimDriver::new(world, SxsInput::default()).expect("driver init");

    for tick in 1_u64..=120 {
        driver
            .set_input_for_tick(tick, input_for_tick(tick))
            .expect("input tick match");
        let receipt = driver.try_tick().expect("tick stamp-assert");
        assert_eq!(receipt.tick, tick);
    }

    (
        driver.tick_count(),
        driver.state_hash(),
        driver.chain_hash(),
    )
}

#[test]
fn tier3_sim_stub_determinism_rewind_and_camera_isolation() {
    let (ticks_a, state_a, chain_a) = drive_baseline_sequence();
    let (ticks_b, state_b, chain_b) = drive_baseline_sequence();
    assert_eq!(ticks_a, 120);
    assert_eq!(ticks_a, ticks_b);
    assert_eq!(state_a, state_b);
    assert_eq!(chain_a, chain_b);

    // VisualCamera mutation must never alter state_hash or chain_hash.
    let mut driver = SimDriver::new(
        SxsWorld::new(0x5358_5330_0000_0001, [0xA5; 32]),
        SxsInput::default(),
    )
    .expect("driver init");
    let mut ring = SnapshotRing::try_new(8).expect("ring init");
    ring.push(driver.snapshot()).expect("push tick 0");

    for tick in 1_u64..=120 {
        driver.visual_camera_mut().mode = if tick.is_multiple_of(2) {
            VisualCameraMode::Orbit
        } else {
            VisualCameraMode::FreeFly
        };
        driver.visual_camera_mut().orbit_yaw =
            Angle::from_degrees_int(i32::try_from(tick * 17).expect("deg"));
        driver.set_input(input_for_tick(tick));
        driver.tick();
        if tick == 60 {
            ring.push(driver.snapshot()).expect("push tick 60");
        }
    }
    assert_eq!(driver.state_hash(), state_a);
    assert_eq!(driver.chain_hash(), chain_a);

    // Rewind to tick 60 and replay ticks 61..=120 -> bit-exact match.
    let restored = driver.rewind_from_ring(&mut ring, 60).expect("rewind");
    assert_eq!(restored, 60);
    for tick in 61_u64..=120 {
        driver.set_input(input_for_tick(tick));
        driver.tick();
    }
    assert_eq!(driver.state_hash(), state_a);
    assert_eq!(driver.chain_hash(), chain_a);
}

// ---------------------------------------------------------------------------
// Tier 4 (Fuzzing): deterministic adversarial mutation sweep on game.toml
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_adversarial_game_toml_mutations_never_panic_and_reject_invalid() {
    let mut rng_state: u64 = 0xDEAD_BEEF_CAFE_0033;
    let mut next_u64 = || {
        rng_state = rng_state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        rng_state
    };

    let budget_keys = [
        ("max_hero_tris", u64::from(DEFAULT_MAX_HERO_TRIS)),
        ("max_prop_tris", u64::from(DEFAULT_MAX_PROP_TRIS)),
        ("max_scene_tris", u64::from(DEFAULT_MAX_SCENE_TRIS)),
        ("max_texture_dim", u64::from(DEFAULT_MAX_TEXTURE_DIM)),
        (
            "max_local_coord",
            u64::from(DEFAULT_MAX_LOCAL_COORD.unsigned_abs()),
        ),
        ("max_core_pack_bytes", DEFAULT_MAX_CORE_PACK_BYTES),
        (
            "max_chunk_vram_bytes",
            u64::from(DEFAULT_MAX_CHUNK_VRAM_BYTES),
        ),
        ("lru_cache_mb", u64::from(MAX_LRU_CACHE_MB)),
        (
            "frame_decode_budget_ms",
            u64::from(MAX_FRAME_DECODE_BUDGET_MS),
        ),
        ("fixed_tick_hz", u64::from(MAX_FIXED_TICK_HZ)),
    ];

    for i in 0..200_u64 {
        let idx = usize::try_from(next_u64() % u64::try_from(budget_keys.len()).expect("len"))
            .expect("idx");
        let (key, limit) = budget_keys[idx];
        let bad_val = match i % 4 {
            0 => limit.saturating_add(1 + (next_u64() % 10_000)),
            1 => 0,
            2 => u64::MAX,
            _ => limit.saturating_add(1),
        };
        let mutated = replace_key(GAME_TOML_SOURCE, key, &format!("{key} = {bad_val}"));
        let res = parse_and_validate_game_toml(&mutated);
        assert!(
            res.is_err(),
            "fuzzer mutation `{key} = {bad_val}` must be rejected"
        );
    }

    // Verify valid TextureFilter enum round-trip.
    let cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE).expect("valid config");
    assert_eq!(cfg.art.texture_filter, TextureFilter::Nearest);
}
