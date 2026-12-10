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
pub mod budget;
pub mod sim;

pub use articulation::{ArmKind, CornerArticulation, PartTransform, SxsArticulation};
pub use audio_events::{
    ENGINE_CHANNEL_INDEX, MAX_AUDIO_EVENTS_PER_TICK, SFXR_BUMP_STOP_RECIPE_JSON,
    SFXR_ENGINE_RECIPE_JSON, SFXR_SKID_RECIPE_JSON, SxsAudioBatch, SxsAudioEvent, SxsAudioKind,
    SxsAudioTracker,
};
pub use budget::{
    ArtBudgets, BudgetError, GameConfig, GameMetadata, MemoryBudgets, parse_and_validate_game_toml,
};
pub use sim::{
    DEFAULT_SPAWN_Y, SxsChassis, SxsCourseInput, SxsCourseWorld, SxsInput, SxsWorld,
    build_flat_ground_bvh, build_washboard_course,
};

/// Raw `game.toml` manifest embedded at compile time for native and `wasm32` validation.
pub const GAME_TOML_SOURCE: &str = include_str!("../game.toml");
