//! Trackmania-style `#tape=` ghost racing, lockstep synchronization, and fail-closed
//! ghost stream recovery (`GAME-05`).
//!
//! - Records player or autonomous bot [`SxsInput`] frames into compact RLE [`Tape`]s and
//!   URL-safe `#tape=<base64url>` fragments.
//! - Spawns a synchronized ghost [`SxsSandboxSession`] from a shared `#tape=` URL across
//!   both native and `wasm32-unknown-unknown` builds.
//! - Computes pure zero-float Trackmania-style lead/lag telemetry (`delta_z_mm`,
//!   `delta_split_ticks`, `delta_checkpoints`) without ever panicking on corrupt `#tape=`
//!   URLs or disconnected/truncated ghost streams.

use core::fmt;
use std::sync::Arc;

use owo_engine_math::{FxQuat, WorldCoord, WorldVec3};
use owo_engine_sim::{
    StaticBvh, Tape, TapeBuilder, TapeError, TapeLimits, decode_tape_fragment_with_limits,
    encode_tape_fragment,
};

use crate::articulation::SxsArticulation;
use crate::sandbox::{
    SandboxCheckpoint, SandboxMode, SxsPreset, SxsSandboxError, SxsSandboxSession,
    SxsSandboxTickReport, SxsSandboxWorld,
};
use crate::sim::{DEFAULT_SPAWN_Y, SXS_TAPE_FRAME_BYTES, SxsInput};

/// Canonical fixed simulation tick rate for SxS `.tape` recordings (`60 Hz`).
pub const SXS_TAPE_TICK_RATE_HZ: u16 = 60;

/// Extra byte allowance for URL prefix (`https://.../#tape=`) beyond the encoded tape limit.
const MAX_URL_PREFIX_OVERHEAD_BYTES: usize = 1024;

/// Maximum ticks accepted when spawning an untrusted `#tape=` ghost in memory.
pub const MAX_GHOST_TAPE_TICKS: u64 = 100_000;

/// Errors returned by `#tape=` ghost racing operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GhostRaceError {
    /// Fragment or URL contained an ASCII control character (including NUL, CR, LF).
    ControlChar,
    /// Fragment or URL exceeded the bounded maximum byte length.
    Oversized { len: usize, max: usize },
    /// Underlying `.tape` codec error.
    Tape(TapeError),
    /// Frame width in the `#tape=` header did not match [`SXS_TAPE_FRAME_BYTES`].
    InputWidthMismatch { found: u16, expected: u16 },
    /// Tick rate in the `#tape=` header did not match [`SXS_TAPE_TICK_RATE_HZ`].
    TickRateMismatch { found: u16, expected: u16 },
    /// Underlying SxS sandbox simulation/script error.
    Sandbox(SxsSandboxError),
}

impl fmt::Display for GhostRaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControlChar => write!(f, "ghost #tape= fragment contains ASCII control char"),
            Self::Oversized { len, max } => {
                write!(f, "ghost #tape= fragment length {len} exceeds max {max}")
            }
            Self::Tape(e) => write!(f, "ghost tape error: {e}"),
            Self::InputWidthMismatch { found, expected } => {
                write!(
                    f,
                    "ghost tape input_bytes {found} does not match expected {expected}"
                )
            }
            Self::TickRateMismatch { found, expected } => {
                write!(
                    f,
                    "ghost tape tick_rate_hz {found} does not match expected {expected}"
                )
            }
            Self::Sandbox(e) => write!(f, "ghost sandbox error: {e}"),
        }
    }
}

impl core::error::Error for GhostRaceError {}

impl From<TapeError> for GhostRaceError {
    fn from(value: TapeError) -> Self {
        Self::Tape(value)
    }
}

impl From<SxsSandboxError> for GhostRaceError {
    fn from(value: SxsSandboxError) -> Self {
        Self::Sandbox(value)
    }
}

/// Lifecycle state of the synchronized `#tape=` ghost racer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GhostStreamState {
    /// No ghost loaded; solo interactive or bot play.
    #[default]
    Inactive,
    /// Valid ghost `#tape=` loaded and advancing in lockstep with the player.
    Syncing,
    /// Ghost completed its recorded tape and holds its final pose.
    Finished,
    /// Ghost stream disconnected mid-run; player continues undisturbed while ghost holds last pose.
    Disconnected,
    /// Untrusted `#tape=` URL was malformed/corrupt; fell back gracefully to solo play.
    InvalidTape,
}

/// Pure zero-float Trackmania-style synchronization delta between player and ghost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GhostSyncDelta {
    /// Player tick count.
    pub player_tick: u64,
    /// Ghost tick count.
    pub ghost_tick: u64,
    /// Signed longitudinal Z lead/lag in millimeters (`player.z - ghost.z`; positive = player ahead along `+Z`).
    pub delta_z_mm: i32,
    /// Signed checkpoint count delta (`player.checkpoints_crossed - ghost.checkpoints_crossed`).
    pub delta_checkpoints: i32,
    /// Signed split time delta in ticks (`player.last_split_ticks - ghost.last_split_ticks`;
    /// negative = player faster than ghost).
    pub delta_split_ticks: i32,
    /// Whether the ghost's committed `chain_hash` matched `tape.header().expected_chain_hash`
    /// upon completing the tape.
    pub ghost_chain_verified: bool,
}

/// Pure zero-float synchronization delta calculation between committed player and ghost worlds.
pub fn compute_ghost_sync_delta(
    player: &SxsSandboxWorld,
    ghost: &SxsSandboxWorld,
    ghost_chain_verified: bool,
) -> GhostSyncDelta {
    let pz_bits = player.sxs.chassis.position().z.to_bits();
    let gz_bits = ghost.sxs.chassis.position().z.to_bits();
    let dz_q16 = pz_bits.saturating_sub(gz_bits);
    let dz_mm_i64 = dz_q16.saturating_mul(1_000) >> 16;
    let delta_z_mm =
        i32::try_from(dz_mm_i64.clamp(i64::from(i32::MIN), i64::from(i32::MAX))).unwrap_or(0);

    let p_cp = i64::from(player.sandbox.checkpoints_crossed);
    let g_cp = i64::from(ghost.sandbox.checkpoints_crossed);
    let delta_checkpoints = i32::try_from(
        p_cp.saturating_sub(g_cp)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)),
    )
    .unwrap_or(0);

    let p_split = i64::from(player.sandbox.last_split_ticks);
    let g_split = i64::from(ghost.sandbox.last_split_ticks);
    let delta_split_ticks = i32::try_from(
        p_split
            .saturating_sub(g_split)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)),
    )
    .unwrap_or(0);

    GhostSyncDelta {
        player_tick: player.sxs.header.tick_count,
        ghost_tick: ghost.sxs.header.tick_count,
        delta_z_mm,
        delta_checkpoints,
        delta_split_ticks,
        ghost_chain_verified,
    }
}

/// Fail-closed `#tape=` fragment decoder for SxS ghost tapes.
pub fn decode_sxs_ghost_fragment(fragment_or_url: &str) -> Result<Tape, GhostRaceError> {
    let limits = TapeLimits {
        max_ticks: MAX_GHOST_TAPE_TICKS,
        ..TapeLimits::default()
    };
    decode_sxs_ghost_fragment_with_limits(fragment_or_url, limits)
}

/// Fail-closed `#tape=` fragment decoder with explicit [`TapeLimits`].
pub fn decode_sxs_ghost_fragment_with_limits(
    fragment_or_url: &str,
    limits: TapeLimits,
) -> Result<Tape, GhostRaceError> {
    if fragment_or_url.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err(GhostRaceError::ControlChar);
    }
    let trimmed = fragment_or_url.trim();
    let max_b64_len = limits.max_encoded_bytes.div_ceil(3).saturating_mul(4);
    let max_len = max_b64_len.saturating_add(MAX_URL_PREFIX_OVERHEAD_BYTES);
    if trimmed.len() > max_len {
        return Err(GhostRaceError::Oversized {
            len: trimmed.len(),
            max: max_len,
        });
    }

    let tape = decode_tape_fragment_with_limits(trimmed, limits)?;
    let expected = u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12);
    if tape.header().input_bytes != expected {
        return Err(GhostRaceError::InputWidthMismatch {
            found: tape.header().input_bytes,
            expected,
        });
    }
    if tape.header().tick_rate_hz != SXS_TAPE_TICK_RATE_HZ {
        return Err(GhostRaceError::TickRateMismatch {
            found: tape.header().tick_rate_hz,
            expected: SXS_TAPE_TICK_RATE_HZ,
        });
    }
    Ok(tape)
}

/// Per-tick report returned by [`SxsGhostRaceSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsGhostTickReport {
    pub player: SxsSandboxTickReport,
    pub ghost_state: GhostStreamState,
    pub sync: GhostSyncDelta,
}

struct ActiveGhost {
    session: SxsSandboxSession,
    frames: Vec<SxsInput>,
    cursor: usize,
    expected_chain_hash: [u8; 32],
    verified: bool,
}

/// Trackmania-style `#tape=` ghost racing session pairing a live player (or autonomous bot)
/// [`SxsSandboxSession`] with an optional lockstep ghost [`SxsSandboxSession`] and an
/// incremental [`TapeBuilder`] for sharing `#tape=` URLs.
pub struct SxsGhostRaceSession {
    player: SxsSandboxSession,
    recorder: TapeBuilder,
    ghost: Option<ActiveGhost>,
    ghost_state: GhostStreamState,
    spawn_pos: WorldVec3,
    spawn_rot: FxQuat,
    script_source: String,
    mode: SandboxMode,
}

impl SxsGhostRaceSession {
    /// Start a new solo ghost-capable race session with `preset`.
    pub fn new(
        world_seed: u64,
        map_hash: [u8; 32],
        preset: SxsPreset,
        checkpoints: Vec<SandboxCheckpoint>,
        mode: SandboxMode,
        initial_bvh: Arc<StaticBvh>,
    ) -> Result<Self, GhostRaceError> {
        Self::with_script_and_spawn(
            world_seed,
            map_hash,
            WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::ZERO),
            FxQuat::IDENTITY,
            preset.rhai_source(),
            checkpoints,
            mode,
            initial_bvh,
        )
    }

    /// Start a new ghost-capable race session with an explicit Layer 3 Rhai script source and spawn.
    #[allow(clippy::too_many_arguments)]
    pub fn with_script_and_spawn(
        world_seed: u64,
        map_hash: [u8; 32],
        spawn_pos: WorldVec3,
        spawn_rot: FxQuat,
        script_source: &str,
        checkpoints: Vec<SandboxCheckpoint>,
        mode: SandboxMode,
        initial_bvh: Arc<StaticBvh>,
    ) -> Result<Self, GhostRaceError> {
        let mut player = SxsSandboxSession::with_script_source(
            world_seed,
            map_hash,
            spawn_pos,
            spawn_rot,
            script_source,
            checkpoints,
            initial_bvh,
        )?;
        player.set_mode(mode);

        let frame_bytes = u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12);
        let recorder = TapeBuilder::new(SXS_TAPE_TICK_RATE_HZ, frame_bytes, world_seed, map_hash)?;

        Ok(Self {
            player,
            recorder,
            ghost: None,
            ghost_state: GhostStreamState::Inactive,
            spawn_pos,
            spawn_rot,
            script_source: script_source.to_owned(),
            mode,
        })
    }

    /// Spawn a synchronized ghost racer from an untrusted `#tape=` URL or fragment.
    ///
    /// Fail-closed: if `fragment_or_url` is malformed, oversized, corrupt, or has the wrong
    /// frame width, sets [`GhostStreamState::InvalidTape`], leaves player state untouched,
    /// and returns `Err(GhostRaceError)`.
    pub fn spawn_ghost_from_fragment(
        &mut self,
        fragment_or_url: &str,
        initial_bvh: Arc<StaticBvh>,
    ) -> Result<u64, GhostRaceError> {
        let tape = match decode_sxs_ghost_fragment(fragment_or_url) {
            Ok(t) => t,
            Err(err) => {
                self.ghost = None;
                self.ghost_state = GhostStreamState::InvalidTape;
                return Err(err);
            }
        };

        let mut frames =
            Vec::with_capacity(usize::try_from(tape.header().total_ticks).unwrap_or(0));
        for raw in tape.iter_frames() {
            if raw.len() != SXS_TAPE_FRAME_BYTES {
                self.ghost = None;
                self.ghost_state = GhostStreamState::InvalidTape;
                return Err(GhostRaceError::Tape(TapeError::FrameLengthMismatch {
                    expected: SXS_TAPE_FRAME_BYTES,
                    actual: raw.len(),
                }));
            }
            let mut arr = [0u8; SXS_TAPE_FRAME_BYTES];
            arr.copy_from_slice(raw);
            frames.push(SxsInput::from_le_bytes(arr));
        }

        let header = tape.header();
        let mut ghost_session = SxsSandboxSession::with_script_source(
            header.world_seed,
            header.map_hash,
            self.spawn_pos,
            self.spawn_rot,
            &self.script_source,
            self.player.checkpoints().to_vec(),
            initial_bvh,
        )?;
        ghost_session.set_mode(self.mode);

        let total_ticks = header.total_ticks;
        let expected_chain_hash = header.expected_chain_hash;
        let verified =
            total_ticks == 0 && ghost_session.driver().chain_hash() == expected_chain_hash;
        let state = if total_ticks == 0 {
            GhostStreamState::Finished
        } else {
            GhostStreamState::Syncing
        };

        self.ghost = Some(ActiveGhost {
            session: ghost_session,
            frames,
            cursor: 0,
            expected_chain_hash,
            verified,
        });
        self.ghost_state = state;
        Ok(total_ticks)
    }

    /// Simulate or handle a mid-run ghost stream disconnection gracefully (zero crash,
    /// player continues undisturbed while ghost holds its last committed pose).
    pub fn disconnect_ghost_stream(&mut self) {
        if let Some(g) = &mut self.ghost {
            g.frames.truncate(g.cursor);
            if self.ghost_state == GhostStreamState::Syncing {
                self.ghost_state = GhostStreamState::Disconnected;
            }
        }
    }

    /// Advance both player (with `input`) and synchronized ghost (if active) by one fixed tick.
    pub fn step_tick(
        &mut self,
        input: SxsInput,
        bvh: Arc<StaticBvh>,
    ) -> Result<SxsGhostTickReport, GhostRaceError> {
        let player_report = self.player.step_tick(input, Arc::clone(&bvh))?;
        self.recorder.push_frame(&input.to_le_bytes())?;
        self.step_ghost_lockstep(bvh)?;
        Ok(SxsGhostTickReport {
            player: player_report,
            ghost_state: self.ghost_state,
            sync: self.sync_delta(),
        })
    }

    /// Advance the player using its Layer 3 autonomous bot script (`driver_bot.rhai`) and
    /// advance the synchronized ghost (if active) by one fixed tick.
    pub fn step_bot_tick(
        &mut self,
        bvh: Arc<StaticBvh>,
    ) -> Result<(SxsGhostTickReport, SxsInput), GhostRaceError> {
        let (player_report, bot_input) = self.player.step_bot_tick(Arc::clone(&bvh))?;
        self.recorder.push_frame(&bot_input.to_le_bytes())?;
        self.step_ghost_lockstep(bvh)?;
        Ok((
            SxsGhostTickReport {
                player: player_report,
                ghost_state: self.ghost_state,
                sync: self.sync_delta(),
            },
            bot_input,
        ))
    }

    fn step_ghost_lockstep(&mut self, bvh: Arc<StaticBvh>) -> Result<(), GhostRaceError> {
        let Some(g) = &mut self.ghost else {
            return Ok(());
        };
        if self.ghost_state != GhostStreamState::Syncing {
            return Ok(());
        }
        if g.cursor < g.frames.len() {
            let ghost_input = g.frames[g.cursor];
            g.cursor += 1;
            let _ = g.session.step_tick(ghost_input, bvh)?;
            if g.cursor >= g.frames.len() {
                g.verified = g.session.driver().chain_hash() == g.expected_chain_hash;
                self.ghost_state = GhostStreamState::Finished;
            }
        } else {
            self.ghost_state = GhostStreamState::Disconnected;
        }
        Ok(())
    }

    /// Export the recorded player run as a deterministic [`Tape`] stamped with the committed `chain_hash`.
    pub fn export_player_tape(&self) -> Tape {
        self.recorder
            .clone()
            .finish(self.player.driver().chain_hash())
    }

    /// Export the recorded player run as a shareable `#tape=<base64url>` URL fragment.
    pub fn export_player_tape_fragment(&self) -> Result<String, GhostRaceError> {
        let tape = self.export_player_tape();
        Ok(encode_tape_fragment(&tape)?)
    }

    /// Current ghost stream lifecycle state.
    #[inline]
    pub const fn ghost_state(&self) -> GhostStreamState {
        self.ghost_state
    }

    /// Read-only access to the player [`SxsSandboxSession`].
    #[inline]
    pub const fn player(&self) -> &SxsSandboxSession {
        &self.player
    }

    /// Mutable access to the player [`SxsSandboxSession`] for preset, mode, script hot-reload,
    /// and rewind coordination.
    #[inline]
    pub const fn player_mut(&mut self) -> &mut SxsSandboxSession {
        &mut self.player
    }

    /// Read-only access to the synchronized ghost [`SxsSandboxSession`], if spawned.
    #[inline]
    pub fn ghost(&self) -> Option<&SxsSandboxSession> {
        self.ghost.as_ref().map(|g| &g.session)
    }

    /// Derive read-only [`SxsArticulation`] for the ghost vehicle (for `RNDR-02` ghost rendering).
    pub fn ghost_articulation(&self) -> Option<SxsArticulation> {
        self.ghost
            .as_ref()
            .map(|g| SxsArticulation::derive(&g.session.world().sxs, g.session.config()))
    }

    /// Compute the current zero-float Trackmania-style [`GhostSyncDelta`].
    pub fn sync_delta(&self) -> GhostSyncDelta {
        match &self.ghost {
            Some(g) => compute_ghost_sync_delta(self.player.world(), g.session.world(), g.verified),
            None => GhostSyncDelta {
                player_tick: self.player.world().sxs.header.tick_count,
                ..GhostSyncDelta::default()
            },
        }
    }
}
