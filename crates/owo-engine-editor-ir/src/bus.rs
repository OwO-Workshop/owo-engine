//! Transactional `EditorCommand` / `EditorEvent` undo/redo bus with atomic rollback.

use std::collections::VecDeque;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{EditorError, IrError};
use crate::ir::{
    ComponentIr, EntityIr, MAX_COMPONENTS_PER_ENTITY, MAX_LOCAL_COORD_BITS, MAX_SCENE_ENTITIES,
    SceneFormat, SceneIr, TransformIr,
};
use crate::validate::{check_identifier, is_coord_within_bits};

/// Default maximum undo history depth retained by [`EditorBus`].
pub const DEFAULT_MAX_HISTORY: usize = 256;
/// Maximum allowed nesting depth for [`EditorCommand::Batch`].
pub const MAX_BATCH_DEPTH: usize = 32;

/// Typed scene mutations shared 1:1 across CLI (`bin/owo engine`), MCP (`owo_engine_*`), and UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditorCommand {
    SpawnEntity {
        entity: EntityIr,
    },
    DespawnEntity {
        id: String,
    },
    SetTransform {
        id: String,
        transform: TransformIr,
    },
    SetComponent {
        id: String,
        key: String,
        component: ComponentIr,
    },
    RemoveComponent {
        id: String,
        key: String,
    },
    SetEntityEnabled {
        id: String,
        enabled: bool,
    },
    SetSceneMeta {
        name: Option<String>,
        world_seed: Option<i64>,
    },
    Batch {
        label: String,
        commands: Vec<EditorCommand>,
    },
}

impl EditorCommand {
    fn label(&self) -> String {
        match self {
            Self::SpawnEntity { entity } => format!("spawn_entity:{}", entity.id),
            Self::DespawnEntity { id } => format!("despawn_entity:{id}"),
            Self::SetTransform { id, .. } => format!("set_transform:{id}"),
            Self::SetComponent { id, key, .. } => format!("set_component:{id}.{key}"),
            Self::RemoveComponent { id, key } => format!("remove_component:{id}.{key}"),
            Self::SetEntityEnabled { id, .. } => format!("set_entity_enabled:{id}"),
            Self::SetSceneMeta { .. } => "set_scene_meta".to_string(),
            Self::Batch { label, .. } => label.clone(),
        }
    }
}

/// Deterministic events emitted when [`EditorBus`] applies, undoes, or redoes a transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EditorEvent {
    EntitySpawned {
        id: String,
    },
    EntityDespawned {
        id: String,
    },
    TransformUpdated {
        id: String,
    },
    ComponentSet {
        id: String,
        key: String,
    },
    ComponentRemoved {
        id: String,
        key: String,
    },
    EntityEnabledUpdated {
        id: String,
        enabled: bool,
    },
    SceneMetaUpdated,
    TransactionApplied {
        label: String,
        revision: u64,
        events: Vec<EditorEvent>,
    },
    TransactionUndone {
        label: String,
        revision: u64,
    },
    TransactionRedone {
        label: String,
        revision: u64,
    },
}

#[derive(Clone, Debug)]
struct HistoryEntry {
    label: String,
    before: SceneIr,
    after: SceneIr,
}

/// Transactional Scene IR document and undo/redo command/event bus.
///
/// Every [`EditorBus::apply`] executes against a staged clone and commits only if every nested
/// command succeeds; any error rolls back atomically with zero mutation to `scene`, `revision`,
/// or undo/redo history.
#[derive(Clone, Debug)]
pub struct EditorBus {
    scene: SceneIr,
    undo_stack: VecDeque<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    max_history: usize,
    revision: u64,
    events: Vec<EditorEvent>,
}

impl EditorBus {
    /// Construct a bus around `scene` with [`DEFAULT_MAX_HISTORY`] undo depth.
    pub fn new(scene: SceneIr) -> Self {
        Self {
            scene: scene.canonicalized(),
            undo_stack: VecDeque::with_capacity(DEFAULT_MAX_HISTORY),
            redo_stack: Vec::new(),
            max_history: DEFAULT_MAX_HISTORY,
            revision: 0,
            events: Vec::new(),
        }
    }

    /// Construct a bus with a custom bounded undo history depth (`>= 1`).
    pub fn with_max_history(scene: SceneIr, max_history: usize) -> Result<Self, EditorError> {
        if max_history == 0 {
            return Err(EditorError::ZeroHistoryCapacity);
        }
        Ok(Self {
            scene: scene.canonicalized(),
            undo_stack: VecDeque::with_capacity(max_history),
            redo_stack: Vec::new(),
            max_history,
            revision: 0,
            events: Vec::new(),
        })
    }

    /// Borrow the current canonical [`SceneIr`].
    #[inline]
    pub fn scene(&self) -> &SceneIr {
        &self.scene
    }

    /// Current monotonically increasing revision counter.
    #[inline]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Number of transactions currently on the undo stack.
    #[inline]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Number of transactions currently on the redo stack.
    #[inline]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    #[inline]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[inline]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// View all accumulated events since last drain.
    #[inline]
    pub fn events(&self) -> &[EditorEvent] {
        &self.events
    }

    /// Drain accumulated events in emission order.
    pub fn drain_events(&mut self) -> Vec<EditorEvent> {
        core::mem::take(&mut self.events)
    }

    /// Replace the scene from serialized `.ron` or `.toml` text atomically.
    ///
    /// On malformed input, the existing scene, revision, and history remain completely untouched.
    pub fn load_from_str(&mut self, src: &str, format: SceneFormat) -> Result<(), IrError> {
        let parsed = SceneIr::from_format(src, format)?.canonicalized();
        self.scene = parsed;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    /// Apply `command` atomically, recording a single undoable transaction on success.
    pub fn apply(&mut self, command: EditorCommand) -> Result<EditorEvent, EditorError> {
        let label = command.label();
        let before = self.scene.clone();
        let mut staged = before.clone();
        let mut inner_events = Vec::new();

        apply_recursive(&mut staged, &command, 0, &mut inner_events)?;
        let after = staged.canonicalized();

        if self.undo_stack.len() == self.max_history {
            let _ = self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(HistoryEntry {
            label: label.clone(),
            before,
            after: after.clone(),
        });
        self.redo_stack.clear();
        self.scene = after;
        self.revision = self.revision.saturating_add(1);

        let event = EditorEvent::TransactionApplied {
            label,
            revision: self.revision,
            events: inner_events,
        };
        self.events.push(event.clone());
        Ok(event)
    }

    /// Undo the most recent transaction, restoring the exact prior [`SceneIr`].
    pub fn undo(&mut self) -> Result<EditorEvent, EditorError> {
        let entry = self
            .undo_stack
            .pop_back()
            .ok_or(EditorError::NothingToUndo)?;
        let label = entry.label.clone();
        self.scene = entry.before.clone();
        self.redo_stack.push(entry);
        self.revision = self.revision.saturating_add(1);

        let event = EditorEvent::TransactionUndone {
            label,
            revision: self.revision,
        };
        self.events.push(event.clone());
        Ok(event)
    }

    /// Redo the most recently undone transaction, restoring the exact post-edit [`SceneIr`].
    pub fn redo(&mut self) -> Result<EditorEvent, EditorError> {
        let entry = self.redo_stack.pop().ok_or(EditorError::NothingToRedo)?;
        let label = entry.label.clone();
        self.scene = entry.after.clone();
        if self.undo_stack.len() == self.max_history {
            let _ = self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(entry);
        self.revision = self.revision.saturating_add(1);

        let event = EditorEvent::TransactionRedone {
            label,
            revision: self.revision,
        };
        self.events.push(event.clone());
        Ok(event)
    }
}

fn check_transform_bounds(entity_id: &str, transform: &TransformIr) -> Result<(), EditorError> {
    let pos = transform.position;
    for (axis, bits) in [("x", pos.x_bits), ("y", pos.y_bits), ("z", pos.z_bits)] {
        if !is_coord_within_bits(bits, MAX_LOCAL_COORD_BITS) {
            return Err(EditorError::CoordOutOfBounds {
                entity_id: entity_id.to_string(),
                axis,
                raw_bits: bits,
                max_abs_bits: MAX_LOCAL_COORD_BITS,
            });
        }
    }
    Ok(())
}

fn apply_recursive(
    scene: &mut SceneIr,
    command: &EditorCommand,
    depth: usize,
    events: &mut Vec<EditorEvent>,
) -> Result<(), EditorError> {
    match command {
        EditorCommand::SpawnEntity { entity } => {
            if let Err(reason) = check_identifier(&entity.id) {
                return Err(EditorError::InvalidEntityId {
                    id: entity.id.clone(),
                    reason,
                });
            }
            if scene.entities.len() >= MAX_SCENE_ENTITIES {
                return Err(EditorError::EntityLimitExceeded {
                    max: MAX_SCENE_ENTITIES,
                });
            }
            if scene.entities.iter().any(|e| e.id == entity.id) {
                return Err(EditorError::DuplicateEntityId {
                    id: entity.id.clone(),
                });
            }
            check_transform_bounds(&entity.id, &entity.transform)?;
            if entity.components.len() > MAX_COMPONENTS_PER_ENTITY {
                return Err(EditorError::ComponentLimitExceeded {
                    entity_id: entity.id.clone(),
                    max: MAX_COMPONENTS_PER_ENTITY,
                });
            }
            for key in entity.components.keys() {
                if let Err(reason) = check_identifier(key) {
                    return Err(EditorError::InvalidComponentKey {
                        key: key.clone(),
                        reason,
                    });
                }
            }
            scene.entities.push(entity.clone());
            events.push(EditorEvent::EntitySpawned {
                id: entity.id.clone(),
            });
            Ok(())
        }
        EditorCommand::DespawnEntity { id } => {
            let idx = scene
                .entities
                .iter()
                .position(|e| e.id == *id)
                .ok_or_else(|| EditorError::EntityNotFound { id: id.clone() })?;
            scene.entities.remove(idx);
            events.push(EditorEvent::EntityDespawned { id: id.clone() });
            Ok(())
        }
        EditorCommand::SetTransform { id, transform } => {
            check_transform_bounds(id, transform)?;
            let entity = scene
                .entities
                .iter_mut()
                .find(|e| e.id == *id)
                .ok_or_else(|| EditorError::EntityNotFound { id: id.clone() })?;
            entity.transform = *transform;
            events.push(EditorEvent::TransformUpdated { id: id.clone() });
            Ok(())
        }
        EditorCommand::SetComponent { id, key, component } => {
            if let Err(reason) = check_identifier(key) {
                return Err(EditorError::InvalidComponentKey {
                    key: key.clone(),
                    reason,
                });
            }
            let entity = scene
                .entities
                .iter_mut()
                .find(|e| e.id == *id)
                .ok_or_else(|| EditorError::EntityNotFound { id: id.clone() })?;
            if !entity.components.contains_key(key)
                && entity.components.len() >= MAX_COMPONENTS_PER_ENTITY
            {
                return Err(EditorError::ComponentLimitExceeded {
                    entity_id: id.clone(),
                    max: MAX_COMPONENTS_PER_ENTITY,
                });
            }
            entity.components.insert(key.clone(), component.clone());
            events.push(EditorEvent::ComponentSet {
                id: id.clone(),
                key: key.clone(),
            });
            Ok(())
        }
        EditorCommand::RemoveComponent { id, key } => {
            let entity = scene
                .entities
                .iter_mut()
                .find(|e| e.id == *id)
                .ok_or_else(|| EditorError::EntityNotFound { id: id.clone() })?;
            if entity.components.remove(key).is_none() {
                return Err(EditorError::ComponentNotFound {
                    entity_id: id.clone(),
                    key: key.clone(),
                });
            }
            events.push(EditorEvent::ComponentRemoved {
                id: id.clone(),
                key: key.clone(),
            });
            Ok(())
        }
        EditorCommand::SetEntityEnabled { id, enabled } => {
            let entity = scene
                .entities
                .iter_mut()
                .find(|e| e.id == *id)
                .ok_or_else(|| EditorError::EntityNotFound { id: id.clone() })?;
            entity.enabled = *enabled;
            events.push(EditorEvent::EntityEnabledUpdated {
                id: id.clone(),
                enabled: *enabled,
            });
            Ok(())
        }
        EditorCommand::SetSceneMeta { name, world_seed } => {
            if let Some(new_name) = name {
                scene.name = new_name.clone();
            }
            if let Some(new_seed) = world_seed {
                scene.world_seed = *new_seed;
            }
            events.push(EditorEvent::SceneMetaUpdated);
            Ok(())
        }
        EditorCommand::Batch { commands, .. } => {
            if depth >= MAX_BATCH_DEPTH {
                return Err(EditorError::BatchDepthExceeded {
                    max_depth: MAX_BATCH_DEPTH,
                });
            }
            if commands.is_empty() {
                return Err(EditorError::EmptyBatch);
            }
            for sub in commands {
                apply_recursive(scene, sub, depth + 1, events)?;
            }
            Ok(())
        }
    }
}
