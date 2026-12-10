//! `#tape=` URL deep-link replay parser and deterministic replay verifier (`RNDR-07`).
//!
//! Validates untrusted browser `location.hash` / URL strings fail-closed before
//! delegating to [`owo_engine_sim::decode_tape_fragment_with_limits`], ensuring
//! malformed fragments degrade gracefully without panicking.

use core::fmt;

use owo_engine_sim::{
    ReplayVerifyError, ReplayVerifyReport, Tape, TapeError, TapeLimits,
    decode_tape_fragment_with_limits, verify_core_parity_tape, verify_reference_tape,
};

/// Extra byte allowance for URL prefix (`https://.../#tape=`) beyond the encoded tape limit.
const MAX_URL_PREFIX_OVERHEAD_BYTES: usize = 1024;

/// Validation or replay error returned by `#tape=` deep-link loading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLinkError {
    /// Fragment or URL contained an ASCII control character (including NUL, CR, LF).
    ControlChar,
    /// Fragment or URL exceeded the bounded maximum byte length.
    Oversized { len: usize, max: usize },
    /// Fragment or URL did not contain a `tape=` parameter.
    MissingTapeParam,
    /// Underlying `.tape` fragment decoding failed.
    TapeDecode(TapeError),
    /// Deterministic replay verification failed.
    ReplayVerify(ReplayVerifyError),
}

impl fmt::Display for DeepLinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControlChar => write!(f, "deep-link fragment contains ASCII control character"),
            Self::Oversized { len, max } => {
                write!(f, "deep-link fragment length {len} exceeds max {max} bytes")
            }
            Self::MissingTapeParam => write!(f, "deep-link fragment is missing tape= parameter"),
            Self::TapeDecode(err) => write!(f, "tape decode failed: {err}"),
            Self::ReplayVerify(err) => write!(f, "replay verification failed: {err}"),
        }
    }
}

impl std::error::Error for DeepLinkError {}

impl From<TapeError> for DeepLinkError {
    fn from(err: TapeError) -> Self {
        Self::TapeDecode(err)
    }
}

impl From<ReplayVerifyError> for DeepLinkError {
    fn from(err: ReplayVerifyError) -> Self {
        Self::ReplayVerify(err)
    }
}

/// Outcome of inspecting a browser URL or `#hash` fragment for a `#tape=` replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLinkOutcome {
    /// No `tape=` parameter present; boot into normal interactive play.
    None,
    /// Valid `#tape=` decoded and ready for deterministic replay.
    Loaded(Tape),
    /// Malformed or oversized `#tape=` parameter; shell falls back to normal play.
    Invalid(DeepLinkError),
}

/// Inspect `fragment_or_url` using default [`TapeLimits`].
pub fn parse_tape_deep_link(fragment_or_url: &str) -> DeepLinkOutcome {
    parse_tape_deep_link_with_limits(fragment_or_url, TapeLimits::default())
}

/// Inspect `fragment_or_url` with explicit [`TapeLimits`].
pub fn parse_tape_deep_link_with_limits(
    fragment_or_url: &str,
    limits: TapeLimits,
) -> DeepLinkOutcome {
    let trimmed = fragment_or_url.trim();
    if trimmed.is_empty() || trimmed == "#" {
        return DeepLinkOutcome::None;
    }

    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return DeepLinkOutcome::Invalid(DeepLinkError::ControlChar);
    }

    let max_len = limits
        .max_encoded_bytes
        .saturating_add(MAX_URL_PREFIX_OVERHEAD_BYTES);
    if trimmed.len() > max_len {
        return DeepLinkOutcome::Invalid(DeepLinkError::Oversized {
            len: trimmed.len(),
            max: max_len,
        });
    }

    if !contains_tape_param(trimmed) {
        return DeepLinkOutcome::None;
    }

    match decode_tape_fragment_with_limits(trimmed, limits) {
        Ok(tape) => DeepLinkOutcome::Loaded(tape),
        Err(err) => DeepLinkOutcome::Invalid(DeepLinkError::TapeDecode(err)),
    }
}

/// Decode a `#tape=` URL/fragment and verify it against [`owo_engine_sim::ReferenceWorld`].
pub fn verify_reference_tape_deep_link(
    fragment_or_url: &str,
) -> Result<ReplayVerifyReport, DeepLinkError> {
    let tape = require_loaded_tape(fragment_or_url)?;
    verify_reference_tape(&tape).map_err(DeepLinkError::ReplayVerify)
}

/// Decode a `#tape=` URL/fragment and verify it against [`owo_engine_sim::CoreParityWorld`].
pub fn verify_core_parity_tape_deep_link(
    fragment_or_url: &str,
) -> Result<ReplayVerifyReport, DeepLinkError> {
    let tape = require_loaded_tape(fragment_or_url)?;
    verify_core_parity_tape(&tape).map_err(DeepLinkError::ReplayVerify)
}

fn require_loaded_tape(fragment_or_url: &str) -> Result<Tape, DeepLinkError> {
    match parse_tape_deep_link(fragment_or_url) {
        DeepLinkOutcome::Loaded(tape) => Ok(tape),
        DeepLinkOutcome::Invalid(err) => Err(err),
        DeepLinkOutcome::None => Err(DeepLinkError::MissingTapeParam),
    }
}

fn contains_tape_param(input: &str) -> bool {
    let body = match input.split_once('#') {
        Some((_, frag)) => frag,
        None => match input.split_once('?') {
            Some((_, query)) => query,
            None => input,
        },
    };
    body.split('&')
        .any(|pair| pair.strip_prefix("tape=").is_some())
}
