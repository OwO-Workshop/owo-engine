//! Shared `#[repr(C)]` `.lpak` schema, offline baker, and progressive chunk streamer.

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-asset";

/// Returns the linked math crate identifier.
#[must_use]
pub const fn math_crate_name() -> &'static str {
    owo_engine_math::CRATE_NAME
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, math_crate_name};

    #[test]
    fn crate_identity_matches_spec() {
        assert_eq!(CRATE_NAME, "owo-engine-asset");
        assert_eq!(math_crate_name(), "owo-engine-math");
    }
}
