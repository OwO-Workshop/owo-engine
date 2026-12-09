//! SxS / UTV 4-Biome Driving Sandbox — isolated OwO Engine dogfood workspace.
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

pub mod budget;
pub mod sim;

pub use budget::{
    ArtBudgets, BudgetError, GameConfig, GameMetadata, MAX_FIXED_TICK_HZ,
    MAX_FRAME_DECODE_BUDGET_MS, MAX_LRU_CACHE_MB, MIN_FIXED_TICK_HZ, MIN_FRAME_DECODE_BUDGET_MS,
    MIN_LRU_CACHE_MB, MemoryBudgets, parse_and_validate_game_toml,
};
pub use sim::{SxsInput, SxsWorld};

/// Raw `game.toml` manifest embedded at compile time for native and `wasm32` validation.
pub const GAME_TOML_SOURCE: &str = include_str!("../game.toml");
