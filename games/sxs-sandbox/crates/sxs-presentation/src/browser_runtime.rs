//! Safe, deterministic browser runtime for `games/sxs-sandbox/` (`GAME-07`).
//!
//! Owns the full 60 Hz simulation (`SxsGhostRaceSession`), 3D PS1/N64 software rasterizer
//! (`SoftwareRenderer`), 44.1 kHz `sfxr` PCM mixer, 40-slot read-only `Int32Array` HUD bridge,
//! bounded `SnapshotRing` rewind buffer, live Rhai (`no_float`) hot-reload state, and `#tape=`
//! ghost codec. Compiled identically on native and `wasm32-unknown-unknown`.

use std::collections::BTreeMap;
use std::sync::Arc;

use owo_engine_audio::compile_recipe_json;
use owo_engine_math::Angle;
use owo_engine_script::ReloadStageOutcome;
use owo_engine_sim::{InputSnapshot, SnapshotRing, StaticBvh, hex_encode_32};
use owo_engine_web::WasmBackendKind;
use sxs_sandbox::{
    BiomeId, DRIVER_BOT_RHAI, GhostStreamState, SANDBOX_WORLD_SEED, SFXR_BUMP_STOP_RECIPE_JSON,
    SFXR_ENGINE_RECIPE_JSON, SFXR_SKID_RECIPE_JSON, SandboxMode, SxsArticulation, SxsAudioKind,
    SxsAudioTracker, SxsGhostRaceSession, SxsInput, SxsPlayEventSummary, SxsPreset, SxsRewindMeta,
    SxsSandboxWorld, build_four_biome_bvh, four_biome_loop_checkpoints,
    sxs_input_from_play_snapshot,
};

use crate::fixed_to_f32;
use crate::hud::SxsHudBridge;
use crate::software_renderer::{FB_BYTE_LEN, FB_HEIGHT, FB_WIDTH, SoftwareRenderer};

/// Canonical deterministic map hash for the 4-biome browser sandbox.
pub const BROWSER_MAP_HASH: [u8; 32] = [0x53; 32];

/// Output audio sample rate in Hz (`44_100 / 60 = 735` exact samples per 60 Hz tick).
pub const AUDIO_SAMPLE_RATE: u32 = 44_100;

/// Exact mono `f32` PCM sample count emitted per 60 Hz simulation tick.
pub const AUDIO_FRAME_SAMPLES: usize = 735;

/// Capacity of the bounded UTF-8 scratch buffer shared across the WASM C-ABI.
pub const IO_BUF_CAP: usize = 65_536;

/// Maximum ticks accepted in a single `play_act` call (10 seconds at 60 Hz).
pub const MAX_PLAY_ACT_TICKS: u32 = 600;

/// Snapshot ring capacity for `play_rewind` (10 seconds at 60 Hz).
const REWIND_RING_CAP: usize = 600;

/// Maximum concurrent polyphonic `sfxr` voices in the software mixer.
const MAX_MIXER_VOICES: usize = 16;

/// Keyboard/digital input bitmask flags for `sxs_step(input_bits)`.
pub const INPUT_BIT_THROTTLE: u32 = 1 << 0;
pub const INPUT_BIT_BRAKE: u32 = 1 << 1;
pub const INPUT_BIT_STEER_LEFT: u32 = 1 << 2;
pub const INPUT_BIT_STEER_RIGHT: u32 = 1 << 3;
pub const INPUT_BIT_HANDBRAKE: u32 = 1 << 4;
pub const INPUT_BIT_REVERSE: u32 = 1 << 5;

/// Pure deterministic bitmask-to-[`SxsInput`] decoder.
#[must_use]
pub const fn decode_input_bits(bits: u32) -> SxsInput {
    let throttle_fwd = (bits & INPUT_BIT_THROTTLE) != 0;
    let brake_pressed = (bits & INPUT_BIT_BRAKE) != 0;
    let reverse_pressed = (bits & INPUT_BIT_REVERSE) != 0;
    let left = (bits & INPUT_BIT_STEER_LEFT) != 0;
    let right = (bits & INPUT_BIT_STEER_RIGHT) != 0;
    let handbrake = if (bits & INPUT_BIT_HANDBRAKE) != 0 {
        1
    } else {
        0
    };

    let throttle = if throttle_fwd && !reverse_pressed {
        1_000
    } else if reverse_pressed && !throttle_fwd {
        -800
    } else {
        0
    };
    let brake = if brake_pressed && !reverse_pressed {
        1_000
    } else {
        0
    };
    let steer = match (left, right) {
        (true, false) => -1_000,
        (false, true) => 1_000,
        _ => 0,
    };

    SxsInput {
        throttle,
        brake,
        steer,
        handbrake,
        input_ref_yaw: Angle::ZERO,
    }
}

#[derive(Clone, Copy, Debug)]
struct MixerVoice {
    kind: SxsAudioKind,
    cursor: f32,
    step: f32,
    gain: f32,
    active: bool,
}

impl MixerVoice {
    const INACTIVE: Self = Self {
        kind: SxsAudioKind::Engine,
        cursor: 0.0,
        step: 1.0,
        gain: 0.0,
        active: false,
    };
}

struct SfxrMixer {
    engine_pcm: Vec<f32>,
    engine_sr: f32,
    skid_pcm: Vec<f32>,
    skid_sr: f32,
    bump_pcm: Vec<f32>,
    bump_sr: f32,
    voices: [MixerVoice; MAX_MIXER_VOICES],
    out_buf: Vec<f32>,
}

impl SfxrMixer {
    fn new() -> Self {
        let (engine_pcm, engine_sr) = compile_or_silence(SFXR_ENGINE_RECIPE_JSON);
        let (skid_pcm, skid_sr) = compile_or_silence(SFXR_SKID_RECIPE_JSON);
        let (bump_pcm, bump_sr) = compile_or_silence(SFXR_BUMP_STOP_RECIPE_JSON);
        Self {
            engine_pcm,
            engine_sr,
            skid_pcm,
            skid_sr,
            bump_pcm,
            bump_sr,
            voices: [MixerVoice::INACTIVE; MAX_MIXER_VOICES],
            out_buf: vec![0.0; AUDIO_FRAME_SAMPLES],
        }
    }

    fn reset(&mut self) {
        self.voices = [MixerVoice::INACTIVE; MAX_MIXER_VOICES];
        self.out_buf.fill(0.0);
    }

    fn trigger(&mut self, kind: SxsAudioKind, gain: f32, pitch: f32) {
        let src_sr = match kind {
            SxsAudioKind::Engine => self.engine_sr,
            SxsAudioKind::Skid => self.skid_sr,
            SxsAudioKind::BumpStop => self.bump_sr,
        };
        let step = (pitch.clamp(0.25, 4.0) * (src_sr / (AUDIO_SAMPLE_RATE as f32))).max(0.05);
        let gain = gain.clamp(0.0, 1.0) * 0.35;

        // Reuse an inactive slot, or steal the oldest/furthest-along voice.
        let mut slot = 0usize;
        let mut max_cursor = -1.0_f32;
        for (i, v) in self.voices.iter().enumerate() {
            if !v.active {
                slot = i;
                break;
            }
            if v.cursor > max_cursor {
                max_cursor = v.cursor;
                slot = i;
            }
        }
        self.voices[slot] = MixerVoice {
            kind,
            cursor: 0.0,
            step,
            gain,
            active: true,
        };
    }

    fn render_frame(&mut self) {
        self.out_buf.fill(0.0);
        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            let src = match voice.kind {
                SxsAudioKind::Engine => &self.engine_pcm,
                SxsAudioKind::Skid => &self.skid_pcm,
                SxsAudioKind::BumpStop => &self.bump_pcm,
            };
            if src.is_empty() {
                voice.active = false;
                continue;
            }
            let len_f = src.len() as f32;
            for sample in &mut self.out_buf {
                let idx = voice.cursor as usize;
                if idx >= src.len() {
                    voice.active = false;
                    break;
                }
                let next_idx = (idx + 1).min(src.len() - 1);
                let frac = voice.cursor - (idx as f32);
                let s = src[idx] + (src[next_idx] - src[idx]) * frac;
                *sample += s * voice.gain;
                voice.cursor += voice.step;
                if voice.cursor >= len_f {
                    voice.active = false;
                    break;
                }
            }
        }
        for s in &mut self.out_buf {
            *s = s.clamp(-0.95, 0.95);
        }
    }
}

fn compile_or_silence(json: &str) -> (Vec<f32>, f32) {
    match compile_recipe_json(json) {
        Ok(pcm) => (pcm.to_f32_samples(), pcm.sample_rate as f32),
        Err(_) => (Vec::new(), AUDIO_SAMPLE_RATE as f32),
    }
}

/// Complete playable, scriptable, and agent-drivable SxS browser runtime.
pub struct SxsBrowserRuntime {
    backend: WasmBackendKind,
    bvh: Arc<StaticBvh>,
    race: SxsGhostRaceSession,
    hud: SxsHudBridge,
    renderer: SoftwareRenderer,
    audio_tracker: SxsAudioTracker,
    mixer: SfxrMixer,
    snapshots: SnapshotRing<SxsSandboxWorld>,
    rewind_meta: BTreeMap<u64, SxsRewindMeta>,
    preset: SxsPreset,
    mode: SandboxMode,
    bot_enabled: bool,
    active_script_source: String,
    last_error: String,
    io_buf: Vec<u8>,
}

impl SxsBrowserRuntime {
    /// Initialize a fresh 4-biome playable SxS runtime for `backend`.
    pub fn new(backend: WasmBackendKind) -> Result<Self, String> {
        let bvh = Arc::new(build_four_biome_bvh());
        let preset = SxsPreset::Default;
        let mode = SandboxMode::Checkpoint;
        let checkpoints = four_biome_loop_checkpoints();

        let race = SxsGhostRaceSession::new(
            SANDBOX_WORLD_SEED,
            BROWSER_MAP_HASH,
            preset,
            checkpoints,
            mode,
            Arc::clone(&bvh),
        )
        .map_err(|e| e.to_string())?;

        let mut hud = SxsHudBridge::new(backend);
        hud.sync(race.player().hud());

        let mut snapshots = SnapshotRing::try_new(REWIND_RING_CAP).map_err(|e| e.to_string())?;
        snapshots
            .push(race.player().driver().snapshot())
            .map_err(|e| e.to_string())?;
        let mut rewind_meta = BTreeMap::new();
        rewind_meta.insert(0, race.player().capture_rewind_meta());

        let mut rt = Self {
            backend,
            bvh,
            race,
            hud,
            renderer: SoftwareRenderer::new(),
            audio_tracker: SxsAudioTracker::new(),
            mixer: SfxrMixer::new(),
            snapshots,
            rewind_meta,
            preset,
            mode,
            bot_enabled: false,
            active_script_source: preset.rhai_source().to_owned(),
            last_error: String::new(),
            io_buf: vec![0u8; IO_BUF_CAP],
        };
        rt.render();
        Ok(rt)
    }

    /// Reset the vehicle, ghost, rewind ring, and chase camera while preserving active preset/mode/bot.
    pub fn reset(&mut self) -> Result<(), String> {
        let script = if self.bot_enabled {
            DRIVER_BOT_RHAI.to_owned()
        } else {
            self.active_script_source.clone()
        };
        let checkpoints = four_biome_loop_checkpoints();
        let race = SxsGhostRaceSession::with_script_and_spawn(
            SANDBOX_WORLD_SEED,
            BROWSER_MAP_HASH,
            owo_engine_math::WorldVec3::new(
                owo_engine_math::WorldCoord::ZERO,
                sxs_sandbox::DEFAULT_SPAWN_Y,
                owo_engine_math::WorldCoord::ZERO,
            ),
            owo_engine_math::FxQuat::IDENTITY,
            &script,
            checkpoints,
            self.mode,
            Arc::clone(&self.bvh),
        )
        .map_err(|e| e.to_string())?;

        let mut snapshots = SnapshotRing::try_new(REWIND_RING_CAP).map_err(|e| e.to_string())?;
        snapshots
            .push(race.player().driver().snapshot())
            .map_err(|e| e.to_string())?;
        let mut rewind_meta = BTreeMap::new();
        rewind_meta.insert(0, race.player().capture_rewind_meta());

        self.race = race;
        self.snapshots = snapshots;
        self.rewind_meta = rewind_meta;
        self.audio_tracker = SxsAudioTracker::new();
        self.mixer.reset();
        self.renderer.reset_camera();
        self.hud = SxsHudBridge::new(self.backend);
        self.hud.sync(self.race.player().hud());
        self.hud.set_ghost_active(false);
        self.last_error.clear();
        self.render();
        Ok(())
    }

    /// Advance one 60 Hz tick using a digital input bitmask (or autonomous `driver_bot.rhai`
    /// when `bot_enabled` is true).
    pub fn step_bits(&mut self, mut input_bits: u32) -> Result<u64, String> {
        if self.bot_enabled {
            return self.step_bot();
        }
        // Ergonomic browser driving: holding Brake (S/Down) while nearly stopped engages Reverse.
        let speed = self.race.player().hud().speed_mm_per_sec();
        if (input_bits & INPUT_BIT_BRAKE) != 0
            && (input_bits & INPUT_BIT_THROTTLE) == 0
            && speed < 350
        {
            input_bits |= INPUT_BIT_REVERSE;
        }
        let input = decode_input_bits(input_bits);
        self.step_input(input)
    }

    /// Advance one 60 Hz tick using clamped analog milli inputs (Gamepad API / direct control).
    pub fn step_analog(
        &mut self,
        steer_milli: i32,
        throttle_milli: i32,
        brake_milli: i32,
        handbrake: u32,
    ) -> Result<u64, String> {
        if self.bot_enabled {
            return self.step_bot();
        }
        let input = SxsInput {
            throttle: i16::try_from(throttle_milli.clamp(-1_000, 1_000)).unwrap_or(0),
            brake: i16::try_from(brake_milli.clamp(0, 1_000)).unwrap_or(0),
            steer: i16::try_from(steer_milli.clamp(-1_000, 1_000)).unwrap_or(0),
            handbrake: u8::from(handbrake != 0),
            input_ref_yaw: Angle::ZERO,
        };
        self.step_input(input)
    }

    /// Advance one 60 Hz tick using an explicit [`SxsInput`].
    pub fn step_input(&mut self, input: SxsInput) -> Result<u64, String> {
        let _report = self
            .race
            .step_tick(input, Arc::clone(&self.bvh))
            .map_err(|e| e.to_string())?;
        self.post_step_update(input)?;
        Ok(self.race.player().driver().tick_count())
    }

    /// Advance one 60 Hz tick driven by the active autonomous Layer 3 Rhai bot script.
    pub fn step_bot(&mut self) -> Result<u64, String> {
        let (_report, bot_input) = self
            .race
            .step_bot_tick(Arc::clone(&self.bvh))
            .map_err(|e| e.to_string())?;
        self.post_step_update(bot_input)?;
        Ok(self.race.player().driver().tick_count())
    }

    fn post_step_update(&mut self, applied_input: SxsInput) -> Result<(), String> {
        // Record rewind snapshot.
        let snapshot = self.race.player().driver().snapshot();
        let tick = snapshot.tick;
        self.snapshots.push(snapshot).map_err(|e| e.to_string())?;
        self.rewind_meta
            .insert(tick, self.race.player().capture_rewind_meta());
        if let Some(oldest) = self.snapshots.oldest() {
            let min_tick = oldest.tick;
            self.rewind_meta.retain(|&k, _| k >= min_tick);
        }

        // Sync read-only 40-slot Int32Array HUD.
        self.hud.sync(self.race.player().hud());
        self.hud.set_ghost_active(matches!(
            self.race.ghost_state(),
            GhostStreamState::Syncing | GhostStreamState::Finished
        ));

        // Synthesize one 60 Hz frame of fire-and-forget sfxr PCM audio.
        let batch = self.audio_tracker.observe(
            &self.race.player().world().sxs,
            self.race.player().config(),
            &applied_input,
        );
        for ev in batch.iter() {
            self.mixer.trigger(
                ev.kind,
                fixed_to_f32(ev.gain_q16),
                fixed_to_f32(ev.pitch_q16),
            );
        }
        self.mixer.render_frame();
        Ok(())
    }

    /// Render the current committed world + optional translucent ghost into the `320x180` RGBA framebuffer.
    pub fn render(&mut self) {
        let player_world = self.race.player().world();
        let player_art = SxsArticulation::derive(&player_world.sxs, self.race.player().config());
        let ghost_art = self.race.ghost_articulation();
        let active_biome =
            BiomeId::from_u8(player_world.sandbox.active_biome).unwrap_or(BiomeId::RedRockCanyon);
        let active_cp = usize::from(player_world.sandbox.checkpoint_index);
        self.renderer.render_frame(
            &player_art,
            ghost_art.as_ref(),
            self.race.player().checkpoints(),
            active_cp,
            active_biome,
        );
    }

    /// Switch to a built-in Layer 3 Rhai tuning preset (`Default`, `RockCrawler`, `DuneRunner`).
    pub fn set_preset(&mut self, preset: SxsPreset) -> Result<(), String> {
        self.preset = preset;
        self.bot_enabled = false;
        let src = preset.rhai_source().to_owned();
        let _ = self
            .race
            .player_mut()
            .switch_preset(preset)
            .map_err(|e| e.to_string())?;
        self.active_script_source = src;
        self.last_error.clear();
        Ok(())
    }

    /// Switch sandbox mode (`FreeRoam`, `Checkpoint`, `Jump`, `RockCrawl`).
    pub fn set_mode(&mut self, mode: SandboxMode) {
        self.mode = mode;
        self.race.player_mut().set_mode(mode);
    }

    /// Cycle through the 4 sandbox modes.
    pub fn cycle_mode(&mut self) -> SandboxMode {
        let next = match self.mode {
            SandboxMode::FreeRoam => SandboxMode::Checkpoint,
            SandboxMode::Checkpoint => SandboxMode::Jump,
            SandboxMode::Jump => SandboxMode::RockCrawl,
            SandboxMode::RockCrawl => SandboxMode::FreeRoam,
        };
        self.set_mode(next);
        next
    }

    /// Toggle autonomous `driver_bot.rhai` driving on or off.
    pub fn set_bot(&mut self, enabled: bool) -> Result<(), String> {
        if enabled == self.bot_enabled {
            return Ok(());
        }
        if enabled {
            let outcome = self
                .race
                .player_mut()
                .stage_preset_reload(DRIVER_BOT_RHAI)
                .map_err(|e| e.to_string())?;
            if matches!(outcome, ReloadStageOutcome::Staged { .. }) {
                let _ = self
                    .race
                    .player_mut()
                    .apply_pending_reloads()
                    .map_err(|e| e.to_string())?;
            }
            self.bot_enabled = true;
            self.active_script_source = DRIVER_BOT_RHAI.to_owned();
        } else {
            let _ = self
                .race
                .player_mut()
                .switch_preset(self.preset)
                .map_err(|e| e.to_string())?;
            self.bot_enabled = false;
            self.active_script_source = self.preset.rhai_source().to_owned();
        }
        self.last_error.clear();
        Ok(())
    }

    /// Hot-eval a user-edited Layer 3 Rhai (`no_float`) script in-browser.
    ///
    /// Fail-closed: on syntax/compile error, retains the Last-Known-Good (LKG) AST, records the
    /// error message, and returns `Err(message)`.
    pub fn eval_rhai(&mut self, source: &str) -> Result<(), String> {
        if source.trim().is_empty() {
            let msg = "empty Rhai script rejected (LKG AST retained)".to_owned();
            self.last_error = msg.clone();
            return Err(msg);
        }
        match self.race.player_mut().stage_preset_reload(source) {
            Ok(ReloadStageOutcome::Staged { .. }) => {
                match self.race.player_mut().apply_pending_reloads() {
                    Ok(_) => {
                        self.active_script_source = source.to_owned();
                        self.last_error.clear();
                        Ok(())
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        self.last_error = msg.clone();
                        Err(msg)
                    }
                }
            }
            Ok(ReloadStageOutcome::Unchanged { .. }) => {
                self.active_script_source = source.to_owned();
                self.last_error.clear();
                Ok(())
            }
            Ok(ReloadStageOutcome::RejectedPreservedLkg(diag)) => {
                let msg = format!("{diag:?}");
                self.last_error = msg.clone();
                Err(msg)
            }
            Err(e) => {
                let msg = e.to_string();
                self.last_error = msg.clone();
                Err(msg)
            }
        }
    }

    /// Load an untrusted `#tape=` URL or fragment to spawn a synchronized ghost racer.
    pub fn load_tape_fragment(&mut self, fragment_or_url: &str) -> Result<u64, String> {
        match self
            .race
            .spawn_ghost_from_fragment(fragment_or_url, Arc::clone(&self.bvh))
        {
            Ok(ticks) => {
                self.hud.set_ghost_active(true);
                self.last_error.clear();
                Ok(ticks)
            }
            Err(e) => {
                self.hud.set_ghost_active(false);
                let msg = e.to_string();
                self.last_error = msg.clone();
                Err(msg)
            }
        }
    }

    /// Export the recorded player run as a shareable `#tape=<base64url>` fragment.
    pub fn export_tape_fragment(&self) -> Result<String, String> {
        self.race
            .export_player_tape_fragment()
            .map_err(|e| e.to_string())
    }

    /// Observe current committed state as a bounded (`<= 4 KiB`) JSON summary (`play_observe`).
    pub fn play_observe_json(&self) -> String {
        let w = self.race.player().world();
        let pos = w.sxs.chassis.position();
        let summary = SxsPlayEventSummary {
            tick: self.race.player().driver().tick_count(),
            state_hash_hex: hex_encode_32(&self.race.player().driver().state_hash()),
            chain_hash_hex: hex_encode_32(&self.race.player().driver().chain_hash()),
            pos_x_m: pos.x.to_bits() >> 16,
            pos_z_m: pos.z.to_bits() >> 16,
            speed_mm_s: self.race.player().hud().speed_mm_per_sec(),
            biome: w.sandbox.active_biome,
            checkpoint_index: w.sandbox.checkpoint_index,
            lap_count: w.sandbox.lap_count,
            score: w.sandbox.total_score(),
        };
        let ghost_state = match self.race.ghost_state() {
            GhostStreamState::Inactive => "inactive",
            GhostStreamState::Syncing => "syncing",
            GhostStreamState::Finished => "finished",
            GhostStreamState::Disconnected => "disconnected",
            GhostStreamState::InvalidTape => "invalid",
        };
        let sync = self.race.sync_delta();
        format!(
            "{{\"topic\":\"engine.play.tick\",\"tick\":{},\"state_hash\":\"{}\",\"chain_hash\":\"{}\",\"pos_x_m\":{},\"pos_z_m\":{},\"speed_mm_s\":{},\"biome\":{},\"mode\":{},\"preset\":{},\"bot\":{},\"checkpoint\":{},\"lap\":{},\"score\":{},\"ghost_state\":\"{}\",\"ghost_delta_z_mm\":{}}}",
            summary.tick,
            summary.state_hash_hex,
            summary.chain_hash_hex,
            summary.pos_x_m,
            summary.pos_z_m,
            summary.speed_mm_s,
            summary.biome,
            self.mode.to_u8(),
            self.preset.to_u8(),
            self.bot_enabled,
            summary.checkpoint_index,
            summary.lap_count,
            summary.score,
            ghost_state,
            sync.delta_z_mm,
        )
    }

    /// Drive `ticks` deterministic steps through the canonical `owo_engine_play_act` `InputSnapshot` path.
    pub fn play_act(
        &mut self,
        buttons: u32,
        move_x: i16,
        move_z: i16,
        ticks: u32,
    ) -> Result<String, String> {
        let clamped_ticks = ticks.min(MAX_PLAY_ACT_TICKS);
        let input = sxs_input_from_play_snapshot(InputSnapshot::new(buttons, move_x, move_z));
        for _ in 0..clamped_ticks {
            let _ = self.step_input(input)?;
        }
        self.render();
        Ok(self.play_observe_json())
    }

    /// Rewind deterministically to `target_tick` from the bounded `SnapshotRing`.
    pub fn play_rewind(&mut self, target_tick: u64) -> Result<String, String> {
        let snap = *self
            .snapshots
            .get_tick(target_tick)
            .ok_or_else(|| format!("rewind tick {target_tick} not in snapshot ring"))?;
        let meta = self
            .rewind_meta
            .get(&target_tick)
            .cloned()
            .ok_or_else(|| format!("rewind metadata for tick {target_tick} missing"))?;
        self.race
            .player_mut()
            .restore_snapshot_with_meta(&snap, &meta)
            .map_err(|e| e.to_string())?;
        let _ = self.snapshots.truncate_after(target_tick);
        self.rewind_meta.retain(|&k, _| k <= target_tick);
        self.hud.sync(self.race.player().hud());
        self.renderer.reset_camera();
        self.render();
        self.last_error.clear();
        Ok(self.play_observe_json())
    }

    // --- Accessors for WASM C-ABI and native tests ---

    #[inline]
    pub const fn fb_width(&self) -> usize {
        FB_WIDTH
    }

    #[inline]
    pub const fn fb_height(&self) -> usize {
        FB_HEIGHT
    }

    #[inline]
    pub const fn fb_byte_len(&self) -> usize {
        FB_BYTE_LEN
    }

    #[inline]
    pub fn fb_bytes(&self) -> &[u8] {
        self.renderer.rgba_bytes()
    }

    #[inline]
    pub fn fb_ptr(&self) -> *const u8 {
        self.renderer.rgba_ptr()
    }

    #[inline]
    pub fn hud_slice(&self) -> &[i32] {
        self.hud.hud().as_slice()
    }

    #[inline]
    pub fn audio_pcm(&self) -> &[f32] {
        &self.mixer.out_buf
    }

    #[inline]
    pub const fn bot_enabled(&self) -> bool {
        self.bot_enabled
    }

    #[inline]
    pub const fn mode(&self) -> SandboxMode {
        self.mode
    }

    #[inline]
    pub const fn preset(&self) -> SxsPreset {
        self.preset
    }

    #[inline]
    pub fn active_script_source(&self) -> &str {
        &self.active_script_source
    }

    #[inline]
    pub fn last_error(&self) -> &str {
        &self.last_error
    }

    #[inline]
    pub fn state_hash_hex(&self) -> String {
        hex_encode_32(&self.race.player().driver().state_hash())
    }

    #[inline]
    pub fn chain_hash_hex(&self) -> String {
        hex_encode_32(&self.race.player().driver().chain_hash())
    }

    #[inline]
    pub fn tick_count(&self) -> u64 {
        self.race.player().driver().tick_count()
    }

    #[inline]
    pub fn ghost_state(&self) -> GhostStreamState {
        self.race.ghost_state()
    }

    #[inline]
    pub fn io_buf_mut_ptr(&mut self) -> *mut u8 {
        self.io_buf.as_mut_ptr()
    }

    #[inline]
    pub const fn io_buf_cap(&self) -> usize {
        IO_BUF_CAP
    }

    /// Write UTF-8 bytes into `io_buf` (truncating safely at `IO_BUF_CAP`) and return bytes written.
    pub fn write_io_str(&mut self, s: &str) -> usize {
        let bytes = s.as_bytes();
        let n = bytes.len().min(self.io_buf.len());
        self.io_buf[..n].copy_from_slice(&bytes[..n]);
        n
    }

    /// Read a UTF-8 string of length `len` from `io_buf`, failing closed if `len > IO_BUF_CAP`
    /// or if the bytes are not valid UTF-8.
    pub fn read_io_str(&self, len: usize) -> Result<String, String> {
        if len > self.io_buf.len() {
            return Err(format!(
                "io_buf length {len} exceeds capacity {}",
                self.io_buf.len()
            ));
        }
        core::str::from_utf8(&self.io_buf[..len])
            .map(str::to_owned)
            .map_err(|e| format!("invalid UTF-8 in io_buf: {e}"))
    }
}
