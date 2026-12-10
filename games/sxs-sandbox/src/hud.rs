//! Read-only `Int32Array`-compatible HUD telemetry snapshot (`SIM -> HUD` one-way firewall).
//!
//! Layout is 1:1 aligned with `owo_engine_web::hud::HudBridge` (`40` `i32` slots = `160` bytes):
//! - Slots `0..24`: engine-standard `HudSlot` fields (`SchemaVersion`, `TickLo/Hi`, `Score`,
//!   `HealthMillis`, `SpeedMmPerSec`, `Lap`, `Checkpoint`, `Flags`, streamer stats, replay
//!   progress, and `ChainHash0..7`).
//! - Slots `24..36` (`User0..User11`): sim-owned SxS telemetry (mode, preset, drivetrain,
//!   biome, grounded wheels, air ticks, best jump mm, split/best lap ticks, rock-crawl gates,
//!   tuning generation, script fault count).
//! - Slots `36..40` (`User12..User15`): script-writable custom HUD telemetry emitted via
//!   `"sxs.hud_user"`. Separating sim-owned and script-owned user slots guarantees scripts can
//!   never desync core HUD telemetry from committed simulation state.

use owo_engine_math::isqrt_u64;

use crate::sandbox::SxsSandboxWorld;

/// Wire schema version matching `owo_engine_web::hud::HUD_SCHEMA_VERSION`.
pub const SXS_HUD_SCHEMA_VERSION: i32 = 1;
/// First index of the 8-word (`32`-byte) little-endian `chain_hash` block.
pub const SXS_HUD_CHAIN_HASH_OFFSET: usize = 16;
/// First index of the 16 game-specific user HUD slots (`User0..User15`).
pub const SXS_HUD_USER_SLOT_OFFSET: usize = 24;
/// Number of game-specific user HUD slots (`User0..User15`).
pub const SXS_HUD_USER_SLOT_COUNT: usize = 16;
/// First user slot index (`0..16`) writable by Layer 3 Rhai scripts (`User12..User15`).
pub const SXS_HUD_SCRIPT_USER_SLOT_START: usize = 12;
/// Total fixed `i32` slot count (`40` slots = `160` bytes).
pub const SXS_HUD_SLOT_COUNT: usize = SXS_HUD_USER_SLOT_OFFSET + SXS_HUD_USER_SLOT_COUNT;

/// Fixed engine-standard slot indices (`0..24`), matching `owo_engine_web::hud::HudSlot`.
pub const SLOT_SCHEMA_VERSION: usize = 0;
pub const SLOT_TICK_LO: usize = 1;
pub const SLOT_TICK_HI: usize = 2;
pub const SLOT_SCORE: usize = 3;
pub const SLOT_HEALTH_MILLIS: usize = 4;
pub const SLOT_SPEED_MM_PER_SEC: usize = 5;
pub const SLOT_LAP: usize = 6;
pub const SLOT_CHECKPOINT: usize = 7;
pub const SLOT_FLAGS: usize = 8;

/// SxS-specific `Flags` bits in [`SLOT_FLAGS`] (upper byte `bits 16..23`, avoiding
/// engine-reserved bits `0..15`).
pub const SXS_HUD_FLAG_AIRBORNE: i32 = 1 << 16;
pub const SXS_HUD_FLAG_SCRIPT_FAULT: i32 = 1 << 17;

/// Named indices into the 16 SxS user slots (`0..16`, offset by [`SXS_HUD_USER_SLOT_OFFSET`]).
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SxsHudUserSlot {
    SandboxMode = 0,
    PresetId = 1,
    DrivetrainMode = 2,
    BiomeId = 3,
    GroundedWheels = 4,
    AirTicks = 5,
    BestJumpDistMm = 6,
    LastSplitTicks = 7,
    BestLapTicks = 8,
    RockCrawlGates = 9,
    TuningGeneration = 10,
    ScriptFaultCount = 11,
    ScriptCustom0 = 12,
    ScriptCustom1 = 13,
    ScriptCustom2 = 14,
    ScriptCustom3 = 15,
}

impl SxsHudUserSlot {
    /// Zero-based user slot index (`0..16`).
    #[inline]
    pub const fn user_index(self) -> usize {
        self as usize
    }

    /// Absolute slot index (`24..40`) in [`SxsHudTelemetry::as_slice`].
    #[inline]
    pub const fn abs_index(self) -> usize {
        SXS_HUD_USER_SLOT_OFFSET + (self as usize)
    }
}

/// Read-only `[i32; 40]` HUD telemetry snapshot derived strictly post-commit from
/// [`SxsSandboxWorld`] and its committed `chain_hash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsHudTelemetry {
    slots: [i32; SXS_HUD_SLOT_COUNT],
}

impl Default for SxsHudTelemetry {
    fn default() -> Self {
        let mut slots = [0_i32; SXS_HUD_SLOT_COUNT];
        slots[SLOT_SCHEMA_VERSION] = SXS_HUD_SCHEMA_VERSION;
        Self { slots }
    }
}

impl SxsHudTelemetry {
    /// Derive a fresh read-only HUD telemetry snapshot from committed simulation state.
    pub fn from_committed(
        world: &SxsSandboxWorld,
        chain_hash: [u8; 32],
        script_fault_count: u32,
    ) -> Self {
        let mut slots = [0_i32; SXS_HUD_SLOT_COUNT];
        slots[SLOT_SCHEMA_VERSION] = SXS_HUD_SCHEMA_VERSION;

        let tick = world.sxs.header.tick_count;
        let (tick_lo, tick_hi) = split_u64(tick);
        slots[SLOT_TICK_LO] = tick_lo;
        slots[SLOT_TICK_HI] = tick_hi;

        slots[SLOT_SCORE] = world.sandbox.total_score();
        // Vehicle structural integrity in milli-units (100_000 = 100%, reduced per rock-crawl fault).
        let penalty = i32::try_from(world.sandbox.rock_crawl_faults)
            .unwrap_or(i32::MAX)
            .saturating_mul(2_500);
        slots[SLOT_HEALTH_MILLIS] = 100_000_i32.saturating_sub(penalty).max(0);
        slots[SLOT_SPEED_MM_PER_SEC] = chassis_speed_mm_per_sec(world);
        slots[SLOT_LAP] = i32::from(world.sandbox.lap_count);
        slots[SLOT_CHECKPOINT] = i32::from(world.sandbox.checkpoint_index);

        let mut flags = 0_i32;
        if world.sandbox.airborne != 0 {
            flags |= SXS_HUD_FLAG_AIRBORNE;
        }
        if script_fault_count > 0 {
            flags |= SXS_HUD_FLAG_SCRIPT_FAULT;
        }
        slots[SLOT_FLAGS] = flags;

        let (chunks, _) = chain_hash.as_chunks::<4>();
        for (i, &chunk) in chunks.iter().enumerate() {
            slots[SXS_HUD_CHAIN_HASH_OFFSET + i] = i32::from_le_bytes(chunk);
        }

        let grounded_wheels = world.sxs.wheels.iter().filter(|w| w.grounded != 0).count();

        slots[SxsHudUserSlot::SandboxMode.abs_index()] = i32::from(world.sandbox.mode);
        slots[SxsHudUserSlot::PresetId.abs_index()] = i32::from(world.sandbox.active_preset);
        slots[SxsHudUserSlot::DrivetrainMode.abs_index()] = i32::from(world.sxs.drivetrain_mode);
        slots[SxsHudUserSlot::BiomeId.abs_index()] = i32::from(world.sandbox.active_biome);
        slots[SxsHudUserSlot::GroundedWheels.abs_index()] =
            i32::try_from(grounded_wheels).unwrap_or(4);
        slots[SxsHudUserSlot::AirTicks.abs_index()] =
            saturating_u32_to_i32(world.sandbox.current_air_ticks);
        slots[SxsHudUserSlot::BestJumpDistMm.abs_index()] = world.sandbox.best_jump_dist_mm;
        slots[SxsHudUserSlot::LastSplitTicks.abs_index()] =
            saturating_u32_to_i32(world.sandbox.last_split_ticks);
        slots[SxsHudUserSlot::BestLapTicks.abs_index()] =
            saturating_u32_to_i32(world.sandbox.best_lap_ticks);
        slots[SxsHudUserSlot::RockCrawlGates.abs_index()] =
            i32::from(world.sandbox.rock_gates_cleared);
        slots[SxsHudUserSlot::TuningGeneration.abs_index()] =
            saturating_u32_to_i32(world.sandbox.tuning_generation);
        slots[SxsHudUserSlot::ScriptFaultCount.abs_index()] =
            saturating_u32_to_i32(script_fault_count);

        // Script-owned custom telemetry slots (User12..User15).
        for offset in 0..4 {
            let user_idx = SXS_HUD_SCRIPT_USER_SLOT_START + offset;
            slots[SXS_HUD_USER_SLOT_OFFSET + user_idx] = world.hud_script_slots[offset];
        }

        Self { slots }
    }

    /// Read-only view of all `40` `Int32Array` HUD slots.
    #[inline]
    pub const fn as_slice(&self) -> &[i32; SXS_HUD_SLOT_COUNT] {
        &self.slots
    }

    /// Reconstruct the 64-bit committed simulation tick from `TickLo`/`TickHi`.
    #[inline]
    pub const fn tick(&self) -> u64 {
        join_u64(self.slots[SLOT_TICK_LO], self.slots[SLOT_TICK_HI])
    }

    /// Committed sandbox total score.
    #[inline]
    pub const fn score(&self) -> i32 {
        self.slots[SLOT_SCORE]
    }

    /// Committed vehicle speed in `mm/s` (derived from `60 Hz` tick velocity).
    #[inline]
    pub const fn speed_mm_per_sec(&self) -> i32 {
        self.slots[SLOT_SPEED_MM_PER_SEC]
    }

    /// Committed lap count.
    #[inline]
    pub const fn lap(&self) -> i32 {
        self.slots[SLOT_LAP]
    }

    /// Committed active checkpoint index.
    #[inline]
    pub const fn checkpoint(&self) -> i32 {
        self.slots[SLOT_CHECKPOINT]
    }

    /// Committed flags bitmask.
    #[inline]
    pub const fn flags(&self) -> i32 {
        self.slots[SLOT_FLAGS]
    }

    /// Read a named SxS user slot (`User0..User15`).
    #[inline]
    pub const fn user(&self, slot: SxsHudUserSlot) -> i32 {
        self.slots[slot.abs_index()]
    }

    /// Reconstruct the committed 32-byte `chain_hash` from slots `16..24`.
    pub fn chain_hash(&self) -> [u8; 32] {
        let mut out = [0_u8; 32];
        for i in 0..8 {
            let bytes = self.slots[SXS_HUD_CHAIN_HASH_OFFSET + i].to_le_bytes();
            let base = i * 4;
            out[base..base + 4].copy_from_slice(&bytes);
        }
        out
    }

    /// Compute a deterministic `blake3` digest over all `40` `i32` HUD slots (little-endian).
    pub fn digest(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        for &slot in &self.slots {
            hasher.update(&slot.to_le_bytes());
        }
        *hasher.finalize().as_bytes()
    }
}

/// Compute chassis speed in `mm/s` assuming `60 Hz` fixed ticks (`1 m/tick = 60_000 mm/s`).
pub(crate) fn chassis_speed_mm_per_sec(world: &SxsSandboxWorld) -> i32 {
    let vel = world.sxs.chassis.velocity();
    let vx = u64::from(vel.x.to_bits().unsigned_abs());
    let vy = u64::from(vel.y.to_bits().unsigned_abs());
    let vz = u64::from(vel.z.to_bits().unsigned_abs());
    let sq = vx
        .saturating_mul(vx)
        .saturating_add(vy.saturating_mul(vy))
        .saturating_add(vz.saturating_mul(vz));
    let speed_q16 = isqrt_u64(sq);
    // `speed_q16` is in Q16.16 meters/tick; multiply by 60_000 and shift right by 16.
    let mm_per_sec = speed_q16.saturating_mul(60_000) >> 16;
    i32::try_from(mm_per_sec).unwrap_or(i32::MAX)
}

#[inline]
const fn split_u64(v: u64) -> (i32, i32) {
    let lo = (v & 0xFFFF_FFFF) as u32 as i32;
    let hi = (v >> 32) as u32 as i32;
    (lo, hi)
}

#[inline]
const fn join_u64(lo: i32, hi: i32) -> u64 {
    let lo_u = (lo as u32) as u64;
    let hi_u = (hi as u32) as u64;
    lo_u | (hi_u << 32)
}

#[inline]
const fn saturating_u32_to_i32(v: u32) -> i32 {
    if v > i32::MAX as u32 {
        i32::MAX
    } else {
        v as i32
    }
}
