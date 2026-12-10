//! Fixed-layout, read-only `Int32Array` HUD bridge (`SIM -> HUD` one-way firewall).
//!
//! All slots are pre-allocated `i32` integers (zero heap allocation, zero floats).
//! On `wasm32`, [`HudBridge::to_readonly_int32_array`] returns a detached `js_sys::Int32Array`
//! snapshot so JS chrome can never mutate WASM linear memory or simulation state.

use core::fmt;

use crate::loader::WasmBackendKind;

/// Wire schema version written to [`HudSlot::SchemaVersion`].
pub const HUD_SCHEMA_VERSION: i32 = 1;

/// Number of game-scriptable HUD slots (`User0..User15`).
pub const HUD_USER_SLOT_COUNT: usize = 16;

/// First index of the 8-word (`32`-byte) little-endian `chain_hash` block.
pub const HUD_CHAIN_HASH_OFFSET: usize = 16;

/// First index of the 16 game-scriptable user HUD slots.
pub const HUD_USER_SLOT_OFFSET: usize = 24;

/// Total fixed `i32` slot count exposed across the HUD bridge (`160` bytes).
pub const HUD_SLOT_COUNT: usize = HUD_USER_SLOT_OFFSET + HUD_USER_SLOT_COUNT;

/// Bitflags stored in [`HudSlot::Flags`].
pub const HUD_FLAG_PAUSED: i32 = 1 << 0;
pub const HUD_FLAG_REPLAY_ACTIVE: i32 = 1 << 1;
pub const HUD_FLAG_WEBGPU_ACTIVE: i32 = 1 << 2;
pub const HUD_FLAG_AUDIO_UNLOCKED: i32 = 1 << 3;
pub const HUD_FLAG_STREAMER_BUSY: i32 = 1 << 4;
pub const HUD_FLAG_DEEP_LINK_ERROR: i32 = 1 << 5;
pub const HUD_FLAG_CACHE_DEGRADED: i32 = 1 << 6;

/// Fixed `i32` slot indices in [`HudBridge`].
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HudSlot {
    SchemaVersion = 0,
    TickLo = 1,
    TickHi = 2,
    Score = 3,
    HealthMillis = 4,
    SpeedMmPerSec = 5,
    Lap = 6,
    Checkpoint = 7,
    Flags = 8,
    ChunksLoaded = 9,
    ChunksPending = 10,
    VramKiB = 11,
    ReplayTickLo = 12,
    ReplayTickHi = 13,
    ReplayTotalTicksLo = 14,
    ReplayTotalTicksHi = 15,
    ChainHash0 = 16,
    ChainHash1 = 17,
    ChainHash2 = 18,
    ChainHash3 = 19,
    ChainHash4 = 20,
    ChainHash5 = 21,
    ChainHash6 = 22,
    ChainHash7 = 23,
}

impl HudSlot {
    /// Zero-based index into the `Int32Array` backing buffer.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Errors returned when indexing game-scriptable HUD slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudError {
    /// Requested user slot index is outside `0..HUD_USER_SLOT_COUNT`.
    UserSlotOutOfBounds { index: usize, max: usize },
}

impl fmt::Display for HudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UserSlotOutOfBounds { index, max } => {
                write!(f, "HUD user slot {index} out of bounds (max {max})")
            }
        }
    }
}

impl std::error::Error for HudError {}

/// Pre-allocated `[i32; HUD_SLOT_COUNT]` one-way HUD bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HudBridge {
    slots: [i32; HUD_SLOT_COUNT],
}

impl HudBridge {
    /// Construct a zeroed HUD bridge initialized with [`HUD_SCHEMA_VERSION`] and backend flag.
    pub fn new(backend: WasmBackendKind) -> Self {
        let mut slots = [0_i32; HUD_SLOT_COUNT];
        slots[HudSlot::SchemaVersion.index()] = HUD_SCHEMA_VERSION;
        if backend == WasmBackendKind::WebGpu {
            slots[HudSlot::Flags.index()] |= HUD_FLAG_WEBGPU_ACTIVE;
        }
        Self { slots }
    }

    /// Read-only slice of all HUD slots.
    pub fn as_slice(&self) -> &[i32] {
        &self.slots
    }

    /// Read a fixed-schema slot.
    pub fn get(&self, slot: HudSlot) -> i32 {
        self.slots[slot.index()]
    }

    /// Write a scalar gameplay slot (score, health, speed, lap, checkpoint).
    pub fn set(&mut self, slot: HudSlot, value: i32) {
        if slot != HudSlot::SchemaVersion {
            self.slots[slot.index()] = value;
        }
    }

    /// Update the 64-bit simulation tick split across `TickLo` and `TickHi`.
    pub fn set_tick(&mut self, tick: u64) {
        let (lo, hi) = split_u64(tick);
        self.slots[HudSlot::TickLo.index()] = lo;
        self.slots[HudSlot::TickHi.index()] = hi;
    }

    /// Reconstruct the 64-bit simulation tick from `TickLo` and `TickHi`.
    pub fn tick(&self) -> u64 {
        join_u64(
            self.slots[HudSlot::TickLo.index()],
            self.slots[HudSlot::TickHi.index()],
        )
    }

    /// Update replay progress counters (`current_tick` / `total_ticks`).
    pub fn set_replay_progress(&mut self, current_tick: u64, total_ticks: u64) {
        let (cur_lo, cur_hi) = split_u64(current_tick);
        let (tot_lo, tot_hi) = split_u64(total_ticks);
        self.slots[HudSlot::ReplayTickLo.index()] = cur_lo;
        self.slots[HudSlot::ReplayTickHi.index()] = cur_hi;
        self.slots[HudSlot::ReplayTotalTicksLo.index()] = tot_lo;
        self.slots[HudSlot::ReplayTotalTicksHi.index()] = tot_hi;
    }

    /// Read `(current_tick, total_ticks)` replay progress.
    pub fn replay_progress(&self) -> (u64, u64) {
        let current = join_u64(
            self.slots[HudSlot::ReplayTickLo.index()],
            self.slots[HudSlot::ReplayTickHi.index()],
        );
        let total = join_u64(
            self.slots[HudSlot::ReplayTotalTicksLo.index()],
            self.slots[HudSlot::ReplayTotalTicksHi.index()],
        );
        (current, total)
    }

    /// Write the 32-byte deterministic `chain_hash` as 8 little-endian `i32` words.
    pub fn set_chain_hash(&mut self, hash: [u8; 32]) {
        let (chunks, _) = hash.as_chunks::<4>();
        for (i, &chunk) in chunks.iter().enumerate() {
            self.slots[HUD_CHAIN_HASH_OFFSET + i] = i32::from_le_bytes(chunk);
        }
    }

    /// Reconstruct the 32-byte `chain_hash` from the 8 `i32` hash slots.
    pub fn chain_hash(&self) -> [u8; 32] {
        let mut out = [0_u8; 32];
        for i in 0..8 {
            let bytes = self.slots[HUD_CHAIN_HASH_OFFSET + i].to_le_bytes();
            let base = i * 4;
            out[base..base + 4].copy_from_slice(&bytes);
        }
        out
    }

    /// Update progressive asset streamer telemetry slots (saturating to `i32::MAX`).
    pub fn set_streamer_stats(&mut self, loaded: usize, pending: usize, vram_bytes: usize) {
        self.slots[HudSlot::ChunksLoaded.index()] = saturating_usize_to_i32(loaded);
        self.slots[HudSlot::ChunksPending.index()] = saturating_usize_to_i32(pending);
        self.slots[HudSlot::VramKiB.index()] = saturating_usize_to_i32(vram_bytes / 1024);
        self.set_flag(HUD_FLAG_STREAMER_BUSY, pending > 0);
    }

    /// Set or clear a bitflag in [`HudSlot::Flags`].
    pub fn set_flag(&mut self, flag: i32, enabled: bool) {
        if enabled {
            self.slots[HudSlot::Flags.index()] |= flag;
        } else {
            self.slots[HudSlot::Flags.index()] &= !flag;
        }
    }

    /// Test whether all bits in `flag` are set in [`HudSlot::Flags`].
    pub fn has_flag(&self, flag: i32) -> bool {
        (self.slots[HudSlot::Flags.index()] & flag) == flag
    }

    /// Write a game-scriptable user slot (`0..HUD_USER_SLOT_COUNT`).
    pub fn set_user_slot(&mut self, index: usize, value: i32) -> Result<(), HudError> {
        if index >= HUD_USER_SLOT_COUNT {
            return Err(HudError::UserSlotOutOfBounds {
                index,
                max: HUD_USER_SLOT_COUNT,
            });
        }
        self.slots[HUD_USER_SLOT_OFFSET + index] = value;
        Ok(())
    }

    /// Read a game-scriptable user slot (`0..HUD_USER_SLOT_COUNT`).
    pub fn user_slot(&self, index: usize) -> Result<i32, HudError> {
        if index >= HUD_USER_SLOT_COUNT {
            return Err(HudError::UserSlotOutOfBounds {
                index,
                max: HUD_USER_SLOT_COUNT,
            });
        }
        Ok(self.slots[HUD_USER_SLOT_OFFSET + index])
    }

    /// Export a detached read-only `Int32Array` copy for JS chrome on `wasm32`.
    #[cfg(all(target_arch = "wasm32", feature = "wasm-bindgen-glue"))]
    pub fn to_readonly_int32_array(&self) -> js_sys::Int32Array {
        js_sys::Int32Array::new_from_slice(&self.slots)
    }
}

fn split_u64(v: u64) -> (i32, i32) {
    let lo = (v & 0xFFFF_FFFF) as u32 as i32;
    let hi = (v >> 32) as u32 as i32;
    (lo, hi)
}

fn join_u64(lo: i32, hi: i32) -> u64 {
    let lo_u = lo as u32 as u64;
    let hi_u = hi as u32 as u64;
    lo_u | (hi_u << 32)
}

fn saturating_usize_to_i32(v: usize) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}
