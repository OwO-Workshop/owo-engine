//! One-way `SIM -> GPU` (`RNDR-02`) and `SIM -> Audio` (`RNDR-06`) presentation bridge
//! for `games/sxs-sandbox/`.
//!
//! Strictly read-only with respect to `sxs_sandbox::SxsWorld`: converts derived fixed-point
//! [`sxs_sandbox::SxsArticulation`] into `owo-engine-render` [`owo_engine_render::DrawInstance`]s
//! and dispatches [`sxs_sandbox::SxsAudioBatch`] fire-and-forget into `owo-engine-audio`.

pub mod audio;
#[cfg(not(target_arch = "wasm32"))]
pub mod biome_baker;
pub mod hud;
pub mod render;
pub mod streaming;
#[cfg(not(target_arch = "wasm32"))]
pub mod web_bundle;

pub use audio::{SOUND_BUMP_STOP, SOUND_ENGINE, SOUND_SKID, SxsAudioBridge, SxsAudioInitError};
#[cfg(not(target_arch = "wasm32"))]
pub use biome_baker::{
    BIOME_TEXTURE_DIM, SandboxBakeBundle, bake_four_biome_sandbox, build_hero_sxs_glb_inputs,
    build_modular_kit_glb,
};
pub use hud::SxsHudBridge;
pub use render::{
    PALETTE_GHOST, SXS_DRAW_INSTANCE_COUNT, SxsMeshSet, build_sxs_draw_instances,
    build_sxs_ghost_draw_instances, upload_sxs_meshes,
};
pub use streaming::{BiomeStreamer, DEFAULT_BIOME_VISIBLE_RADIUS_M};
#[cfg(not(target_arch = "wasm32"))]
pub use web_bundle::{
    BUNDLE_MANIFEST_FILENAME, BundleChunkEntry, CORE_LPAK_FILENAME, INDEX_HTML_FILENAME,
    LOADER_JS_FILENAME, MAX_LOADER_JS_BYTES, StaticWebBundleManifest, WASM_MAGIC, WebBundleError,
    assemble_static_web_dist, validate_static_web_dist,
};

#[inline]
pub(crate) fn fixed_to_f32(v: owo_engine_math::Fixed) -> f32 {
    (v.to_bits() as f32) / (owo_engine_math::Fixed::SCALE as f32)
}
