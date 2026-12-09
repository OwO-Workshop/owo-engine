//! Deterministic procedural `sfxr` and `FunDSP`-style JSON audio recipe compiler.
//!
//! All synthesis uses integer phase accumulators, `owo_engine_math::Angle::sin`
//! (zero-`libm` quarter-wave LUT), algebraic one-pole filters, and xorshift64*
//! PRNG so compiled PCM buffers and their `blake3` hashes are bit-identical
//! across `aarch64-macos`, `x86_64-linux`, and `wasm32-unknown-unknown`.

use std::f64::consts::TAU;
use std::fmt;

use owo_engine_math::Angle;
use serde::{Deserialize, Serialize};

/// Default synthesis sample rate in Hz.
pub const DEFAULT_SAMPLE_RATE: u32 = 44_100;
/// Minimum accepted sample rate in Hz.
pub const MIN_SAMPLE_RATE: u32 = 8_000;
/// Maximum accepted sample rate in Hz.
pub const MAX_SAMPLE_RATE: u32 = 96_000;

const UNIT_FIXED_SCALE: f64 = 1_073_741_824.0; // 2^30 (I2F30)
const PHASE_FULL_TURN: f64 = 4_294_967_296.0; // 2^32

/// Hard resource ceilings enforced when parsing and compiling audio recipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecipeLimits {
    /// Maximum accepted JSON payload size in bytes.
    pub max_json_bytes: usize,
    /// Maximum rendered clip duration in milliseconds.
    pub max_duration_ms: u32,
    /// Maximum node count in a `FunDSP` graph recipe.
    pub max_nodes: usize,
    /// Maximum mono PCM samples emitted for a single recipe.
    pub max_samples: usize,
}

impl Default for RecipeLimits {
    fn default() -> Self {
        Self {
            max_json_bytes: 64 * 1024,
            max_duration_ms: 10_000,
            max_nodes: 64,
            max_samples: 480_000,
        }
    }
}

/// Canonical 32-byte `blake3` digest of a deterministic [`PcmBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PcmHash([u8; 32]);

impl PcmHash {
    /// Returns the raw 32-byte digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Formats the digest as lowercase 64-character hex.
    #[must_use]
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0x0f)] as char);
        }
        out
    }
}

impl fmt::Display for PcmHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Deterministic mono 16-bit PCM buffer emitted by the recipe compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcmBuffer {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Canonical mono 16-bit signed PCM samples.
    pub samples: Vec<i16>,
}

impl PcmBuffer {
    /// Computes the canonical `blake3` hash of sample rate, length, and LE `i16` samples.
    #[must_use]
    pub fn blake3_hash(&self) -> PcmHash {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.sample_rate.to_le_bytes());
        hasher.update(&(self.samples.len() as u64).to_le_bytes());
        for &sample in &self.samples {
            hasher.update(&sample.to_le_bytes());
        }
        PcmHash(*hasher.finalize().as_bytes())
    }

    /// Converts mono `i16` samples to normalized `[-1.0, 1.0]` `f32` samples for playback backends.
    #[must_use]
    pub fn to_f32_samples(&self) -> Vec<f32> {
        self.samples
            .iter()
            .map(|&s| f32::from(s) / 32_767.0)
            .collect()
    }

    /// Returns clip duration in milliseconds (rounded to nearest millisecond).
    #[must_use]
    pub fn duration_ms(&self) -> u32 {
        if self.sample_rate == 0 {
            return 0;
        }
        let sr = u64::from(self.sample_rate);
        let ms = (self.samples.len() as u64)
            .saturating_mul(1_000)
            .saturating_add(sr / 2)
            / sr;
        u32::try_from(ms).unwrap_or(u32::MAX)
    }
}

/// Typed validation and compilation errors returned for malformed audio recipes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecipeError {
    /// Raw JSON exceeded [`RecipeLimits::max_json_bytes`].
    PayloadTooLarge { len: usize, max: usize },
    /// Input contained an interior NUL byte.
    ContainsNulByte,
    /// JSON syntax or schema deserialization failed.
    InvalidJson(String),
    /// Sample rate fell outside `[MIN_SAMPLE_RATE, MAX_SAMPLE_RATE]`.
    InvalidSampleRate(u32),
    /// Total envelope/clip duration was zero.
    ZeroDuration,
    /// Total duration exceeded [`RecipeLimits::max_duration_ms`].
    DurationTooLong { duration_ms: u32, max_ms: u32 },
    /// Sample count exceeded [`RecipeLimits::max_samples`].
    TooManySamples { samples: usize, max_samples: usize },
    /// A numeric parameter was non-finite or out of its allowed range.
    InvalidParameter { field: &'static str, detail: String },
    /// `FunDSP` graph contained zero nodes.
    EmptyGraph,
    /// `FunDSP` graph exceeded [`RecipeLimits::max_nodes`].
    TooManyNodes { count: usize, max: usize },
    /// `FunDSP` node referenced an out-of-bounds node index.
    InvalidNodeRef {
        node: usize,
        target: usize,
        node_count: usize,
    },
    /// `FunDSP` graph contained a cycle.
    CycleDetected { node: usize },
}

impl fmt::Display for RecipeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { len, max } => {
                write!(f, "recipe JSON size {len} exceeds limit {max} bytes")
            }
            Self::ContainsNulByte => write!(f, "recipe JSON must not contain NUL bytes"),
            Self::InvalidJson(msg) => write!(f, "invalid recipe JSON: {msg}"),
            Self::InvalidSampleRate(sr) => write!(
                f,
                "sample_rate {sr} out of range [{MIN_SAMPLE_RATE}, {MAX_SAMPLE_RATE}]"
            ),
            Self::ZeroDuration => write!(f, "recipe duration must be greater than 0 ms"),
            Self::DurationTooLong {
                duration_ms,
                max_ms,
            } => write!(
                f,
                "recipe duration {duration_ms} ms exceeds limit {max_ms} ms"
            ),
            Self::TooManySamples {
                samples,
                max_samples,
            } => write!(
                f,
                "recipe sample count {samples} exceeds limit {max_samples}"
            ),
            Self::InvalidParameter { field, detail } => {
                write!(f, "invalid parameter `{field}`: {detail}")
            }
            Self::EmptyGraph => write!(f, "fundsp graph must contain at least one node"),
            Self::TooManyNodes { count, max } => {
                write!(f, "fundsp graph has {count} nodes (limit {max})")
            }
            Self::InvalidNodeRef {
                node,
                target,
                node_count,
            } => write!(
                f,
                "fundsp node {node} references out-of-bounds node {target} (count {node_count})"
            ),
            Self::CycleDetected { node } => {
                write!(f, "fundsp graph contains a cycle involving node {node}")
            }
        }
    }
}

impl std::error::Error for RecipeError {}

/// Top-level tagged JSON recipe union supporting `sfxr` and `FunDSP` node graphs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AudioRecipe {
    /// Retro sfxr-style one-shot sound effect patch.
    Sfxr(SfxrRecipe),
    /// Modular FunDSP-style acyclic audio DSP graph.
    Fundsp(FundspRecipe),
}

/// Basic oscillator waveforms supported by `sfxr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waveform {
    Square,
    Sawtooth,
    Sine,
    Triangle,
    Noise,
}

fn default_sample_rate() -> u32 {
    DEFAULT_SAMPLE_RATE
}
fn default_seed() -> u64 {
    1
}
fn default_min_freq() -> f32 {
    20.0
}
fn default_sustain_ms() -> u32 {
    120
}
fn default_decay_ms() -> u32 {
    180
}
fn default_duty() -> f32 {
    0.5
}
fn default_arp_mod() -> f32 {
    1.0
}
fn default_gain() -> f32 {
    0.8
}

/// Declarative `sfxr` procedural sound recipe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SfxrRecipe {
    pub waveform: Waveform,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    #[serde(default = "default_seed")]
    pub seed: u64,
    pub base_freq_hz: f32,
    #[serde(default = "default_min_freq")]
    pub min_freq_hz: f32,
    #[serde(default)]
    pub freq_slide_hz_per_sec: f32,
    #[serde(default)]
    pub attack_ms: u32,
    #[serde(default = "default_sustain_ms")]
    pub sustain_ms: u32,
    #[serde(default)]
    pub sustain_punch: f32,
    #[serde(default = "default_decay_ms")]
    pub decay_ms: u32,
    #[serde(default = "default_duty")]
    pub duty: f32,
    #[serde(default)]
    pub duty_sweep_per_sec: f32,
    #[serde(default)]
    pub vibrato_depth_hz: f32,
    #[serde(default)]
    pub vibrato_speed_hz: f32,
    #[serde(default = "default_arp_mod")]
    pub arp_mod_ratio: f32,
    #[serde(default)]
    pub arp_speed_ms: u32,
    #[serde(default)]
    pub lpf_cutoff_hz: Option<f32>,
    #[serde(default)]
    pub hpf_cutoff_hz: Option<f32>,
    #[serde(default = "default_gain")]
    pub gain: f32,
}

/// Declarative `FunDSP`-style acyclic DSP node graph recipe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FundspRecipe {
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    pub duration_ms: u32,
    #[serde(default = "default_seed")]
    pub seed: u64,
    #[serde(default = "default_gain")]
    pub gain: f32,
    pub output: usize,
    pub nodes: Vec<FundspNode>,
}

/// Single DSP node inside a [`FundspRecipe`] graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum FundspNode {
    Sine {
        freq_hz: f32,
    },
    Saw {
        freq_hz: f32,
    },
    Square {
        freq_hz: f32,
        #[serde(default = "default_duty")]
        duty: f32,
    },
    Triangle {
        freq_hz: f32,
    },
    Noise {
        #[serde(default = "default_seed")]
        seed: u64,
    },
    Constant {
        value: f32,
    },
    Adsr {
        attack_ms: u32,
        decay_ms: u32,
        sustain_level: f32,
        release_ms: u32,
    },
    Add {
        a: usize,
        b: usize,
    },
    Mul {
        a: usize,
        b: usize,
    },
    Gain {
        input: usize,
        amount: f32,
    },
    Lowpass {
        input: usize,
        cutoff_hz: f32,
    },
    Highpass {
        input: usize,
        cutoff_hz: f32,
    },
    Clamp {
        input: usize,
        min: f32,
        max: f32,
    },
}

/// Parses and compiles a JSON audio recipe using [`RecipeLimits::default`].
pub fn compile_recipe_json(json: &str) -> Result<PcmBuffer, RecipeError> {
    compile_recipe_json_with_limits(json, RecipeLimits::default())
}

/// Parses and compiles a JSON audio recipe enforcing explicit [`RecipeLimits`].
pub fn compile_recipe_json_with_limits(
    json: &str,
    limits: RecipeLimits,
) -> Result<PcmBuffer, RecipeError> {
    if json.len() > limits.max_json_bytes {
        return Err(RecipeError::PayloadTooLarge {
            len: json.len(),
            max: limits.max_json_bytes,
        });
    }
    if json.as_bytes().contains(&0) {
        return Err(RecipeError::ContainsNulByte);
    }
    let recipe: AudioRecipe =
        serde_json::from_str(json).map_err(|err| RecipeError::InvalidJson(err.to_string()))?;
    compile_recipe(&recipe, limits)
}

/// Validates and synthesizes a typed [`AudioRecipe`] into a deterministic [`PcmBuffer`].
pub fn compile_recipe(
    recipe: &AudioRecipe,
    limits: RecipeLimits,
) -> Result<PcmBuffer, RecipeError> {
    match recipe {
        AudioRecipe::Sfxr(sfxr) => compile_sfxr(sfxr, limits),
        AudioRecipe::Fundsp(graph) => compile_fundsp(graph, limits),
    }
}

fn check_finite_range(
    field: &'static str,
    value: f32,
    min: f32,
    max: f32,
) -> Result<f64, RecipeError> {
    if !value.is_finite() {
        return Err(RecipeError::InvalidParameter {
            field,
            detail: "must be finite".to_string(),
        });
    }
    if value < min || value > max {
        return Err(RecipeError::InvalidParameter {
            field,
            detail: format!("{value} out of range [{min}, {max}]"),
        });
    }
    Ok(f64::from(value))
}

fn check_sample_rate(sample_rate: u32) -> Result<(), RecipeError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(RecipeError::InvalidSampleRate(sample_rate));
    }
    Ok(())
}

fn compute_sample_count(
    sample_rate: u32,
    duration_ms: u32,
    limits: RecipeLimits,
) -> Result<usize, RecipeError> {
    if duration_ms == 0 {
        return Err(RecipeError::ZeroDuration);
    }
    if duration_ms > limits.max_duration_ms {
        return Err(RecipeError::DurationTooLong {
            duration_ms,
            max_ms: limits.max_duration_ms,
        });
    }
    let samples_u64 = (u64::from(sample_rate) * u64::from(duration_ms)) / 1_000;
    let samples = usize::try_from(samples_u64).unwrap_or(usize::MAX);
    if samples == 0 {
        return Err(RecipeError::ZeroDuration);
    }
    if samples > limits.max_samples {
        return Err(RecipeError::TooManySamples {
            samples,
            max_samples: limits.max_samples,
        });
    }
    Ok(samples)
}

/// Deterministic xorshift64* PRNG for noise generators.
#[derive(Debug, Clone, Copy)]
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        let s = if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        };
        Self(s)
    }

    fn next_sample(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        let bits = x.wrapping_mul(0x2545_f491_4f6c_dd1d);
        let top = (bits >> 40) as u32; // 24-bit unsigned integer in [0, 2^24 - 1]
        (f64::from(top) / 8_388_607.5) - 1.0
    }
}

#[inline]
fn phase_step(freq_hz: f64, sample_rate: f64) -> u32 {
    let clamped = freq_hz.clamp(0.0, sample_rate * 0.49);
    let step = (clamped / sample_rate) * PHASE_FULL_TURN;
    if step <= 0.0 {
        0
    } else if step >= PHASE_FULL_TURN - 1.0 {
        u32::MAX
    } else {
        step as u32
    }
}

#[inline]
fn eval_sine(phase: u32) -> f64 {
    f64::from(Angle::from_bits(phase).sin().to_bits()) / UNIT_FIXED_SCALE
}

#[inline]
fn eval_saw(phase: u32) -> f64 {
    (f64::from(phase) / PHASE_FULL_TURN) * 2.0 - 1.0
}

#[inline]
fn eval_square(phase: u32, duty: f64) -> f64 {
    let threshold = (duty.clamp(0.05, 0.95) * PHASE_FULL_TURN) as u32;
    if phase < threshold { 1.0 } else { -1.0 }
}

#[inline]
fn eval_triangle(phase: u32) -> f64 {
    let norm = f64::from(phase) / PHASE_FULL_TURN;
    if norm < 0.25 {
        norm * 4.0
    } else if norm < 0.75 {
        2.0 - norm * 4.0
    } else {
        norm * 4.0 - 4.0
    }
}

#[inline]
fn one_pole_alpha(cutoff_hz: f64, sample_rate: f64) -> f64 {
    let dt = 1.0 / sample_rate;
    let rc = 1.0 / (TAU * cutoff_hz);
    dt / (rc + dt)
}

#[inline]
fn quantize_i16(sample: f64) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0) * 32_767.0;
    let rounded = if clamped >= 0.0 {
        (clamped + 0.5) as i32
    } else {
        (clamped - 0.5) as i32
    };
    rounded.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn compile_sfxr(recipe: &SfxrRecipe, limits: RecipeLimits) -> Result<PcmBuffer, RecipeError> {
    check_sample_rate(recipe.sample_rate)?;
    let base_freq = check_finite_range("base_freq_hz", recipe.base_freq_hz, 20.0, 20_000.0)?;
    let min_freq = check_finite_range("min_freq_hz", recipe.min_freq_hz, 0.0, 20_000.0)?;
    let freq_slide = check_finite_range(
        "freq_slide_hz_per_sec",
        recipe.freq_slide_hz_per_sec,
        -100_000.0,
        100_000.0,
    )?;
    let sustain_punch = check_finite_range("sustain_punch", recipe.sustain_punch, 0.0, 1.0)?;
    let duty_init = check_finite_range("duty", recipe.duty, 0.05, 0.95)?;
    let duty_sweep =
        check_finite_range("duty_sweep_per_sec", recipe.duty_sweep_per_sec, -10.0, 10.0)?;
    let vib_depth = check_finite_range("vibrato_depth_hz", recipe.vibrato_depth_hz, 0.0, 2_000.0)?;
    let vib_speed = check_finite_range("vibrato_speed_hz", recipe.vibrato_speed_hz, 0.0, 100.0)?;
    let arp_mod = check_finite_range("arp_mod_ratio", recipe.arp_mod_ratio, 0.125, 8.0)?;
    let gain = check_finite_range("gain", recipe.gain, 0.0, 1.0)?;

    let lpf_alpha = match recipe.lpf_cutoff_hz {
        Some(hz) => {
            let cutoff = check_finite_range("lpf_cutoff_hz", hz, 20.0, 20_000.0)?;
            Some(one_pole_alpha(cutoff, f64::from(recipe.sample_rate)))
        }
        None => None,
    };
    let hpf_alpha = match recipe.hpf_cutoff_hz {
        Some(hz) => {
            let cutoff = check_finite_range("hpf_cutoff_hz", hz, 20.0, 20_000.0)?;
            let dt = 1.0 / f64::from(recipe.sample_rate);
            let rc = 1.0 / (TAU * cutoff);
            Some(rc / (rc + dt))
        }
        None => None,
    };

    let total_ms = recipe
        .attack_ms
        .saturating_add(recipe.sustain_ms)
        .saturating_add(recipe.decay_ms);
    let total_samples = compute_sample_count(recipe.sample_rate, total_ms, limits)?;

    let sr_f = f64::from(recipe.sample_rate);
    let attack_samples =
        ((u64::from(recipe.sample_rate) * u64::from(recipe.attack_ms)) / 1_000) as usize;
    let sustain_samples =
        ((u64::from(recipe.sample_rate) * u64::from(recipe.sustain_ms)) / 1_000) as usize;
    let decay_samples =
        total_samples.saturating_sub(attack_samples.saturating_add(sustain_samples));
    let arp_trigger_sample =
        ((u64::from(recipe.sample_rate) * u64::from(recipe.arp_speed_ms)) / 1_000) as usize;

    let mut samples = Vec::with_capacity(total_samples);
    let mut phase: u32 = 0;
    let mut vib_phase: u32 = 0;
    let vib_step = phase_step(vib_speed, sr_f);
    let mut rng = XorShift64::new(recipe.seed);
    let mut freq = base_freq;
    let mut duty = duty_init;
    let mut arp_applied = false;
    let mut lpf_state = 0.0_f64;
    let mut hpf_state = 0.0_f64;
    let mut hpf_prev_in = 0.0_f64;

    for i in 0..total_samples {
        if recipe.arp_speed_ms > 0 && !arp_applied && i >= arp_trigger_sample {
            freq = (freq * arp_mod).clamp(20.0, 20_000.0);
            arp_applied = true;
        }
        freq = (freq + freq_slide / sr_f).clamp(min_freq, 20_000.0);
        duty = (duty + duty_sweep / sr_f).clamp(0.05, 0.95);

        let vib = if vib_depth > 0.0 && vib_speed > 0.0 {
            let v = eval_sine(vib_phase) * vib_depth;
            vib_phase = vib_phase.wrapping_add(vib_step);
            v
        } else {
            0.0
        };
        let inst_freq = (freq + vib).clamp(0.0, sr_f * 0.49);
        phase = phase.wrapping_add(phase_step(inst_freq, sr_f));

        let raw = match recipe.waveform {
            Waveform::Square => eval_square(phase, duty),
            Waveform::Sawtooth => eval_saw(phase),
            Waveform::Sine => eval_sine(phase),
            Waveform::Triangle => eval_triangle(phase),
            Waveform::Noise => rng.next_sample(),
        };

        let env = if i < attack_samples && attack_samples > 0 {
            (i as f64) / (attack_samples as f64)
        } else if i < attack_samples + sustain_samples {
            let s_idx = i - attack_samples;
            let progress = if sustain_samples > 0 {
                (s_idx as f64) / (sustain_samples as f64)
            } else {
                1.0
            };
            1.0 + (1.0 - progress) * 2.0 * sustain_punch
        } else if decay_samples > 0 {
            let d_idx = i.saturating_sub(attack_samples + sustain_samples);
            (1.0 - (d_idx as f64) / (decay_samples as f64)).max(0.0)
        } else {
            0.0
        };

        let mut sig = raw * env;
        if let Some(alpha) = lpf_alpha {
            lpf_state += alpha * (sig - lpf_state);
            sig = lpf_state;
        }
        if let Some(alpha) = hpf_alpha {
            let y = alpha * (hpf_state + sig - hpf_prev_in);
            hpf_prev_in = sig;
            hpf_state = y;
            sig = y;
        }
        samples.push(quantize_i16(sig * gain));
    }

    Ok(PcmBuffer {
        sample_rate: recipe.sample_rate,
        samples,
    })
}

fn node_inputs(node: &FundspNode) -> [Option<usize>; 2] {
    match *node {
        FundspNode::Sine { .. }
        | FundspNode::Saw { .. }
        | FundspNode::Square { .. }
        | FundspNode::Triangle { .. }
        | FundspNode::Noise { .. }
        | FundspNode::Constant { .. }
        | FundspNode::Adsr { .. } => [None, None],
        FundspNode::Add { a, b } | FundspNode::Mul { a, b } => [Some(a), Some(b)],
        FundspNode::Gain { input, .. }
        | FundspNode::Lowpass { input, .. }
        | FundspNode::Highpass { input, .. }
        | FundspNode::Clamp { input, .. } => [Some(input), None],
    }
}

fn topo_sort_graph(nodes: &[FundspNode], output: usize) -> Result<Vec<usize>, RecipeError> {
    let count = nodes.len();
    if output >= count {
        return Err(RecipeError::InvalidNodeRef {
            node: output,
            target: output,
            node_count: count,
        });
    }
    for (idx, node) in nodes.iter().enumerate() {
        for dep in node_inputs(node).into_iter().flatten() {
            if dep >= count {
                return Err(RecipeError::InvalidNodeRef {
                    node: idx,
                    target: dep,
                    node_count: count,
                });
            }
        }
    }

    // Iterative DFS post-order traversal from `output` (0 = unvisited, 1 = visiting, 2 = done).
    let mut state = vec![0_u8; count];
    let mut order = Vec::with_capacity(count);
    let mut stack: Vec<(usize, bool)> = vec![(output, false)];

    while let Some((node_idx, expanded)) = stack.pop() {
        if expanded {
            state[node_idx] = 2;
            order.push(node_idx);
            continue;
        }
        match state[node_idx] {
            2 => continue,
            1 => return Err(RecipeError::CycleDetected { node: node_idx }),
            _ => {
                state[node_idx] = 1;
                stack.push((node_idx, true));
                for dep in node_inputs(&nodes[node_idx]).into_iter().flatten() {
                    if state[dep] == 1 {
                        return Err(RecipeError::CycleDetected { node: dep });
                    }
                    if state[dep] == 0 {
                        stack.push((dep, false));
                    }
                }
            }
        }
    }

    Ok(order)
}

enum CompiledNode {
    Sine {
        phase: u32,
        step: u32,
    },
    Saw {
        phase: u32,
        step: u32,
    },
    Square {
        phase: u32,
        step: u32,
        duty: f64,
    },
    Triangle {
        phase: u32,
        step: u32,
    },
    Noise {
        rng: XorShift64,
    },
    Constant {
        value: f64,
    },
    Adsr {
        attack: usize,
        decay: usize,
        sustain_level: f64,
        release: usize,
    },
    Add {
        a: usize,
        b: usize,
    },
    Mul {
        a: usize,
        b: usize,
    },
    Gain {
        input: usize,
        amount: f64,
    },
    Lowpass {
        input: usize,
        alpha: f64,
        state: f64,
    },
    Highpass {
        input: usize,
        alpha: f64,
        state: f64,
        prev_in: f64,
    },
    Clamp {
        input: usize,
        min: f64,
        max: f64,
    },
}

fn compile_fundsp(recipe: &FundspRecipe, limits: RecipeLimits) -> Result<PcmBuffer, RecipeError> {
    check_sample_rate(recipe.sample_rate)?;
    let gain = check_finite_range("gain", recipe.gain, 0.0, 1.0)?;
    if recipe.nodes.is_empty() {
        return Err(RecipeError::EmptyGraph);
    }
    if recipe.nodes.len() > limits.max_nodes {
        return Err(RecipeError::TooManyNodes {
            count: recipe.nodes.len(),
            max: limits.max_nodes,
        });
    }
    let total_samples = compute_sample_count(recipe.sample_rate, recipe.duration_ms, limits)?;
    let order = topo_sort_graph(&recipe.nodes, recipe.output)?;

    let sr_f = f64::from(recipe.sample_rate);
    let mut compiled = Vec::with_capacity(recipe.nodes.len());
    for (idx, node) in recipe.nodes.iter().enumerate() {
        let cn = match *node {
            FundspNode::Sine { freq_hz } => {
                let f = check_finite_range("freq_hz", freq_hz, 0.0, 20_000.0)?;
                CompiledNode::Sine {
                    phase: 0,
                    step: phase_step(f, sr_f),
                }
            }
            FundspNode::Saw { freq_hz } => {
                let f = check_finite_range("freq_hz", freq_hz, 0.0, 20_000.0)?;
                CompiledNode::Saw {
                    phase: 0,
                    step: phase_step(f, sr_f),
                }
            }
            FundspNode::Square { freq_hz, duty } => {
                let f = check_finite_range("freq_hz", freq_hz, 0.0, 20_000.0)?;
                let d = check_finite_range("duty", duty, 0.05, 0.95)?;
                CompiledNode::Square {
                    phase: 0,
                    step: phase_step(f, sr_f),
                    duty: d,
                }
            }
            FundspNode::Triangle { freq_hz } => {
                let f = check_finite_range("freq_hz", freq_hz, 0.0, 20_000.0)?;
                CompiledNode::Triangle {
                    phase: 0,
                    step: phase_step(f, sr_f),
                }
            }
            FundspNode::Noise { seed } => {
                let mixed = recipe
                    .seed
                    .wrapping_add(seed)
                    .wrapping_add((idx as u64).wrapping_mul(0x9e37_79b9));
                CompiledNode::Noise {
                    rng: XorShift64::new(mixed),
                }
            }
            FundspNode::Constant { value } => {
                let v = check_finite_range("value", value, -1_000.0, 1_000.0)?;
                CompiledNode::Constant { value: v }
            }
            FundspNode::Adsr {
                attack_ms,
                decay_ms,
                sustain_level,
                release_ms,
            } => {
                let s = check_finite_range("sustain_level", sustain_level, 0.0, 1.0)?;
                let attack =
                    ((u64::from(recipe.sample_rate) * u64::from(attack_ms)) / 1_000) as usize;
                let decay =
                    ((u64::from(recipe.sample_rate) * u64::from(decay_ms)) / 1_000) as usize;
                let release =
                    ((u64::from(recipe.sample_rate) * u64::from(release_ms)) / 1_000) as usize;
                CompiledNode::Adsr {
                    attack,
                    decay,
                    sustain_level: s,
                    release,
                }
            }
            FundspNode::Add { a, b } => CompiledNode::Add { a, b },
            FundspNode::Mul { a, b } => CompiledNode::Mul { a, b },
            FundspNode::Gain { input, amount } => {
                let amt = check_finite_range("amount", amount, -16.0, 16.0)?;
                CompiledNode::Gain { input, amount: amt }
            }
            FundspNode::Lowpass { input, cutoff_hz } => {
                let c = check_finite_range("cutoff_hz", cutoff_hz, 20.0, 20_000.0)?;
                CompiledNode::Lowpass {
                    input,
                    alpha: one_pole_alpha(c, sr_f),
                    state: 0.0,
                }
            }
            FundspNode::Highpass { input, cutoff_hz } => {
                let c = check_finite_range("cutoff_hz", cutoff_hz, 20.0, 20_000.0)?;
                let dt = 1.0 / sr_f;
                let rc = 1.0 / (TAU * c);
                CompiledNode::Highpass {
                    input,
                    alpha: rc / (rc + dt),
                    state: 0.0,
                    prev_in: 0.0,
                }
            }
            FundspNode::Clamp { input, min, max } => {
                let lo = check_finite_range("min", min, -1_000.0, 1_000.0)?;
                let hi = check_finite_range("max", max, -1_000.0, 1_000.0)?;
                if lo > hi {
                    return Err(RecipeError::InvalidParameter {
                        field: "min",
                        detail: format!("min ({min}) must be <= max ({max})"),
                    });
                }
                CompiledNode::Clamp {
                    input,
                    min: lo,
                    max: hi,
                }
            }
        };
        compiled.push(cn);
    }

    let mut samples = Vec::with_capacity(total_samples);
    let mut values = vec![0.0_f64; compiled.len()];

    for sample_idx in 0..total_samples {
        for &node_idx in &order {
            let out = match &mut compiled[node_idx] {
                CompiledNode::Sine { phase, step } => {
                    let v = eval_sine(*phase);
                    *phase = phase.wrapping_add(*step);
                    v
                }
                CompiledNode::Saw { phase, step } => {
                    let v = eval_saw(*phase);
                    *phase = phase.wrapping_add(*step);
                    v
                }
                CompiledNode::Square { phase, step, duty } => {
                    let v = eval_square(*phase, *duty);
                    *phase = phase.wrapping_add(*step);
                    v
                }
                CompiledNode::Triangle { phase, step } => {
                    let v = eval_triangle(*phase);
                    *phase = phase.wrapping_add(*step);
                    v
                }
                CompiledNode::Noise { rng } => rng.next_sample(),
                CompiledNode::Constant { value } => *value,
                CompiledNode::Adsr {
                    attack,
                    decay,
                    sustain_level,
                    release,
                } => eval_adsr(
                    sample_idx,
                    total_samples,
                    *attack,
                    *decay,
                    *sustain_level,
                    *release,
                ),
                CompiledNode::Add { a, b } => values[*a] + values[*b],
                CompiledNode::Mul { a, b } => values[*a] * values[*b],
                CompiledNode::Gain { input, amount } => values[*input] * *amount,
                CompiledNode::Lowpass {
                    input,
                    alpha,
                    state,
                } => {
                    let x = values[*input];
                    *state += *alpha * (x - *state);
                    *state
                }
                CompiledNode::Highpass {
                    input,
                    alpha,
                    state,
                    prev_in,
                } => {
                    let x = values[*input];
                    let y = *alpha * (*state + x - *prev_in);
                    *prev_in = x;
                    *state = y;
                    y
                }
                CompiledNode::Clamp { input, min, max } => values[*input].clamp(*min, *max),
            };
            values[node_idx] = out;
        }
        samples.push(quantize_i16(values[recipe.output] * gain));
    }

    Ok(PcmBuffer {
        sample_rate: recipe.sample_rate,
        samples,
    })
}

#[inline]
fn eval_adsr(
    idx: usize,
    total: usize,
    attack: usize,
    decay: usize,
    sustain_level: f64,
    release: usize,
) -> f64 {
    let release_start = total.saturating_sub(release);
    if release > 0 && idx >= release_start {
        let r_idx = idx - release_start;
        let t = (r_idx as f64) / (release as f64);
        return (sustain_level * (1.0 - t)).max(0.0);
    }
    if attack > 0 && idx < attack {
        return (idx as f64) / (attack as f64);
    }
    let after_attack = idx.saturating_sub(attack);
    if decay > 0 && after_attack < decay {
        let t = (after_attack as f64) / (decay as f64);
        return 1.0 - (1.0 - sustain_level) * t;
    }
    sustain_level
}
