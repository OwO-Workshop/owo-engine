//! Sandboxed deterministic Rhai (`no_float`) scripting host for OwO Engine.
//!
//! Compiles identically to native host targets and `wasm32-unknown-unknown` with:
//! - `no_float`, `no_time`, `no_module`, and `only_i64` Rhai feature flags,
//! - `BTreeMap`-backed [`OrderedMap`] (`rhai::Map`) for deterministic key iteration,
//! - hard per-evaluation op, call-depth, expression-depth, and memory caps,
//! - zero filesystem, network, clock, or dynamic `eval` bindings,
//! - stable, deterministic [`ScriptErrorCode`] reporting.
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

mod bot;
mod command;
mod config;
mod error;
mod host;
mod hot_reload;
mod map_helpers;
mod math_bindings;
mod procgen;
mod query;
mod rng;
mod runtime;

pub use bot::{BotRunReport, BotRunner};
pub use command::{
    CommandBatch, CommandBufferLimits, CommandValue, ScriptCommand, ScriptId, StampedCommand,
};
pub use config::ScriptLimits;
pub use error::{ScriptError, ScriptErrorCode};
pub use host::{CompiledScript, EvalReport, ScriptHost};
pub use hot_reload::{
    AstCache, AstCacheLookup, AstCacheStats, DEFAULT_AST_CACHE_CAPACITY, FaultPolicy,
    ReloadApplied, ReloadDiagnostic, ReloadStageOutcome, ScriptFault, ScriptHealth,
    ScriptReloadInbox,
};
#[cfg(not(target_arch = "wasm32"))]
pub use hot_reload::{FileHotReloader, FileReloadReport};
pub use owo_engine_math::{Angle, Fixed, FxVec3, WorldCoord};
pub use procgen::{ProcgenOutput, ProcgenRunner};
pub use query::{QueryValue, ScriptQueryView, ScriptQueryViewBuilder};
pub use rhai::{Dynamic, Module, Scope};
pub use rng::SubstreamRng;
pub use runtime::{
    HookInvocation, HookReport, LifecycleHook, ScriptRuntime, ScriptedInput, ScriptedTickReceipt,
};

/// Alias for [`WorldCoord`] matching the Rhai `WorldFixed` type name.
pub type WorldFixed = WorldCoord;

/// Deterministic ordered map type used by Rhai object maps (`BTreeMap`).
pub type OrderedMap = rhai::Map;

// Compile-time proof that `rhai::Map` is backed by `std::collections::BTreeMap`
// (never `HashMap` / `RandomState`).
const fn assert_is_btreemap<K, V>(_: fn(std::collections::BTreeMap<K, V>)) {}
const _: () = assert_is_btreemap(|_: OrderedMap| {});
