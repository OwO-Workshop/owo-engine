//! Bounded, typed Command Buffer applied in canonical `(script_id, emit_seq)` order.
//!
//! Scripts emit commands into a per-invocation staging [`CommandSink`]. Nothing
//! mutates [`owo_engine_sim::World`] during Rhai execution; if a script faults
//! or overflows its cap, the staged commands are discarded atomically.

use core::fmt;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use owo_engine_math::{Angle, Fixed, FxVec3};
use rhai::{Dynamic, Engine, EvalAltResult, Position};

use crate::error::{ScriptError, ScriptErrorCode};
use crate::{OrderedMap, WorldFixed};

/// Validated unique identifier for a registered script.
///
/// Ordered lexicographically so canonical `(script_id, emit_seq)` ordering is
/// completely independent of registration or map insertion order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScriptId(String);

impl ScriptId {
    /// Constructs a validated [`ScriptId`], rejecting empty or NUL-containing IDs.
    pub fn try_new(id: impl Into<String>) -> Result<Self, ScriptError> {
        let id = id.into();
        if id.is_empty() || id.bytes().any(|b| b == 0) {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                "script_id must be non-empty and contain no NUL bytes",
            ));
        }
        Ok(Self(id))
    }

    /// Returns the underlying identifier string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ScriptId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Hard capacity limits enforced on the typed Command Buffer.
///
/// Every field must be strictly positive and `max_commands_per_script <= max_commands_per_tick`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandBufferLimits {
    /// Maximum commands a single script may emit within one tick transaction.
    pub max_commands_per_script: usize,
    /// Maximum cumulative commands across all scripts within one tick transaction.
    pub max_commands_per_tick: usize,
    /// Maximum UTF-8 byte length of a command `kind` or payload key.
    pub max_command_kind_bytes: usize,
    /// Maximum number of fields in a single command payload map.
    pub max_payload_fields: usize,
    /// Maximum UTF-8 byte length of any [`CommandValue::Text`] payload value.
    pub max_text_value_bytes: usize,
}

impl Default for CommandBufferLimits {
    fn default() -> Self {
        Self {
            max_commands_per_script: 256,
            max_commands_per_tick: 1_024,
            max_command_kind_bytes: 64,
            max_payload_fields: 32,
            max_text_value_bytes: 256,
        }
    }
}

impl CommandBufferLimits {
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if any limit is zero
    /// or `max_commands_per_script > max_commands_per_tick`.
    pub fn validate(&self) -> Result<(), ScriptError> {
        let checks: [(&str, bool); 5] = [
            ("max_commands_per_script", self.max_commands_per_script > 0),
            ("max_commands_per_tick", self.max_commands_per_tick > 0),
            ("max_command_kind_bytes", self.max_command_kind_bytes > 0),
            ("max_payload_fields", self.max_payload_fields > 0),
            ("max_text_value_bytes", self.max_text_value_bytes > 0),
        ];
        for (field, ok) in checks {
            if !ok {
                return Err(ScriptError::new(
                    ScriptErrorCode::InvalidConfig,
                    None,
                    None,
                    format!("{field} must be > 0"),
                ));
            }
        }
        if self.max_commands_per_script > self.max_commands_per_tick {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                format!(
                    "max_commands_per_script ({}) must be <= max_commands_per_tick ({})",
                    self.max_commands_per_script, self.max_commands_per_tick
                ),
            ));
        }
        Ok(())
    }
}

/// Deterministic typed value permitted inside a [`ScriptCommand`] payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandValue {
    /// Unit / empty value.
    Unit,
    /// Boolean flag.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// Q16.16 fixed-point scalar.
    Fixed(Fixed),
    /// Q48.16 world coordinate scalar.
    WorldFixed(WorldFixed),
    /// Binary Angle Measurement (`u32` BAM).
    Angle(Angle),
    /// 3D fixed-point vector.
    Vec3(FxVec3),
    /// UTF-8 text value.
    Text(String),
}

impl CommandValue {
    fn from_dynamic(value: &Dynamic, max_text_bytes: usize) -> Result<Self, Box<EvalAltResult>> {
        if value.is_unit() {
            return Ok(Self::Unit);
        }
        if let Ok(v) = value.as_bool() {
            return Ok(Self::Bool(v));
        }
        if let Ok(v) = value.as_int() {
            return Ok(Self::Int(v));
        }
        if let Some(v) = value.read_lock::<Fixed>() {
            return Ok(Self::Fixed(*v));
        }
        if let Some(v) = value.read_lock::<WorldFixed>() {
            return Ok(Self::WorldFixed(*v));
        }
        if let Some(v) = value.read_lock::<Angle>() {
            return Ok(Self::Angle(*v));
        }
        if let Some(v) = value.read_lock::<FxVec3>() {
            return Ok(Self::Vec3(*v));
        }
        if let Some(v) = value.read_lock::<rhai::ImmutableString>() {
            let s = v.as_str();
            if s.bytes().any(|b| b == 0) {
                return Err(runtime_err(
                    "command text payload must not contain NUL bytes",
                ));
            }
            if s.len() > max_text_bytes {
                return Err(overflow_err(format!(
                    "command text value length {} exceeded max_text_value_bytes ({max_text_bytes})",
                    s.len()
                )));
            }
            return Ok(Self::Text(s.to_owned()));
        }
        Err(EvalAltResult::ErrorMismatchDataType(
            "unit | bool | i64 | Fixed | WorldFixed | Angle | FxVec3 | string".into(),
            value.type_name().into(),
            Position::NONE,
        )
        .into())
    }
}

/// Typed, game-agnostic command emitted by a Layer 3 Rhai script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCommand {
    /// Command discriminator (e.g. `"apply_impulse"`, `"set_score"`).
    pub kind: String,
    /// Optional target entity identifier.
    pub target_entity: Option<i64>,
    /// Canonically ordered (`BTreeMap`) typed command arguments.
    pub payload: BTreeMap<String, CommandValue>,
}

/// A [`ScriptCommand`] stamped with its canonical `(script_id, emit_seq)` ordering key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StampedCommand {
    /// Originating script identifier.
    pub script_id: ScriptId,
    /// Monotonic 0-based emission sequence number for `script_id` within the tick.
    pub emit_seq: u32,
    /// Typed command payload.
    pub command: ScriptCommand,
}

/// Finalized batch of commands guaranteed to be sorted in canonical
/// `(script_id, emit_seq)` order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandBatch {
    commands: Vec<StampedCommand>,
}

impl CommandBatch {
    /// Finalizes `commands` into canonical `(script_id, emit_seq)` order.
    #[must_use]
    pub fn from_unsorted(mut commands: Vec<StampedCommand>) -> Self {
        commands.sort_by(|a, b| (&a.script_id, a.emit_seq).cmp(&(&b.script_id, b.emit_seq)));
        Self { commands }
    }

    /// Returns the canonically ordered command slice.
    #[must_use]
    pub fn as_slice(&self) -> &[StampedCommand] {
        &self.commands
    }

    /// Number of commands in the batch.
    #[must_use]
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// Returns `true` if no commands were emitted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Iterates commands in canonical `(script_id, emit_seq)` order.
    pub fn iter(&self) -> core::slice::Iter<'_, StampedCommand> {
        self.commands.iter()
    }

    /// Consumes the batch and returns the underlying canonically ordered `Vec`.
    #[must_use]
    pub fn into_vec(self) -> Vec<StampedCommand> {
        self.commands
    }
}

/// Internal sentinel carried inside non-catchable `EvalAltResult::ErrorTerminated`
/// so Rhai `try/catch` cannot swallow `CommandBufferOverflow` to bypass rollback.
#[derive(Clone, Debug)]
struct CmdOverflowToken(String);

pub(crate) fn extract_cmd_overflow_detail(token: &Dynamic) -> Option<String> {
    token.read_lock::<CmdOverflowToken>().map(|t| t.0.clone())
}

fn overflow_err(detail: String) -> Box<EvalAltResult> {
    EvalAltResult::ErrorTerminated(Dynamic::from(CmdOverflowToken(detail)), Position::NONE).into()
}

fn runtime_err(detail: impl Into<String>) -> Box<EvalAltResult> {
    EvalAltResult::ErrorRuntime(Dynamic::from(detail.into()), Position::NONE).into()
}

struct CommandSinkState {
    script_id: ScriptId,
    next_seq: u32,
    limits: CommandBufferLimits,
    tick_emitted: Rc<Cell<usize>>,
    commands: Vec<StampedCommand>,
    closed: bool,
}

/// Bounded per-script staging command buffer exposed to Rhai as `CommandBuffer`.
///
/// Closed automatically when its originating hook returns (or rolls back) so a
/// leaked reference can never mutate future ticks.
#[derive(Clone)]
pub(crate) struct CommandSink {
    inner: Rc<RefCell<CommandSinkState>>,
}

impl CommandSink {
    pub(crate) fn new(
        script_id: ScriptId,
        start_seq: u32,
        limits: CommandBufferLimits,
        tick_emitted: Rc<Cell<usize>>,
    ) -> Self {
        Self {
            inner: Rc::new(RefCell::new(CommandSinkState {
                script_id,
                next_seq: start_seq,
                limits,
                tick_emitted,
                commands: Vec::new(),
                closed: false,
            })),
        }
    }

    /// Closes the sink and drains all staged commands alongside the next `emit_seq`.
    pub(crate) fn close_and_take(&self) -> (Vec<StampedCommand>, u32) {
        let mut state = self.inner.borrow_mut();
        state.closed = true;
        let cmds = std::mem::take(&mut state.commands);
        (cmds, state.next_seq)
    }

    /// Closes the sink, discards all staged commands, and refunds their count
    /// from the shared tick command budget (atomic rollback / quarantine).
    pub(crate) fn close_and_discard(&self) -> usize {
        let mut state = self.inner.borrow_mut();
        state.closed = true;
        let dropped = state.commands.len();
        state.commands.clear();
        let current = state.tick_emitted.get();
        state.tick_emitted.set(current.saturating_sub(dropped));
        dropped
    }

    fn push_command(
        &self,
        kind: &str,
        target_entity: Option<i64>,
        payload_map: Option<OrderedMap>,
    ) -> Result<(), Box<EvalAltResult>> {
        let mut state = self.inner.borrow_mut();
        if state.closed {
            return Err(runtime_err(
                "command buffer is closed outside its originating hook",
            ));
        }
        if kind.is_empty() || kind.bytes().any(|b| b == 0) {
            return Err(runtime_err(
                "command kind must be non-empty and contain no NUL bytes",
            ));
        }
        if kind.len() > state.limits.max_command_kind_bytes {
            return Err(overflow_err(format!(
                "command kind length {} exceeded max_command_kind_bytes {}",
                kind.len(),
                state.limits.max_command_kind_bytes
            )));
        }
        let emitted_so_far = usize::try_from(state.next_seq)
            .map_err(|_| overflow_err("emit_seq exceeded usize::MAX".into()))?;
        if emitted_so_far >= state.limits.max_commands_per_script {
            return Err(overflow_err(format!(
                "script '{}' exceeded max_commands_per_script ({})",
                state.script_id, state.limits.max_commands_per_script
            )));
        }
        let current_tick = state.tick_emitted.get();
        if current_tick >= state.limits.max_commands_per_tick {
            return Err(overflow_err(format!(
                "tick command buffer exceeded max_commands_per_tick ({})",
                state.limits.max_commands_per_tick
            )));
        }

        let mut payload = BTreeMap::new();
        if let Some(map) = payload_map {
            if map.len() > state.limits.max_payload_fields {
                return Err(overflow_err(format!(
                    "command '{}' payload has {} fields, exceeding max_payload_fields ({})",
                    kind,
                    map.len(),
                    state.limits.max_payload_fields
                )));
            }
            for (k, v) in map {
                if k.is_empty() || k.bytes().any(|b| b == 0) {
                    return Err(runtime_err(format!(
                        "command '{kind}' payload key must be non-empty and contain no NUL bytes"
                    )));
                }
                if k.len() > state.limits.max_command_kind_bytes {
                    return Err(overflow_err(format!(
                        "command '{}' payload key length {} exceeded max_command_kind_bytes ({})",
                        kind,
                        k.len(),
                        state.limits.max_command_kind_bytes
                    )));
                }
                let typed = CommandValue::from_dynamic(&v, state.limits.max_text_value_bytes)?;
                payload.insert(k.to_string(), typed);
            }
        }

        let emit_seq = state.next_seq;
        let next_seq = emit_seq
            .checked_add(1)
            .ok_or_else(|| overflow_err("emit_seq overflowed u32::MAX".into()))?;

        let script_id = state.script_id.clone();
        state.next_seq = next_seq;
        state.tick_emitted.set(current_tick.saturating_add(1));
        state.commands.push(StampedCommand {
            script_id,
            emit_seq,
            command: ScriptCommand {
                kind: kind.to_owned(),
                target_entity,
                payload,
            },
        });
        Ok(())
    }

    fn len(&self) -> i64 {
        let state = self.inner.borrow();
        if state.closed {
            0
        } else {
            i64::from(state.next_seq)
        }
    }

    fn remaining(&self) -> Result<i64, Box<EvalAltResult>> {
        let state = self.inner.borrow();
        if state.closed {
            return Ok(0);
        }
        let emitted = usize::try_from(state.next_seq).unwrap_or(usize::MAX);
        let per_script_rem = state.limits.max_commands_per_script.saturating_sub(emitted);
        let per_tick_rem = state
            .limits
            .max_commands_per_tick
            .saturating_sub(state.tick_emitted.get());
        let rem = per_script_rem.min(per_tick_rem);
        i64::try_from(rem).map_err(|_| {
            EvalAltResult::ErrorArithmetic(
                "remaining capacity exceeds i64::MAX".into(),
                Position::NONE,
            )
            .into()
        })
    }
}

/// Registers the bounded `CommandBuffer` (`CommandSink`) type and methods in Rhai.
pub(crate) fn register_command_buffer(engine: &mut Engine) {
    engine.register_type_with_name::<CommandSink>("CommandBuffer");

    engine.register_fn(
        "emit",
        |sink: &mut CommandSink,
         kind: &str,
         payload: OrderedMap|
         -> Result<(), Box<EvalAltResult>> { sink.push_command(kind, None, Some(payload)) },
    );
    engine.register_fn(
        "emit_entity",
        |sink: &mut CommandSink,
         kind: &str,
         entity_id: i64,
         payload: OrderedMap|
         -> Result<(), Box<EvalAltResult>> {
            sink.push_command(kind, Some(entity_id), Some(payload))
        },
    );
    engine.register_fn(
        "emit_signal",
        |sink: &mut CommandSink, kind: &str| -> Result<(), Box<EvalAltResult>> {
            sink.push_command(kind, None, None)
        },
    );
    engine.register_fn("len", |sink: &mut CommandSink| -> i64 { sink.len() });
    engine.register_fn(
        "remaining",
        |sink: &mut CommandSink| -> Result<i64, Box<EvalAltResult>> { sink.remaining() },
    );
}
