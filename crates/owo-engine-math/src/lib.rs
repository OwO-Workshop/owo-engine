//! Zero-float, zero-`i128` fixed-point math core for OwO Engine (`no_std`).
#![no_std]
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-math";

#[cfg(test)]
mod tests {
    use super::CRATE_NAME;

    #[test]
    fn crate_identity_matches_spec() {
        assert_eq!(CRATE_NAME, "owo-engine-math");
    }
}
