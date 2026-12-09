//! Deterministic passive-library simulation core for OwO Engine.
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

mod header;
mod pool;
mod world;

pub use header::{RngState, SimHeader};
pub use pool::{Pool, PoolError, PoolHandle, PoolPod};
pub use world::World;
