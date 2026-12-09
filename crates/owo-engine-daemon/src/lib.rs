//! Zone B1 zero-network host daemon (`libexec/owo-engined`) for OwO Engine.

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-daemon";

/// Returns the linked engine crate identifiers.
#[must_use]
pub const fn dependencies() -> (&'static str, &'static str, &'static str) {
    (
        owo_engine_sim::CRATE_NAME,
        owo_engine_asset::CRATE_NAME,
        owo_engine_editor_ir::CRATE_NAME,
    )
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, dependencies};

    #[test]
    fn crate_identity_matches_spec() {
        assert_eq!(CRATE_NAME, "owo-engine-daemon");
        assert_eq!(
            dependencies(),
            ("owo-engine-sim", "owo-engine-asset", "owo-engine-editor-ir")
        );
    }
}
