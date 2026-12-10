//! Zone B1 zero-network host daemon (`libexec/owo-engined`) for OwO Engine.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod config;
pub mod error;
pub mod limits;

#[cfg(unix)]
pub mod abilities;
#[cfg(unix)]
pub mod approval;
#[cfg(unix)]
pub mod cli;
#[cfg(unix)]
pub mod control;
#[cfg(unix)]
pub mod engine_ops;
#[cfg(unix)]
pub mod jobs;
#[cfg(unix)]
pub mod logging;
#[cfg(unix)]
pub mod mcp;
#[cfg(unix)]
pub(crate) mod owod_bridge;
#[cfg(unix)]
pub mod parity_ops;
#[cfg(unix)]
pub mod paths;
#[cfg(unix)]
pub mod play;
#[cfg(unix)]
pub mod subprocess;
#[cfg(unix)]
pub mod watcher;
