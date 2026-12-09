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
pub mod control;
#[cfg(unix)]
pub mod paths;
