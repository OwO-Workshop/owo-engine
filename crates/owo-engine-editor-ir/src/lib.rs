//! Editable git-friendly Scene/Project IR and `EditorCommand`/`EditorEvent` undo/redo bus.

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-editor-ir";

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
        assert_eq!(CRATE_NAME, "owo-engine-editor-ir");
        assert_eq!(dependencies(), ("owo-engine-math", "owo-engine-sim"));
    }
}
