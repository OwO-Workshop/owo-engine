//! Zero-copy 60 Hz HUD telemetry buffer (`[i32; 40]`, `HUD_SCHEMA_VERSION = 1`) for `owo ui engine`.
//!
//! Strictly read-only view of [`BakedWorld`] + [`ViewportState`]: sampling telemetry never
//! mutates `World` or perturbs `state_hash` / `chain_hash`.

use owo_engine_sim::World;

use crate::bake::BakedWorld;
use crate::viewport::{ViewportPath, ViewportState};

/// Matches `owo-engine-web`'s `HUD_SCHEMA_VERSION`.
pub const EDITOR_HUD_SCHEMA_VERSION: i32 = 1;
/// Total fixed `i32` slot count (`160` bytes) shared with `Int32Array` JS HUD chrome.
pub const EDITOR_HUD_SLOT_COUNT: usize = 40;
/// First slot of the 8-word (`32`-byte) little-endian `state_hash` block.
pub const EDITOR_HUD_HASH_OFFSET: usize = 16;
/// First slot of the 16 editor/user telemetry slots (`24..40`).
pub const EDITOR_HUD_USER_OFFSET: usize = 24;

/// Bitflags in slot `8` (`Flags`), aligned with `owo-engine-web` + editor path flags.
pub const EDITOR_HUD_FLAG_DOCKED_METAL_STAGE: i32 = 1 << 7;
pub const EDITOR_HUD_FLAG_STRICT_CSP_UNMODIFIED: i32 = 1 << 8;
pub const EDITOR_HUD_FLAG_VIEWPORT_VISIBLE: i32 = 1 << 9;
pub const EDITOR_HUD_FLAG_PACING_OVER_BUDGET: i32 = 1 << 10;

/// Fixed slot indices for [`EditorHudTelemetry`].
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditorHudSlot {
    SchemaVersion = 0,
    TickLo = 1,
    TickHi = 2,
    EntityCount = 3,
    ActiveEntityCount = 4,
    EditorRevisionLo = 5,
    EditorRevisionHi = 6,
    TargetHz = 7,
    Flags = 8,
    LastFrameUs = 9,
    MaxFrameUs = 10,
    OverBudgetFrames = 11,
    DrawableWidthPx = 12,
    DrawableHeightPx = 13,
    BackingScaleMilli = 14,
    BudgetUs = 15,
}

impl EditorHudSlot {
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Pre-allocated, zero-heap-allocation `[i32; 40]` HUD telemetry snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditorHudTelemetry {
    slots: [i32; EDITOR_HUD_SLOT_COUNT],
}

impl Default for EditorHudTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorHudTelemetry {
    /// Construct a zeroed telemetry buffer stamped with [`EDITOR_HUD_SCHEMA_VERSION`].
    pub const fn new() -> Self {
        let mut slots = [0_i32; EDITOR_HUD_SLOT_COUNT];
        slots[EditorHudSlot::SchemaVersion.index()] = EDITOR_HUD_SCHEMA_VERSION;
        Self { slots }
    }

    /// Zero-copy read-only slice view suitable for direct `Int32Array` projection.
    #[inline]
    pub const fn as_slice(&self) -> &[i32; EDITOR_HUD_SLOT_COUNT] {
        &self.slots
    }

    /// Read a fixed telemetry slot.
    #[inline]
    pub const fn get(&self, slot: EditorHudSlot) -> i32 {
        self.slots[slot.index()]
    }

    /// Reconstruct the 64-bit simulation tick from `TickLo` and `TickHi`.
    #[inline]
    pub const fn tick(&self) -> u64 {
        join_u64(
            self.slots[EditorHudSlot::TickLo.index()],
            self.slots[EditorHudSlot::TickHi.index()],
        )
    }

    /// Reconstruct the 32-byte deterministic `World` `state_hash`.
    pub fn world_state_hash(&self) -> [u8; 32] {
        let mut out = [0_u8; 32];
        for i in 0..8 {
            let bytes = self.slots[EDITOR_HUD_HASH_OFFSET + i].to_le_bytes();
            let base = i * 4;
            out[base..base + 4].copy_from_slice(&bytes);
        }
        out
    }

    /// Sample read-only telemetry from `world` + `viewport` into `self` with zero heap allocation.
    pub fn sample_from_world(
        &mut self,
        world: &BakedWorld,
        editor_revision: u64,
        viewport: &ViewportState,
    ) {
        self.slots[EditorHudSlot::SchemaVersion.index()] = EDITOR_HUD_SCHEMA_VERSION;
        let (tick_lo, tick_hi) = split_u64(world.header.tick_count);
        self.slots[EditorHudSlot::TickLo.index()] = tick_lo;
        self.slots[EditorHudSlot::TickHi.index()] = tick_hi;
        self.slots[EditorHudSlot::EntityCount.index()] = sat_u32_to_i32(world.entity_count);
        self.slots[EditorHudSlot::ActiveEntityCount.index()] = sat_u32_to_i32(world.active_count);

        let (rev_lo, rev_hi) = split_u64(editor_revision);
        self.slots[EditorHudSlot::EditorRevisionLo.index()] = rev_lo;
        self.slots[EditorHudSlot::EditorRevisionHi.index()] = rev_hi;

        self.slots[EditorHudSlot::TargetHz.index()] = sat_u32_to_i32(viewport.pacing.target_hz);
        self.slots[EditorHudSlot::LastFrameUs.index()] =
            sat_u32_to_i32(viewport.pacing.last_frame_us);
        self.slots[EditorHudSlot::MaxFrameUs.index()] =
            sat_u32_to_i32(viewport.pacing.max_frame_us);
        self.slots[EditorHudSlot::OverBudgetFrames.index()] =
            sat_u64_to_i32(viewport.pacing.over_budget_frames);

        let (dw, dh) = viewport.physical_drawable_size();
        self.slots[EditorHudSlot::DrawableWidthPx.index()] = sat_u32_to_i32(dw);
        self.slots[EditorHudSlot::DrawableHeightPx.index()] = sat_u32_to_i32(dh);
        self.slots[EditorHudSlot::BackingScaleMilli.index()] =
            sat_u32_to_i32(viewport.stage_rect.backing_scale_milli);
        self.slots[EditorHudSlot::BudgetUs.index()] = sat_u32_to_i32(viewport.pacing.budget_us);

        let mut flags = 0_i32;
        if viewport.path == ViewportPath::DockedMetalStage {
            flags |= EDITOR_HUD_FLAG_DOCKED_METAL_STAGE;
        }
        if viewport.strict_csp_unmodified() {
            flags |= EDITOR_HUD_FLAG_STRICT_CSP_UNMODIFIED;
        }
        if viewport.stage_rect.visible {
            flags |= EDITOR_HUD_FLAG_VIEWPORT_VISIBLE;
        }
        if viewport.pacing.last_frame_us > viewport.pacing.budget_us {
            flags |= EDITOR_HUD_FLAG_PACING_OVER_BUDGET;
        }
        self.slots[EditorHudSlot::Flags.index()] = flags;

        let hash = world.state_hash();
        let (chunks, _) = hash.as_chunks::<4>();
        for (i, &chunk) in chunks.iter().enumerate() {
            self.slots[EDITOR_HUD_HASH_OFFSET + i] = i32::from_le_bytes(chunk);
        }
    }
}

#[inline]
const fn split_u64(v: u64) -> (i32, i32) {
    let lo = (v & 0xFFFF_FFFF) as u32 as i32;
    let hi = (v >> 32) as u32 as i32;
    (lo, hi)
}

#[inline]
const fn join_u64(lo: i32, hi: i32) -> u64 {
    let lo_u = lo as u32 as u64;
    let hi_u = hi as u32 as u64;
    lo_u | (hi_u << 32)
}

#[inline]
fn sat_u32_to_i32(v: u32) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

#[inline]
fn sat_u64_to_i32(v: u64) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}
