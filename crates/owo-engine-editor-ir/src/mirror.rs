//! Live Watchable Agent Editing & Play Mirror (`EDIT-03`).
//!
//! Maintains 1:1 parity between headless agent/CLI execution (`owo_engine_*` MCP / `bin/owo engine`)
//! and live-watchable human inspection, `Cmd+Z` undo, and instant takeover with seamless
//! [`InputSnapshot`] handoff inside `owo ui engine`.

use core::fmt;
use std::collections::VecDeque;

use owo_engine_sim::InputSnapshot;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::bus::{EditorBus, EditorCommand, EditorEvent};
use crate::error::EditorError;
use crate::ir::SceneIr;
use crate::validate::check_identifier;

/// Bounded activity feed capacity retained by [`AgentMirrorSession`].
pub const MAX_ACTIVITY_FEED: usize = 256;

/// Active control owner for play input handoff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "owner", rename_all = "snake_case")]
pub enum ControlOwner {
    Human,
    Agent { agent_id: String },
}

/// Live agent camera highlight state displayed in `owo ui engine`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentCameraFocus {
    pub entity_id: Option<String>,
    pub position_bits: [i64; 3],
    pub yaw_bam: u32,
}

/// Activity feed event classification for the Live Watchable Agent Mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MirrorActivityKind {
    AgentEdit,
    AgentPlayTick,
    HumanEdit,
    HumanUndo,
    HumanRedo,
    HumanTakeover,
    HumanPlayTick,
    AgentResumed,
}

/// Monotonically sequenced activity entry shown in the `owo ui engine` activity feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MirrorActivityEntry {
    pub seq: u64,
    pub actor: String,
    pub kind: MirrorActivityKind,
    pub summary: String,
    pub revision: u64,
    pub tick: u64,
    pub entity_id: Option<String>,
}

/// Proof emitted when a human clicks Take Over, handing off the exact [`InputSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeoverReceipt {
    pub seq: u64,
    pub previous_owner: ControlOwner,
    pub handed_off_input: InputSnapshot,
    pub tick: u64,
    pub state_hash: [u8; 32],
}

/// Typed errors for [`AgentMirrorSession`] atomic ordering and control handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MirrorError {
    Editor(EditorError),
    InvalidActorId { actor: String },
    HumanHasControl,
    AgentHasControl { agent_id: String },
    StalePlayTick { latest: u64, incoming: u64 },
}

impl From<EditorError> for MirrorError {
    fn from(value: EditorError) -> Self {
        Self::Editor(value)
    }
}

impl fmt::Display for MirrorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Editor(err) => write!(f, "editor bus error: {err}"),
            Self::InvalidActorId { actor } => write!(f, "invalid actor id '{actor}'"),
            Self::HumanHasControl => {
                write!(
                    f,
                    "human currently owns play control; agent play tick rejected"
                )
            }
            Self::AgentHasControl { agent_id } => write!(
                f,
                "agent '{agent_id}' currently owns play control; call human_takeover first"
            ),
            Self::StalePlayTick { latest, incoming } => {
                write!(f, "stale play tick {incoming} (latest is {latest})")
            }
        }
    }
}

impl std::error::Error for MirrorError {}

/// Extracts the primary entity ID affected by an [`EditorCommand`] for agent selection highlight.
fn primary_entity_id(cmd: &EditorCommand) -> Option<String> {
    match cmd {
        EditorCommand::SpawnEntity { entity } => Some(entity.id.clone()),
        EditorCommand::DespawnEntity { id }
        | EditorCommand::SetTransform { id, .. }
        | EditorCommand::SetComponent { id, .. }
        | EditorCommand::RemoveComponent { id, .. }
        | EditorCommand::SetEntityEnabled { id, .. } => Some(id.clone()),
        EditorCommand::SetSceneMeta { .. } => None,
        EditorCommand::Batch { commands, .. } => commands.iter().find_map(primary_entity_id),
    }
}

/// Live Watchable Agent Editing & Play Mirror session.
///
/// Wraps [`EditorBus`] as the single source of truth so agent MCP mutations and human edits share
/// one atomic undo/redo stack (`Cmd+Z` reverts agent edits cleanly), while play control handoff
/// enforces strict monotonic sequencing and seamless [`InputSnapshot`] takeover.
#[derive(Clone, Debug)]
pub struct AgentMirrorSession {
    bus: EditorBus,
    owner: ControlOwner,
    agent_selected_entity: Option<String>,
    agent_camera: AgentCameraFocus,
    last_input: InputSnapshot,
    play_tick: u64,
    play_state_hash: [u8; 32],
    activity_feed: VecDeque<MirrorActivityEntry>,
    command_seq: u64,
}

impl AgentMirrorSession {
    /// Create a live mirror session starting in `ControlOwner::Human` around `scene`.
    #[must_use]
    pub fn new(scene: SceneIr) -> Self {
        Self {
            bus: EditorBus::new(scene),
            owner: ControlOwner::Human,
            agent_selected_entity: None,
            agent_camera: AgentCameraFocus::default(),
            last_input: InputSnapshot::default(),
            play_tick: 0,
            play_state_hash: [0u8; 32],
            activity_feed: VecDeque::new(),
            command_seq: 0,
        }
    }

    #[must_use]
    pub const fn bus(&self) -> &EditorBus {
        &self.bus
    }

    #[must_use]
    pub fn scene(&self) -> &SceneIr {
        self.bus.scene()
    }

    #[must_use]
    pub const fn owner(&self) -> &ControlOwner {
        &self.owner
    }

    #[must_use]
    pub const fn command_seq(&self) -> u64 {
        self.command_seq
    }

    #[must_use]
    pub fn agent_selected_entity(&self) -> Option<&str> {
        self.agent_selected_entity.as_deref()
    }

    #[must_use]
    pub const fn agent_camera(&self) -> &AgentCameraFocus {
        &self.agent_camera
    }

    #[must_use]
    pub const fn last_input(&self) -> InputSnapshot {
        self.last_input
    }

    #[must_use]
    pub const fn play_tick(&self) -> u64 {
        self.play_tick
    }

    #[must_use]
    pub const fn play_state_hash(&self) -> [u8; 32] {
        self.play_state_hash
    }

    #[must_use]
    pub fn activity_feed(&self) -> &VecDeque<MirrorActivityEntry> {
        &self.activity_feed
    }

    fn record_activity(
        &mut self,
        actor: String,
        kind: MirrorActivityKind,
        summary: String,
        entity_id: Option<String>,
    ) -> u64 {
        self.command_seq = self.command_seq.saturating_add(1);
        let entry = MirrorActivityEntry {
            seq: self.command_seq,
            actor,
            kind,
            summary,
            revision: self.bus.revision(),
            tick: self.play_tick,
            entity_id,
        };
        if self.activity_feed.len() == MAX_ACTIVITY_FEED {
            let _ = self.activity_feed.pop_front();
        }
        self.activity_feed.push_back(entry);
        self.command_seq
    }

    fn refresh_agent_selection(&mut self, hinted_entity: Option<String>) {
        let target_id = hinted_entity.or_else(|| self.agent_selected_entity.clone());
        if let Some(id) = target_id
            && let Some(ent) = self.bus.scene().entities.iter().find(|e| e.id == id)
        {
            self.agent_selected_entity = Some(id.clone());
            self.agent_camera = AgentCameraFocus {
                entity_id: Some(id),
                position_bits: [
                    ent.transform.position.x_bits,
                    ent.transform.position.y_bits,
                    ent.transform.position.z_bits,
                ],
                yaw_bam: ent.transform.yaw_bam,
            };
            return;
        }
        self.agent_selected_entity = None;
        self.agent_camera.entity_id = None;
    }

    /// Apply a live MCP agent scene edit through the shared [`EditorBus`] so human `Cmd+Z`
    /// reverts it cleanly and the agent selection/camera highlight updates immediately.
    pub fn apply_agent_edit(
        &mut self,
        agent_id: &str,
        cmd: EditorCommand,
    ) -> Result<EditorEvent, MirrorError> {
        if check_identifier(agent_id).is_err() {
            return Err(MirrorError::InvalidActorId {
                actor: agent_id.to_string(),
            });
        }
        let target_entity = primary_entity_id(&cmd);
        let event = self.bus.apply(cmd)?;
        self.refresh_agent_selection(target_entity.clone());
        let summary = match &event {
            EditorEvent::TransactionApplied { label, .. } => label.clone(),
            _ => "agent_edit".to_string(),
        };
        self.record_activity(
            agent_id.to_string(),
            MirrorActivityKind::AgentEdit,
            summary,
            target_entity,
        );
        Ok(event)
    }

    /// Apply a human scene edit through the shared [`EditorBus`].
    pub fn apply_human_edit(&mut self, cmd: EditorCommand) -> Result<EditorEvent, MirrorError> {
        let target_entity = primary_entity_id(&cmd);
        let event = self.bus.apply(cmd)?;
        self.refresh_agent_selection(None);
        let summary = match &event {
            EditorEvent::TransactionApplied { label, .. } => label.clone(),
            _ => "human_edit".to_string(),
        };
        self.record_activity(
            "human".to_string(),
            MirrorActivityKind::HumanEdit,
            summary,
            target_entity,
        );
        Ok(event)
    }

    /// Human `Cmd+Z` undo: reverts the most recent transaction (agent or human) atomically.
    pub fn human_undo(&mut self) -> Result<EditorEvent, MirrorError> {
        let event = self.bus.undo()?;
        self.refresh_agent_selection(None);
        let summary = match &event {
            EditorEvent::TransactionUndone { label, .. } => format!("undo:{label}"),
            _ => "undo".to_string(),
        };
        self.record_activity(
            "human".to_string(),
            MirrorActivityKind::HumanUndo,
            summary,
            self.agent_selected_entity.clone(),
        );
        Ok(event)
    }

    /// Human `Cmd+Shift+Z` redo.
    pub fn human_redo(&mut self) -> Result<EditorEvent, MirrorError> {
        let event = self.bus.redo()?;
        self.refresh_agent_selection(None);
        let summary = match &event {
            EditorEvent::TransactionRedone { label, .. } => format!("redo:{label}"),
            _ => "redo".to_string(),
        };
        self.record_activity(
            "human".to_string(),
            MirrorActivityKind::HumanRedo,
            summary,
            self.agent_selected_entity.clone(),
        );
        Ok(event)
    }

    /// Hand play control to `agent_id` so live `play_*` ticks mirror in `owo ui engine`.
    pub fn release_to_agent(&mut self, agent_id: &str) -> Result<u64, MirrorError> {
        if check_identifier(agent_id).is_err() {
            return Err(MirrorError::InvalidActorId {
                actor: agent_id.to_string(),
            });
        }
        self.owner = ControlOwner::Agent {
            agent_id: agent_id.to_string(),
        };
        let seq = self.record_activity(
            agent_id.to_string(),
            MirrorActivityKind::AgentResumed,
            format!("agent_control:{agent_id}"),
            self.agent_selected_entity.clone(),
        );
        Ok(seq)
    }

    /// Mirror a live `play_act` / `engine.play.tick` frame from an agent.
    ///
    /// Fails closed if the human has taken over (`MirrorError::HumanHasControl`) or if `tick` is
    /// strictly older than the latest mirrored tick (preventing stale mirror state under fuzzing).
    pub fn apply_agent_play_tick(
        &mut self,
        agent_id: &str,
        tick: u64,
        input: InputSnapshot,
        state_hash: [u8; 32],
        camera: Option<AgentCameraFocus>,
    ) -> Result<u64, MirrorError> {
        if check_identifier(agent_id).is_err() {
            return Err(MirrorError::InvalidActorId {
                actor: agent_id.to_string(),
            });
        }
        match &self.owner {
            ControlOwner::Human => return Err(MirrorError::HumanHasControl),
            ControlOwner::Agent { agent_id: active } if active != agent_id => {
                return Err(MirrorError::AgentHasControl {
                    agent_id: active.clone(),
                });
            }
            ControlOwner::Agent { .. } => {}
        }
        if tick < self.play_tick {
            return Err(MirrorError::StalePlayTick {
                latest: self.play_tick,
                incoming: tick,
            });
        }
        self.play_tick = tick;
        self.last_input = input;
        self.play_state_hash = state_hash;
        if let Some(mut cam) = camera {
            let valid_id = cam
                .entity_id
                .as_ref()
                .filter(|eid| self.bus.scene().entities.iter().any(|e| &e.id == *eid))
                .cloned();
            cam.entity_id = valid_id.clone();
            self.agent_selected_entity = valid_id;
            self.agent_camera = cam;
        }
        let seq = self.record_activity(
            agent_id.to_string(),
            MirrorActivityKind::AgentPlayTick,
            format!(
                "tick={tick} btn=0x{:x} move=({},{})",
                input.buttons, input.move_x, input.move_z
            ),
            self.agent_selected_entity.clone(),
        );
        Ok(seq)
    }

    /// Instant human takeover: atomically transfers play control to `ControlOwner::Human` and
    /// hands off the exact active [`InputSnapshot`] (or `override_input` if provided).
    pub fn human_takeover(&mut self, override_input: Option<InputSnapshot>) -> TakeoverReceipt {
        let previous_owner = core::mem::replace(&mut self.owner, ControlOwner::Human);
        let handed_off_input = override_input.unwrap_or(self.last_input);
        self.last_input = handed_off_input;
        let seq = self.record_activity(
            "human".to_string(),
            MirrorActivityKind::HumanTakeover,
            format!(
                "takeover@tick={} btn=0x{:x} move=({},{})",
                self.play_tick,
                handed_off_input.buttons,
                handed_off_input.move_x,
                handed_off_input.move_z
            ),
            self.agent_selected_entity.clone(),
        );
        TakeoverReceipt {
            seq,
            previous_owner,
            handed_off_input,
            tick: self.play_tick,
            state_hash: self.play_state_hash,
        }
    }

    /// Step play input directly as `Human` after takeover.
    pub fn human_act(
        &mut self,
        tick: u64,
        input: InputSnapshot,
        state_hash: [u8; 32],
    ) -> Result<u64, MirrorError> {
        if let ControlOwner::Agent { agent_id } = &self.owner {
            return Err(MirrorError::AgentHasControl {
                agent_id: agent_id.clone(),
            });
        }
        if tick < self.play_tick {
            return Err(MirrorError::StalePlayTick {
                latest: self.play_tick,
                incoming: tick,
            });
        }
        self.play_tick = tick;
        self.last_input = input;
        self.play_state_hash = state_hash;
        let seq = self.record_activity(
            "human".to_string(),
            MirrorActivityKind::HumanPlayTick,
            format!(
                "human_tick={tick} btn=0x{:x} move=({},{})",
                input.buttons, input.move_x, input.move_z
            ),
            self.agent_selected_entity.clone(),
        );
        Ok(seq)
    }
}
