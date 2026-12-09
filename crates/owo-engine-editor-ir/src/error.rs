//! Typed errors for Scene IR serialization, transactional editing, validation, and live bake.

use core::fmt;

use crate::validate::ValidationReport;

/// Errors returned by `.ron` / `.toml` / JSON Schema encoding and decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IrError {
    InputTooLarge {
        actual: usize,
        max: usize,
    },
    UnsupportedSchemaVersion {
        found: u32,
        supported: u32,
    },
    EntityLimitExceeded {
        count: usize,
        max: usize,
    },
    ComponentLimitExceeded {
        entity_id: String,
        count: usize,
        max: usize,
    },
    DuplicateEntityId {
        id: String,
    },
    RonEncode(String),
    RonDecode(String),
    TomlEncode(String),
    TomlDecode(String),
    JsonEncode(String),
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { actual, max } => {
                write!(f, "scene IR input size {actual} bytes exceeds limit {max}")
            }
            Self::UnsupportedSchemaVersion { found, supported } => {
                write!(
                    f,
                    "unsupported scene IR schema_version {found} (supported: {supported})"
                )
            }
            Self::EntityLimitExceeded { count, max } => {
                write!(f, "scene has {count} entities, exceeding limit {max}")
            }
            Self::ComponentLimitExceeded {
                entity_id,
                count,
                max,
            } => {
                write!(
                    f,
                    "entity '{entity_id}' has {count} components, exceeding limit {max}"
                )
            }
            Self::DuplicateEntityId { id } => {
                write!(f, "scene IR contains duplicate entity id '{id}'")
            }
            Self::RonEncode(msg) => write!(f, "failed to encode RON scene IR: {msg}"),
            Self::RonDecode(msg) => write!(f, "failed to decode RON scene IR: {msg}"),
            Self::TomlEncode(msg) => write!(f, "failed to encode TOML scene IR: {msg}"),
            Self::TomlDecode(msg) => write!(f, "failed to decode TOML scene IR: {msg}"),
            Self::JsonEncode(msg) => write!(f, "failed to encode JSON schema: {msg}"),
        }
    }
}

impl std::error::Error for IrError {}

/// Errors returned by transactional [`crate::EditorBus`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorError {
    DuplicateEntityId {
        id: String,
    },
    EntityNotFound {
        id: String,
    },
    ComponentNotFound {
        entity_id: String,
        key: String,
    },
    InvalidEntityId {
        id: String,
        reason: &'static str,
    },
    InvalidComponentKey {
        key: String,
        reason: &'static str,
    },
    CoordOutOfBounds {
        entity_id: String,
        axis: &'static str,
        raw_bits: i64,
        max_abs_bits: i64,
    },
    BatchDepthExceeded {
        max_depth: usize,
    },
    EmptyBatch,
    NothingToUndo,
    NothingToRedo,
    ZeroHistoryCapacity,
    HistoryCapacityExceeded {
        requested: usize,
        max: usize,
    },
    EntityLimitExceeded {
        max: usize,
    },
    ComponentLimitExceeded {
        entity_id: String,
        max: usize,
    },
}

impl fmt::Display for EditorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateEntityId { id } => write!(f, "duplicate entity id '{id}'"),
            Self::EntityNotFound { id } => write!(f, "entity '{id}' not found"),
            Self::ComponentNotFound { entity_id, key } => {
                write!(f, "component '{key}' not found on entity '{entity_id}'")
            }
            Self::InvalidEntityId { id, reason } => {
                write!(f, "invalid entity id '{id}': {reason}")
            }
            Self::InvalidComponentKey { key, reason } => {
                write!(f, "invalid component key '{key}': {reason}")
            }
            Self::CoordOutOfBounds {
                entity_id,
                axis,
                raw_bits,
                max_abs_bits,
            } => {
                write!(
                    f,
                    "entity '{entity_id}' {axis} coordinate {raw_bits} exceeds |bits| <= {max_abs_bits}"
                )
            }
            Self::BatchDepthExceeded { max_depth } => {
                write!(f, "nested batch depth exceeds maximum {max_depth}")
            }
            Self::EmptyBatch => write!(f, "batch command must contain at least one sub-command"),
            Self::NothingToUndo => write!(f, "undo stack is empty"),
            Self::NothingToRedo => write!(f, "redo stack is empty"),
            Self::ZeroHistoryCapacity => write!(f, "editor history capacity must be >= 1"),
            Self::HistoryCapacityExceeded { requested, max } => {
                write!(
                    f,
                    "editor history capacity {requested} exceeds maximum {max}"
                )
            }
            Self::EntityLimitExceeded { max } => {
                write!(f, "entity count exceeds maximum {max}")
            }
            Self::ComponentLimitExceeded { entity_id, max } => {
                write!(
                    f,
                    "entity '{entity_id}' component count exceeds maximum {max}"
                )
            }
        }
    }
}

impl std::error::Error for EditorError {}

/// Errors returned by live baking a [`crate::SceneIr`] into a runtime [`crate::BakedWorld`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BakeError {
    ValidationFailed(ValidationReport),
    PoolExhausted { capacity: usize },
}

impl fmt::Display for BakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ValidationFailed(report) => {
                write!(
                    f,
                    "scene validation failed with {} diagnostic(s)",
                    report.diagnostics.len()
                )
            }
            Self::PoolExhausted { capacity } => {
                write!(f, "baked world entity pool exhausted (capacity {capacity})")
            }
        }
    }
}

impl std::error::Error for BakeError {}
