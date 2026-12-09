//! WebGPU/WASM shell, dual-WASM loader, progressive fetch queue, and `Int32Array` HUD bridge.

/// Canonical crate identifier for bootstrap and feature-parity checks.
pub const CRATE_NAME: &str = "owo-engine-web";

/// Returns the linked engine crate identifiers.
#[must_use]
pub const fn dependencies() -> (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
) {
    (
        owo_engine_math::CRATE_NAME,
        owo_engine_sim::CRATE_NAME,
        owo_engine_asset::CRATE_NAME,
        owo_engine_render::CRATE_NAME,
        owo_engine_audio::CRATE_NAME,
    )
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, dependencies};

    #[test]
    fn crate_identity_matches_spec() {
        assert_eq!(CRATE_NAME, "owo-engine-web");
        assert_eq!(
            dependencies(),
            (
                "owo-engine-math",
                "owo-engine-sim",
                "owo-engine-asset",
                "owo-engine-render",
                "owo-engine-audio",
            )
        );
    }
}
