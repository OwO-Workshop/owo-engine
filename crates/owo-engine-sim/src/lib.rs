//! Deterministic passive-library simulation core for OwO Engine.
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-sim";

/// Returns the underlying deterministic math crate name.
#[must_use]
pub const fn math_crate_name() -> &'static str {
    owo_engine_math::CRATE_NAME
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, math_crate_name};

    #[test]
    fn crate_identity_and_math_link() {
        assert_eq!(CRATE_NAME, "owo-engine-sim");
        assert_eq!(math_crate_name(), "owo-engine-math");
    }
}
