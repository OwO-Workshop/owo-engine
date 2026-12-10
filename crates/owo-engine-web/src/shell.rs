//! Top-level `owo-engine-web` shell composing the dual-WASM backend label,
//! read-only `Int32Array` [`HudBridge`], `#tape=` deep-link replay session,
//! and one-way [`AudioEventSink`].

use owo_engine_audio::{AudioCommand, AudioEventSink, AudioLimits};
use owo_engine_sim::{
    ReplayVerifyReport, Tape, hex_encode_32, verify_core_parity_tape, verify_reference_tape,
};

use crate::deep_link::{DeepLinkError, DeepLinkOutcome, parse_tape_deep_link};
use crate::hud::{
    HUD_FLAG_AUDIO_UNLOCKED, HUD_FLAG_CACHE_DEGRADED, HUD_FLAG_DEEP_LINK_ERROR,
    HUD_FLAG_REPLAY_ACTIVE, HudBridge,
};
use crate::loader::WasmBackendKind;

/// Active `#tape=` replay mode tracked by [`WebShell`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellReplayState {
    /// Interactive play (no `#tape=` fragment present).
    Interactive,
    /// Valid `#tape=` decoded and ready for deterministic verification/playback.
    Loaded {
        tape: Tape,
        verified: Option<ReplayVerifyReport>,
    },
    /// Malformed or oversized `#tape=` fragment; fell back gracefully to interactive play.
    FallbackError(DeepLinkError),
}

/// Pure-Rust web shell state shared across native tests and `wasm32-unknown-unknown`.
pub struct WebShell {
    backend: WasmBackendKind,
    hud: HudBridge,
    replay: ShellReplayState,
    audio_sink: AudioEventSink,
}

impl WebShell {
    /// Boot a new [`WebShell`] for `backend` and inspect `location_hash` for `#tape=`.
    ///
    /// Never panics on malformed or oversized fragments: invalid `#tape=` values set
    /// [`HUD_FLAG_DEEP_LINK_ERROR`] and fall back cleanly to interactive play.
    pub fn boot(backend: WasmBackendKind, location_hash: &str) -> Self {
        let mut hud = HudBridge::new(backend);
        let replay = match parse_tape_deep_link(location_hash) {
            DeepLinkOutcome::None => ShellReplayState::Interactive,
            DeepLinkOutcome::Loaded(tape) => {
                let total_ticks = tape.header().total_ticks;
                hud.set_flag(HUD_FLAG_REPLAY_ACTIVE, true);
                hud.set_replay_progress(0, total_ticks);
                hud.set_chain_hash(tape.header().expected_chain_hash);
                ShellReplayState::Loaded {
                    tape,
                    verified: None,
                }
            }
            DeepLinkOutcome::Invalid(err) => {
                hud.set_flag(HUD_FLAG_DEEP_LINK_ERROR, true);
                ShellReplayState::FallbackError(err)
            }
        };

        Self {
            backend,
            hud,
            replay,
            audio_sink: AudioEventSink::new(AudioLimits::default()),
        }
    }

    /// Active dual-WASM backend (`WebGpu` or `WebGl2`).
    pub const fn backend(&self) -> WasmBackendKind {
        self.backend
    }

    /// Read-only view of the `SIM -> HUD` bridge.
    pub fn hud(&self) -> &HudBridge {
        &self.hud
    }

    /// Mutable access to the `SIM -> HUD` bridge for simulation/render updates.
    pub fn hud_mut(&mut self) -> &mut HudBridge {
        &mut self.hud
    }

    /// Current `#tape=` deep-link replay state.
    pub fn replay_state(&self) -> &ShellReplayState {
        &self.replay
    }

    /// Verify a loaded `#tape=` replay against [`owo_engine_sim::CoreParityWorld`] and
    /// publish the resulting `chain_hash` and tick count into [`HudBridge`].
    pub fn verify_loaded_core_parity_replay(
        &mut self,
    ) -> Result<ReplayVerifyReport, DeepLinkError> {
        let tape = match &self.replay {
            ShellReplayState::Loaded { tape, .. } => tape.clone(),
            ShellReplayState::FallbackError(err) => return Err(err.clone()),
            ShellReplayState::Interactive => {
                return Err(DeepLinkError::MissingTapeParam);
            }
        };

        match verify_core_parity_tape(&tape) {
            Ok(report) => {
                self.hud.set_tick(report.ticks_verified);
                self.hud
                    .set_replay_progress(report.ticks_verified, tape.header().total_ticks);
                self.hud.set_chain_hash(report.final_chain_hash);
                self.hud.set_flag(HUD_FLAG_REPLAY_ACTIVE, true);
                self.hud.set_flag(HUD_FLAG_DEEP_LINK_ERROR, false);
                self.replay = ShellReplayState::Loaded {
                    tape,
                    verified: Some(report),
                };
                Ok(report)
            }
            Err(err) => {
                let dl_err = DeepLinkError::ReplayVerify(err);
                self.hud.set_flag(HUD_FLAG_REPLAY_ACTIVE, false);
                self.hud.set_flag(HUD_FLAG_DEEP_LINK_ERROR, true);
                self.replay = ShellReplayState::FallbackError(dl_err.clone());
                Err(dl_err)
            }
        }
    }

    /// Verify a loaded `#tape=` replay against [`owo_engine_sim::ReferenceWorld`] and
    /// publish the resulting `chain_hash` and tick count into [`HudBridge`].
    pub fn verify_loaded_reference_replay(&mut self) -> Result<ReplayVerifyReport, DeepLinkError> {
        let tape = match &self.replay {
            ShellReplayState::Loaded { tape, .. } => tape.clone(),
            ShellReplayState::FallbackError(err) => return Err(err.clone()),
            ShellReplayState::Interactive => {
                return Err(DeepLinkError::MissingTapeParam);
            }
        };

        match verify_reference_tape(&tape) {
            Ok(report) => {
                self.hud.set_tick(report.ticks_verified);
                self.hud
                    .set_replay_progress(report.ticks_verified, tape.header().total_ticks);
                self.hud.set_chain_hash(report.final_chain_hash);
                self.hud.set_flag(HUD_FLAG_REPLAY_ACTIVE, true);
                self.hud.set_flag(HUD_FLAG_DEEP_LINK_ERROR, false);
                self.replay = ShellReplayState::Loaded {
                    tape,
                    verified: Some(report),
                };
                Ok(report)
            }
            Err(err) => {
                let dl_err = DeepLinkError::ReplayVerify(err);
                self.hud.set_flag(HUD_FLAG_REPLAY_ACTIVE, false);
                self.hud.set_flag(HUD_FLAG_DEEP_LINK_ERROR, true);
                self.replay = ShellReplayState::FallbackError(dl_err.clone());
                Err(dl_err)
            }
        }
    }

    /// Update HUD streamer telemetry and degraded-cache flag.
    pub fn sync_streamer_stats(
        &mut self,
        loaded: usize,
        pending: usize,
        vram_bytes: usize,
        cache_degraded: bool,
    ) {
        self.hud.set_streamer_stats(loaded, pending, vram_bytes);
        self.hud.set_flag(HUD_FLAG_CACHE_DEGRADED, cache_degraded);
    }

    /// Mark browser WebAudio unlocked after a user gesture.
    pub fn set_audio_unlocked(&mut self, unlocked: bool) {
        self.hud.set_flag(HUD_FLAG_AUDIO_UNLOCKED, unlocked);
    }

    /// Enqueue a one-way fire-and-forget audio command (never feeds back into simulation).
    pub fn push_audio_command(&mut self, cmd: AudioCommand) {
        self.audio_sink.push(cmd);
    }

    /// Drain queued audio commands into a concrete [`owo_engine_audio::AudioBackend`].
    pub fn drain_audio_into<B: owo_engine_audio::AudioBackend>(&mut self, backend: &mut B) {
        self.audio_sink.drain_into(backend);
    }

    /// Lowercase 64-hex encoding of the current HUD `chain_hash`.
    pub fn hud_chain_hash_hex(&self) -> String {
        hex_encode_32(&self.hud.chain_hash())
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_exports {
    use wasm_bindgen::prelude::*;

    use super::WebShell;
    use crate::loader::WasmBackendKind;

    /// `wasm-bindgen` handle exposed to the ~10-line `loader.js` boot shim.
    #[wasm_bindgen]
    pub struct WebShellHandle {
        inner: WebShell,
    }

    #[wasm_bindgen]
    impl WebShellHandle {
        /// Active backend label (`"webgpu"` or `"webgl"`).
        #[wasm_bindgen(getter)]
        pub fn backend(&self) -> String {
            self.inner.backend().as_str().to_owned()
        }

        /// Export a detached, read-only `Int32Array` snapshot of the HUD bridge.
        pub fn hud_snapshot(&self) -> js_sys::Int32Array {
            self.inner.hud().to_readonly_int32_array()
        }

        /// Verify any loaded `#tape=` core-parity replay and return its 64-hex `chain_hash`
        /// (or an empty string if no valid replay is loaded).
        pub fn verify_core_parity_chain_hash_hex(&mut self) -> String {
            match self.inner.verify_loaded_core_parity_replay() {
                Ok(_) => self.inner.hud_chain_hash_hex(),
                Err(_) => String::new(),
            }
        }

        /// Verify any loaded `#tape=` reference replay and return its 64-hex `chain_hash`
        /// (or an empty string if no valid replay is loaded).
        pub fn verify_reference_chain_hash_hex(&mut self) -> String {
            match self.inner.verify_loaded_reference_replay() {
                Ok(_) => self.inner.hud_chain_hash_hex(),
                Err(_) => String::new(),
            }
        }
    }

    /// Entry point invoked by `web/loader.js` once `game_webgpu.wasm` or `game_webgl.wasm` loads.
    #[wasm_bindgen]
    pub fn boot_web_shell(backend_label: &str, location_hash: &str) -> WebShellHandle {
        let backend = WasmBackendKind::from_label(backend_label);
        WebShellHandle {
            inner: WebShell::boot(backend, location_hash),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm_exports::{WebShellHandle, boot_web_shell};
