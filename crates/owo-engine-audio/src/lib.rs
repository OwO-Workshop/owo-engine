//! Thin `AudioBackend` trait, procedural `sfxr`/`FunDSP` JSON recipe compiler,
//! and one-way fire-and-forget event sink for OwO Engine.
//!
//! # Determinism Contract
//!
//! Audio is strictly a one-way fire-and-forget sink: playback errors, voice
//! limits, decode latency, and hardware availability never feed back into
//! `owo-engine-sim::World`. Procedural `sfxr` and `FunDSP` recipes compile via
//! zero-`libm` deterministic synthesis into bit-identical [`PcmBuffer`]s across
//! `aarch64-macos`, `x86_64-linux`, and `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

mod backend;
mod recipe;

#[cfg(not(target_arch = "wasm32"))]
pub use backend::KiraAudioBackend;
#[cfg(target_arch = "wasm32")]
pub use backend::WebAudioBackend;
pub use backend::{
    AudioBackend, AudioBackendError, AudioCommand, AudioEventSink, AudioLimits, AudioStats,
    NullAudioBackend, PlayParams, SoundId, WebAudioUnlockState,
};
pub use recipe::{
    AudioRecipe, DEFAULT_SAMPLE_RATE, FundspNode, FundspRecipe, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE,
    PcmBuffer, PcmHash, RecipeError, RecipeLimits, SfxrRecipe, Waveform, compile_recipe,
    compile_recipe_json, compile_recipe_json_with_limits,
};
