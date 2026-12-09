//! `SIM -> GPU` firewall, `wgpu` renderer, Mega-Buffer + Palette LUT, and headless capture.

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-render";

/// Returns the linked engine crate identifiers.
#[must_use]
pub const fn dependencies() -> (&'static str, &'static str, &'static str) {
    (
        owo_engine_math::CRATE_NAME,
        owo_engine_sim::CRATE_NAME,
        owo_engine_asset::CRATE_NAME,
    )
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, dependencies};

    #[test]
    fn crate_identity_matches_spec() {
        assert_eq!(CRATE_NAME, "owo-engine-render");
        assert_eq!(
            dependencies(),
            ("owo-engine-math", "owo-engine-sim", "owo-engine-asset")
        );
    }
}
