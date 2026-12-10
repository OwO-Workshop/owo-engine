//! Deterministic editor workflows (`EDIT-03`):
//! - Play-In-Editor (PIE) `<1 ms` POD snapshot/restore and `+1/-1` tick stepping.
//! - Replay Scrubber + Edit-and-Re-simulate matching headless `verify_replay` bit-for-bit.
//! - `replay_bisect` State Diff view (`WorldDiff` for [`BakedWorld`]).
//! - Pillar 5 single-use Micro-Approval Card state machine.

use core::fmt;
use std::collections::{BTreeMap, VecDeque};

use owo_engine_sim::{
    BisectError, BisectOutcome, BisectReport, FieldDiff, SimDriver, SimError, Snapshot,
    SnapshotRing, Tape, TapeBuilder, TapeError, TickReceipt, WorldDiff, ceil_log2, diff_sim_header,
    hex_encode_32, replay_bisect,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::bake::{BakedInput, BakedScene, BakedWorld, bake_scene};
use crate::error::BakeError;
use crate::ir::SceneIr;
use crate::validate::ValidationContext;

/// Default bounded `SnapshotRing` depth for PIE and Replay Scrubber sessions.
pub const PIE_DEFAULT_SNAPSHOT_CAPACITY: usize = 1_024;
/// Hard upper bound on scrubber timeline length to prevent OOM on untrusted input.
pub const MAX_SCRUBBER_TICKS: usize = 100_000;
/// Hard upper bound on staged Pillar 5 Micro-Approval Cards.
pub const MAX_APPROVAL_CARDS: usize = 128;
/// Encoded byte width of [`BakedInput`] in a `.tape` frame (`4 * 4 = 16` bytes).
pub const BAKED_INPUT_BYTE_WIDTH: u16 = 16;

/// Typed errors for PIE, Replay Scrubber, Bisect, and Pillar 5 Micro-Approval workflows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeterminismError {
    Bake(BakeError),
    Sim(SimError),
    Tape(TapeError),
    Bisect(BisectError),
    NotInPie,
    AlreadyInPie,
    CannotStepBeforeOrigin,
    SnapshotEvicted {
        requested_tick: u64,
        oldest_tick: u64,
    },
    SeekOutOfRange {
        requested_tick: u64,
        total_ticks: u64,
    },
    TickLimitExceeded {
        ticks: usize,
        max: usize,
    },
    InvalidApprovalAction {
        action: String,
    },
    ApprovalNotFound {
        approval_id: String,
    },
    InvalidApprovalTransition {
        approval_id: String,
        from: ApprovalCardStatus,
        to: &'static str,
    },
    ApprovalActionMismatch {
        expected: ApprovalAction,
        actual: ApprovalAction,
    },
}

impl From<BakeError> for DeterminismError {
    fn from(value: BakeError) -> Self {
        Self::Bake(value)
    }
}

impl From<SimError> for DeterminismError {
    fn from(value: SimError) -> Self {
        Self::Sim(value)
    }
}

impl From<TapeError> for DeterminismError {
    fn from(value: TapeError) -> Self {
        Self::Tape(value)
    }
}

impl From<BisectError> for DeterminismError {
    fn from(value: BisectError) -> Self {
        Self::Bisect(value)
    }
}

impl fmt::Display for DeterminismError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bake(err) => write!(f, "bake failed: {err}"),
            Self::Sim(err) => write!(f, "simulation error: {err}"),
            Self::Tape(err) => write!(f, "tape error: {err}"),
            Self::Bisect(err) => write!(f, "bisect error: {err}"),
            Self::NotInPie => write!(f, "operation requires an active PIE session"),
            Self::AlreadyInPie => write!(f, "PIE session is already active"),
            Self::CannotStepBeforeOrigin => write!(f, "cannot step backward before tick 0"),
            Self::SnapshotEvicted {
                requested_tick,
                oldest_tick,
            } => write!(
                f,
                "snapshot for tick {requested_tick} was evicted (oldest retained: {oldest_tick})"
            ),
            Self::SeekOutOfRange {
                requested_tick,
                total_ticks,
            } => write!(
                f,
                "seek tick {requested_tick} exceeds timeline length {total_ticks}"
            ),
            Self::TickLimitExceeded { ticks, max } => {
                write!(f, "timeline length {ticks} exceeds maximum {max}")
            }
            Self::InvalidApprovalAction { action } => {
                write!(f, "unsupported Pillar 5 approval action '{action}'")
            }
            Self::ApprovalNotFound { approval_id } => {
                write!(f, "unknown approval card '{approval_id}'")
            }
            Self::InvalidApprovalTransition {
                approval_id,
                from,
                to,
            } => write!(
                f,
                "invalid approval transition for '{approval_id}': {from:?} -> {to}"
            ),
            Self::ApprovalActionMismatch { expected, actual } => write!(
                f,
                "approval action mismatch: expected {expected:?}, got {actual:?}"
            ),
        }
    }
}

impl std::error::Error for DeterminismError {}

/// Encode [`BakedInput`] into its canonical 16-byte little-endian `.tape` frame layout.
#[must_use]
pub fn baked_input_to_le_bytes(input: BakedInput) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&input.move_x.to_le_bytes());
    out[4..8].copy_from_slice(&input.move_z.to_le_bytes());
    out[8..12].copy_from_slice(&input.input_ref_yaw.to_le_bytes());
    out[12..16].copy_from_slice(&input.buttons.to_le_bytes());
    out
}

/// Decode a 16-byte little-endian `.tape` frame back into [`BakedInput`].
pub fn baked_input_from_le_bytes(bytes: &[u8]) -> Result<BakedInput, TapeError> {
    if bytes.len() != usize::from(BAKED_INPUT_BYTE_WIDTH) {
        return Err(TapeError::FrameLengthMismatch {
            expected: usize::from(BAKED_INPUT_BYTE_WIDTH),
            actual: bytes.len(),
        });
    }
    Ok(BakedInput {
        move_x: i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        move_z: i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        input_ref_yaw: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        buttons: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
    })
}

// ---------------------------------------------------------------------------
// PIE: <1 ms snapshot/restore & +1/-1 tick stepping
// ---------------------------------------------------------------------------

/// Play-In-Editor lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PieMode {
    Stopped,
    Playing,
    Paused,
}

/// Summary returned when entering Play-In-Editor mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PieSnapshotSummary {
    pub pre_play_state_hash: [u8; 32],
    pub map_hash: [u8; 32],
    pub entity_count: u32,
}

/// Proof returned when stopping PIE and restoring the pre-play POD snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PieRestoreReport {
    pub restored_tick: u64,
    pub pre_play_state_hash: [u8; 32],
    pub restored_state_hash: [u8; 32],
    pub exact_match: bool,
    pub ticks_elapsed_before_stop: u64,
}

/// Play-In-Editor controller owning the pre-play POD snapshot, live `SimDriver`, and bounded
/// rewind `SnapshotRing` for `+1/-1` deterministic stepping.
#[derive(Clone, Debug)]
pub struct PieSession {
    mode: PieMode,
    snapshot_capacity: usize,
    pre_play_snapshot: Option<Snapshot<BakedWorld>>,
    pre_play_state_hash: Option<[u8; 32]>,
    driver: Option<SimDriver<BakedWorld>>,
    snapshots: SnapshotRing<BakedWorld>,
    inputs: Vec<BakedInput>,
}

impl PieSession {
    /// Construct a stopped PIE session with bounded rewind ring capacity (`>= 1`).
    pub fn new(snapshot_capacity: usize) -> Result<Self, DeterminismError> {
        let snapshots = SnapshotRing::try_new(snapshot_capacity)?;
        Ok(Self {
            mode: PieMode::Stopped,
            snapshot_capacity,
            pre_play_snapshot: None,
            pre_play_state_hash: None,
            driver: None,
            snapshots,
            inputs: Vec::new(),
        })
    }

    #[must_use]
    pub const fn mode(&self) -> PieMode {
        self.mode
    }

    #[must_use]
    pub const fn snapshot_capacity(&self) -> usize {
        self.snapshot_capacity
    }

    #[must_use]
    pub fn tick(&self) -> u64 {
        self.driver.as_ref().map_or(0, SimDriver::tick_count)
    }

    #[must_use]
    pub fn state_hash(&self) -> Option<[u8; 32]> {
        self.driver.as_ref().map(SimDriver::state_hash)
    }

    #[must_use]
    pub fn chain_hash(&self) -> Option<[u8; 32]> {
        self.driver.as_ref().map(SimDriver::chain_hash)
    }

    #[must_use]
    pub const fn pre_play_state_hash(&self) -> Option<[u8; 32]> {
        self.pre_play_state_hash
    }

    #[must_use]
    pub fn world(&self) -> Option<&BakedWorld> {
        self.driver.as_ref().map(SimDriver::world)
    }

    #[must_use]
    pub fn inputs(&self) -> &[BakedInput] {
        &self.inputs
    }

    /// Bake `scene`, capture the exact pre-play POD snapshot at tick 0, and enter `Playing`.
    pub fn start_play(
        &mut self,
        scene: &SceneIr,
        ctx: &ValidationContext,
    ) -> Result<PieSnapshotSummary, DeterminismError> {
        if self.mode != PieMode::Stopped {
            return Err(DeterminismError::AlreadyInPie);
        }
        let baked: BakedScene = bake_scene(scene, ctx)?;
        let driver = SimDriver::new(baked.world, BakedInput::default())?;
        let pre_snap = driver.snapshot();
        let pre_hash = driver.state_hash();

        self.snapshots.clear();
        self.snapshots.push(pre_snap)?;
        self.pre_play_snapshot = Some(pre_snap);
        self.pre_play_state_hash = Some(pre_hash);
        self.driver = Some(driver);
        self.inputs.clear();
        self.mode = PieMode::Playing;

        Ok(PieSnapshotSummary {
            pre_play_state_hash: pre_hash,
            map_hash: baked.map_hash,
            entity_count: baked.entity_count,
        })
    }

    /// Pause an active PIE session (idempotent when already paused).
    pub fn pause(&mut self) -> Result<(), DeterminismError> {
        if self.mode == PieMode::Stopped {
            return Err(DeterminismError::NotInPie);
        }
        self.mode = PieMode::Paused;
        Ok(())
    }

    /// Resume a paused PIE session.
    pub fn resume(&mut self) -> Result<(), DeterminismError> {
        if self.mode == PieMode::Stopped {
            return Err(DeterminismError::NotInPie);
        }
        self.mode = PieMode::Playing;
        Ok(())
    }

    /// Advance PIE by `+1` deterministic tick and record its snapshot for `-1` stepping.
    pub fn step_forward(&mut self, input: BakedInput) -> Result<TickReceipt, DeterminismError> {
        if self.mode == PieMode::Stopped {
            return Err(DeterminismError::NotInPie);
        }
        let Some(driver) = self.driver.as_mut() else {
            return Err(DeterminismError::NotInPie);
        };
        if self.inputs.len() >= MAX_SCRUBBER_TICKS {
            return Err(DeterminismError::TickLimitExceeded {
                ticks: self.inputs.len().saturating_add(1),
                max: MAX_SCRUBBER_TICKS,
            });
        }
        driver.set_input(input);
        let receipt = driver.try_tick()?;
        self.snapshots.push(driver.snapshot())?;
        self.inputs.push(input);
        Ok(receipt)
    }

    /// Rewind PIE by `-1` tick using the bounded `SnapshotRing`, truncating the future tick.
    pub fn step_backward(&mut self) -> Result<TickReceipt, DeterminismError> {
        if self.mode == PieMode::Stopped {
            return Err(DeterminismError::NotInPie);
        }
        let Some(driver) = self.driver.as_mut() else {
            return Err(DeterminismError::NotInPie);
        };
        let current = driver.tick_count();
        if current == 0 {
            return Err(DeterminismError::CannotStepBeforeOrigin);
        }
        let target = current - 1;
        let snap = if target == 0 {
            self.pre_play_snapshot.ok_or(DeterminismError::NotInPie)?
        } else {
            *self.snapshots.get_tick(target).ok_or_else(|| {
                let oldest = self.snapshots.oldest().map_or(0, |s| s.tick);
                DeterminismError::SnapshotEvicted {
                    requested_tick: target,
                    oldest_tick: oldest,
                }
            })?
        };
        driver.restore(&snap)?;
        self.snapshots.truncate_after(target);
        let target_len = usize::try_from(target).unwrap_or(self.inputs.len());
        self.inputs.truncate(target_len);
        self.mode = PieMode::Paused;

        Ok(TickReceipt {
            tick: driver.tick_count(),
            state_hash: driver.state_hash(),
            chain_hash: driver.chain_hash(),
        })
    }

    /// Stop PIE and restore the exact pre-play POD `BakedWorld` snapshot (`<1 ms`).
    pub fn stop_and_restore(&mut self) -> Result<PieRestoreReport, DeterminismError> {
        if self.mode == PieMode::Stopped {
            return Err(DeterminismError::NotInPie);
        }
        let Some(driver) = self.driver.as_mut() else {
            return Err(DeterminismError::NotInPie);
        };
        let pre_snap = self.pre_play_snapshot.ok_or(DeterminismError::NotInPie)?;
        let pre_hash = self.pre_play_state_hash.ok_or(DeterminismError::NotInPie)?;
        let ticks_elapsed = driver.tick_count();

        driver.restore(&pre_snap)?;
        let restored_hash = driver.state_hash();
        let restored_tick = driver.tick_count();

        self.snapshots.clear();
        self.snapshots.push(pre_snap)?;
        self.inputs.clear();
        self.mode = PieMode::Stopped;

        Ok(PieRestoreReport {
            restored_tick,
            pre_play_state_hash: pre_hash,
            restored_state_hash: restored_hash,
            exact_match: restored_hash == pre_hash && restored_tick == 0,
            ticks_elapsed_before_stop: ticks_elapsed,
        })
    }
}

// ---------------------------------------------------------------------------
// Replay Scrubber + Edit-and-Re-simulate
// ---------------------------------------------------------------------------

/// Result of seeking a [`ReplayScrubber`] to a target tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrubberSeekResult {
    pub tick: u64,
    pub total_ticks: u64,
    pub state_hash: [u8; 32],
    pub chain_hash: [u8; 32],
    pub ticks_replayed: u64,
}

/// Result of editing a timeline input and deterministically re-simulating to the end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResimulateReport {
    pub edited_tick_index: u64,
    pub total_ticks: u64,
    pub final_state_hash: [u8; 32],
    pub final_chain_hash: [u8; 32],
    pub tape: Tape,
}

/// Deterministic Replay Scrubber supporting exact seek and Edit-and-Re-simulate.
#[derive(Clone, Debug)]
pub struct ReplayScrubber {
    base_world: BakedWorld,
    map_hash: [u8; 32],
    tick_rate_hz: u16,
    inputs: Vec<BakedInput>,
    driver: SimDriver<BakedWorld>,
    snapshots: SnapshotRing<BakedWorld>,
}

impl ReplayScrubber {
    /// Bake `scene` and populate a scrubbable timeline over `inputs`.
    pub fn from_scene(
        scene: &SceneIr,
        ctx: &ValidationContext,
        tick_rate_hz: u16,
        inputs: Vec<BakedInput>,
        snapshot_capacity: usize,
    ) -> Result<Self, DeterminismError> {
        if inputs.len() > MAX_SCRUBBER_TICKS {
            return Err(DeterminismError::TickLimitExceeded {
                ticks: inputs.len(),
                max: MAX_SCRUBBER_TICKS,
            });
        }
        let baked = bake_scene(scene, ctx)?;
        let mut driver = SimDriver::new(baked.world, BakedInput::default())?;
        let mut snapshots = SnapshotRing::try_new(snapshot_capacity)?;
        snapshots.push(driver.snapshot())?;
        for &inp in &inputs {
            driver.set_input(inp);
            driver.try_tick()?;
            snapshots.push(driver.snapshot())?;
        }
        Ok(Self {
            base_world: baked.world,
            map_hash: baked.map_hash,
            tick_rate_hz,
            inputs,
            driver,
            snapshots,
        })
    }

    #[must_use]
    pub const fn base_world(&self) -> &BakedWorld {
        &self.base_world
    }

    #[must_use]
    pub fn total_ticks(&self) -> u64 {
        self.inputs.len() as u64
    }

    #[must_use]
    pub fn cursor_tick(&self) -> u64 {
        self.driver.tick_count()
    }

    #[must_use]
    pub fn state_hash(&self) -> [u8; 32] {
        self.driver.state_hash()
    }

    #[must_use]
    pub fn chain_hash(&self) -> [u8; 32] {
        self.driver.chain_hash()
    }

    #[must_use]
    pub fn world(&self) -> &BakedWorld {
        self.driver.world()
    }

    #[must_use]
    pub fn inputs(&self) -> &[BakedInput] {
        &self.inputs
    }

    /// Deterministically seek the scrubber cursor to `target_tick` (`0..=total_ticks`).
    pub fn seek(&mut self, target_tick: u64) -> Result<ScrubberSeekResult, DeterminismError> {
        let total = self.total_ticks();
        if target_tick > total {
            return Err(DeterminismError::SeekOutOfRange {
                requested_tick: target_tick,
                total_ticks: total,
            });
        }

        if let Some(exact) = self.snapshots.get_tick(target_tick).copied() {
            self.driver.restore(&exact)?;
            return Ok(ScrubberSeekResult {
                tick: target_tick,
                total_ticks: total,
                state_hash: self.driver.state_hash(),
                chain_hash: self.driver.chain_hash(),
                ticks_replayed: 0,
            });
        }

        // Restore nearest cached snapshot <= target_tick, or reset to base_world at tick 0.
        let start_tick = if let Some(nearest) = self.snapshots.nearest_at_or_before(target_tick) {
            let snap = *nearest;
            self.driver.restore(&snap)?;
            snap.tick
        } else {
            self.driver = SimDriver::new(self.base_world, BakedInput::default())?;
            0
        };

        let start_idx = usize::try_from(start_tick).unwrap_or(self.inputs.len());
        let end_idx = usize::try_from(target_tick).unwrap_or(self.inputs.len());
        let mut replayed = 0u64;
        for &inp in &self.inputs[start_idx..end_idx] {
            self.driver.set_input(inp);
            self.driver.try_tick()?;
            replayed = replayed.saturating_add(1);
        }

        Ok(ScrubberSeekResult {
            tick: self.driver.tick_count(),
            total_ticks: total,
            state_hash: self.driver.state_hash(),
            chain_hash: self.driver.chain_hash(),
            ticks_replayed: replayed,
        })
    }

    /// Replace the input applied at `tick_index` (0-based, producing tick `tick_index + 1`),
    /// rewind to `tick_index`, and re-simulate deterministically through `total_ticks`.
    ///
    /// The returned [`Tape`] verifies bit-for-bit against headless `owo_engine_sim::verify_replay`.
    pub fn edit_input_and_resimulate(
        &mut self,
        tick_index: u64,
        replacement: BakedInput,
    ) -> Result<ResimulateReport, DeterminismError> {
        let total = self.total_ticks();
        if tick_index >= total {
            return Err(DeterminismError::SeekOutOfRange {
                requested_tick: tick_index,
                total_ticks: total,
            });
        }
        let idx = usize::try_from(tick_index).unwrap_or(self.inputs.len());
        self.inputs[idx] = replacement;

        // Rewind to tick_index and drop invalidated future snapshots.
        self.seek(tick_index)?;
        self.snapshots.truncate_after(tick_index);

        for &inp in &self.inputs[idx..] {
            self.driver.set_input(inp);
            self.driver.try_tick()?;
            let snap = self.driver.snapshot();
            // Keep snapshot ring monotonic when re-simulating from an uncached tick.
            if self
                .snapshots
                .latest()
                .is_none_or(|last| snap.tick > last.tick)
            {
                self.snapshots.push(snap)?;
            }
        }

        let final_state_hash = self.driver.state_hash();
        let final_chain_hash = self.driver.chain_hash();
        let tape = self.export_tape()?;

        Ok(ResimulateReport {
            edited_tick_index: tick_index,
            total_ticks: total,
            final_state_hash,
            final_chain_hash,
            tape,
        })
    }

    /// Export a canonical RLE [`Tape`] whose `final_chain_hash` matches headless `verify_replay`.
    pub fn export_tape(&self) -> Result<Tape, DeterminismError> {
        let mut builder = TapeBuilder::new(
            self.tick_rate_hz,
            BAKED_INPUT_BYTE_WIDTH,
            self.base_world.header.world_seed,
            self.map_hash,
        )?;
        for &inp in &self.inputs {
            let frame = baked_input_to_le_bytes(inp);
            builder.push_frame(&frame)?;
        }
        // Compute exact final chain_hash if cursor isn't currently at total_ticks.
        let final_chain_hash = if self.driver.tick_count() == self.total_ticks() {
            self.driver.chain_hash()
        } else {
            let mut drv = SimDriver::new(self.base_world, BakedInput::default())?;
            for &inp in &self.inputs {
                drv.set_input(inp);
                drv.try_tick()?;
            }
            drv.chain_hash()
        };
        Ok(builder.finish(final_chain_hash))
    }
}

// ---------------------------------------------------------------------------
// replay_bisect State Diff view (WorldDiff for BakedWorld)
// ---------------------------------------------------------------------------

impl WorldDiff for BakedWorld {
    fn diff_fields(&self, other: &Self) -> Vec<FieldDiff> {
        let mut out = Vec::new();
        diff_sim_header(&self.header, &other.header, &mut out);
        if self.entity_count != other.entity_count {
            out.push(FieldDiff {
                system: "world",
                field: "entity_count",
                expected: self.entity_count.to_string(),
                actual: other.entity_count.to_string(),
            });
        }
        if self.active_count != other.active_count {
            out.push(FieldDiff {
                system: "world",
                field: "active_count",
                expected: self.active_count.to_string(),
                actual: other.active_count.to_string(),
            });
        }

        let mut left_iter = self.entities.iter();
        let mut right_iter = other.entities.iter();
        loop {
            match (left_iter.next(), right_iter.next()) {
                (Some((lh, le)), Some((rh, re))) => {
                    if lh != rh {
                        out.push(FieldDiff {
                            system: "entities",
                            field: "handle",
                            expected: format!("{}:{}", lh.index, lh.generation),
                            actual: format!("{}:{}", rh.index, rh.generation),
                        });
                    }
                    if le.pos_x != re.pos_x {
                        out.push(FieldDiff {
                            system: "transform",
                            field: "pos_x",
                            expected: le.pos_x.to_string(),
                            actual: re.pos_x.to_string(),
                        });
                    }
                    if le.pos_y != re.pos_y {
                        out.push(FieldDiff {
                            system: "transform",
                            field: "pos_y",
                            expected: le.pos_y.to_string(),
                            actual: re.pos_y.to_string(),
                        });
                    }
                    if le.pos_z != re.pos_z {
                        out.push(FieldDiff {
                            system: "transform",
                            field: "pos_z",
                            expected: le.pos_z.to_string(),
                            actual: re.pos_z.to_string(),
                        });
                    }
                    if le.yaw_bam != re.yaw_bam {
                        out.push(FieldDiff {
                            system: "transform",
                            field: "yaw_bam",
                            expected: le.yaw_bam.to_string(),
                            actual: re.yaw_bam.to_string(),
                        });
                    }
                    if le.scale_x != re.scale_x {
                        out.push(FieldDiff {
                            system: "transform",
                            field: "scale_x",
                            expected: le.scale_x.to_string(),
                            actual: re.scale_x.to_string(),
                        });
                    }
                    if le.scale_y != re.scale_y {
                        out.push(FieldDiff {
                            system: "transform",
                            field: "scale_y",
                            expected: le.scale_y.to_string(),
                            actual: re.scale_y.to_string(),
                        });
                    }
                    if le.scale_z != re.scale_z {
                        out.push(FieldDiff {
                            system: "transform",
                            field: "scale_z",
                            expected: le.scale_z.to_string(),
                            actual: re.scale_z.to_string(),
                        });
                    }
                    if le.collider_half_extents != re.collider_half_extents {
                        out.push(FieldDiff {
                            system: "collider",
                            field: "half_extents",
                            expected: format!("{:?}", le.collider_half_extents),
                            actual: format!("{:?}", re.collider_half_extents),
                        });
                    }
                    if le.id_hash != re.id_hash {
                        out.push(FieldDiff {
                            system: "entity",
                            field: "id_hash",
                            expected: hex_encode_32(&le.id_hash),
                            actual: hex_encode_32(&re.id_hash),
                        });
                    }
                    if le.mesh_hash != re.mesh_hash {
                        out.push(FieldDiff {
                            system: "mesh",
                            field: "mesh_hash",
                            expected: hex_encode_32(&le.mesh_hash),
                            actual: hex_encode_32(&re.mesh_hash),
                        });
                    }
                    if le.script_hash != re.script_hash {
                        out.push(FieldDiff {
                            system: "script",
                            field: "script_hash",
                            expected: hex_encode_32(&le.script_hash),
                            actual: hex_encode_32(&re.script_hash),
                        });
                    }
                    if le.flags != re.flags {
                        out.push(FieldDiff {
                            system: "entity",
                            field: "flags",
                            expected: le.flags.to_string(),
                            actual: re.flags.to_string(),
                        });
                    }
                }
                (Some((lh, _)), None) => {
                    out.push(FieldDiff {
                        system: "entities",
                        field: "presence",
                        expected: format!("present({}:{})", lh.index, lh.generation),
                        actual: "missing".to_string(),
                    });
                }
                (None, Some((rh, _))) => {
                    out.push(FieldDiff {
                        system: "entities",
                        field: "presence",
                        expected: "missing".to_string(),
                        actual: format!("present({}:{})", rh.index, rh.generation),
                    });
                }
                (None, None) => break,
            }
        }
        out
    }
}

/// Serializable field diff entry for the `owo ui engine` State Diff panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BisectFieldDiff {
    pub system: String,
    pub field: String,
    pub expected: String,
    pub actual: String,
}

/// Structured `replay_bisect` State Diff view shared between Rust core and `owo ui engine`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BisectDiffView {
    pub total_ticks: u64,
    pub probes: u32,
    pub max_probes: u32,
    pub diverged: bool,
    pub divergent_tick: Option<u64>,
    pub expected_state_hash: Option<String>,
    pub actual_state_hash: Option<String>,
    pub expected_chain_hash: Option<String>,
    pub actual_chain_hash: Option<String>,
    pub diffs: Vec<BisectFieldDiff>,
}

impl BisectDiffView {
    /// Convert a [`BisectReport`] from `owo-engine-sim` into a UI-ready State Diff view.
    #[must_use]
    pub fn from_report(report: &BisectReport) -> Self {
        let max_probes = ceil_log2(report.total_ticks).saturating_add(1);
        match &report.outcome {
            BisectOutcome::NoDivergence => Self {
                total_ticks: report.total_ticks,
                probes: report.probes,
                max_probes,
                diverged: false,
                divergent_tick: None,
                expected_state_hash: None,
                actual_state_hash: None,
                expected_chain_hash: None,
                actual_chain_hash: None,
                diffs: Vec::new(),
            },
            BisectOutcome::Diverged(detail) => Self {
                total_ticks: report.total_ticks,
                probes: report.probes,
                max_probes,
                diverged: true,
                divergent_tick: Some(detail.tick),
                expected_state_hash: Some(hex_encode_32(&detail.expected_state_hash)),
                actual_state_hash: Some(hex_encode_32(&detail.actual_state_hash)),
                expected_chain_hash: Some(hex_encode_32(&detail.expected_chain_hash)),
                actual_chain_hash: Some(hex_encode_32(&detail.actual_chain_hash)),
                diffs: detail
                    .diffs
                    .iter()
                    .map(|d| BisectFieldDiff {
                        system: d.system.to_string(),
                        field: d.field.to_string(),
                        expected: d.expected.clone(),
                        actual: d.actual.clone(),
                    })
                    .collect(),
            },
        }
    }
}

/// Run `O(log N)` `replay_bisect` on a baked scene [`Tape`] and return a [`BisectDiffView`].
pub fn run_baked_replay_bisect<F>(
    base_world: BakedWorld,
    tape: &Tape,
    candidate_post_step: F,
) -> Result<BisectDiffView, DeterminismError>
where
    F: FnMut(u64, &mut BakedWorld),
{
    let report = replay_bisect(
        tape,
        move |_seed, _map_hash| base_world,
        baked_input_from_le_bytes,
        candidate_post_step,
    )?;
    Ok(BisectDiffView::from_report(&report))
}

// ---------------------------------------------------------------------------
// Pillar 5 Micro-Approval Card UI state machine
// ---------------------------------------------------------------------------

/// Privileged Tier-3 engine actions that always require `prompt-user` Micro-Approval Cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAction {
    BaselineUpdate,
    BuildPublishWasm,
    ConfigWrite,
}

impl ApprovalAction {
    /// Parse an action string fail-closed; only the 3 Pillar 5 Tier-3 actions are accepted.
    pub fn parse(raw: &str) -> Result<Self, DeterminismError> {
        match raw {
            "baseline_update" => Ok(Self::BaselineUpdate),
            "build_publish_wasm" => Ok(Self::BuildPublishWasm),
            "config_write" => Ok(Self::ConfigWrite),
            other => Err(DeterminismError::InvalidApprovalAction {
                action: other.to_string(),
            }),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BaselineUpdate => "baseline_update",
            Self::BuildPublishWasm => "build_publish_wasm",
            Self::ConfigWrite => "config_write",
        }
    }

    #[must_use]
    pub const fn is_danger(self) -> bool {
        matches!(self, Self::ConfigWrite)
    }
}

/// Lifecycle status of a Pillar 5 Micro-Approval Card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalCardStatus {
    Pending,
    Approved,
    Denied,
    Consumed,
}

/// Single-use Pillar 5 Micro-Approval Card staged for human confirmation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MicroApprovalCard {
    pub approval_id: String,
    pub action: ApprovalAction,
    pub scope: String,
    pub summary: String,
    pub diff_lines: Vec<String>,
    pub args_digest: String,
    pub danger: bool,
    pub status: ApprovalCardStatus,
}

/// Bounded Pillar 5 Micro-Approval Card queue enforcing single-use state transitions.
#[derive(Clone, Debug, Default)]
pub struct MicroApprovalQueue {
    next_seq: u64,
    cards: BTreeMap<String, MicroApprovalCard>,
    order: VecDeque<String>,
}

impl MicroApprovalQueue {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stage a new `Pending` Micro-Approval Card bound to `(action, args_canonical)`.
    pub fn stage(
        &mut self,
        action: ApprovalAction,
        summary: impl Into<String>,
        diff_lines: Vec<String>,
        args_canonical: &str,
    ) -> MicroApprovalCard {
        self.next_seq = self.next_seq.saturating_add(1);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"owo-engine-editor-ir/approval/v1");
        hasher.update(action.as_str().as_bytes());
        hasher.update(&[0u8]);
        hasher.update(args_canonical.as_bytes());
        let digest = hex_encode_32(hasher.finalize().as_bytes());
        let approval_id = format!("apr_{:016x}{}", self.next_seq, &digest[..16]);

        let card = MicroApprovalCard {
            approval_id: approval_id.clone(),
            action,
            scope: format!("services.engine.{}", action.as_str()),
            summary: summary.into(),
            diff_lines,
            args_digest: digest,
            danger: action.is_danger(),
            status: ApprovalCardStatus::Pending,
        };

        self.cards.insert(approval_id.clone(), card.clone());
        self.order.push_back(approval_id);
        while self.order.len() > MAX_APPROVAL_CARDS {
            if let Some(oldest) = self.order.pop_front() {
                self.cards.remove(&oldest);
            }
        }
        card
    }

    /// Human clicks Approve on a `Pending` card (`Pending -> Approved`).
    pub fn approve(&mut self, approval_id: &str) -> Result<MicroApprovalCard, DeterminismError> {
        let card =
            self.cards
                .get_mut(approval_id)
                .ok_or_else(|| DeterminismError::ApprovalNotFound {
                    approval_id: approval_id.to_string(),
                })?;
        if card.status != ApprovalCardStatus::Pending {
            return Err(DeterminismError::InvalidApprovalTransition {
                approval_id: approval_id.to_string(),
                from: card.status,
                to: "approved",
            });
        }
        card.status = ApprovalCardStatus::Approved;
        Ok(card.clone())
    }

    /// Human clicks Deny on a `Pending` card (`Pending -> Denied`).
    pub fn deny(&mut self, approval_id: &str) -> Result<MicroApprovalCard, DeterminismError> {
        let card =
            self.cards
                .get_mut(approval_id)
                .ok_or_else(|| DeterminismError::ApprovalNotFound {
                    approval_id: approval_id.to_string(),
                })?;
        if card.status != ApprovalCardStatus::Pending {
            return Err(DeterminismError::InvalidApprovalTransition {
                approval_id: approval_id.to_string(),
                from: card.status,
                to: "denied",
            });
        }
        card.status = ApprovalCardStatus::Denied;
        Ok(card.clone())
    }

    /// Consume an `Approved` single-use card for `expected_action` (`Approved -> Consumed`).
    pub fn consume(
        &mut self,
        approval_id: &str,
        expected_action: ApprovalAction,
    ) -> Result<MicroApprovalCard, DeterminismError> {
        let card =
            self.cards
                .get_mut(approval_id)
                .ok_or_else(|| DeterminismError::ApprovalNotFound {
                    approval_id: approval_id.to_string(),
                })?;
        if card.action != expected_action {
            return Err(DeterminismError::ApprovalActionMismatch {
                expected: expected_action,
                actual: card.action,
            });
        }
        if card.status != ApprovalCardStatus::Approved {
            return Err(DeterminismError::InvalidApprovalTransition {
                approval_id: approval_id.to_string(),
                from: card.status,
                to: "consumed",
            });
        }
        card.status = ApprovalCardStatus::Consumed;
        Ok(card.clone())
    }

    #[must_use]
    pub fn get(&self, approval_id: &str) -> Option<&MicroApprovalCard> {
        self.cards.get(approval_id)
    }

    #[must_use]
    pub fn cards_in_order(&self) -> Vec<&MicroApprovalCard> {
        self.order
            .iter()
            .filter_map(|id| self.cards.get(id))
            .collect()
    }

    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.cards
            .values()
            .filter(|c| c.status == ApprovalCardStatus::Pending)
            .count()
    }
}
