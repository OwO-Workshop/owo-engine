//! Deterministic named substream RNG (`blake3(world_seed || tick_count || stream_id)`)
//! feeding `ChaCha8Rng` via [`owo_engine_sim::RngState`].
//!
//! Substreams are completely isolated from [`SimHeader::rng_state`] and from one
//! another: consuming any number of draws from stream A never perturbs stream B
//! or simulation state.

use owo_engine_math::Fixed;
use owo_engine_sim::{RngState, SimHeader};
use rhai::{Engine, EvalAltResult, Position};

use crate::error::{ScriptError, ScriptErrorCode};

const SUBSTREAM_DOMAIN: &[u8] = b"owo-engine-script/substream-rng/v1";

/// Isolated deterministic `ChaCha8Rng`-backed substream derived from
/// `(world_seed, tick_count, stream_id)` via `blake3`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubstreamRng {
    state: RngState,
}

impl SubstreamRng {
    /// Derives the 32-byte `ChaCha8Rng` seed for `(world_seed, tick_count, stream_id)`.
    #[must_use]
    pub fn derive_seed(world_seed: u64, tick_count: u64, stream_id: &[u8]) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(SUBSTREAM_DOMAIN);
        hasher.update(&world_seed.to_le_bytes());
        hasher.update(&tick_count.to_le_bytes());
        let len_u64 = u64::try_from(stream_id.len()).unwrap_or(u64::MAX);
        hasher.update(&len_u64.to_le_bytes());
        hasher.update(stream_id);
        *hasher.finalize().as_bytes()
    }

    /// Creates a deterministic substream for `(world_seed, tick_count, stream_id)`.
    #[must_use]
    pub fn new(world_seed: u64, tick_count: u64, stream_id: &str) -> Self {
        Self::from_bytes(world_seed, tick_count, stream_id.as_bytes())
    }

    /// Creates a deterministic substream from arbitrary `stream_id` bytes.
    #[must_use]
    pub fn from_bytes(world_seed: u64, tick_count: u64, stream_id: &[u8]) -> Self {
        let seed = Self::derive_seed(world_seed, tick_count, stream_id);
        Self {
            state: RngState::from_seed(seed),
        }
    }

    /// Creates a deterministic substream from `header.world_seed` and `header.tick_count`
    /// without mutating `header.rng_state`.
    #[must_use]
    pub fn from_header(header: &SimHeader, stream_id: &str) -> Self {
        Self::new(header.world_seed, header.tick_count, stream_id)
    }

    /// Returns the underlying POD [`RngState`] snapshot.
    #[must_use]
    pub const fn state(&self) -> RngState {
        self.state
    }

    /// Draws the next deterministic `u32`.
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        self.state.next_u32()
    }

    /// Draws the next deterministic `u64`.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state.next_u64()
    }

    /// Draws the next deterministic `i64`.
    #[inline]
    pub fn next_i64(&mut self) -> i64 {
        i64::from_le_bytes(self.next_u64().to_le_bytes())
    }

    /// Draws a deterministic `bool`.
    #[inline]
    pub fn next_bool(&mut self) -> bool {
        (self.next_u32() & 1) != 0
    }

    /// Draws an unbiased deterministic `i64` in `[min, max)`.
    ///
    /// Fails closed with [`ScriptErrorCode::ArithmeticError`] if `min >= max`.
    pub fn range_i64(&mut self, min: i64, max: i64) -> Result<i64, ScriptError> {
        if min >= max {
            return Err(ScriptError::new(
                ScriptErrorCode::ArithmeticError,
                None,
                None,
                format!("rng range requires min < max, got [{min}, {max})"),
            ));
        }
        let span = u64::from_le_bytes(max.wrapping_sub(min).to_le_bytes());
        // Rejection threshold = (2^64) % span without u128 arithmetic.
        let threshold = span.wrapping_neg() % span;
        loop {
            let sample = self.next_u64();
            if sample >= threshold {
                return Ok(min.wrapping_add_unsigned(sample % span));
            }
        }
    }

    /// Draws a uniform Q16.16 [`Fixed`] in `[0, 1)`.
    #[inline]
    pub fn next_fixed_unit(&mut self) -> Fixed {
        let frac = i32::try_from(self.next_u32() & 0xFFFF).expect("masked 16-bit value fits i32");
        Fixed::from_bits(frac)
    }

    /// Draws an unbiased Q16.16 [`Fixed`] in `[min, max)`.
    ///
    /// Fails closed with [`ScriptErrorCode::ArithmeticError`] if `min >= max`.
    pub fn range_fixed(&mut self, min: Fixed, max: Fixed) -> Result<Fixed, ScriptError> {
        let bits = self.range_i64(i64::from(min.to_bits()), i64::from(max.to_bits()))?;
        let raw = i32::try_from(bits).expect("Fixed raw bits stay within i32 range");
        Ok(Fixed::from_bits(raw))
    }
}

fn eval_arithmetic(err: ScriptError) -> Box<EvalAltResult> {
    EvalAltResult::ErrorArithmetic(err.detail().to_owned(), Position::NONE).into()
}

/// Registers [`SubstreamRng`] and its deterministic Rhai methods on `engine`.
pub(crate) fn register_substream_rng(engine: &mut Engine) {
    engine.register_type_with_name::<SubstreamRng>("SubstreamRng");

    engine.register_fn(
        "substream_rng",
        |world_seed: i64, tick: i64, stream_id: &str| -> Result<SubstreamRng, Box<EvalAltResult>> {
            let tick_u64 = u64::try_from(tick).map_err(|_| {
                EvalAltResult::ErrorArithmetic(
                    format!("substream_rng tick must be >= 0, got {tick}"),
                    Position::NONE,
                )
            })?;
            let seed_u64 = u64::from_le_bytes(world_seed.to_le_bytes());
            Ok(SubstreamRng::new(seed_u64, tick_u64, stream_id))
        },
    );

    engine.register_fn("next_i64", |rng: &mut SubstreamRng| -> i64 {
        rng.next_i64()
    });
    engine.register_fn("next_u32", |rng: &mut SubstreamRng| -> i64 {
        i64::from(rng.next_u32())
    });
    engine.register_fn("next_bool", |rng: &mut SubstreamRng| -> bool {
        rng.next_bool()
    });
    engine.register_fn(
        "range",
        |rng: &mut SubstreamRng, min: i64, max: i64| -> Result<i64, Box<EvalAltResult>> {
            rng.range_i64(min, max).map_err(eval_arithmetic)
        },
    );
    engine.register_fn("next_fixed", |rng: &mut SubstreamRng| -> Fixed {
        rng.next_fixed_unit()
    });
    engine.register_fn(
        "range_fixed",
        |rng: &mut SubstreamRng, min: Fixed, max: Fixed| -> Result<Fixed, Box<EvalAltResult>> {
            rng.range_fixed(min, max).map_err(eval_arithmetic)
        },
    );
}
