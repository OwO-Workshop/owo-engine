//! Compact versioned RLE `.tape` replay format, URL-safe `#tape=` base64url helpers,
//! and headless deterministic replay verification.

use core::fmt;

use bytemuck::{Pod, Zeroable};

use crate::{SimDriver, SimError, SimHeader, World};

/// 4-byte magic prefix identifying an OwO Engine `.tape` binary payload.
pub const TAPE_MAGIC: [u8; 4] = *b"OWOT";
/// Current `.tape` binary format version.
pub const TAPE_FORMAT_VERSION: u16 = 1;
/// Fixed byte size of a `.tape` v1 header (`96` bytes metadata + `32` bytes BLAKE3 integrity hash).
pub const TAPE_HEADER_BYTES: usize = 128;

/// Default maximum raw `.tape` byte size accepted by the decoder (`4 MiB`).
pub const DEFAULT_MAX_ENCODED_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum byte width of a single canonical input frame.
pub const DEFAULT_MAX_INPUT_BYTES: u16 = 64;
/// Default maximum number of RLE runs accepted in a single `.tape`.
pub const DEFAULT_MAX_RUNS: u32 = 262_144;
/// Default maximum number of simulated ticks accepted in a single `.tape` (`1000` min @ `60 Hz`).
pub const DEFAULT_MAX_TICKS: u64 = 3_600_000;

const TAPE_HEADER_META_BYTES: usize = 96;
const TAPE_INTEGRITY_DOMAIN: &[u8] = b"owo-engine-sim/tape-integrity/v1";
const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Bounded decoding and encoding limits enforced fail-closed to prevent OOM and hostile RLE bombs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TapeLimits {
    pub max_encoded_bytes: usize,
    pub max_input_bytes: u16,
    pub max_runs: u32,
    pub max_ticks: u64,
}

impl Default for TapeLimits {
    fn default() -> Self {
        Self {
            max_encoded_bytes: DEFAULT_MAX_ENCODED_BYTES,
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_runs: DEFAULT_MAX_RUNS,
            max_ticks: DEFAULT_MAX_TICKS,
        }
    }
}

/// Errors produced while building, encoding, decoding, or parsing `.tape` payloads and fragments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapeError {
    EmptyInput,
    TooLarge { actual: usize, max: usize },
    TruncatedHeader { actual: usize, expected: usize },
    InvalidMagic { found: [u8; 4] },
    UnsupportedVersion { found: u16, supported: u16 },
    UnsupportedFlags { found: u16 },
    ZeroTickRate,
    InvalidInputBytes { found: u16, max: u16 },
    RunLimitExceeded { runs: u32, max: u32 },
    TickLimitExceeded { ticks: u64, max: u64 },
    ChecksumMismatch,
    InvalidVarint,
    ZeroRunLength,
    TruncatedPayload,
    TrailingBytes { count: usize },
    RunCountMismatch { declared: u32, decoded: u32 },
    TickCountMismatch { declared: u64, decoded: u64 },
    FrameLengthMismatch { expected: usize, actual: usize },
    InvalidBase64,
    MissingTapeFragment,
    InvalidHexHash,
}

impl fmt::Display for TapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EmptyInput => write!(f, "tape input is empty"),
            Self::TooLarge { actual, max } => {
                write!(f, "tape size {actual} bytes exceeds limit {max}")
            }
            Self::TruncatedHeader { actual, expected } => {
                write!(
                    f,
                    "truncated tape header: got {actual} bytes, expected at least {expected}"
                )
            }
            Self::InvalidMagic { found } => {
                write!(f, "invalid tape magic: {found:?}")
            }
            Self::UnsupportedVersion { found, supported } => {
                write!(
                    f,
                    "unsupported tape version {found} (supported: {supported})"
                )
            }
            Self::UnsupportedFlags { found } => {
                write!(f, "unsupported non-zero tape flags: 0x{found:04x}")
            }
            Self::ZeroTickRate => write!(f, "tape tick_rate_hz must be >= 1"),
            Self::InvalidInputBytes { found, max } => {
                write!(f, "invalid input_bytes {found} (expected 1..={max})")
            }
            Self::RunLimitExceeded { runs, max } => {
                write!(f, "tape run_count {runs} exceeds limit {max}")
            }
            Self::TickLimitExceeded { ticks, max } => {
                write!(f, "tape total_ticks {ticks} exceeds limit {max}")
            }
            Self::ChecksumMismatch => write!(f, "tape BLAKE3 integrity checksum mismatch"),
            Self::InvalidVarint => write!(f, "malformed or overflowing LEB128 run_len varint"),
            Self::ZeroRunLength => write!(f, "RLE run_len must be >= 1"),
            Self::TruncatedPayload => write!(f, "unexpected end of RLE tape payload"),
            Self::TrailingBytes { count } => {
                write!(f, "tape payload contains {count} trailing byte(s)")
            }
            Self::RunCountMismatch { declared, decoded } => {
                write!(
                    f,
                    "tape run_count mismatch: header declared {declared}, decoded {decoded}"
                )
            }
            Self::TickCountMismatch { declared, decoded } => {
                write!(
                    f,
                    "tape total_ticks mismatch: header declared {declared}, decoded {decoded}"
                )
            }
            Self::FrameLengthMismatch { expected, actual } => {
                write!(
                    f,
                    "input frame length mismatch: expected {expected} bytes, got {actual}"
                )
            }
            Self::InvalidBase64 => write!(f, "invalid URL-safe base64 payload"),
            Self::MissingTapeFragment => write!(f, "URL or fragment does not contain #tape="),
            Self::InvalidHexHash => write!(f, "expected 64-character lowercase/uppercase hex hash"),
        }
    }
}

impl core::error::Error for TapeError {}

/// Decoded versioned `.tape` v1 header metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TapeHeader {
    pub version: u16,
    pub flags: u16,
    pub tick_rate_hz: u16,
    pub input_bytes: u16,
    pub world_seed: u64,
    pub map_hash: [u8; 32],
    pub total_ticks: u64,
    pub expected_chain_hash: [u8; 32],
    pub run_count: u32,
}

/// Compact in-memory RLE replay tape storing runs compressed (`O(runs)` memory, `O(1)` tick iteration).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tape {
    header: TapeHeader,
    run_lens: Vec<u32>,
    frames: Vec<u8>,
}

/// Incremental RLE `.tape` builder that coalesces consecutive identical input frames.
#[derive(Clone, Debug)]
pub struct TapeBuilder {
    limits: TapeLimits,
    tick_rate_hz: u16,
    input_bytes: u16,
    world_seed: u64,
    map_hash: [u8; 32],
    total_ticks: u64,
    run_lens: Vec<u32>,
    frames: Vec<u8>,
}

impl TapeBuilder {
    /// Start a new `.tape` builder using [`TapeLimits::default`].
    pub fn new(
        tick_rate_hz: u16,
        input_bytes: u16,
        world_seed: u64,
        map_hash: [u8; 32],
    ) -> Result<Self, TapeError> {
        Self::with_limits(
            tick_rate_hz,
            input_bytes,
            world_seed,
            map_hash,
            TapeLimits::default(),
        )
    }

    /// Start a new `.tape` builder with explicit bounds.
    pub fn with_limits(
        tick_rate_hz: u16,
        input_bytes: u16,
        world_seed: u64,
        map_hash: [u8; 32],
        limits: TapeLimits,
    ) -> Result<Self, TapeError> {
        if tick_rate_hz == 0 {
            return Err(TapeError::ZeroTickRate);
        }
        if input_bytes == 0 || input_bytes > limits.max_input_bytes {
            return Err(TapeError::InvalidInputBytes {
                found: input_bytes,
                max: limits.max_input_bytes,
            });
        }
        Ok(Self {
            limits,
            tick_rate_hz,
            input_bytes,
            world_seed,
            map_hash,
            total_ticks: 0,
            run_lens: Vec::new(),
            frames: Vec::new(),
        })
    }

    /// Append a single tick's canonical input frame, coalescing into the previous run when identical.
    pub fn push_frame(&mut self, frame: &[u8]) -> Result<(), TapeError> {
        self.push_run(1, frame)
    }

    /// Append `run_len` consecutive ticks of `frame`, coalescing when identical and within `u32::MAX`.
    pub fn push_run(&mut self, run_len: u32, frame: &[u8]) -> Result<(), TapeError> {
        if run_len == 0 {
            return Err(TapeError::ZeroRunLength);
        }
        let width = usize::from(self.input_bytes);
        if frame.len() != width {
            return Err(TapeError::FrameLengthMismatch {
                expected: width,
                actual: frame.len(),
            });
        }

        let next_total = self.total_ticks.checked_add(u64::from(run_len)).ok_or(
            TapeError::TickLimitExceeded {
                ticks: u64::MAX,
                max: self.limits.max_ticks,
            },
        )?;
        if next_total > self.limits.max_ticks {
            return Err(TapeError::TickLimitExceeded {
                ticks: next_total,
                max: self.limits.max_ticks,
            });
        }

        let can_coalesce = if let Some(&last_len) = self.run_lens.last() {
            let tail_start = self.frames.len().saturating_sub(width);
            &self.frames[tail_start..] == frame && last_len.checked_add(run_len).is_some()
        } else {
            false
        };

        if can_coalesce {
            if let Some(last_len) = self.run_lens.last_mut() {
                *last_len += run_len;
            }
        } else {
            let next_runs = u32::try_from(self.run_lens.len())
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or(TapeError::RunLimitExceeded {
                    runs: u32::MAX,
                    max: self.limits.max_runs,
                })?;
            if next_runs > self.limits.max_runs {
                return Err(TapeError::RunLimitExceeded {
                    runs: next_runs,
                    max: self.limits.max_runs,
                });
            }
            self.run_lens.push(run_len);
            self.frames.extend_from_slice(frame);
        }

        self.total_ticks = next_total;
        Ok(())
    }

    /// Finalize the builder into an immutable [`Tape`] with `expected_chain_hash`.
    pub fn finish(self, expected_chain_hash: [u8; 32]) -> Tape {
        let run_count = u32::try_from(self.run_lens.len()).unwrap_or(u32::MAX);
        Tape {
            header: TapeHeader {
                version: TAPE_FORMAT_VERSION,
                flags: 0,
                tick_rate_hz: self.tick_rate_hz,
                input_bytes: self.input_bytes,
                world_seed: self.world_seed,
                map_hash: self.map_hash,
                total_ticks: self.total_ticks,
                expected_chain_hash,
                run_count,
            },
            run_lens: self.run_lens,
            frames: self.frames,
        }
    }
}

impl Tape {
    /// Access the decoded [`TapeHeader`].
    #[inline]
    pub const fn header(&self) -> &TapeHeader {
        &self.header
    }

    /// Number of compressed RLE runs stored in this tape.
    #[inline]
    pub fn run_count(&self) -> usize {
        self.run_lens.len()
    }

    /// Total number of simulated ticks represented by this tape.
    #[inline]
    pub const fn total_ticks(&self) -> u64 {
        self.header.total_ticks
    }

    /// Iterate over compressed `(run_len, frame_bytes)` pairs.
    #[inline]
    pub fn runs(&self) -> TapeRunIter<'_> {
        TapeRunIter {
            tape: self,
            run_idx: 0,
        }
    }

    /// Lazily iterate over every tick's input frame in `O(1)` memory.
    #[inline]
    pub fn iter_frames(&self) -> TapeFrameIter<'_> {
        TapeFrameIter {
            tape: self,
            run_idx: 0,
            remaining_in_run: self.run_lens.first().copied().unwrap_or(0),
        }
    }

    /// Serialize this tape into canonical v1 `.tape` binary bytes using [`TapeLimits::default`].
    pub fn encode(&self) -> Result<Vec<u8>, TapeError> {
        self.encode_with_limits(TapeLimits::default())
    }

    /// Serialize this tape into canonical v1 `.tape` binary bytes under `limits`.
    pub fn encode_with_limits(&self, limits: TapeLimits) -> Result<Vec<u8>, TapeError> {
        let h = &self.header;
        if h.version != TAPE_FORMAT_VERSION {
            return Err(TapeError::UnsupportedVersion {
                found: h.version,
                supported: TAPE_FORMAT_VERSION,
            });
        }
        if h.flags != 0 {
            return Err(TapeError::UnsupportedFlags { found: h.flags });
        }
        if h.tick_rate_hz == 0 {
            return Err(TapeError::ZeroTickRate);
        }
        if h.input_bytes == 0 || h.input_bytes > limits.max_input_bytes {
            return Err(TapeError::InvalidInputBytes {
                found: h.input_bytes,
                max: limits.max_input_bytes,
            });
        }
        if h.run_count > limits.max_runs {
            return Err(TapeError::RunLimitExceeded {
                runs: h.run_count,
                max: limits.max_runs,
            });
        }
        if h.total_ticks > limits.max_ticks {
            return Err(TapeError::TickLimitExceeded {
                ticks: h.total_ticks,
                max: limits.max_ticks,
            });
        }

        let header_meta = encode_header_meta(h);
        let width = usize::from(h.input_bytes);
        let estimated_payload = self.run_lens.len().saturating_mul(width.saturating_add(1));
        let mut payload = Vec::with_capacity(estimated_payload.min(limits.max_encoded_bytes));

        for (run_len, frame) in self.runs() {
            if run_len == 0 {
                return Err(TapeError::ZeroRunLength);
            }
            encode_leb128_u32(run_len, &mut payload);
            payload.extend_from_slice(frame);
            let total_size = TAPE_HEADER_BYTES.saturating_add(payload.len());
            if total_size > limits.max_encoded_bytes {
                return Err(TapeError::TooLarge {
                    actual: total_size,
                    max: limits.max_encoded_bytes,
                });
            }
        }

        let total_size = TAPE_HEADER_BYTES.saturating_add(payload.len());
        if total_size > limits.max_encoded_bytes {
            return Err(TapeError::TooLarge {
                actual: total_size,
                max: limits.max_encoded_bytes,
            });
        }

        let checksum = compute_tape_checksum(&header_meta, &payload);
        let mut out = Vec::with_capacity(total_size);
        out.extend_from_slice(&header_meta);
        out.extend_from_slice(&checksum);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decode and verify a `.tape` v1 binary payload using [`TapeLimits::default`].
    pub fn decode(bytes: &[u8]) -> Result<Self, TapeError> {
        Self::decode_with_limits(bytes, TapeLimits::default())
    }

    /// Decode and verify a `.tape` v1 binary payload with explicit bounds (zero panics, bounded memory).
    pub fn decode_with_limits(bytes: &[u8], limits: TapeLimits) -> Result<Self, TapeError> {
        if bytes.is_empty() {
            return Err(TapeError::EmptyInput);
        }
        if bytes.len() > limits.max_encoded_bytes {
            return Err(TapeError::TooLarge {
                actual: bytes.len(),
                max: limits.max_encoded_bytes,
            });
        }
        if bytes.len() < TAPE_HEADER_BYTES {
            return Err(TapeError::TruncatedHeader {
                actual: bytes.len(),
                expected: TAPE_HEADER_BYTES,
            });
        }

        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if magic != TAPE_MAGIC {
            return Err(TapeError::InvalidMagic { found: magic });
        }

        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != TAPE_FORMAT_VERSION {
            return Err(TapeError::UnsupportedVersion {
                found: version,
                supported: TAPE_FORMAT_VERSION,
            });
        }

        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        if flags != 0 {
            return Err(TapeError::UnsupportedFlags { found: flags });
        }

        let tick_rate_hz = u16::from_le_bytes([bytes[8], bytes[9]]);
        if tick_rate_hz == 0 {
            return Err(TapeError::ZeroTickRate);
        }

        let input_bytes = u16::from_le_bytes([bytes[10], bytes[11]]);
        if input_bytes == 0 || input_bytes > limits.max_input_bytes {
            return Err(TapeError::InvalidInputBytes {
                found: input_bytes,
                max: limits.max_input_bytes,
            });
        }

        let world_seed = read_u64_le(bytes, 12);
        let map_hash = read_array_32(bytes, 20);
        let total_ticks = read_u64_le(bytes, 52);
        if total_ticks > limits.max_ticks {
            return Err(TapeError::TickLimitExceeded {
                ticks: total_ticks,
                max: limits.max_ticks,
            });
        }

        let expected_chain_hash = read_array_32(bytes, 60);
        let run_count = read_u32_le(bytes, 92);
        if run_count > limits.max_runs {
            return Err(TapeError::RunLimitExceeded {
                runs: run_count,
                max: limits.max_runs,
            });
        }

        let stored_checksum = read_array_32(bytes, 96);
        let payload = &bytes[TAPE_HEADER_BYTES..];
        let computed_checksum = compute_tape_checksum(&bytes[..TAPE_HEADER_META_BYTES], payload);
        if stored_checksum != computed_checksum {
            return Err(TapeError::ChecksumMismatch);
        }

        let width = usize::from(input_bytes);
        let min_bytes_per_run = width.saturating_add(1);
        let max_possible_runs = payload.len() / min_bytes_per_run;
        // Cap pre-allocation to what the payload bytes can physically hold (defends against OOM headers).
        let cap_runs = usize::try_from(run_count)
            .unwrap_or(max_possible_runs)
            .min(max_possible_runs);

        let mut run_lens = Vec::with_capacity(cap_runs);
        let mut frames = Vec::with_capacity(cap_runs.saturating_mul(width));

        let mut cursor = 0usize;
        let mut decoded_ticks = 0u64;
        let mut decoded_runs = 0u32;

        while decoded_runs < run_count {
            let (run_len, next_cursor) = decode_leb128_u32(payload, cursor)?;
            if run_len == 0 {
                return Err(TapeError::ZeroRunLength);
            }
            let frame_end = next_cursor
                .checked_add(width)
                .ok_or(TapeError::TruncatedPayload)?;
            if frame_end > payload.len() {
                return Err(TapeError::TruncatedPayload);
            }

            decoded_ticks = decoded_ticks.checked_add(u64::from(run_len)).ok_or(
                TapeError::TickLimitExceeded {
                    ticks: u64::MAX,
                    max: limits.max_ticks,
                },
            )?;
            if decoded_ticks > limits.max_ticks {
                return Err(TapeError::TickLimitExceeded {
                    ticks: decoded_ticks,
                    max: limits.max_ticks,
                });
            }

            run_lens.push(run_len);
            frames.extend_from_slice(&payload[next_cursor..frame_end]);
            cursor = frame_end;
            decoded_runs += 1;
        }

        if cursor < payload.len() {
            return Err(TapeError::TrailingBytes {
                count: payload.len() - cursor,
            });
        }
        if decoded_runs != run_count {
            return Err(TapeError::RunCountMismatch {
                declared: run_count,
                decoded: decoded_runs,
            });
        }
        if decoded_ticks != total_ticks {
            return Err(TapeError::TickCountMismatch {
                declared: total_ticks,
                decoded: decoded_ticks,
            });
        }

        Ok(Self {
            header: TapeHeader {
                version,
                flags,
                tick_rate_hz,
                input_bytes,
                world_seed,
                map_hash,
                total_ticks,
                expected_chain_hash,
                run_count,
            },
            run_lens,
            frames,
        })
    }

    /// Encode this tape into a `#tape=<base64url>` URL fragment string.
    pub fn to_url_fragment(&self) -> Result<String, TapeError> {
        encode_tape_fragment(self)
    }

    /// Decode a `#tape=<base64url>` fragment or full URL using [`TapeLimits::default`].
    pub fn from_url_fragment(url_or_fragment: &str) -> Result<Self, TapeError> {
        decode_tape_fragment(url_or_fragment)
    }

    /// Decode a `#tape=<base64url>` fragment or full URL with explicit [`TapeLimits`].
    pub fn from_url_fragment_with_limits(
        url_or_fragment: &str,
        limits: TapeLimits,
    ) -> Result<Self, TapeError> {
        decode_tape_fragment_with_limits(url_or_fragment, limits)
    }
}

/// Iterator over compressed `(run_len, frame_bytes)` entries in a [`Tape`].
pub struct TapeRunIter<'a> {
    tape: &'a Tape,
    run_idx: usize,
}

impl<'a> Iterator for TapeRunIter<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let run_len = *self.tape.run_lens.get(self.run_idx)?;
        let width = usize::from(self.tape.header.input_bytes);
        let start = self.run_idx.checked_mul(width)?;
        let end = start.checked_add(width)?;
        let frame = self.tape.frames.get(start..end)?;
        self.run_idx += 1;
        Some((run_len, frame))
    }
}

/// Zero-allocation tick-by-tick frame iterator over a compressed [`Tape`].
pub struct TapeFrameIter<'a> {
    tape: &'a Tape,
    run_idx: usize,
    remaining_in_run: u32,
}

impl<'a> Iterator for TapeFrameIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        while self.remaining_in_run == 0 {
            self.run_idx = self.run_idx.checked_add(1)?;
            self.remaining_in_run = *self.tape.run_lens.get(self.run_idx)?;
        }
        let width = usize::from(self.tape.header.input_bytes);
        let start = self.run_idx.checked_mul(width)?;
        let end = start.checked_add(width)?;
        let frame = self.tape.frames.get(start..end)?;
        self.remaining_in_run -= 1;
        Some(frame)
    }
}

/// Encode bytes using RFC 4648 URL-safe base64 without `=` padding.
pub fn encode_base64url(input: &[u8]) -> String {
    let out_len = input
        .len()
        .div_ceil(3)
        .saturating_mul(4)
        .saturating_sub(match input.len() % 3 {
            1 => 2,
            2 => 1,
            _ => 0,
        });
    let mut out = String::with_capacity(out_len);

    for chunk in input.chunks(3) {
        let b0 = usize::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0usize, usize::from);
        let b2 = chunk.get(2).copied().map_or(0usize, usize::from);

        out.push(char::from(BASE64URL_ALPHABET[b0 >> 2]));
        out.push(char::from(
            BASE64URL_ALPHABET[((b0 & 0x03) << 4) | (b1 >> 4)],
        ));
        if chunk.len() >= 2 {
            out.push(char::from(
                BASE64URL_ALPHABET[((b1 & 0x0F) << 2) | (b2 >> 6)],
            ));
        }
        if chunk.len() == 3 {
            out.push(char::from(BASE64URL_ALPHABET[b2 & 0x3F]));
        }
    }
    out
}

/// Decode RFC 4648 URL-safe unpadded base64 using [`DEFAULT_MAX_ENCODED_BYTES`].
pub fn decode_base64url(encoded: &str) -> Result<Vec<u8>, TapeError> {
    decode_base64url_bounded(encoded, DEFAULT_MAX_ENCODED_BYTES)
}

/// Decode RFC 4648 URL-safe unpadded base64 with a strict maximum decoded byte limit.
pub fn decode_base64url_bounded(
    encoded: &str,
    max_decoded_bytes: usize,
) -> Result<Vec<u8>, TapeError> {
    let bytes = encoded.as_bytes();
    let rem = bytes.len() % 4;
    if rem == 1 {
        return Err(TapeError::InvalidBase64);
    }

    let full_groups = bytes.len() / 4;
    let decoded_len = full_groups
        .checked_mul(3)
        .and_then(|n| {
            n.checked_add(match rem {
                0 => 0,
                2 => 1,
                3 => 2,
                _ => return None,
            })
        })
        .ok_or(TapeError::TooLarge {
            actual: usize::MAX,
            max: max_decoded_bytes,
        })?;

    if decoded_len > max_decoded_bytes {
        return Err(TapeError::TooLarge {
            actual: decoded_len,
            max: max_decoded_bytes,
        });
    }

    let mut out = Vec::with_capacity(decoded_len);
    let mut idx = 0usize;
    while idx + 4 <= bytes.len() {
        let v0 = decode_b64url_byte(bytes[idx])?;
        let v1 = decode_b64url_byte(bytes[idx + 1])?;
        let v2 = decode_b64url_byte(bytes[idx + 2])?;
        let v3 = decode_b64url_byte(bytes[idx + 3])?;

        out.push((v0 << 2) | (v1 >> 4));
        out.push((v1 << 4) | (v2 >> 2));
        out.push((v2 << 6) | v3);
        idx += 4;
    }

    if rem == 2 {
        let v0 = decode_b64url_byte(bytes[idx])?;
        let v1 = decode_b64url_byte(bytes[idx + 1])?;
        // Canonical unpadded base64 requires unused trailing 4 bits to be zero.
        if (v1 & 0x0F) != 0 {
            return Err(TapeError::InvalidBase64);
        }
        out.push((v0 << 2) | (v1 >> 4));
    } else if rem == 3 {
        let v0 = decode_b64url_byte(bytes[idx])?;
        let v1 = decode_b64url_byte(bytes[idx + 1])?;
        let v2 = decode_b64url_byte(bytes[idx + 2])?;
        // Canonical unpadded base64 requires unused trailing 2 bits to be zero.
        if (v2 & 0x03) != 0 {
            return Err(TapeError::InvalidBase64);
        }
        out.push((v0 << 2) | (v1 >> 4));
        out.push((v1 << 4) | (v2 >> 2));
    }

    Ok(out)
}

/// Encode a [`Tape`] into a `#tape=<base64url>` fragment string.
pub fn encode_tape_fragment(tape: &Tape) -> Result<String, TapeError> {
    let raw = tape.encode()?;
    let b64 = encode_base64url(&raw);
    let mut out = String::with_capacity(6 + b64.len());
    out.push_str("#tape=");
    out.push_str(&b64);
    Ok(out)
}

/// Extract and decode a `#tape=<base64url>` payload from a fragment or full URL.
pub fn decode_tape_fragment(url_or_fragment: &str) -> Result<Tape, TapeError> {
    decode_tape_fragment_with_limits(url_or_fragment, TapeLimits::default())
}

/// Extract and decode a `#tape=<base64url>` payload with explicit [`TapeLimits`].
pub fn decode_tape_fragment_with_limits(
    url_or_fragment: &str,
    limits: TapeLimits,
) -> Result<Tape, TapeError> {
    let fragment = match url_or_fragment.split_once('#') {
        Some((_, frag)) => frag,
        None => url_or_fragment,
    };

    let b64_payload = fragment
        .split('&')
        .find_map(|part| part.strip_prefix("tape="))
        .ok_or(TapeError::MissingTapeFragment)?;

    if b64_payload.is_empty() {
        return Err(TapeError::EmptyInput);
    }

    let raw = decode_base64url_bounded(b64_payload, limits.max_encoded_bytes)?;
    Tape::decode_with_limits(&raw, limits)
}

/// Result of a successful headless replay verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayVerifyReport {
    pub ticks_verified: u64,
    pub tick_rate_hz: u16,
    pub final_state_hash: [u8; 32],
    pub final_chain_hash: [u8; 32],
}

/// Errors returned by [`verify_replay`] and [`verify_reference_tape`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayVerifyError {
    Tape(TapeError),
    Sim(SimError),
    ChainHashMismatch {
        expected: [u8; 32],
        actual: [u8; 32],
        ticks_verified: u64,
    },
}

impl From<TapeError> for ReplayVerifyError {
    fn from(value: TapeError) -> Self {
        Self::Tape(value)
    }
}

impl From<SimError> for ReplayVerifyError {
    fn from(value: SimError) -> Self {
        Self::Sim(value)
    }
}

impl fmt::Display for ReplayVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Tape(err) => write!(f, "tape error: {err}"),
            Self::Sim(err) => write!(f, "simulation error: {err}"),
            Self::ChainHashMismatch {
                expected,
                actual,
                ticks_verified,
            } => write!(
                f,
                "chain_hash mismatch after {ticks_verified} ticks: expected {}, actual {}",
                hex_encode_32(&expected),
                hex_encode_32(&actual),
            ),
        }
    }
}

impl core::error::Error for ReplayVerifyError {}

/// Deterministically replay `tape` through [`SimDriver<W>`] and verify `expected_chain_hash` bit-for-bit.
pub fn verify_replay<W, Init, Dec>(
    tape: &Tape,
    init_world: Init,
    decode_input: Dec,
) -> Result<ReplayVerifyReport, ReplayVerifyError>
where
    W: World,
    W::Input: Default,
    Init: FnOnce(u64, [u8; 32]) -> W,
    Dec: Fn(&[u8]) -> Result<W::Input, TapeError>,
{
    let header = tape.header();
    let world = init_world(header.world_seed, header.map_hash);
    let mut driver = SimDriver::new(world, W::Input::default())?;

    let mut verified_ticks = 0u64;
    for frame in tape.iter_frames() {
        let input = decode_input(frame)?;
        driver.set_input(input);
        driver.try_tick()?;
        verified_ticks += 1;
    }

    if verified_ticks != header.total_ticks {
        return Err(ReplayVerifyError::Tape(TapeError::TickCountMismatch {
            declared: header.total_ticks,
            decoded: verified_ticks,
        }));
    }

    let actual_chain_hash = driver.chain_hash();
    if actual_chain_hash != header.expected_chain_hash {
        return Err(ReplayVerifyError::ChainHashMismatch {
            expected: header.expected_chain_hash,
            actual: actual_chain_hash,
            ticks_verified: verified_ticks,
        });
    }

    Ok(ReplayVerifyReport {
        ticks_verified: verified_ticks,
        tick_rate_hz: header.tick_rate_hz,
        final_state_hash: driver.state_hash(),
        final_chain_hash: actual_chain_hash,
    })
}

/// Canonical 8-byte POD input frame for [`ReferenceWorld`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct ReferenceInput {
    pub buttons: u32,
    pub move_x: i16,
    pub move_y: i16,
}

impl ReferenceInput {
    /// Fixed byte width of an encoded [`ReferenceInput`].
    pub const BYTE_WIDTH: u16 = 8;

    /// Serialize into canonical 8-byte little-endian layout.
    #[inline]
    pub fn to_le_bytes(self) -> [u8; 8] {
        let b = self.buttons.to_le_bytes();
        let x = self.move_x.to_le_bytes();
        let y = self.move_y.to_le_bytes();
        [b[0], b[1], b[2], b[3], x[0], x[1], y[0], y[1]]
    }

    /// Deserialize from a canonical 8-byte little-endian slice.
    #[inline]
    pub fn from_le_bytes(bytes: &[u8]) -> Result<Self, TapeError> {
        if bytes.len() != 8 {
            return Err(TapeError::FrameLengthMismatch {
                expected: 8,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            buttons: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            move_x: i16::from_le_bytes([bytes[4], bytes[5]]),
            move_y: i16::from_le_bytes([bytes[6], bytes[7]]),
        })
    }
}

/// Compact 128-byte deterministic POD [`World`] used for headless `replay_verify` and cross-target parity.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct ReferenceWorld {
    pub header: SimHeader,
    pub pos_x: i64,
    pub pos_y: i64,
    pub vel_x: i32,
    pub vel_y: i32,
    pub score: u32,
    pub last_buttons: u32,
}

impl ReferenceWorld {
    /// Construct a fresh [`ReferenceWorld`] at tick 0.
    pub fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(world_seed, map_hash),
            pos_x: 0,
            pos_y: 0,
            vel_x: 0,
            vel_y: 0,
            score: 0,
            last_buttons: 0,
        }
    }
}

impl World for ReferenceWorld {
    type Input = ReferenceInput;

    #[inline]
    fn header(&self) -> &SimHeader {
        &self.header
    }

    #[inline]
    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        let boost: i32 = if (input.buttons & 1) != 0 { 2 } else { 1 };
        let accel_x = i32::from(input.move_x).saturating_mul(boost);
        let accel_y = i32::from(input.move_y).saturating_mul(boost);
        // Simple deterministic integer damping + velocity integration.
        self.vel_x = (self.vel_x - (self.vel_x >> 4)).saturating_add(accel_x >> 3);
        self.vel_y = (self.vel_y - (self.vel_y >> 4)).saturating_add(accel_y >> 3);
        self.pos_x = self.pos_x.wrapping_add(i64::from(self.vel_x));
        self.pos_y = self.pos_y.wrapping_add(i64::from(self.vel_y));
        let rising_edge = input.buttons & !self.last_buttons;
        self.score = self.score.wrapping_add(rising_edge.count_ones());
        self.last_buttons = input.buttons;
    }
}

/// Record a deterministic [`ReferenceWorld`] replay of `total_ticks` ticks with realistic RLE input holds.
pub fn record_reference_tape(
    world_seed: u64,
    map_hash: [u8; 32],
    tick_rate_hz: u16,
    total_ticks: u64,
) -> Result<Tape, ReplayVerifyError> {
    let mut driver = SimDriver::new(
        ReferenceWorld::new(world_seed, map_hash),
        ReferenceInput::default(),
    )?;
    let mut builder = TapeBuilder::new(
        tick_rate_hz,
        ReferenceInput::BYTE_WIDTH,
        world_seed,
        map_hash,
    )?;

    let mut prng = world_seed ^ 0xA076_1D64_78BD_642F;
    let mut current_input = ReferenceInput::default();
    let mut hold_remaining = 0u64;

    for _ in 0..total_ticks {
        if hold_remaining == 0 {
            prng = prng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            // Typical 60 Hz gameplay hold length: 6..=17 ticks (~3,000 runs per 36,000 ticks => ~27 KB).
            hold_remaining = 6 + ((prng >> 56) % 12);
            let buttons = u32::try_from((prng >> 32) & 0x0F).unwrap_or(0);
            let mx_raw = u16::try_from((prng >> 16) & 0x0FFF).unwrap_or(0);
            let my_raw = u16::try_from(prng & 0x0FFF).unwrap_or(0);
            let move_x = i16::try_from(i32::from(mx_raw) - 2048).unwrap_or(0);
            let move_y = i16::try_from(i32::from(my_raw) - 2048).unwrap_or(0);
            current_input = ReferenceInput {
                buttons,
                move_x,
                move_y,
            };
        }
        hold_remaining -= 1;

        driver.set_input(current_input);
        driver.try_tick()?;
        builder.push_frame(&current_input.to_le_bytes())?;
    }

    Ok(builder.finish(driver.chain_hash()))
}

/// Replay and verify a [`Tape`] against [`ReferenceWorld`].
pub fn verify_reference_tape(tape: &Tape) -> Result<ReplayVerifyReport, ReplayVerifyError> {
    if tape.header().input_bytes != ReferenceInput::BYTE_WIDTH {
        return Err(ReplayVerifyError::Tape(TapeError::FrameLengthMismatch {
            expected: usize::from(ReferenceInput::BYTE_WIDTH),
            actual: usize::from(tape.header().input_bytes),
        }));
    }
    verify_replay(tape, ReferenceWorld::new, ReferenceInput::from_le_bytes)
}

/// Format a 32-byte hash as 64 lowercase hexadecimal characters.
pub fn hex_encode_32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0F)]));
    }
    out
}

/// Parse a 64-character hexadecimal string into a 32-byte hash.
pub fn hex_decode_32(hex: &str) -> Result<[u8; 32], TapeError> {
    let raw = hex.as_bytes();
    if raw.len() != 64 {
        return Err(TapeError::InvalidHexHash);
    }
    let mut out = [0u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        let hi = decode_hex_nibble(raw[idx * 2])?;
        let lo = decode_hex_nibble(raw[idx * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn decode_hex_nibble(b: u8) -> Result<u8, TapeError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(TapeError::InvalidHexHash),
    }
}

fn encode_header_meta(h: &TapeHeader) -> [u8; TAPE_HEADER_META_BYTES] {
    let mut out = [0u8; TAPE_HEADER_META_BYTES];
    out[0..4].copy_from_slice(&TAPE_MAGIC);
    out[4..6].copy_from_slice(&h.version.to_le_bytes());
    out[6..8].copy_from_slice(&h.flags.to_le_bytes());
    out[8..10].copy_from_slice(&h.tick_rate_hz.to_le_bytes());
    out[10..12].copy_from_slice(&h.input_bytes.to_le_bytes());
    out[12..20].copy_from_slice(&h.world_seed.to_le_bytes());
    out[20..52].copy_from_slice(&h.map_hash);
    out[52..60].copy_from_slice(&h.total_ticks.to_le_bytes());
    out[60..92].copy_from_slice(&h.expected_chain_hash);
    out[92..96].copy_from_slice(&h.run_count.to_le_bytes());
    out
}

fn compute_tape_checksum(header_meta: &[u8], payload: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(TAPE_INTEGRITY_DOMAIN);
    hasher.update(header_meta);
    hasher.update(payload);
    *hasher.finalize().as_bytes()
}

fn encode_leb128_u32(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let low = u8::try_from(value & 0x7F).unwrap_or(0);
        value >>= 7;
        if value == 0 {
            out.push(low);
            break;
        }
        out.push(low | 0x80);
    }
}

fn decode_leb128_u32(bytes: &[u8], start: usize) -> Result<(u32, usize), TapeError> {
    let mut value = 0u32;
    let mut shift = 0u32;
    let mut idx = start;

    loop {
        let byte = *bytes.get(idx).ok_or(TapeError::TruncatedPayload)?;
        idx += 1;

        let low = u32::from(byte & 0x7F);
        // On the 5th byte (shift == 28), only the lower 4 bits fit into u32 and continuation must be 0.
        if shift == 28 && (byte & 0xF0) != 0 {
            return Err(TapeError::InvalidVarint);
        }
        value |= low << shift;

        if (byte & 0x80) == 0 {
            return Ok((value, idx));
        }
        shift += 7;
        if shift > 28 {
            return Err(TapeError::InvalidVarint);
        }
    }
}

fn decode_b64url_byte(b: u8) -> Result<u8, TapeError> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'-' => Ok(62),
        b'_' => Ok(63),
        _ => Err(TapeError::InvalidBase64),
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn read_array_32(bytes: &[u8], offset: usize) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes[offset..offset + 32]);
    out
}
