//! `RNDR-06` fire-and-forget `sfxr` audio recipe compiler & one-way event dispatcher.

use core::fmt;

use owo_engine_audio::{
    AudioBackend, AudioBackendError, AudioCommand, AudioEventSink, PcmHash, PlayParams,
    RecipeError, SoundId, compile_recipe_json,
};
use sxs_sandbox::{
    SFXR_BUMP_STOP_RECIPE_JSON, SFXR_ENGINE_RECIPE_JSON, SFXR_SKID_RECIPE_JSON, SxsAudioBatch,
    SxsAudioEvent, SxsAudioKind,
};

use crate::fixed_to_f32;

/// Pre-loaded [`SoundId`] for the procedural SxS `sfxr` engine pulse.
pub const SOUND_ENGINE: SoundId = SoundId(1);
/// Pre-loaded [`SoundId`] for the procedural SxS `sfxr` tire skid scrub.
pub const SOUND_SKID: SoundId = SoundId(2);
/// Pre-loaded [`SoundId`] for the procedural SxS `sfxr` suspension bump-stop thud.
pub const SOUND_BUMP_STOP: SoundId = SoundId(3);

/// Error returned while compiling or pre-loading the 3 SxS `sfxr` recipes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SxsAudioInitError {
    Recipe {
        kind: SxsAudioKind,
        source: RecipeError,
    },
    Backend {
        kind: SxsAudioKind,
        source: AudioBackendError,
    },
}

impl fmt::Display for SxsAudioInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Recipe { kind, source } => {
                write!(f, "failed to compile sfxr recipe for {kind:?}: {source}")
            }
            Self::Backend { kind, source } => {
                write!(f, "failed to load audio buffer for {kind:?}: {source}")
            }
        }
    }
}

impl std::error::Error for SxsAudioInitError {}

/// Pre-compiled `RNDR-06` `sfxr` audio bridge for one-way fire-and-forget SxS events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsAudioBridge {
    pub engine_hash: PcmHash,
    pub skid_hash: PcmHash,
    pub bump_stop_hash: PcmHash,
}

fn load_recipe<B: AudioBackend + ?Sized>(
    backend: &mut B,
    kind: SxsAudioKind,
    id: SoundId,
    json: &str,
) -> Result<PcmHash, SxsAudioInitError> {
    let pcm =
        compile_recipe_json(json).map_err(|source| SxsAudioInitError::Recipe { kind, source })?;
    backend
        .load_buffer(id, &pcm)
        .map_err(|source| SxsAudioInitError::Backend { kind, source })?;
    Ok(pcm.blake3_hash())
}

impl SxsAudioBridge {
    /// Compile all 3 `sfxr` JSON recipes deterministically and load them into `backend`.
    pub fn compile_and_load<B: AudioBackend + ?Sized>(
        backend: &mut B,
    ) -> Result<Self, SxsAudioInitError> {
        let engine_hash = load_recipe(
            backend,
            SxsAudioKind::Engine,
            SOUND_ENGINE,
            SFXR_ENGINE_RECIPE_JSON,
        )?;
        let skid_hash = load_recipe(
            backend,
            SxsAudioKind::Skid,
            SOUND_SKID,
            SFXR_SKID_RECIPE_JSON,
        )?;
        let bump_stop_hash = load_recipe(
            backend,
            SxsAudioKind::BumpStop,
            SOUND_BUMP_STOP,
            SFXR_BUMP_STOP_RECIPE_JSON,
        )?;

        Ok(Self {
            engine_hash,
            skid_hash,
            bump_stop_hash,
        })
    }

    /// Translate one fixed-point [`SxsAudioEvent`] into a sanitized [`AudioCommand`].
    #[inline]
    pub fn to_command(&self, event: &SxsAudioEvent) -> AudioCommand {
        let sound_id = match event.kind {
            SxsAudioKind::Engine => SOUND_ENGINE,
            SxsAudioKind::Skid => SOUND_SKID,
            SxsAudioKind::BumpStop => SOUND_BUMP_STOP,
        };
        let params = PlayParams {
            gain: fixed_to_f32(event.gain_q16),
            pan: fixed_to_f32(event.pan_q16),
            pitch: fixed_to_f32(event.pitch_q16),
        }
        .sanitized();
        AudioCommand::Play { sound_id, params }
    }

    /// Enqueue a batch into a bounded [`AudioEventSink`] (strictly one-way, returns `()`).
    pub fn dispatch_to_sink(&self, batch: &SxsAudioBatch, sink: &mut AudioEventSink) {
        for event in batch.iter() {
            sink.push(self.to_command(event));
        }
    }
}
