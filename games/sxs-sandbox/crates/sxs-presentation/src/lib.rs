//! One-way `SIM -> GPU` (`RNDR-02`) and `SIM -> Audio` (`RNDR-06`) presentation bridge
//! for `games/sxs-sandbox/`.
//!
//! Strictly read-only with respect to `sxs_sandbox::SxsWorld`: converts derived fixed-point
//! [`sxs_sandbox::SxsArticulation`] into `owo-engine-render` [`owo_engine_render::DrawInstance`]s
//! and dispatches [`sxs_sandbox::SxsAudioBatch`] fire-and-forget into `owo-engine-audio`.

pub mod audio;
pub mod render;

pub use audio::{SOUND_BUMP_STOP, SOUND_ENGINE, SOUND_SKID, SxsAudioBridge, SxsAudioInitError};
pub use render::{
    SXS_DRAW_INSTANCE_COUNT, SxsMeshSet, build_sxs_draw_instances, upload_sxs_meshes,
};

#[inline]
pub(crate) fn fixed_to_f32(v: owo_engine_math::Fixed) -> f32 {
    (v.to_bits() as f32) / (owo_engine_math::Fixed::SCALE as f32)
}
