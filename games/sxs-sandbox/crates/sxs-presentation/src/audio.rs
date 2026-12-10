//! `RNDR-06` fire-and-forget `sfxr` audio recipe compiler & one-way event dispatcher.

use core::fmt;

use owo_engine_audio::{
    AudioBackend, AudioBackendError, AudioCommand, AudioEventSink, PcmHash, PlayParams,
    RecipeError, SoundId, compile_recipe_json,
};
use owo_engine_math::Fixed;
use sxs_sandbox::{
    SFXR_BUMP_STOP_RECIPE_JSON, SFXR_ENGINE_RECIPE_JSON, SFXR_SKID_RECIPE_JSON, SxsAudioBatch,
    SxsAudioEvent, SxsAudioKind,
};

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

impl SxsAudioBridge {
    /// Compile all 3 `sfxr` JSON recipes deterministically and load them into `backend`.
    pub fn compile_and_load<B: AudioBackend + ?Sized>(
        backend: &mut B,
    ) -> Result<Self, SxsAudioInitError> {
        let engine_pcm = compile_recipe_json(SFXR_ENGINE_RECIPE_JSON).map_err(|source| {
            SxsAudioInitError::Recipe {
                kind: SxsAudioKind::Engine,
                source,
            }
        })?;
        let skid_pcm = compile_recipe_json(SFXR_SKID_RECIPE_JSON).map_err(|source| {
            SxsAudioInitError::Recipe {
                kind: SxsAudioKind::Skid,
                source,
            }
        })?;
        let bump_pcm = compile_recipe_json(SFXR_BUMP_STOP_RECIPE_JSON).map_err(|source| {
            SxsAudioInitError::Recipe {
                kind: SxsAudioKind::BumpStop,
                source,
            }
        })?;

        backend
            .load_buffer(SOUND_ENGINE, &engine_pcm)
            .map_err(|source| SxsAudioInitError::Backend {
                kind: SxsAudioKind::Engine,
                source,
            })?;
        backend
            .load_buffer(SOUND_SKID, &skid_pcm)
            .map_err(|source| SxsAudioInitError::Backend {
                kind: SxsAudioKind::Skid,
                source,
            })?;
        backend
            .load_buffer(SOUND_BUMP_STOP, &bump_pcm)
            .map_err(|source| SxsAudioInitError::Backend {
                kind: SxsAudioKind::BumpStop,
                source,
            })?;

        Ok(Self {
            engine_hash: engine_pcm.blake3_hash(),
            skid_hash: skid_pcm.blake3_hash(),
            bump_stop_hash: bump_pcm.blake3_hash(),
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

    /// Dispatch a batch directly into `backend` (strictly one-way, returns `()`).
    pub fn dispatch_to_backend<B: AudioBackend + ?Sized>(
        &self,
        batch: &SxsAudioBatch,
        backend: &mut B,
    ) {
        for event in batch.iter() {
            backend.submit(self.to_command(event));
        }
        backend.flush();
    }

    /// Enqueue a batch into a bounded [`AudioEventSink`] (strictly one-way, returns `()`).
    pub fn dispatch_to_sink(&self, batch: &SxsAudioBatch, sink: &mut AudioEventSink) {
        for event in batch.iter() {
            sink.push(self.to_command(event));
        }
    }
}

#[inline]
fn fixed_to_f32(v: Fixed) -> f32 {
    (v.to_bits() as f32) / (Fixed::SCALE as f32)
}
