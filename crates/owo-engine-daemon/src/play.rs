//! First-class deterministic Agent Play Surface (`CTRL-04`).
//!
//! Drives canonical 8-byte `owo_engine_sim::InputSnapshot` frames (zero OS synthetic input)
//! through `SimDriver<CoreParityWorld>` with:
//! - Bounded `SnapshotRing` rewind & timeline branching.
//! - Bit-exact ghost `.tape` export compatible with `engine.replay_verify` and `wasm32` parity.
//! - Live `<= 4 KiB` metadata-only `engine.play.tick` event streaming for `owo ui engine` mirroring.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, mpsc};

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_sim::{
    CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ, CoreParityInput,
    CoreParityWorld, InputSnapshot, SimDriver, SnapshotRing, Tape, TapeBuilder,
    encode_tape_fragment, hex_decode_32, hex_encode_32,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::control::DaemonState;
use crate::engine_ops::{capture_viewport_artifact, resolve_scoped_artifact, write_artifact_bytes};
use crate::limits::{bytes_digest_hex, lock_unpoisoned, validate_event_payload};

/// Canonical `owo-ctl/v1` event topic for live play session mirroring in `owo ui engine`.
pub const PLAY_EVENT_TOPIC: &str = "engine.play.tick";

/// Maximum concurrent active play sessions held in daemon memory.
pub const MAX_PLAY_SESSIONS: usize = 16;

/// Maximum total ticks per play session (prevents unbounded history growth).
pub const MAX_SESSION_TICKS: u64 = 100_000;

/// Maximum ticks allowed in a single `play_act` call.
pub const MAX_ACT_TICKS: u64 = 10_000;

/// Maximum snapshot ring capacity per play session.
pub const MAX_SNAPSHOT_CAPACITY: usize = 4_096;

/// Maximum base64url inline `.tape` string length returned in `play_observe` responses.
const MAX_INLINE_TAPE_B64_BYTES: usize = 196_608;

/// Minimum allowed signed stick axis value (`-32767`, symmetric around `0`).
pub const MIN_AXIS_VALUE: i64 = -32_767;

/// Maximum allowed signed stick axis value (`32767`, symmetric around `0`).
pub const MAX_AXIS_VALUE: i64 = 32_767;

/// Converts a canonical [`InputSnapshot`] into the bit-identical 8-byte [`CoreParityInput`].
#[must_use]
pub const fn input_snapshot_to_core_parity(snap: InputSnapshot) -> CoreParityInput {
    CoreParityInput {
        buttons: snap.buttons,
        move_x: snap.move_x,
        move_y: snap.move_z,
    }
}

/// Encodes a canonical [`InputSnapshot`] into its exact 8-byte little-endian wire layout.
#[must_use]
pub fn encode_input_snapshot(snap: InputSnapshot) -> [u8; 8] {
    input_snapshot_to_core_parity(snap).to_le_bytes()
}

/// Parses and validates an [`InputSnapshot`] from `play_act` arguments (either top-level
/// `buttons`/`move_x`/`move_z` flags or an `input` JSON object, mutually exclusive).
pub fn parse_input_snapshot_args(args: &Map<String, Value>) -> Result<InputSnapshot, ErrorObject> {
    let has_direct =
        args.contains_key("buttons") || args.contains_key("move_x") || args.contains_key("move_z");
    if let Some(input_val) = args.get("input") {
        if has_direct {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "provide either `input` object or top-level `buttons`/`move_x`/`move_z`, not both",
            ));
        }
        let Some(obj) = input_val.as_object() else {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "argument `input` must be a JSON object",
            ));
        };
        for key in obj.keys() {
            if !matches!(key.as_str(), "buttons" | "move_x" | "move_z") {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("unknown field `{key}` in InputSnapshot `input` object"),
                ));
            }
        }
        return parse_input_fields(obj);
    }
    parse_input_fields(args)
}

fn parse_input_fields(map: &Map<String, Value>) -> Result<InputSnapshot, ErrorObject> {
    let buttons = match map.get("buttons") {
        None => 0u32,
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "InputSnapshot `buttons` must be an unsigned 32-bit integer",
                )
            })?;
            u32::try_from(raw).map_err(|_| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("InputSnapshot `buttons` value {raw} exceeds u32::MAX"),
                )
            })?
        }
    };
    let move_x = parse_axis_i16(map.get("move_x"), "move_x")?;
    let move_z = parse_axis_i16(map.get("move_z"), "move_z")?;
    Ok(InputSnapshot::new(buttons, move_x, move_z))
}

fn parse_axis_i16(val: Option<&Value>, field: &str) -> Result<i16, ErrorObject> {
    let Some(v) = val else {
        return Ok(0);
    };
    let raw = v.as_i64().ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("InputSnapshot `{field}` must be a signed integer"),
        )
    })?;
    if !(MIN_AXIS_VALUE..=MAX_AXIS_VALUE).contains(&raw) {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!(
                "InputSnapshot `{field}` value {raw} out of bounds ({MIN_AXIS_VALUE}..={MAX_AXIS_VALUE})"
            ),
        ));
    }
    i16::try_from(raw).map_err(|_| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("InputSnapshot `{field}` value {raw} out of i16 range"),
        )
    })
}

/// Lifecycle kind for metadata-only `engine.play.tick` events streamed to `owo ui engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayEventKind {
    SessionStarted,
    TickAdvanced,
    SessionRewound,
    TapeExported,
    SessionClosed,
}

/// Bounded (`<= 4 KiB`), secret-free `engine.play.tick` broadcast envelope for live mirroring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayEventEnvelope {
    pub topic: String,
    pub seq: u64,
    pub session_id: String,
    pub kind: PlayEventKind,
    pub tick: u64,
    pub state_hash: String,
    pub chain_hash: String,
    pub detail: Option<String>,
}

impl PlayEventEnvelope {
    /// Serializes and validates that this event obeys the `<= 4 KiB` and zero-secret rules.
    pub fn to_validated_json(&self) -> Result<Value, ErrorObject> {
        let val = serde_json::to_value(self)
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
        validate_event_payload(&val).map_err(|err| {
            ErrorObject::new(
                ErrorCode::FrameTooLarge,
                format!("play event failed 4 KiB / secret guard: {err}"),
            )
        })?;
        Ok(val)
    }
}

/// Single active deterministic play session backed by `SimDriver<CoreParityWorld>` and `SnapshotRing`.
#[derive(Debug)]
struct PlaySession {
    seed: u64,
    map_hash: [u8; 32],
    tick_rate_hz: u16,
    driver: SimDriver<CoreParityWorld>,
    snapshots: SnapshotRing<CoreParityWorld>,
    history: Vec<InputSnapshot>,
    rewind_count: u64,
    branch_count: u64,
    just_rewound: bool,
}

impl PlaySession {
    fn build_ghost_tape(&self) -> Result<Tape, ErrorObject> {
        let mut builder = TapeBuilder::new(
            self.tick_rate_hz,
            CoreParityInput::BYTE_WIDTH,
            self.seed,
            self.map_hash,
        )
        .map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("ghost tape header init failed: {err}"),
            )
        })?;
        for &snap in &self.history {
            let bytes = encode_input_snapshot(snap);
            builder.push_frame(&bytes).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InternalError,
                    format!("ghost tape frame append failed: {err}"),
                )
            })?;
        }
        Ok(builder.finish(self.driver.chain_hash()))
    }

    fn world_json(&self) -> Value {
        let w = self.driver.world();
        json!({
            "pos_x": w.pos_x,
            "pos_y": w.pos_y,
            "pos_z": w.pos_z,
            "vel_x": w.vel_x,
            "vel_y": w.vel_y,
            "vel_z": w.vel_z,
            "contact_count": w.contact_count,
            "last_toi_raw": w.last_toi_raw,
            "last_surface_tag": w.last_surface_tag,
            "score": w.score,
            "energy": w.energy,
            "last_buttons": w.last_buttons,
            "rng_digest": w.rng_digest,
        })
    }

    fn snapshot_window_json(&self) -> Value {
        let oldest = self.snapshots.oldest().map_or(0, |s| s.tick);
        let latest = self.snapshots.latest().map_or(0, |s| s.tick);
        json!({
            "oldest_tick": oldest,
            "latest_tick": latest,
            "count": self.snapshots.len() as u64,
            "capacity": self.snapshots.capacity() as u64,
        })
    }
}

#[derive(Debug, Default)]
struct PlayStoreInner {
    sessions: BTreeMap<String, PlaySession>,
    next_session_seq: u64,
    next_event_seq: u64,
    subscribers: Vec<mpsc::SyncSender<PlayEventEnvelope>>,
}

impl PlayStoreInner {
    fn emit_event(
        &mut self,
        session_id: &str,
        kind: PlayEventKind,
        tick: u64,
        state_hash: [u8; 32],
        chain_hash: [u8; 32],
        detail: Option<String>,
    ) -> Result<u64, ErrorObject> {
        let seq = self.next_event_seq.saturating_add(1);
        let env = PlayEventEnvelope {
            topic: PLAY_EVENT_TOPIC.to_owned(),
            seq,
            session_id: session_id.to_owned(),
            kind,
            tick,
            state_hash: hex_encode_32(&state_hash),
            chain_hash: hex_encode_32(&chain_hash),
            detail,
        };
        // Validate <= 4 KiB & zero-secret guard before committing sequence or broadcasting.
        let _ = env.to_validated_json()?;
        self.next_event_seq = seq;

        self.subscribers
            .retain(|tx| match tx.try_send(env.clone()) {
                Ok(()) | Err(mpsc::TrySendError::Full(_)) => true,
                Err(mpsc::TrySendError::Disconnected(_)) => false,
            });

        Ok(seq)
    }
}

/// Thread-safe store of active play sessions and live `engine.play.tick` event subscribers.
#[derive(Debug, Default)]
pub struct PlaySessionStore {
    inner: Mutex<PlayStoreInner>,
}

impl PlaySessionStore {
    /// Creates an empty [`PlaySessionStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribes to live `engine.play.tick` events for `owo ui engine` mirroring.
    #[must_use]
    pub fn subscribe(&self, capacity: usize) -> mpsc::Receiver<PlayEventEnvelope> {
        let cap = capacity.clamp(1, 1024);
        let (tx, rx) = mpsc::sync_channel(cap);
        lock_unpoisoned(&self.inner).subscribers.push(tx);
        rx
    }

    /// Returns the count of currently open play sessions.
    #[must_use]
    pub fn active_session_count(&self) -> usize {
        lock_unpoisoned(&self.inner).sessions.len()
    }

    /// Closes and drops all active play sessions (invoked on clean daemon shutdown).
    pub fn close_all(&self) {
        let mut guard = lock_unpoisoned(&self.inner);
        let drained = std::mem::take(&mut guard.sessions);
        for (id, s) in drained {
            if let Err(err) = guard.emit_event(
                &id,
                PlayEventKind::SessionClosed,
                s.driver.tick_count(),
                s.driver.state_hash(),
                s.driver.chain_hash(),
                Some("daemon_shutdown".into()),
            ) {
                eprintln!("owo-engined: SessionClosed emit failed for {id}: {err:?}");
            }
        }
    }
}

/// `engine.play_session_start` (`owo_engine_play_session_start` / `owo engine play start`).
pub(crate) fn op_play_session_start(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let cfg = state.config_snapshot();
    let seed = args
        .get("seed")
        .and_then(Value::as_u64)
        .unwrap_or(CORE_PARITY_SEED);
    let tick_rate_hz = args
        .get("tick_rate_hz")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .unwrap_or(CORE_PARITY_TICK_RATE_HZ);
    let map_hash = match args.get("map_hash").and_then(Value::as_str) {
        Some(hex) => hex_decode_32(hex).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid map_hash hex: {err}"),
            )
        })?,
        None => CORE_PARITY_MAP_HASH,
    };
    let default_cap = usize::try_from(cfg.sim.snapshot_ring_len)
        .unwrap_or(300)
        .clamp(1, MAX_SNAPSHOT_CAPACITY);
    let snapshot_capacity = match args.get("snapshot_capacity").and_then(Value::as_u64) {
        Some(v) => usize::try_from(v).map_err(|_| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("snapshot_capacity {v} out of bounds (1..={MAX_SNAPSHOT_CAPACITY})"),
            )
        })?,
        None => default_cap,
    };
    if !(1..=MAX_SNAPSHOT_CAPACITY).contains(&snapshot_capacity) {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!(
                "snapshot_capacity {snapshot_capacity} out of bounds (1..={MAX_SNAPSHOT_CAPACITY})"
            ),
        ));
    }

    let world = CoreParityWorld::new(seed, map_hash);
    let driver = SimDriver::new(world, CoreParityInput::default()).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("failed to initialize play SimDriver: {err}"),
        )
    })?;
    let mut snapshots = SnapshotRing::try_new(snapshot_capacity).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("failed to initialize SnapshotRing: {err}"),
        )
    })?;
    snapshots.push(driver.snapshot()).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("failed to push initial tick-0 snapshot: {err}"),
        )
    })?;

    let state_hash = driver.state_hash();
    let chain_hash = driver.chain_hash();

    let mut guard = lock_unpoisoned(&state.play_sessions.inner);
    if guard.sessions.len() >= MAX_PLAY_SESSIONS {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!(
                "maximum active play sessions ({MAX_PLAY_SESSIONS}) reached; close an existing session first"
            ),
        ));
    }
    let next_seq = guard.next_session_seq.saturating_add(1);
    let session_id = format!("play_{next_seq:08x}");

    let event_seq = guard.emit_event(
        &session_id,
        PlayEventKind::SessionStarted,
        0,
        state_hash,
        chain_hash,
        Some(format!(
            "seed={seed} hz={tick_rate_hz} cap={snapshot_capacity}"
        )),
    )?;
    guard.next_session_seq = next_seq;
    guard.sessions.insert(
        session_id.clone(),
        PlaySession {
            seed,
            map_hash,
            tick_rate_hz,
            driver,
            snapshots,
            history: Vec::new(),
            rewind_count: 0,
            branch_count: 0,
            just_rewound: false,
        },
    );

    let mut out = Map::new();
    out.insert("session_id".into(), Value::String(session_id));
    out.insert("tick".into(), Value::from(0u64));
    out.insert("seed".into(), Value::from(seed));
    out.insert("tick_rate_hz".into(), Value::from(tick_rate_hz));
    out.insert("map_hash".into(), Value::String(hex_encode_32(&map_hash)));
    out.insert(
        "snapshot_capacity".into(),
        Value::from(snapshot_capacity as u64),
    );
    out.insert(
        "state_hash".into(),
        Value::String(hex_encode_32(&state_hash)),
    );
    out.insert(
        "chain_hash".into(),
        Value::String(hex_encode_32(&chain_hash)),
    );
    out.insert("event_seq".into(), Value::from(event_seq));
    Ok(out)
}

/// `engine.play_observe` (`owo_engine_play_observe` / `owo engine play observe`).
pub(crate) fn op_play_observe(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let session_id = req_session_id(args)?;
    let capture_viewport = args
        .get("capture_viewport")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let export_tape_path = args.get("export_tape_path").and_then(Value::as_str);
    let include_tape_b64 = args
        .get("include_tape_b64")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let close = args.get("close").and_then(Value::as_bool).unwrap_or(false);

    // Pre-validate scoped tape destination before reading or mutating any session state.
    let resolved_tape_dest = match export_tape_path {
        Some(rel) => Some((rel, resolve_scoped_artifact(&state.dirs, rel, "tapes")?)),
        None => None,
    };

    // Phase 1: snapshot session data under lock, build ghost tape if requested.
    let (
        tick,
        seed,
        tick_rate_hz,
        map_hash,
        state_hash,
        chain_hash,
        world_json,
        snapshot_window,
        history_ticks,
        rewind_count,
        branch_count,
        maybe_tape,
    ) = {
        let guard = lock_unpoisoned(&state.play_sessions.inner);
        let session = guard.sessions.get(session_id).ok_or_else(|| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unknown or closed play session `{session_id}`"),
            )
        })?;
        let tape = if resolved_tape_dest.is_some() || include_tape_b64 {
            Some(session.build_ghost_tape()?)
        } else {
            None
        };
        (
            session.driver.tick_count(),
            session.seed,
            session.tick_rate_hz,
            session.map_hash,
            session.driver.state_hash(),
            session.driver.chain_hash(),
            session.world_json(),
            session.snapshot_window_json(),
            session.history.len() as u64,
            session.rewind_count,
            session.branch_count,
            tape,
        )
    };

    // Phase 2: perform any disk I/O (tape export, optional viewport capture) outside session lock.
    let mut tape_export_val: Option<Value> = None;
    let mut exported_rel: Option<String> = None;
    if let Some(tape) = maybe_tape {
        let dest_pair = resolved_tape_dest.as_ref().map(|(r, p)| (*r, p.as_path()));
        let export_info =
            export_tape_payload(&tape, dest_pair, include_tape_b64, state_hash, chain_hash)?;
        if let Some((rel, _)) = resolved_tape_dest {
            exported_rel = Some(rel.to_owned());
        }
        tape_export_val = Some(export_info);
    }

    let capture_val = if capture_viewport {
        let rel_capture = format!("captures/{session_id}_t{tick}.png");
        let cap = capture_viewport_artifact(320, 180, &rel_capture, "auto", state)?;
        Some(Value::Object(cap))
    } else {
        None
    };

    // Phase 3: emit tape_exported and/or close session cleanly (guarding against concurrent close).
    let mut event_seq = 0u64;
    {
        let mut guard = lock_unpoisoned(&state.play_sessions.inner);
        if let Some(rel) = exported_rel {
            event_seq = guard.emit_event(
                session_id,
                PlayEventKind::TapeExported,
                tick,
                state_hash,
                chain_hash,
                Some(format!("path={rel} ticks={history_ticks}")),
            )?;
        }
        if close && let Some(removed) = guard.sessions.remove(session_id) {
            event_seq = guard.emit_event(
                session_id,
                PlayEventKind::SessionClosed,
                removed.driver.tick_count(),
                removed.driver.state_hash(),
                removed.driver.chain_hash(),
                Some("closed_by_observe".into()),
            )?;
        }
    }

    let mut out = Map::new();
    out.insert("session_id".into(), Value::String(session_id.to_owned()));
    out.insert("tick".into(), Value::from(tick));
    out.insert("seed".into(), Value::from(seed));
    out.insert("tick_rate_hz".into(), Value::from(tick_rate_hz));
    out.insert("map_hash".into(), Value::String(hex_encode_32(&map_hash)));
    out.insert(
        "state_hash".into(),
        Value::String(hex_encode_32(&state_hash)),
    );
    out.insert(
        "chain_hash".into(),
        Value::String(hex_encode_32(&chain_hash)),
    );
    out.insert("world".into(), world_json);
    out.insert("snapshot_window".into(), snapshot_window);
    out.insert("history_ticks".into(), Value::from(history_ticks));
    out.insert("rewind_count".into(), Value::from(rewind_count));
    out.insert("branch_count".into(), Value::from(branch_count));
    out.insert("closed".into(), Value::Bool(close));
    if event_seq > 0 {
        out.insert("event_seq".into(), Value::from(event_seq));
    }
    if let Some(cap) = capture_val {
        out.insert("capture".into(), cap);
    }
    if let Some(exp) = tape_export_val {
        out.insert("tape_export".into(), exp);
    }
    Ok(out)
}

/// `engine.play_act` (`owo_engine_play_act` / `owo engine play act`).
pub(crate) fn op_play_act(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let session_id = req_session_id(args)?;
    let input = parse_input_snapshot_args(args)?;
    let ticks = args.get("ticks").and_then(Value::as_u64).unwrap_or(1);
    if !(1..=MAX_ACT_TICKS).contains(&ticks) {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("ticks {ticks} out of bounds (1..={MAX_ACT_TICKS})"),
        ));
    }
    let expected_tick = args.get("expected_tick").and_then(Value::as_u64);

    let encoded_bytes = encode_input_snapshot(input);
    let encoded_hex = format!("{:016x}", u64::from_be_bytes(encoded_bytes));
    let core_input = input_snapshot_to_core_parity(input);

    let mut guard = lock_unpoisoned(&state.play_sessions.inner);
    let session = guard.sessions.get_mut(session_id).ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("unknown or closed play session `{session_id}`"),
        )
    })?;

    let from_tick = session.driver.tick_count();
    if let Some(exp) = expected_tick
        && exp != from_tick
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!(
                "out-of-order play_act: expected_tick {exp} does not match current session tick {from_tick}"
            ),
        ));
    }
    let target_tick = from_tick.checked_add(ticks).ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            "play_act tick addition overflowed u64",
        )
    })?;
    if target_tick > MAX_SESSION_TICKS {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!(
                "play_act would advance session to tick {target_tick}, exceeding MAX_SESSION_TICKS ({MAX_SESSION_TICKS})"
            ),
        ));
    }

    // Step a staging clone so any mid-batch error leaves session driver/snapshots/history untouched.
    let mut staged_driver = session.driver.clone();
    staged_driver.set_input(core_input);
    let ring_cap = session.snapshots.capacity();
    let keep_from = ticks.saturating_sub(ring_cap as u64);
    let mut staged_snaps =
        Vec::with_capacity(usize::try_from(ticks).unwrap_or(ring_cap).min(ring_cap));
    for step_idx in 0..ticks {
        staged_driver.try_tick().map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("play_act simulation step failed: {err}"),
            )
        })?;
        if step_idx >= keep_from {
            staged_snaps.push(staged_driver.snapshot());
        }
    }

    let mut staged_ring = session.snapshots.clone();
    for snap in staged_snaps {
        staged_ring.push(snap).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("play_act snapshot ring push failed: {err}"),
            )
        })?;
    }

    // All steps & snapshots validated: commit atomically.
    if session.just_rewound {
        session.branch_count = session.branch_count.saturating_add(1);
        session.just_rewound = false;
    }
    session.driver = staged_driver;
    session.snapshots = staged_ring;
    let extra_len = usize::try_from(ticks)
        .map_err(|_| ErrorObject::new(ErrorCode::InternalError, "ticks exceeds platform usize"))?;
    session
        .history
        .resize(session.history.len() + extra_len, input);

    let to_tick = session.driver.tick_count();
    let state_hash = session.driver.state_hash();
    let chain_hash = session.driver.chain_hash();
    let branch_count = session.branch_count;

    let event_seq = guard.emit_event(
        session_id,
        PlayEventKind::TickAdvanced,
        to_tick,
        state_hash,
        chain_hash,
        Some(format!(
            "from={from_tick} ticks={ticks} input={encoded_hex}"
        )),
    )?;

    let mut out = Map::new();
    out.insert("session_id".into(), Value::String(session_id.to_owned()));
    out.insert("from_tick".into(), Value::from(from_tick));
    out.insert("to_tick".into(), Value::from(to_tick));
    out.insert("ticks_advanced".into(), Value::from(ticks));
    out.insert("branch_count".into(), Value::from(branch_count));
    out.insert(
        "input".into(),
        json!({
            "buttons": input.buttons,
            "move_x": input.move_x,
            "move_z": input.move_z,
            "encoded_hex": encoded_hex,
        }),
    );
    out.insert(
        "state_hash".into(),
        Value::String(hex_encode_32(&state_hash)),
    );
    out.insert(
        "chain_hash".into(),
        Value::String(hex_encode_32(&chain_hash)),
    );
    out.insert("event_seq".into(), Value::from(event_seq));
    Ok(out)
}

/// `engine.play_rewind` (`owo_engine_play_rewind` / `owo engine play rewind`).
pub(crate) fn op_play_rewind(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let session_id = req_session_id(args)?;
    let target_tick_arg = args.get("target_tick").and_then(Value::as_u64);
    let ticks_back_arg = args.get("ticks_back").and_then(Value::as_u64);
    let export_tape_path = args.get("export_tape_path").and_then(Value::as_str);

    // Pre-validate scoped tape destination BEFORE mutating any session state (fail-closed).
    let resolved_tape_dest = match export_tape_path {
        Some(rel) => Some((rel, resolve_scoped_artifact(&state.dirs, rel, "tapes")?)),
        None => None,
    };

    let (
        from_tick,
        to_tick,
        dropped_snapshots,
        state_hash,
        chain_hash,
        rewind_count,
        mut event_seq,
        maybe_tape,
    ) = {
        let mut guard = lock_unpoisoned(&state.play_sessions.inner);
        let session = guard.sessions.get_mut(session_id).ok_or_else(|| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unknown or closed play session `{session_id}`"),
            )
        })?;

        let current_tick = session.driver.tick_count();
        let target_tick = match (target_tick_arg, ticks_back_arg) {
            (Some(_), Some(_)) => {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "provide either `target_tick` or `ticks_back`, not both",
                ));
            }
            (None, None) => {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "play_rewind requires either `target_tick` or `ticks_back`",
                ));
            }
            (Some(t), None) => {
                if t > current_tick {
                    return Err(ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!(
                            "cannot rewind forward to target_tick {t} past current tick {current_tick}"
                        ),
                    ));
                }
                t
            }
            (None, Some(back)) => {
                if back > current_tick {
                    return Err(ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!(
                            "cannot rewind {back} ticks past tick 0 (current tick is {current_tick})"
                        ),
                    ));
                }
                current_tick - back
            }
        };

        let oldest_tick = session.snapshots.oldest().map_or(0, |s| s.tick);
        if target_tick < oldest_tick {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!(
                    "target_tick {target_tick} precedes oldest retained snapshot tick {oldest_tick} in SnapshotRing"
                ),
            ));
        }

        let snapshot = *session.snapshots.get_tick(target_tick).ok_or_else(|| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("exact snapshot for target_tick {target_tick} not found in SnapshotRing"),
            )
        })?;
        let keep_len = usize::try_from(target_tick).map_err(|_| {
            ErrorObject::new(
                ErrorCode::InternalError,
                "target_tick exceeds platform usize",
            )
        })?;

        session.driver.restore(&snapshot).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("play_rewind restore failed: {err}"),
            )
        })?;
        let dropped = session.snapshots.truncate_after(target_tick) as u64;
        session.history.truncate(keep_len);
        if target_tick < current_tick {
            session.rewind_count = session.rewind_count.saturating_add(1);
            session.just_rewound = true;
        }

        let state_hash = session.driver.state_hash();
        let chain_hash = session.driver.chain_hash();
        let rewind_count = session.rewind_count;
        let maybe_tape = if resolved_tape_dest.is_some() {
            Some(session.build_ghost_tape()?)
        } else {
            None
        };

        let event_seq = guard.emit_event(
            session_id,
            PlayEventKind::SessionRewound,
            target_tick,
            state_hash,
            chain_hash,
            Some(format!(
                "from={current_tick} to={target_tick} dropped={dropped}"
            )),
        )?;

        (
            current_tick,
            target_tick,
            dropped,
            state_hash,
            chain_hash,
            rewind_count,
            event_seq,
            maybe_tape,
        )
    };

    let mut out = Map::new();
    out.insert("session_id".into(), Value::String(session_id.to_owned()));
    out.insert("from_tick".into(), Value::from(from_tick));
    out.insert("to_tick".into(), Value::from(to_tick));
    out.insert(
        "ticks_rewound".into(),
        Value::from(from_tick.saturating_sub(to_tick)),
    );
    out.insert("dropped_snapshots".into(), Value::from(dropped_snapshots));
    out.insert("rewind_count".into(), Value::from(rewind_count));
    out.insert(
        "state_hash".into(),
        Value::String(hex_encode_32(&state_hash)),
    );
    out.insert(
        "chain_hash".into(),
        Value::String(hex_encode_32(&chain_hash)),
    );

    if let Some(tape) = maybe_tape {
        let dest_pair = resolved_tape_dest.as_ref().map(|(r, p)| (*r, p.as_path()));
        let export_info = export_tape_payload(&tape, dest_pair, false, state_hash, chain_hash)?;
        if let Some((rel, _)) = resolved_tape_dest {
            let mut guard = lock_unpoisoned(&state.play_sessions.inner);
            event_seq = guard.emit_event(
                session_id,
                PlayEventKind::TapeExported,
                to_tick,
                state_hash,
                chain_hash,
                Some(format!("path={rel} ticks={to_tick}")),
            )?;
        }
        out.insert("tape_export".into(), export_info);
    }
    out.insert("event_seq".into(), Value::from(event_seq));

    Ok(out)
}

fn export_tape_payload(
    tape: &Tape,
    dest_pair: Option<(&str, &Path)>,
    include_tape_b64: bool,
    state_hash: [u8; 32],
    chain_hash: [u8; 32],
) -> Result<Value, ErrorObject> {
    let encoded = tape.encode().map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("ghost .tape encode failed: {err}"),
        )
    })?;
    let digest = bytes_digest_hex(&encoded);

    let mut info = Map::from_iter([
        ("ticks".into(), Value::from(tape.header().total_ticks)),
        ("tape_bytes".into(), Value::from(encoded.len() as u64)),
        ("digest".into(), Value::String(digest)),
        ("state_hash".into(), hex_encode_32(&state_hash).into()),
        ("chain_hash".into(), hex_encode_32(&chain_hash).into()),
    ]);

    if let Some((rel, dest)) = dest_pair {
        write_artifact_bytes(dest, &encoded, 0o600)?;
        info.insert("output_path".into(), Value::String(rel.to_owned()));
    }
    if include_tape_b64 {
        let frag = encode_tape_fragment(tape).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("ghost .tape base64url encode failed: {err}"),
            )
        })?;
        if frag.len() > MAX_INLINE_TAPE_B64_BYTES {
            return Err(ErrorObject::new(
                ErrorCode::FrameTooLarge,
                format!(
                    "inline tape_b64 length {} exceeds limit {MAX_INLINE_TAPE_B64_BYTES}; use export_tape_path instead",
                    frag.len()
                ),
            ));
        }
        info.insert("tape_b64".into(), Value::String(frag));
    }

    Ok(Value::Object(info))
}

fn req_session_id(args: &Map<String, Value>) -> Result<&str, ErrorObject> {
    let id = args
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                "missing required string argument `session_id`",
            )
        })?;
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("invalid session_id `{id}`"),
        ));
    }
    Ok(id)
}

/// Lists all active deterministic play sessions held in `PlaySessionStore` (`GAP-09`).
pub(crate) fn op_play_session_list(state: &DaemonState) -> Result<Map<String, Value>, ErrorObject> {
    let guard = lock_unpoisoned(&state.play_sessions.inner);
    let sessions: Vec<Value> = guard
        .sessions
        .iter()
        .map(|(session_id, session)| {
            json!({
                "session_id": session_id,
                "seed": session.seed,
                "map_hash": hex_encode_32(&session.map_hash),
                "tick_rate_hz": session.tick_rate_hz,
                "tick": session.driver.tick_count(),
                "state_hash": hex_encode_32(&session.driver.state_hash()),
                "chain_hash": hex_encode_32(&session.driver.chain_hash()),
                "history_ticks": session.history.len() as u64,
                "rewind_count": session.rewind_count,
                "branch_count": session.branch_count,
                "snapshots": session.snapshot_window_json(),
            })
        })
        .collect();

    let mut out = Map::new();
    out.insert("count".into(), Value::from(sessions.len() as u64));
    out.insert("max_sessions".into(), Value::from(MAX_PLAY_SESSIONS as u64));
    out.insert("sessions".into(), Value::Array(sessions));
    Ok(out)
}
