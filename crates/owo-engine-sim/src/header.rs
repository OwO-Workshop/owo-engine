//! Deterministic `#[repr(C)]` simulation header and `ChaCha8Rng`-backed POD RNG state.

use bytemuck::{Pod, Zeroable};
use rand_chacha::ChaCha8Rng;
use rand_core::{RngCore, SeedableRng};

const CHACHA_BLOCK_WORDS: u64 = 16;
const HEADER_RNG_DOMAIN: &[u8] = b"owo-engine-sim/header-rng/v1";
const SUBSTREAM_RNG_DOMAIN: &[u8] = b"owo-engine-sim/substream-rng/v1";

/// Plain-old-data (`#[repr(C)]`, zero padding) snapshot of a deterministic [`ChaCha8Rng`] stream.
///
/// Advances `stream` once per 16-word (64-byte) ChaCha8 block and tracks `word_index` in `0..16`,
/// allowing O(1) deterministic reconstruction without touching banned `u128` word offsets.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct RngState {
    pub seed: [u8; 32],
    pub stream: u64,
    pub word_index: u64,
}

impl RngState {
    /// Create a fresh deterministic RNG state from a 32-byte ChaCha8 seed.
    #[inline]
    pub const fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            seed,
            stream: 0,
            word_index: 0,
        }
    }

    #[inline]
    fn chacha8(&self) -> ChaCha8Rng {
        let mut rng = ChaCha8Rng::from_seed(self.seed);
        rng.set_stream(self.stream);
        let skip = self.word_index % CHACHA_BLOCK_WORDS;
        for _ in 0..skip {
            let _ = rng.next_u32();
        }
        rng
    }

    /// Draw the next deterministic `u32` and advance the POD state.
    // shortcut: recomputes a 16-word ChaCha8 block per draw to keep RngState 48 B POD; cache block if tick RNG profiles hot
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        let mut rng = self.chacha8();
        let value = rng.next_u32();
        self.advance_words(1);
        value
    }

    /// Draw the next deterministic `u64` (two little-endian `u32` words) and advance the POD state.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let lo = u64::from(self.next_u32());
        let hi = u64::from(self.next_u32());
        lo | (hi << 32)
    }

    /// Fill `dest` with deterministic bytes from the ChaCha8 stream.
    pub fn fill_bytes(&mut self, dest: &mut [u8]) {
        for chunk in dest.chunks_mut(4) {
            let bytes = self.next_u32().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }

    #[inline]
    fn advance_words(&mut self, words: u64) {
        let normalized = (self.word_index % CHACHA_BLOCK_WORDS).wrapping_add(words);
        self.stream = self.stream.wrapping_add(normalized / CHACHA_BLOCK_WORDS);
        self.word_index = normalized % CHACHA_BLOCK_WORDS;
    }
}

impl RngCore for RngState {
    #[inline]
    fn next_u32(&mut self) -> u32 {
        RngState::next_u32(self)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        RngState::next_u64(self)
    }

    #[inline]
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        RngState::fill_bytes(self, dest);
    }
}

/// Canonical `#[repr(C)]` simulation header positioned at byte offset `0` of every [`crate::World`].
///
/// Layout: `size_of::<SimHeader>() == 96`, `align_of::<SimHeader>() == 8`, zero padding bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SimHeader {
    pub tick_count: u64,
    pub world_seed: u64,
    pub map_hash: [u8; 32],
    pub rng_state: RngState,
}

impl SimHeader {
    /// Initialize a `SimHeader` at tick 0 with its ChaCha8 seed derived via `blake3`.
    pub fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(HEADER_RNG_DOMAIN);
        hasher.update(&world_seed.to_le_bytes());
        hasher.update(&map_hash);
        let seed = *hasher.finalize().as_bytes();

        Self {
            tick_count: 0,
            world_seed,
            map_hash,
            rng_state: RngState::from_seed(seed),
        }
    }

    /// Derive an isolated deterministic [`ChaCha8Rng`] substream for `(world_seed, tick_count, stream_id)`
    /// without mutating `self.rng_state`.
    pub fn substream(&self, stream_id: u64) -> ChaCha8Rng {
        let mut hasher = blake3::Hasher::new();
        hasher.update(SUBSTREAM_RNG_DOMAIN);
        hasher.update(&self.world_seed.to_le_bytes());
        hasher.update(&self.tick_count.to_le_bytes());
        hasher.update(&stream_id.to_le_bytes());
        ChaCha8Rng::from_seed(*hasher.finalize().as_bytes())
    }
}
