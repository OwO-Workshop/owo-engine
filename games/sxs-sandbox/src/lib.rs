//! SxS / UTV 4-Biome Driving Sandbox — isolated OwO Engine dogfood workspace.
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

pub mod articulation;
pub mod audio_events;
pub mod biomes;
pub mod budget;
pub mod ghost;
pub mod golden;
pub mod hud;
pub mod play_bridge;
pub mod sandbox;
pub mod script_api;
pub mod sim;

pub use articulation::{ArmKind, CornerArticulation, PartTransform, SxsArticulation};
pub use audio_events::{
    ENGINE_CHANNEL_INDEX, MAX_AUDIO_EVENTS_PER_TICK, SFXR_BUMP_STOP_RECIPE_JSON,
    SFXR_ENGINE_RECIPE_JSON, SFXR_SKID_RECIPE_JSON, SxsAudioBatch, SxsAudioEvent, SxsAudioKind,
    SxsAudioTracker,
};
pub use biomes::{
    BIOME_COUNT, BIOME_TRIGGER_KIND, BIOME_ZONES, BiomeChunkMap, BiomeId, BiomeZone,
    HERO_SXS_PARTS, HeroSxsPart, KitCategory, MODULAR_KIT_CATALOG, ModularKitPiece,
    SANDBOX_WORLD_SEED, ZONE_HALF_WIDTH_M, ZONE_LENGTH_M, base_sandbox_palette, biome_at_world_pos,
    biome_at_z, biome_palette, biome_terrain_height, biome_zone, build_four_biome_bvh,
    build_four_biome_sim_colliders, build_four_biome_triggers, chunk_priorities_for_pos,
    hero_sxs_max_total_tris, validate_palette_lut,
};
pub use budget::{
    ArtBudgets, BudgetError, GameConfig, GameMetadata, MemoryBudgets, parse_and_validate_game_toml,
};
pub use ghost::{
    GhostRaceError, GhostStreamState, GhostSyncDelta, MAX_GHOST_TAPE_TICKS, SXS_TAPE_TICK_RATE_HZ,
    SxsGhostRaceSession, SxsGhostTickReport, compute_ghost_sync_delta, decode_sxs_ghost_fragment,
    decode_sxs_ghost_fragment_with_limits,
};
pub use golden::{
    GOLDEN_BIOME_DEFAULT_TICKS, GoldenBiomeReport, GoldenBiomeScenario, GoldenTapeError,
    SXS_SOAK_DEFAULT_TICKS, SXS_SOAK_SEED, SxsSoakReport, aggregate_golden_corpus_hash,
    golden_biome_input_for_tick, record_biome_golden_tape, run_sxs_autonomous_soak,
    verify_biome_golden_tape, verify_biome_golden_tape_bytes,
};
pub use hud::{
    SXS_HUD_CHAIN_HASH_OFFSET, SXS_HUD_FLAG_AIRBORNE, SXS_HUD_FLAG_GHOST_ACTIVE,
    SXS_HUD_FLAG_SCRIPT_FAULT, SXS_HUD_SCHEMA_VERSION, SXS_HUD_SCRIPT_USER_SLOT_START,
    SXS_HUD_SLOT_COUNT, SXS_HUD_USER_SLOT_COUNT, SXS_HUD_USER_SLOT_OFFSET, SxsHudTelemetry,
    SxsHudUserSlot,
};
pub use play_bridge::{
    MAX_WATCH_EVENT_BYTES, PLAY_BTN_HANDBRAKE, PLAY_BTN_REVERSE, SxsPlayEventSummary,
    SxsPlaySessionBridge, sxs_input_from_play_snapshot, sxs_input_to_play_snapshot,
};
pub use sandbox::{
    DRIVER_BOT_RHAI, DUNE_RUNNER_RHAI, ROCK_CRAWLER_RHAI, SandboxCheckpoint, SandboxMode,
    SandboxModeState, SxsPreset, SxsRewindMeta, SxsSandboxError, SxsSandboxSession,
    SxsSandboxStepInput, SxsSandboxTickReport, SxsSandboxWorld, default_sandbox_checkpoints,
    four_biome_loop_checkpoints,
};
pub use script_api::{
    CMD_BONUS_SCORE, CMD_BOT_DRIVE, CMD_HUD_USER, CMD_SET_DRIVETRAIN, CMD_SET_MODE, CMD_SET_TUNING,
    MAX_SCRIPT_BONUS_DELTA, SXS_PRESET_SCRIPT_ID, apply_sxs_tuning_payload,
    parse_bot_drive_payload, populate_sxs_query_view, populate_sxs_query_view_with_target,
    register_sxs_rhai_api,
};
pub use sim::{
    DEFAULT_SPAWN_Y, SXS_TAPE_FRAME_BYTES, SxsChassis, SxsCourseInput, SxsCourseWorld, SxsInput,
    SxsWorld, build_flat_ground_bvh, build_washboard_course,
};

/// Raw `game.toml` manifest embedded at compile time for native and `wasm32` validation.
pub const GAME_TOML_SOURCE: &str = include_str!("../game.toml");
