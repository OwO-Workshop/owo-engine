//! Thin `AudioBackend` trait, procedural patch compiler, and fire-and-forget event sink.

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-audio";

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
        assert_eq!(CRATE_NAME, "owo-engine-audio");
        assert_eq!(math_crate_name(), "owo-engine-math");
    }
}
