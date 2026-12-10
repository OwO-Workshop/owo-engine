//! Live watchable agent driving bridge wired to `owo_engine_play_*` (`CTRL-04`) canonical
//! 8-byte [`InputSnapshot`] frames, bounded [`SnapshotRing`] rewind, metadata-only `<= 4 KiB`
//! tick telemetry, and `#tape=` ghost export (`GAME-05`).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use owo_engine_math::{Angle, FxQuat, WorldCoord, WorldVec3};
use owo_engine_sim::{
    InputSnapshot, SnapshotRing, StaticBvh, Tape, TapeBuilder, encode_tape_fragment, hex_encode_32,
};

use crate::ghost::{GhostRaceError, SXS_TAPE_TICK_RATE_HZ};
use crate::sandbox::{
    SandboxCheckpoint, SandboxMode, SxsPreset, SxsRewindMeta, SxsSandboxSession, SxsSandboxWorld,
};
use crate::sim::{DEFAULT_SPAWN_Y, SXS_TAPE_FRAME_BYTES, SxsInput};

/// `InputSnapshot::buttons` bit `0`: engage rear handbrake.
pub const PLAY_BTN_HANDBRAKE: u32 = 1 << 0;
/// `InputSnapshot::buttons` bit `1`: treat negative `move_z` as reverse throttle instead of brake.
pub const PLAY_BTN_REVERSE: u32 = 1 << 1;

/// Maximum byte size of a watchable metadata-only `engine.play.tick` summary (`4 KiB`).
pub const MAX_WATCH_EVENT_BYTES: usize = 4_096;

/// Convert a canonical 8-byte `owo_engine_play_act` [`InputSnapshot`] into a bounded [`SxsInput`].
///
/// - `move_x` (`-32767..=32767`) -> `steer` (`-1000..=1000`)
/// - `move_z >= 0` -> `throttle` (`0..=1000`), `brake = 0`
/// - `move_z < 0`: if [`PLAY_BTN_REVERSE`] is set -> negative `throttle`, else `brake` (`0..=1000`)
/// - [`PLAY_BTN_HANDBRAKE`] -> `handbrake = 1`
#[must_use]
pub fn sxs_input_from_play_snapshot(snap: InputSnapshot) -> SxsInput {
    let steer = scale_axis_to_milli(snap.move_x);
    let z_milli = scale_axis_to_milli(snap.move_z);
    let (throttle, brake) = if z_milli >= 0 || (snap.buttons & PLAY_BTN_REVERSE) != 0 {
        (z_milli, 0)
    } else {
        (0, z_milli.saturating_neg())
    };
    let handbrake = u8::from((snap.buttons & PLAY_BTN_HANDBRAKE) != 0);
    SxsInput {
        throttle,
        brake,
        steer,
        handbrake,
        input_ref_yaw: Angle::ZERO,
    }
}

/// Convert a bounded [`SxsInput`] into a canonical 8-byte `owo_engine_play_*` [`InputSnapshot`].
#[must_use]
pub fn sxs_input_to_play_snapshot(input: SxsInput) -> InputSnapshot {
    let mut buttons = 0u32;
    if input.handbrake != 0 {
        buttons |= PLAY_BTN_HANDBRAKE;
    }
    let move_x = scale_milli_to_axis(input.steer);
    let move_z = if input.brake > 0 {
        scale_milli_to_axis(input.brake.clamp(0, 1_000).saturating_neg())
    } else if input.throttle < 0 {
        buttons |= PLAY_BTN_REVERSE;
        scale_milli_to_axis(input.throttle)
    } else {
        scale_milli_to_axis(input.throttle)
    };
    InputSnapshot::new(buttons, move_x, move_z)
}

#[inline]
fn scale_axis_to_milli(axis: i16) -> i16 {
    let clamped = i32::from(axis).clamp(-32_767, 32_767);
    let scaled = (clamped * 1_000) / 32_767;
    i16::try_from(scaled.clamp(-1_000, 1_000)).unwrap_or(0)
}

#[inline]
fn scale_milli_to_axis(milli: i16) -> i16 {
    let clamped = i32::from(milli).clamp(-1_000, 1_000);
    let scaled = (clamped * 32_767) / 1_000;
    i16::try_from(scaled.clamp(-32_767, 32_767)).unwrap_or(0)
}

/// Bounded (`<= 4 KiB`) metadata-only live watchable event emitted per `play_act` / `play_rewind`
/// for `owo ui engine` mirroring (`EDIT-03` / `CTRL-04`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SxsPlayEventSummary {
    pub tick: u64,
    pub state_hash_hex: String,
    pub chain_hash_hex: String,
    pub pos_x_m: i64,
    pub pos_z_m: i64,
    pub speed_mm_s: i32,
    pub biome: u8,
    pub checkpoint_index: u16,
    pub lap_count: u16,
    pub score: i32,
}

impl SxsPlayEventSummary {
    /// Serialize into a compact JSON string guaranteed `<= MAX_WATCH_EVENT_BYTES`.
    pub fn to_compact_json(&self) -> String {
        format!(
            "{{\"topic\":\"engine.play.tick\",\"tick\":{},\"state_hash\":\"{}\",\"chain_hash\":\"{}\",\"pos_x_m\":{},\"pos_z_m\":{},\"speed_mm_s\":{},\"biome\":{},\"checkpoint\":{},\"lap\":{},\"score\":{}}}",
            self.tick,
            self.state_hash_hex,
            self.chain_hash_hex,
            self.pos_x_m,
            self.pos_z_m,
            self.speed_mm_s,
            self.biome,
            self.checkpoint_index,
            self.lap_count,
            self.score
        )
    }
}

/// Live watchable agent play bridge wrapping [`SxsSandboxSession`], a bounded
/// [`SnapshotRing<SxsSandboxWorld>`] for `play_rewind`, and `#tape=` ghost export.
pub struct SxsPlaySessionBridge {
    seed: u64,
    map_hash: [u8; 32],
    session: SxsSandboxSession,
    snapshots: SnapshotRing<SxsSandboxWorld>,
    rewind_meta: BTreeMap<u64, SxsRewindMeta>,
    history: Vec<SxsInput>,
    events: VecDeque<SxsPlayEventSummary>,
    event_capacity: usize,
}

impl SxsPlaySessionBridge {
    /// Start a new live watchable agent play session over `games/sxs-sandbox/`.
    pub fn start(
        seed: u64,
        map_hash: [u8; 32],
        preset: SxsPreset,
        checkpoints: Vec<SandboxCheckpoint>,
        mode: SandboxMode,
        snapshot_capacity: usize,
        initial_bvh: Arc<StaticBvh>,
    ) -> Result<Self, GhostRaceError> {
        let mut session = SxsSandboxSession::with_spawn_and_checkpoints(
            seed,
            map_hash,
            WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::ZERO),
            FxQuat::IDENTITY,
            preset,
            checkpoints,
            initial_bvh,
        )?;
        session.set_mode(mode);

        let cap = snapshot_capacity.clamp(1, 4_096);
        let mut snapshots = SnapshotRing::try_new(cap)
            .map_err(|e| GhostRaceError::Sandbox(crate::sandbox::SxsSandboxError::Sim(e)))?;
        snapshots
            .push(session.driver().snapshot())
            .map_err(|e| GhostRaceError::Sandbox(crate::sandbox::SxsSandboxError::Sim(e)))?;

        let mut rewind_meta = BTreeMap::new();
        rewind_meta.insert(0, session.capture_rewind_meta());

        let mut bridge = Self {
            seed,
            map_hash,
            session,
            snapshots,
            rewind_meta,
            history: Vec::new(),
            events: VecDeque::with_capacity(cap.min(256)),
            event_capacity: cap,
        };
        bridge.record_event();
        Ok(bridge)
    }

    /// Advance `ticks` deterministic steps driven by a canonical `owo_engine_play_act`
    /// [`InputSnapshot`], pushing each tick into the rewind [`SnapshotRing`] and emitting a
    /// bounded (`<= 4 KiB`) watchable [`SxsPlayEventSummary`].
    pub fn play_act(
        &mut self,
        snap: InputSnapshot,
        ticks: u64,
        bvh: Arc<StaticBvh>,
    ) -> Result<SxsPlayEventSummary, GhostRaceError> {
        let sxs_input = sxs_input_from_play_snapshot(snap);
        for _ in 0..ticks {
            let _ = self.session.step_tick(sxs_input, Arc::clone(&bvh))?;
            self.history.push(sxs_input);
            let snapshot = self.session.driver().snapshot();
            let tick = snapshot.tick;
            self.snapshots
                .push(snapshot)
                .map_err(|e| GhostRaceError::Sandbox(crate::sandbox::SxsSandboxError::Sim(e)))?;
            self.rewind_meta
                .insert(tick, self.session.capture_rewind_meta());
            if let Some(oldest) = self.snapshots.oldest() {
                let min_tick = oldest.tick;
                self.rewind_meta.retain(|&k, _| k >= min_tick);
            }
        }
        Ok(self.record_event())
    }

    /// Rewind to `target_tick` using the bounded [`SnapshotRing`] (`owo_engine_play_rewind`),
    /// restoring paired session metadata (`SxsConfig`, `pending_mode`, `pending_checkpoint_event`)
    /// and truncating recorded history so subsequent `play_act` calls branch cleanly.
    pub fn play_rewind(&mut self, target_tick: u64) -> Result<SxsPlayEventSummary, GhostRaceError> {
        let snap = *self.snapshots.get_tick(target_tick).ok_or_else(|| {
            GhostRaceError::Tape(owo_engine_sim::TapeError::TickCountMismatch {
                declared: target_tick,
                decoded: self.session.driver().tick_count(),
            })
        })?;
        let meta = self.rewind_meta.get(&target_tick).cloned().ok_or_else(|| {
            GhostRaceError::Tape(owo_engine_sim::TapeError::TickCountMismatch {
                declared: target_tick,
                decoded: self.session.driver().tick_count(),
            })
        })?;
        self.session.restore_snapshot_with_meta(&snap, &meta)?;
        let _ = self.snapshots.truncate_after(target_tick);
        self.rewind_meta.retain(|&k, _| k <= target_tick);
        let keep = usize::try_from(target_tick).unwrap_or(self.history.len());
        self.history.truncate(keep);
        Ok(self.record_event())
    }

    /// Observe current committed state summary (`owo_engine_play_observe`).
    pub fn observe(&self) -> SxsPlayEventSummary {
        let w = self.session.world();
        let pos = w.sxs.chassis.position();
        SxsPlayEventSummary {
            tick: self.session.driver().tick_count(),
            state_hash_hex: hex_encode_32(&self.session.driver().state_hash()),
            chain_hash_hex: hex_encode_32(&self.session.driver().chain_hash()),
            pos_x_m: pos.x.to_bits() >> 16,
            pos_z_m: pos.z.to_bits() >> 16,
            speed_mm_s: self.session.hud().speed_mm_per_sec(),
            biome: w.sandbox.active_biome,
            checkpoint_index: w.sandbox.checkpoint_index,
            lap_count: w.sandbox.lap_count,
            score: w.sandbox.total_score(),
        }
    }

    /// Export the live agent's played run as a deterministic SxS [`Tape`].
    pub fn export_ghost_tape(&self) -> Result<Tape, GhostRaceError> {
        let frame_bytes = u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12);
        let mut builder =
            TapeBuilder::new(SXS_TAPE_TICK_RATE_HZ, frame_bytes, self.seed, self.map_hash)?;
        for &inp in &self.history {
            builder.push_frame(&inp.to_le_bytes())?;
        }
        Ok(builder.finish(self.session.driver().chain_hash()))
    }

    /// Export the live agent's played run as a shareable `#tape=<base64url>` URL fragment.
    pub fn export_ghost_tape_fragment(&self) -> Result<String, GhostRaceError> {
        let tape = self.export_ghost_tape()?;
        Ok(encode_tape_fragment(&tape)?)
    }

    /// Read-only access to the underlying [`SxsSandboxSession`].
    #[inline]
    pub const fn session(&self) -> &SxsSandboxSession {
        &self.session
    }

    /// Read-only iterator over bounded watchable [`SxsPlayEventSummary`] frames.
    #[inline]
    pub fn watch_events(&self) -> &VecDeque<SxsPlayEventSummary> {
        &self.events
    }

    fn record_event(&mut self) -> SxsPlayEventSummary {
        let summary = self.observe();
        if self.events.len() >= self.event_capacity {
            let _ = self.events.pop_front();
        }
        self.events.push_back(summary.clone());
        summary
    }
}
