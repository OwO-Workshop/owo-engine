//! Sandboxed deterministic Rhai (`no_float`) scripting host for OwO Engine.

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-script";

/// Returns the linked math and sim crate identifiers.
#[must_use]
pub const fn dependencies() -> (&'static str, &'static str) {
    (owo_engine_math::CRATE_NAME, owo_engine_sim::CRATE_NAME)
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, dependencies};

    #[test]
    fn crate_identity_matches_spec() {
        assert_eq!(CRATE_NAME, "owo-engine-script");
        assert_eq!(dependencies(), ("owo-engine-math", "owo-engine-sim"));
    }
}
