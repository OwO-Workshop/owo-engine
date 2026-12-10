//! Deterministic, zero-float fire-and-forget `sfxr` audio event derivation for `sxs-sandbox`.
//!
//! [`SxsAudioTracker`] lives strictly outside [`SxsWorld`], reads `&SxsWorld` without mutating
//! simulation state, and produces a bounded stack-allocated [`SxsAudioBatch`] (engine, skid,
//! and bump-stop events) for one-way dispatch into `owo-engine-audio`.

use owo_engine_math::Fixed;
use owo_engine_sim::{SxsConfig, WHEEL_COUNT, WHEEL_FL, WHEEL_RL};

use crate::{SxsInput, SxsWorld};

/// Maximum number of audio events emitted on a single tick:
/// 1 engine pulse + up to 4 tire skids + up to 4 suspension bump-stops.
pub const MAX_AUDIO_EVENTS_PER_TICK: usize = 1 + WHEEL_COUNT + WHEEL_COUNT;

/// Sentinel `wheel_index` for vehicle-wide (non-wheel-specific) events such as engine pulses.
pub const ENGINE_CHANNEL_INDEX: u8 = u8::MAX;

/// Cooldown ticks between engine pulse triggers (~10 Hz at 60 Hz tick rate).
const ENGINE_COOLDOWN_TICKS: u8 = 6;
/// Cooldown ticks between per-wheel tire skid triggers.
const SKID_COOLDOWN_TICKS: u8 = 8;
/// Cooldown ticks between per-wheel bump-stop impact triggers.
const BUMP_STOP_COOLDOWN_TICKS: u8 = 6;

/// Minimum wheel speed or slip threshold (`0.35` rad/tick) to emit a tire skid event.
const SKID_OMEGA_THRESHOLD: Fixed = Fixed::from_bits(22_938);
/// Minimum chassis speed (`0.08` u/tick) for handbrake/braking skid emission.
const SKID_SPEED_THRESHOLD: Fixed = Fixed::from_bits(5_243);
/// Stereo pan magnitude (`0.45`) for left/right wheel audio events.
const WHEEL_PAN_MAG: Fixed = Fixed::from_bits(29_491);

/// Procedural `sfxr` JSON recipe for the SxS engine exhaust pulse.
pub const SFXR_ENGINE_RECIPE_JSON: &str = r#"{
  "kind": "sfxr",
  "waveform": "sawtooth",
  "sample_rate": 22050,
  "seed": 3701,
  "base_freq_hz": 92.0,
  "min_freq_hz": 55.0,
  "freq_slide_hz_per_sec": 35.0,
  "attack_ms": 4,
  "sustain_ms": 48,
  "sustain_punch": 0.25,
  "decay_ms": 38,
  "lpf_cutoff_hz": 900.0,
  "gain": 0.65
}"#;

/// Procedural `sfxr` JSON recipe for gravel/tire skid scrub.
pub const SFXR_SKID_RECIPE_JSON: &str = r#"{
  "kind": "sfxr",
  "waveform": "noise",
  "sample_rate": 22050,
  "seed": 3702,
  "base_freq_hz": 420.0,
  "min_freq_hz": 180.0,
  "freq_slide_hz_per_sec": -120.0,
  "attack_ms": 6,
  "sustain_ms": 55,
  "decay_ms": 45,
  "lpf_cutoff_hz": 2400.0,
  "hpf_cutoff_hz": 320.0,
  "gain": 0.70
}"#;

/// Procedural `sfxr` JSON recipe for hard suspension bump-stop thud.
pub const SFXR_BUMP_STOP_RECIPE_JSON: &str = r#"{
  "kind": "sfxr",
  "waveform": "triangle",
  "sample_rate": 22050,
  "seed": 3703,
  "base_freq_hz": 135.0,
  "min_freq_hz": 38.0,
  "freq_slide_hz_per_sec": -520.0,
  "attack_ms": 1,
  "sustain_ms": 22,
  "sustain_punch": 0.65,
  "decay_ms": 65,
  "lpf_cutoff_hz": 600.0,
  "gain": 0.85
}"#;

/// Canonical fire-and-forget SxS `sfxr` event category.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SxsAudioKind {
    Engine = 0,
    Skid = 1,
    BumpStop = 2,
}

/// Fixed-point fire-and-forget audio trigger derived read-only from [`SxsWorld`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsAudioEvent {
    pub kind: SxsAudioKind,
    /// Wheel index (`0..=3`) for corner events, or [`ENGINE_CHANNEL_INDEX`] for engine pulses.
    pub wheel_index: u8,
    /// Linear gain in `I16F16` (`[0.0, 1.0]`).
    pub gain_q16: Fixed,
    /// Stereo pan in `I16F16` (`[-1.0, 1.0]`).
    pub pan_q16: Fixed,
    /// Pitch multiplier in `I16F16` (`[0.25, 4.0]`).
    pub pitch_q16: Fixed,
}

impl SxsAudioEvent {
    const EMPTY: Self = Self {
        kind: SxsAudioKind::Engine,
        wheel_index: ENGINE_CHANNEL_INDEX,
        gain_q16: Fixed::ZERO,
        pan_q16: Fixed::ZERO,
        pitch_q16: Fixed::ONE,
    };
}

/// Zero-allocation bounded per-tick batch of fire-and-forget [`SxsAudioEvent`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsAudioBatch {
    events: [SxsAudioEvent; MAX_AUDIO_EVENTS_PER_TICK],
    len: u8,
}

impl Default for SxsAudioBatch {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl SxsAudioBatch {
    /// Create an empty audio event batch.
    #[inline]
    pub const fn new() -> Self {
        Self {
            events: [SxsAudioEvent::EMPTY; MAX_AUDIO_EVENTS_PER_TICK],
            len: 0,
        }
    }

    /// Append an event if capacity remains (drops silently if full; never panics).
    #[inline]
    pub fn push(&mut self, event: SxsAudioEvent) {
        let idx = usize::from(self.len);
        if idx < MAX_AUDIO_EVENTS_PER_TICK {
            self.events[idx] = event;
            self.len = self.len.saturating_add(1);
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn as_slice(&self) -> &[SxsAudioEvent] {
        &self.events[..usize::from(self.len)]
    }

    #[inline]
    pub fn iter(&self) -> core::slice::Iter<'_, SxsAudioEvent> {
        self.as_slice().iter()
    }
}

/// Read-only observer tracking edge-triggered bump-stops, tire skids, and engine pulses.
///
/// Lives strictly outside [`SxsWorld`] so audio cadence, cooldowns, or dropped voices can
/// never feed back into simulation state or `chain_hash`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SxsAudioTracker {
    prev_compression: [i32; WHEEL_COUNT],
    engine_cooldown: u8,
    skid_cooldown: [u8; WHEEL_COUNT],
    bump_cooldown: [u8; WHEEL_COUNT],
}

impl SxsAudioTracker {
    /// Construct a fresh tracker with zeroed edge-detection history.
    #[inline]
    pub const fn new() -> Self {
        Self {
            prev_compression: [0; WHEEL_COUNT],
            engine_cooldown: 0,
            skid_cooldown: [0; WHEEL_COUNT],
            bump_cooldown: [0; WHEEL_COUNT],
        }
    }

    /// Observe immutable `&SxsWorld` state and emit up to [`MAX_AUDIO_EVENTS_PER_TICK`]
    /// fire-and-forget audio events.
    pub fn observe(
        &mut self,
        world: &SxsWorld,
        config: &SxsConfig,
        input: &SxsInput,
    ) -> SxsAudioBatch {
        let mut batch = SxsAudioBatch::new();

        // 1. Engine pulse (modulated by throttle + average wheel spin speed).
        if self.engine_cooldown > 0 {
            self.engine_cooldown -= 1;
        } else {
            let throttle_abs = i32::from(input.throttle.unsigned_abs()).min(1_000);
            let mut sum_omega: i64 = 0;
            for w in &world.wheels {
                sum_omega += i64::from(w.angular_velocity.unsigned_abs());
            }
            let avg_omega = sum_omega / (WHEEL_COUNT as i64);
            // Emit engine pulse whenever throttle is active or wheels are spinning.
            if throttle_abs > 25 || avg_omega > 2_048 {
                // Gain in [0.25, 0.85]
                let gain_raw = 16_384_i64 + ((i64::from(throttle_abs) * 39_322) / 1_000);
                // Pitch in [0.75, 2.25]
                let pitch_raw =
                    49_152_i64 + ((i64::from(throttle_abs) * 49_152) / 1_000) + (avg_omega >> 2);
                batch.push(SxsAudioEvent {
                    kind: SxsAudioKind::Engine,
                    wheel_index: ENGINE_CHANNEL_INDEX,
                    gain_q16: clamp_q16(gain_raw, 16_384, 65_536),
                    pan_q16: Fixed::ZERO,
                    pitch_q16: clamp_q16(pitch_raw, 32_768, 163_840),
                });
                self.engine_cooldown = ENGINE_COOLDOWN_TICKS;
            }
        }

        let vel = world.chassis.velocity();
        let chassis_speed_l1 = vel
            .x
            .saturating_abs()
            .saturating_add(vel.z.saturating_abs());
        let bump_start_bits = config.bump_stop_start.to_bits();
        let max_comp_bits = config
            .max_compression
            .to_bits()
            .max(bump_start_bits.saturating_add(1));

        // 2. Per-wheel bump-stop impacts & tire skids.
        for wi in 0..WHEEL_COUNT {
            let w = world.wheels[wi];
            let prev_c = self.prev_compression[wi];
            self.prev_compression[wi] = w.compression;

            let pan = if wi == WHEEL_FL || wi == WHEEL_RL {
                WHEEL_PAN_MAG.saturating_neg()
            } else {
                WHEEL_PAN_MAG
            };

            if self.bump_cooldown[wi] > 0 {
                self.bump_cooldown[wi] -= 1;
            } else if w.grounded != 0
                && w.compression >= bump_start_bits
                && prev_c < bump_start_bits
            {
                let excess = i64::from(w.compression.saturating_sub(bump_start_bits));
                let span = i64::from(max_comp_bits.saturating_sub(bump_start_bits)).max(1);
                let intensity = (excess * i64::from(Fixed::SCALE)) / span;
                let gain_raw = 32_768_i64 + (intensity >> 1);
                let pitch_raw = 58_982_i64 + (intensity >> 3);
                batch.push(SxsAudioEvent {
                    kind: SxsAudioKind::BumpStop,
                    wheel_index: u8::try_from(wi).unwrap_or(0),
                    gain_q16: clamp_q16(gain_raw, 26_214, 65_536),
                    pan_q16: pan,
                    pitch_q16: clamp_q16(pitch_raw, 49_152, 98_304),
                });
                self.bump_cooldown[wi] = BUMP_STOP_COOLDOWN_TICKS;
            }

            if self.skid_cooldown[wi] > 0 {
                self.skid_cooldown[wi] -= 1;
            } else if w.grounded != 0 {
                let wheel_omega = Fixed::from_bits(w.angular_velocity).saturating_abs();
                // PHYS-05 applies the handbrake strictly to the rear axle (RL, RR).
                let handbrake_skid = wi >= WHEEL_RL
                    && input.handbrake != 0
                    && chassis_speed_l1 > SKID_SPEED_THRESHOLD;
                let spin_skid = wheel_omega > SKID_OMEGA_THRESHOLD
                    && (i32::from(input.steer.unsigned_abs()) > 250
                        || input.brake > 300
                        || i32::from(input.throttle.unsigned_abs()) > 800);
                if handbrake_skid || spin_skid {
                    let gain_raw = if handbrake_skid {
                        49_152_i64
                    } else {
                        32_768_i64
                    };
                    let pitch_raw = 58_982_i64 + (i64::from(wheel_omega.to_bits()) >> 3);
                    batch.push(SxsAudioEvent {
                        kind: SxsAudioKind::Skid,
                        wheel_index: u8::try_from(wi).unwrap_or(0),
                        gain_q16: clamp_q16(gain_raw, 16_384, 65_536),
                        pan_q16: pan,
                        pitch_q16: clamp_q16(pitch_raw, 49_152, 114_688),
                    });
                    self.skid_cooldown[wi] = SKID_COOLDOWN_TICKS;
                }
            }
        }

        batch
    }
}

#[inline]
const fn clamp_q16(raw: i64, lo: i64, hi: i64) -> Fixed {
    let clamped = if raw < lo {
        lo
    } else if raw > hi {
        hi
    } else {
        raw
    };
    let b = clamped.to_le_bytes();
    Fixed::from_bits(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
