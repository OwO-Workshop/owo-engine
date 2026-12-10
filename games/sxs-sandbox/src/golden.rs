//! Frozen additive-only 4-biome golden `.tape` corpus & 1,000,000-tick autonomous SxS
//! agent fuzzing soak (`GAME-06`, `RULE-030`).
//!
//! Zero-float, zero-`i128`, zero-`HashMap` deterministic verification compiled identically
//! for native (`aarch64-macos`, `x86_64-linux`) and `wasm32-unknown-unknown`.

use core::fmt;
use std::sync::Arc;

use owo_engine_math::{Angle, FxQuat, WorldCoord, WorldVec3};
use owo_engine_sim::{
    DrivetrainMode, SimDriver, SimError, StaticBvh, SxsConfig, Tape, TapeBuilder, TapeError,
};

use crate::articulation::SxsArticulation;
use crate::audio_events::SxsAudioTracker;
use crate::biomes::{
    BIOME_COUNT, BiomeId, SANDBOX_WORLD_SEED, ZONE_HALF_WIDTH_M, biome_at_world_pos,
    biome_terrain_height, biome_zone, build_four_biome_bvh,
};
use crate::ghost::SXS_TAPE_TICK_RATE_HZ;
use crate::sandbox::four_biome_loop_checkpoints;
use crate::sim::{
    DEFAULT_SPAWN_Y, SXS_TAPE_FRAME_BYTES, SxsCourseInput, SxsCourseWorld, SxsInput, SxsWorld,
};

/// Default tick count per frozen biome golden `.tape` (`300` ticks = 5 seconds at 60 Hz).
pub const GOLDEN_BIOME_DEFAULT_TICKS: u64 = 300;

/// Default tick count for the `GAME-06` Tier 4 autonomous SxS agent fuzzing soak.
pub const SXS_SOAK_DEFAULT_TICKS: u64 = 1_000_000;

/// Canonical deterministic seed for the `GAME-06` 1M-tick autonomous SxS agent fuzzing soak.
pub const SXS_SOAK_SEED: u64 = 0x5358_5306_0001_0000;

/// Upper bound on chassis speed (`mm/s` equivalent in `I16F16`, `250 m/s`) before a
/// fixed-point saturation fault is flagged.
const MAX_SOAK_SPEED_FIXED_BITS: i32 = 250 * 65_536;

/// Upper bound on angular velocity (`rad/s` in `I16F16`, `200 rad/s`).
const MAX_SOAK_ANGVEL_FIXED_BITS: i32 = 200 * 65_536;

/// World coordinate bounds (`[-512, 1408]` m) beyond which a vehicle escape fault is flagged.
const MIN_WORLD_X_M: i64 = -512;
const MAX_WORLD_X_M: i64 = 512;
const MIN_WORLD_Y_M: i64 = -64;
const MAX_WORLD_Y_M: i64 = 256;
const MIN_WORLD_Z_M: i64 = -512;
const MAX_WORLD_Z_M: i64 = 1_408;

/// Errors returned by 4-biome golden `.tape` recording and verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoldenTapeError {
    /// Underlying `.tape` codec error.
    Tape(TapeError),
    /// Underlying `SimDriver` error.
    Sim(SimError),
    /// Tape `map_hash` did not match any of the 4 canonical biome golden scenarios.
    UnknownBiomeMapHash,
    /// Tape `tick_rate_hz` did not match [`SXS_TAPE_TICK_RATE_HZ`].
    TickRateMismatch { found: u16, expected: u16 },
    /// Tape `input_bytes` did not match [`SXS_TAPE_FRAME_BYTES`].
    InputWidthMismatch { found: u16, expected: u16 },
    /// Tape `world_seed` did not match the canonical scenario seed.
    SeedMismatch { found: u64, expected: u64 },
    /// Tape contained zero ticks.
    EmptyTape,
    /// Replayed `chain_hash` did not match `tape.header().expected_chain_hash`.
    ChainHashMismatch {
        biome: BiomeId,
        expected: [u8; 32],
        actual: [u8; 32],
    },
    /// Vehicle never entered or remained in its target biome during replay.
    BiomeNotVisited { biome: BiomeId },
}

impl fmt::Display for GoldenTapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tape(e) => write!(f, "golden tape codec error: {e}"),
            Self::Sim(e) => write!(f, "golden tape sim error: {e}"),
            Self::UnknownBiomeMapHash => {
                write!(
                    f,
                    "golden tape map_hash does not match any canonical SxS biome"
                )
            }
            Self::TickRateMismatch { found, expected } => {
                write!(f, "golden tape tick_rate_hz {found} != expected {expected}")
            }
            Self::InputWidthMismatch { found, expected } => {
                write!(f, "golden tape input_bytes {found} != expected {expected}")
            }
            Self::SeedMismatch { found, expected } => {
                write!(f, "golden tape seed {found:#x} != expected {expected:#x}")
            }
            Self::EmptyTape => write!(f, "golden tape contains 0 ticks"),
            Self::ChainHashMismatch { biome, .. } => {
                write!(
                    f,
                    "golden tape chain_hash mismatch for biome {}",
                    biome.slug()
                )
            }
            Self::BiomeNotVisited { biome } => {
                write!(f, "golden tape replay did not visit biome {}", biome.slug())
            }
        }
    }
}

impl core::error::Error for GoldenTapeError {}

impl From<TapeError> for GoldenTapeError {
    fn from(value: TapeError) -> Self {
        Self::Tape(value)
    }
}

impl From<SimError> for GoldenTapeError {
    fn from(value: SimError) -> Self {
        Self::Sim(value)
    }
}

/// Canonical metadata for one of the 4 frozen biome golden `.tape` baselines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoldenBiomeScenario {
    pub biome: BiomeId,
    pub filename: &'static str,
    pub map_tag: &'static [u8],
    pub seed: u64,
    pub drivetrain: DrivetrainMode,
}

impl GoldenBiomeScenario {
    /// All 4 canonical biome golden scenarios in traversal order.
    pub const ALL: [Self; BIOME_COUNT] = [
        Self {
            biome: BiomeId::RedRockCanyon,
            filename: "red-rock-canyon-v1.tape",
            map_tag: b"owo-sxs-golden-v1:red-rock-canyon",
            seed: SANDBOX_WORLD_SEED ^ 0x0600_0000_0000_0001,
            drivetrain: DrivetrainMode::DiffLock,
        },
        Self {
            biome: BiomeId::DesertDunes,
            filename: "desert-dunes-v1.tape",
            map_tag: b"owo-sxs-golden-v1:desert-dunes",
            seed: SANDBOX_WORLD_SEED ^ 0x0600_0000_0000_0002,
            drivetrain: DrivetrainMode::FourWd,
        },
        Self {
            biome: BiomeId::AlpineMudForest,
            filename: "alpine-mud-forest-v1.tape",
            map_tag: b"owo-sxs-golden-v1:alpine-mud-forest",
            seed: SANDBOX_WORLD_SEED ^ 0x0600_0000_0000_0003,
            drivetrain: DrivetrainMode::DiffLock,
        },
        Self {
            biome: BiomeId::GlacierRidge,
            filename: "glacier-ridge-v1.tape",
            map_tag: b"owo-sxs-golden-v1:glacier-ridge",
            seed: SANDBOX_WORLD_SEED ^ 0x0600_0000_0000_0004,
            drivetrain: DrivetrainMode::FourWd,
        },
    ];

    /// Look up the canonical golden scenario for a [`BiomeId`].
    #[inline]
    pub const fn for_biome(biome: BiomeId) -> Self {
        Self::ALL[biome.index()]
    }

    /// Deterministic 32-byte `map_hash` identifying this biome golden scenario.
    #[inline]
    pub fn map_hash(self) -> [u8; 32] {
        *blake3::hash(self.map_tag).as_bytes()
    }

    /// Look up a scenario from a `.tape` header's `map_hash`.
    pub fn from_map_hash(map_hash: &[u8; 32]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|scenario| &scenario.map_hash() == map_hash)
    }

    /// Canonical spawn position cleanly above the terrain inside this biome's zone.
    pub fn spawn_pos(self) -> WorldVec3 {
        let zone = biome_zone(self.biome);
        let x_m = zone.center_x;
        let z_m = zone.min_z + 24;
        let terrain_y = biome_terrain_height(x_m, z_m);
        let y = WorldCoord::from_bits(
            i64::from(terrain_y.to_bits()).saturating_add(DEFAULT_SPAWN_Y.to_bits()),
        );
        WorldVec3::new(WorldCoord::from_int(x_m), y, WorldCoord::from_int(z_m))
    }
}

/// Deterministic multi-phase driving input schedule for recording a biome golden `.tape`.
///
/// Exercises launch acceleration, alternating slalom steering, handbrake drift initiation,
/// and braking recovery so every biome's surface friction and suspension articulation are
/// covered in the frozen `.tape` baseline.
pub fn golden_biome_input_for_tick(biome: BiomeId, tick: u64) -> SxsInput {
    let phase = (tick + u64::from(biome as u8) * 19) % 120;
    let steer: i16 = if phase < 25 {
        0
    } else if phase < 55 {
        520
    } else if phase < 85 {
        -520
    } else if phase < 105 {
        360
    } else {
        -240
    };
    let (throttle, brake, handbrake): (i16, i16, u8) = if phase < 75 {
        (900, 0, 0)
    } else if phase < 90 {
        (450, 0, 1)
    } else if phase < 105 {
        (0, 650, 0)
    } else {
        (780, 0, 0)
    };
    SxsInput {
        throttle,
        brake,
        steer,
        handbrake,
        input_ref_yaw: Angle::ZERO,
    }
}

/// Verification report returned after replaying a frozen biome golden `.tape`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoldenBiomeReport {
    pub biome: BiomeId,
    pub ticks_verified: u64,
    pub tick_rate_hz: u16,
    pub final_state_hash: [u8; 32],
    pub final_chain_hash: [u8; 32],
    pub max_compression_bits: i32,
}

fn init_biome_driver(
    scenario: GoldenBiomeScenario,
    bvh: Arc<StaticBvh>,
) -> Result<SimDriver<SxsCourseWorld>, GoldenTapeError> {
    let mut world = SxsWorld::at(
        scenario.seed,
        scenario.map_hash(),
        scenario.spawn_pos(),
        FxQuat::IDENTITY,
    );
    world.drivetrain_mode = scenario.drivetrain.to_u8();
    let driver = SimDriver::new(
        SxsCourseWorld(world),
        SxsCourseInput::new(SxsInput::default(), bvh),
    )?;
    Ok(driver)
}

/// Record a deterministic golden `.tape` for `biome` over `ticks` fixed 60 Hz ticks.
pub fn record_biome_golden_tape(biome: BiomeId, ticks: u64) -> Result<Tape, GoldenTapeError> {
    if ticks == 0 {
        return Err(GoldenTapeError::EmptyTape);
    }
    let scenario = GoldenBiomeScenario::for_biome(biome);
    let bvh = Arc::new(build_four_biome_bvh());
    let mut driver = init_biome_driver(scenario, Arc::clone(&bvh))?;
    let frame_width = u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12);
    let mut builder = TapeBuilder::new(
        SXS_TAPE_TICK_RATE_HZ,
        frame_width,
        scenario.seed,
        scenario.map_hash(),
    )?;

    for tick in 0..ticks {
        let input = golden_biome_input_for_tick(biome, tick);
        builder.push_frame(&input.to_le_bytes())?;
        driver.set_input(SxsCourseInput::new(input, Arc::clone(&bvh)));
        driver.tick();
    }

    let tape = builder.finish(driver.chain_hash());
    Ok(tape)
}

/// Verify a decoded biome golden [`Tape`] by replaying every frame through the 4-biome BVH
/// and asserting bit-exact `chain_hash` parity.
pub fn verify_biome_golden_tape(tape: &Tape) -> Result<GoldenBiomeReport, GoldenTapeError> {
    let header = tape.header();
    let scenario = GoldenBiomeScenario::from_map_hash(&header.map_hash)
        .ok_or(GoldenTapeError::UnknownBiomeMapHash)?;

    if header.tick_rate_hz != SXS_TAPE_TICK_RATE_HZ {
        return Err(GoldenTapeError::TickRateMismatch {
            found: header.tick_rate_hz,
            expected: SXS_TAPE_TICK_RATE_HZ,
        });
    }
    let expected_width = u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12);
    if header.input_bytes != expected_width {
        return Err(GoldenTapeError::InputWidthMismatch {
            found: header.input_bytes,
            expected: expected_width,
        });
    }
    if header.world_seed != scenario.seed {
        return Err(GoldenTapeError::SeedMismatch {
            found: header.world_seed,
            expected: scenario.seed,
        });
    }
    if tape.total_ticks() == 0 {
        return Err(GoldenTapeError::EmptyTape);
    }

    let bvh = Arc::new(build_four_biome_bvh());
    let mut driver = init_biome_driver(scenario, Arc::clone(&bvh))?;
    let mut visited_target_biome = false;
    let mut max_compression_bits: i32 = 0;

    for frame in tape.iter_frames() {
        let mut raw = [0u8; SXS_TAPE_FRAME_BYTES];
        raw.copy_from_slice(frame);
        let input = SxsInput::from_le_bytes(raw);
        driver.set_input(SxsCourseInput::new(input, Arc::clone(&bvh)));
        driver.tick();

        let world = &driver.world().0;
        if biome_at_world_pos(world.chassis.position()) == scenario.biome {
            visited_target_biome = true;
        }
        for w in &world.wheels {
            if w.compression > max_compression_bits {
                max_compression_bits = w.compression;
            }
        }
    }

    let actual_chain = driver.chain_hash();
    if actual_chain != header.expected_chain_hash {
        return Err(GoldenTapeError::ChainHashMismatch {
            biome: scenario.biome,
            expected: header.expected_chain_hash,
            actual: actual_chain,
        });
    }
    if !visited_target_biome {
        return Err(GoldenTapeError::BiomeNotVisited {
            biome: scenario.biome,
        });
    }

    Ok(GoldenBiomeReport {
        biome: scenario.biome,
        ticks_verified: tape.total_ticks(),
        tick_rate_hz: header.tick_rate_hz,
        final_state_hash: driver.state_hash(),
        final_chain_hash: actual_chain,
        max_compression_bits,
    })
}

/// Decode and verify a raw biome golden `.tape` byte slice (used identically on native and `wasm32`).
pub fn verify_biome_golden_tape_bytes(bytes: &[u8]) -> Result<GoldenBiomeReport, GoldenTapeError> {
    let tape = Tape::decode(bytes)?;
    verify_biome_golden_tape(&tape)
}

/// Aggregate deterministic BLAKE3 hash over all 4 biome golden reports.
pub fn aggregate_golden_corpus_hash(reports: &[GoldenBiomeReport; BIOME_COUNT]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"owo-sxs-golden-corpus-v1");
    for r in reports {
        hasher.update(&[r.biome as u8]);
        hasher.update(&r.ticks_verified.to_le_bytes());
        hasher.update(&r.final_state_hash);
        hasher.update(&r.final_chain_hash);
    }
    *hasher.finalize().as_bytes()
}

// ---------------------------------------------------------------------------
// Tier 4: 1,000,000-tick autonomous SxS agent fuzzing soak
// ---------------------------------------------------------------------------

/// Summary metrics for the `GAME-06` autonomous SxS agent fuzzing soak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsSoakReport {
    pub ticks: u64,
    pub seed: u64,
    pub state_hash: [u8; 32],
    pub chain_hash: [u8; 32],
    pub visited_biomes_mask: u8,
    pub biome_transitions: u64,
    pub checkpoints_crossed: u64,
    pub laps_completed: u64,
    pub adversarial_perturbations: u64,
    pub respawns: u64,
    pub fixed_point_faults: u64,
    pub invariant_violations: u64,
    pub max_compression_bits: i32,
}

#[inline]
const fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Pure zero-float autonomous steering & throttle law matching `scripts/driver_bot.rhai`,
/// paired with deterministic adversarial fuzzing perturbations (handbrake jabs, full-lock
/// steering reversals, brake spikes) for the 1,000,000-tick soak.
fn autonomous_soak_input(
    world: &SxsWorld,
    target_x_m: i32,
    target_z_m: i32,
    tick: u64,
    rng: &mut u64,
) -> (SxsInput, bool) {
    let pos = world.chassis.position();
    let px = pos.x.to_bits() >> 16;
    let pz = pos.z.to_bits() >> 16;

    let fwd = world
        .chassis
        .orientation()
        .rotate_vec3(owo_engine_math::FxVec3::Z);
    let fx = (i64::from(fwd.x.to_bits()) * 1_000) >> 16;
    let fz = (i64::from(fwd.z.to_bits()) * 1_000) >> 16;

    let dx = i64::from(target_x_m) - px;
    let dz = i64::from(target_z_m) - pz;

    let cross = fz.saturating_mul(dx).saturating_sub(fx.saturating_mul(dz));
    let dot = fx.saturating_mul(dx).saturating_add(fz.saturating_mul(dz));

    let manhattan = dx.abs().saturating_add(dz.abs());
    let denom = if manhattan < 4 { 4 } else { manhattan };

    let mut steer = if dot < 0 {
        if cross >= 0 { 1_000_i16 } else { -1_000_i16 }
    } else {
        let raw = (cross.saturating_mul(2)) / denom;
        let clamped = raw.clamp(-1_000, 1_000);
        i16::try_from(clamped).unwrap_or(0)
    };

    let vel = world.chassis.velocity();
    let vx_mm = (i64::from(vel.x.to_bits()) * 1_000) >> 16;
    let vz_mm = (i64::from(vel.z.to_bits()) * 1_000) >> 16;
    let speed_sq = vx_mm
        .saturating_mul(vx_mm)
        .saturating_add(vz_mm.saturating_mul(vz_mm));
    let speed_mm = owo_engine_math::isqrt_u64(u64::try_from(speed_sq.max(0)).unwrap_or(0));

    let mut throttle: i16 = 820;
    let mut brake: i16 = 0;
    let mut handbrake: u8 = 0;

    if dot < 0 {
        if speed_mm > 14_000 {
            throttle = 0;
            brake = 600;
        } else {
            throttle = 520;
        }
    } else if steer.abs() > 650 {
        if speed_mm > 18_000 {
            throttle = 150;
            brake = 400;
        } else {
            throttle = 560;
        }
    } else if speed_mm > 36_000 {
        throttle = 350;
    }

    // Deterministic adversarial fuzzing pulse every 257 ticks (exercises hard transient loads).
    let mut perturbed = false;
    if tick > 0 && tick.is_multiple_of(257) {
        let r = splitmix64(rng);
        perturbed = true;
        match r & 0x3 {
            0 => {
                handbrake = 1;
                steer = if (r & 4) == 0 { 1_000 } else { -1_000 };
            }
            1 => {
                throttle = 0;
                brake = 1_000;
            }
            2 => {
                throttle = -800;
                steer = if (r & 4) == 0 { 750 } else { -750 };
            }
            _ => {
                throttle = 1_000;
                steer = if (r & 4) == 0 { 950 } else { -950 };
            }
        }
    }

    (
        SxsInput {
            throttle,
            brake,
            steer,
            handbrake,
            input_ref_yaw: Angle::ZERO,
        },
        perturbed,
    )
}

fn check_soak_invariants(world: &SxsWorld, cfg: &SxsConfig) -> (u64, u64, i32) {
    let mut fp_faults: u64 = 0;
    let mut inv_violations: u64 = 0;
    let mut max_comp: i32 = 0;

    let pos = world.chassis.position();
    let px = pos.x.to_bits() >> 16;
    let py = pos.y.to_bits() >> 16;
    let pz = pos.z.to_bits() >> 16;
    if !(MIN_WORLD_X_M..=MAX_WORLD_X_M).contains(&px)
        || !(MIN_WORLD_Y_M..=MAX_WORLD_Y_M).contains(&py)
        || !(MIN_WORLD_Z_M..=MAX_WORLD_Z_M).contains(&pz)
    {
        inv_violations = inv_violations.saturating_add(1);
    }

    let lv = world.chassis.velocity();
    for bits in [lv.x.to_bits(), lv.y.to_bits(), lv.z.to_bits()] {
        if bits == i32::MAX || bits == i32::MIN || bits.saturating_abs() > MAX_SOAK_SPEED_FIXED_BITS
        {
            fp_faults = fp_faults.saturating_add(1);
        }
    }

    let av = world.chassis.angular_velocity();
    for bits in [av.x.to_bits(), av.y.to_bits(), av.z.to_bits()] {
        if bits == i32::MAX
            || bits == i32::MIN
            || bits.saturating_abs() > MAX_SOAK_ANGVEL_FIXED_BITS
        {
            fp_faults = fp_faults.saturating_add(1);
        }
    }

    let max_comp_bits = cfg.max_compression.to_bits();
    for w in &world.wheels {
        let comp = w.compression;
        if comp < 0 || comp > max_comp_bits {
            inv_violations = inv_violations.saturating_add(1);
        }
        if comp > max_comp {
            max_comp = comp;
        }
        if w.angular_velocity == i32::MAX || w.angular_velocity == i32::MIN {
            fp_faults = fp_faults.saturating_add(1);
        }
    }

    (fp_faults, inv_violations, max_comp)
}

/// Execute the `GAME-06` Tier 4 autonomous SxS agent fuzzing soak for `ticks` fixed 60 Hz ticks
/// across the contiguous 4-biome BVH.
pub fn run_sxs_autonomous_soak(ticks: u64, seed: u64) -> Result<SxsSoakReport, GoldenTapeError> {
    if ticks == 0 {
        return Err(GoldenTapeError::EmptyTape);
    }
    let bvh = Arc::new(build_four_biome_bvh());
    let checkpoints = four_biome_loop_checkpoints();
    let cfg = SxsConfig::default();
    let map_hash = *blake3::hash(b"owo-sxs-game06-autonomous-soak-v1").as_bytes();
    let spawn = WorldVec3::new(WorldCoord::from_int(-16), DEFAULT_SPAWN_Y, WorldCoord::ZERO);

    let mut world = SxsWorld::at(seed, map_hash, spawn, FxQuat::IDENTITY);
    world.drivetrain_mode = DrivetrainMode::FourWd.to_u8();
    let mut driver = SimDriver::new(
        SxsCourseWorld(world),
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )?;

    let mut rng = seed ^ 0xA5A5_5A5A_1234_5678;
    let mut cp_idx: usize = 0;
    let mut checkpoints_crossed: u64 = 0;
    let mut laps_completed: u64 = 0;
    let mut visited_biomes_mask: u8 = 0;
    let mut prev_biome = biome_at_world_pos(spawn);
    visited_biomes_mask |= 1u8 << (prev_biome as u8);
    let mut biome_transitions: u64 = 0;
    let mut adversarial_perturbations: u64 = 0;
    let mut respawns: u64 = 0;
    let mut fixed_point_faults: u64 = 0;
    let mut invariant_violations: u64 = 0;
    let mut max_compression_bits: i32 = 0;
    let mut audio_tracker = SxsAudioTracker::new();
    let mut ticks_since_cp: u64 = 0;

    for tick in 0..ticks {
        let target = checkpoints[cp_idx];
        let (input, perturbed) = {
            let w = &driver.world().0;
            autonomous_soak_input(w, target.x_m, target.z_m, tick, &mut rng)
        };
        if perturbed {
            adversarial_perturbations = adversarial_perturbations.saturating_add(1);
        }

        driver.set_input(SxsCourseInput::new(input, Arc::clone(&bvh)));
        driver.tick();

        let w = &driver.world().0;
        let (fp_f, inv_v, comp_max) = check_soak_invariants(w, &cfg);
        fixed_point_faults = fixed_point_faults.saturating_add(fp_f);
        invariant_violations = invariant_violations.saturating_add(inv_v);
        if comp_max > max_compression_bits {
            max_compression_bits = comp_max;
        }

        // Periodic articulation & audio event derivation (every 1024 ticks) to keep
        // the SIM -> presentation readouts exercised throughout the 1M-tick soak.
        if (tick & 0x3FF) == 0 {
            let art = SxsArticulation::derive(w, &cfg);
            let _batch = audio_tracker.observe(w, &cfg, &input);
            for corner in &art.corners {
                if corner.coilover.scale.y.to_bits() <= 0 {
                    invariant_violations = invariant_violations.saturating_add(1);
                }
            }
        }

        let pos = w.chassis.position();
        let px = pos.x.to_bits() >> 16;
        let pz = pos.z.to_bits() >> 16;

        let new_biome = biome_at_world_pos(pos);
        visited_biomes_mask |= 1u8 << (new_biome as u8);
        if new_biome != prev_biome {
            biome_transitions = biome_transitions.saturating_add(1);
            prev_biome = new_biome;
        }

        // Checkpoint crossing check (pure integer squared distance).
        let dx = px - i64::from(target.x_m);
        let dz = pz - i64::from(target.z_m);
        let r = i64::from(target.radius_m);
        if dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz)) <= r.saturating_mul(r) {
            checkpoints_crossed = checkpoints_crossed.saturating_add(1);
            cp_idx = (cp_idx + 1) % checkpoints.len();
            if cp_idx == 0 {
                laps_completed = laps_completed.saturating_add(1);
            }
            ticks_since_cp = 0;
        } else {
            ticks_since_cp = ticks_since_cp.saturating_add(1);
        }

        // If an adversarial perturbation pushes the vehicle outside the corridor or stalls it,
        // re-seed the SimDriver at the previous checkpoint (never onto the target checkpoint)
        // while preserving chain continuity.
        let out_of_corridor = px.abs() > i64::from(ZONE_HALF_WIDTH_M - 8)
            || !(-120..=888).contains(&pz)
            || ticks_since_cp > 1_800;
        if out_of_corridor {
            let prev_cp_idx = (cp_idx + checkpoints.len() - 1) % checkpoints.len();
            let prev_cp = checkpoints[prev_cp_idx];
            let rx = prev_cp.x_m.clamp(-96, 96);
            let rz = prev_cp.z_m.clamp(-96, 864);
            let ry = biome_terrain_height(rx, rz);
            let respawn = WorldVec3::new(
                WorldCoord::from_int(rx),
                WorldCoord::from_bits(
                    i64::from(ry.to_bits()).saturating_add(DEFAULT_SPAWN_Y.to_bits()),
                ),
                WorldCoord::from_int(rz),
            );
            let mut next_world = SxsWorld::at(seed, driver.chain_hash(), respawn, FxQuat::IDENTITY);
            next_world.drivetrain_mode = match biome_at_world_pos(respawn) {
                BiomeId::RedRockCanyon | BiomeId::AlpineMudForest => {
                    DrivetrainMode::DiffLock.to_u8()
                }
                BiomeId::DesertDunes | BiomeId::GlacierRidge => DrivetrainMode::FourWd.to_u8(),
            };
            driver = SimDriver::new(
                SxsCourseWorld(next_world),
                SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
            )?;
            respawns = respawns.saturating_add(1);
            ticks_since_cp = 0;
        }
    }

    Ok(SxsSoakReport {
        ticks,
        seed,
        state_hash: driver.state_hash(),
        chain_hash: driver.chain_hash(),
        visited_biomes_mask,
        biome_transitions,
        checkpoints_crossed,
        laps_completed,
        adversarial_perturbations,
        respawns,
        fixed_point_faults,
        invariant_violations,
        max_compression_bits,
    })
}
