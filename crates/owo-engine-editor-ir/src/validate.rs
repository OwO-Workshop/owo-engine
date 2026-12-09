//! Static `level_validate` gate: duplicate IDs, `|coord| <= 16384`, missing assets, and path guards.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ir::{
    ComponentIr, DEFAULT_MAX_LOCAL_COORD, MAX_COMPONENTS_PER_ENTITY, MAX_LOCAL_COORD_BITS,
    MAX_SCENE_ENTITIES, SCENE_IR_VERSION, SceneIr,
};

const MAX_IDENTIFIER_BYTES: usize = 128;

/// Machine-readable diagnostic codes emitted by [`level_validate`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ValidationCode {
    UnsupportedSchemaVersion,
    EntityCapacityExceeded,
    ComponentCapacityExceeded,
    InvalidEntityId,
    DuplicateEntityId,
    InvalidComponentKey,
    DuplicateComponentKind,
    CoordOutOfBounds,
    InvalidScale,
    InvalidCollider,
    InvalidAssetPath,
    MissingAsset,
}

/// Single deterministic diagnostic finding from [`level_validate`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ValidationDiagnostic {
    pub code: ValidationCode,
    pub entity_id: Option<String>,
    pub field: String,
    pub message: String,
}

/// Deterministic summary returned by [`level_validate`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ValidationReport {
    pub ok: bool,
    pub diagnostics: Vec<ValidationDiagnostic>,
}

impl ValidationReport {
    /// Returns `true` when zero diagnostics were recorded.
    #[inline]
    pub const fn is_ok(&self) -> bool {
        self.ok
    }

    /// Returns `true` if any diagnostic matches `code`.
    pub fn has_code(&self, code: ValidationCode) -> bool {
        self.diagnostics.iter().any(|d| d.code == code)
    }
}

/// Configuration and asset catalog for [`level_validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationContext {
    pub max_local_coord: i32,
    pub max_entities: usize,
    pub max_components_per_entity: usize,
    /// When `Some`, every referenced mesh/script asset path must exist in this set.
    pub available_assets: Option<BTreeSet<String>>,
}

impl Default for ValidationContext {
    fn default() -> Self {
        Self {
            max_local_coord: DEFAULT_MAX_LOCAL_COORD,
            max_entities: MAX_SCENE_ENTITIES,
            max_components_per_entity: MAX_COMPONENTS_PER_ENTITY,
            available_assets: None,
        }
    }
}

impl ValidationContext {
    /// Build a validation context that checks asset references against `assets`.
    pub fn with_assets<I, S>(assets: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            available_assets: Some(assets.into_iter().map(Into::into).collect()),
            ..Self::default()
        }
    }

    /// Clamped local coordinate ceiling in whole world units (`0..=16384`).
    #[inline]
    pub fn effective_max_coord(&self) -> i32 {
        self.max_local_coord.clamp(0, DEFAULT_MAX_LOCAL_COORD)
    }

    /// Maximum allowed absolute `I48F16` raw bit coordinate (`|bits| <= max_bits`).
    #[inline]
    pub fn max_coord_bits(&self) -> i64 {
        i64::from(self.effective_max_coord()) << 16
    }
}

/// Validate an entity ID or component key for non-empty, printable, NUL-free, trimmed UTF-8.
pub(crate) fn check_identifier(id: &str) -> Result<(), &'static str> {
    if id.is_empty() {
        return Err("must not be empty");
    }
    if id.len() > MAX_IDENTIFIER_BYTES {
        return Err("exceeds 128 bytes");
    }
    if id.trim() != id {
        return Err("must not have leading or trailing whitespace");
    }
    if id.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err("must not contain NUL or ASCII control characters");
    }
    Ok(())
}

/// Fail-closed relative asset path guard: rejects empty, NUL, control chars, `:`, `\`, leading `/`, `.` and `..`.
pub fn is_safe_relative_asset_path(path: &str) -> bool {
    if path.contains('\\') || path.contains(':') {
        return false;
    }
    if path.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return false;
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
    }
    true
}

/// Check whether `raw_bits` fits within `|raw_bits| <= max_abs_bits` without signed overflow.
#[inline]
pub(crate) fn is_coord_within_bits(raw_bits: i64, max_abs_bits: i64) -> bool {
    raw_bits.unsigned_abs() <= max_abs_bits.unsigned_abs()
}

/// Run static validation checks over a [`SceneIr`] and return a deterministic [`ValidationReport`].
pub fn level_validate(scene: &SceneIr, ctx: &ValidationContext) -> ValidationReport {
    let mut diagnostics = Vec::new();
    let effective_max = ctx.effective_max_coord();
    let max_bits = ctx.max_coord_bits();

    if scene.schema_version != SCENE_IR_VERSION {
        diagnostics.push(ValidationDiagnostic {
            code: ValidationCode::UnsupportedSchemaVersion,
            entity_id: None,
            field: "schema_version".to_string(),
            message: format!(
                "unsupported schema_version {} (expected {SCENE_IR_VERSION})",
                scene.schema_version
            ),
        });
    }

    if scene.entities.len() > ctx.max_entities {
        diagnostics.push(ValidationDiagnostic {
            code: ValidationCode::EntityCapacityExceeded,
            entity_id: None,
            field: "entities".to_string(),
            message: format!(
                "scene has {} entities, exceeding limit {}",
                scene.entities.len(),
                ctx.max_entities
            ),
        });
    }

    let mut seen_ids = BTreeSet::new();
    for entity in &scene.entities {
        let eid = Some(entity.id.clone());

        if let Err(reason) = check_identifier(&entity.id) {
            diagnostics.push(ValidationDiagnostic {
                code: ValidationCode::InvalidEntityId,
                entity_id: eid.clone(),
                field: "id".to_string(),
                message: format!("invalid entity id '{}': {reason}", entity.id),
            });
        } else if !seen_ids.insert(entity.id.as_str()) {
            diagnostics.push(ValidationDiagnostic {
                code: ValidationCode::DuplicateEntityId,
                entity_id: eid.clone(),
                field: "id".to_string(),
                message: format!("duplicate entity id '{}'", entity.id),
            });
        }

        let pos = entity.transform.position;
        for (axis, bits) in [
            ("position.x", pos.x_bits),
            ("position.y", pos.y_bits),
            ("position.z", pos.z_bits),
        ] {
            if !is_coord_within_bits(bits, max_bits) {
                diagnostics.push(ValidationDiagnostic {
                    code: ValidationCode::CoordOutOfBounds,
                    entity_id: eid.clone(),
                    field: format!("transform.{axis}"),
                    message: format!(
                        "{axis} raw bits {bits} exceed |coord| <= {effective_max} (|bits| <= {max_bits})"
                    ),
                });
            }
        }

        let scale = entity.transform.scale;
        for (axis, bits) in [
            ("scale.x", scale.x_bits),
            ("scale.y", scale.y_bits),
            ("scale.z", scale.z_bits),
        ] {
            if bits <= 0 || !is_coord_within_bits(i64::from(bits), MAX_LOCAL_COORD_BITS) {
                diagnostics.push(ValidationDiagnostic {
                    code: ValidationCode::InvalidScale,
                    entity_id: eid.clone(),
                    field: format!("transform.{axis}"),
                    message: format!("{axis} raw bits {bits} must be positive and within bounds"),
                });
            }
        }

        if entity.components.len() > ctx.max_components_per_entity {
            diagnostics.push(ValidationDiagnostic {
                code: ValidationCode::ComponentCapacityExceeded,
                entity_id: eid.clone(),
                field: "components".to_string(),
                message: format!(
                    "entity '{}' has {} components, exceeding limit {}",
                    entity.id,
                    entity.components.len(),
                    ctx.max_components_per_entity
                ),
            });
        }

        let mut has_mesh = false;
        let mut has_script = false;
        let mut has_collider = false;

        for (key, component) in &entity.components {
            if let Err(reason) = check_identifier(key) {
                diagnostics.push(ValidationDiagnostic {
                    code: ValidationCode::InvalidComponentKey,
                    entity_id: eid.clone(),
                    field: format!("components.{key}"),
                    message: format!("invalid component key '{key}': {reason}"),
                });
            }

            match component {
                ComponentIr::MeshRef { asset_path, .. } => {
                    if has_mesh {
                        diagnostics.push(ValidationDiagnostic {
                            code: ValidationCode::DuplicateComponentKind,
                            entity_id: eid.clone(),
                            field: format!("components.{key}"),
                            message: "entity may declare at most one mesh_ref component"
                                .to_string(),
                        });
                    }
                    has_mesh = true;
                    validate_asset_ref(
                        &mut diagnostics,
                        eid.as_ref(),
                        &format!("components.{key}.asset_path"),
                        asset_path,
                        ctx,
                    );
                }
                ComponentIr::ScriptRef { script_path, .. } => {
                    if has_script {
                        diagnostics.push(ValidationDiagnostic {
                            code: ValidationCode::DuplicateComponentKind,
                            entity_id: eid.clone(),
                            field: format!("components.{key}"),
                            message: "entity may declare at most one script_ref component"
                                .to_string(),
                        });
                    }
                    has_script = true;
                    validate_asset_ref(
                        &mut diagnostics,
                        eid.as_ref(),
                        &format!("components.{key}.script_path"),
                        script_path,
                        ctx,
                    );
                }
                ComponentIr::Collider { half_extents, .. } => {
                    if has_collider {
                        diagnostics.push(ValidationDiagnostic {
                            code: ValidationCode::DuplicateComponentKind,
                            entity_id: eid.clone(),
                            field: format!("components.{key}"),
                            message: "entity may declare at most one collider component"
                                .to_string(),
                        });
                    }
                    has_collider = true;
                    validate_extents(
                        &mut diagnostics,
                        eid.as_ref(),
                        key,
                        *half_extents,
                        pos,
                        effective_max,
                        max_bits,
                    );
                }
                ComponentIr::Trigger { half_extents, .. } => {
                    validate_extents(
                        &mut diagnostics,
                        eid.as_ref(),
                        key,
                        *half_extents,
                        pos,
                        effective_max,
                        max_bits,
                    );
                }
                ComponentIr::Tag { .. } => {}
            }
        }
    }

    diagnostics.sort();
    ValidationReport {
        ok: diagnostics.is_empty(),
        diagnostics,
    }
}

fn validate_extents(
    diagnostics: &mut Vec<ValidationDiagnostic>,
    entity_id: Option<&String>,
    key: &str,
    half_extents: crate::ir::IrFixedVec3,
    pos: crate::ir::IrWorldVec3,
    effective_max: i32,
    max_bits: i64,
) {
    for (axis, ext_bits, pos_bits) in [
        ("x", half_extents.x_bits, pos.x_bits),
        ("y", half_extents.y_bits, pos.y_bits),
        ("z", half_extents.z_bits, pos.z_bits),
    ] {
        if ext_bits <= 0 {
            diagnostics.push(ValidationDiagnostic {
                code: ValidationCode::InvalidCollider,
                entity_id: entity_id.cloned(),
                field: format!("components.{key}.half_extents.{axis}"),
                message: format!("half_extents.{axis} must be > 0 (got {ext_bits})"),
            });
            continue;
        }
        let ext_i64 = i64::from(ext_bits);
        let min_bound = pos_bits.checked_sub(ext_i64);
        let max_bound = pos_bits.checked_add(ext_i64);
        let in_bounds = matches!(
            (min_bound, max_bound),
            (Some(lo), Some(hi))
                if is_coord_within_bits(lo, max_bits) && is_coord_within_bits(hi, max_bits)
        );
        if !in_bounds {
            diagnostics.push(ValidationDiagnostic {
                code: ValidationCode::CoordOutOfBounds,
                entity_id: entity_id.cloned(),
                field: format!("components.{key}.half_extents.{axis}"),
                message: format!("bounds along {axis} exceed |coord| <= {effective_max}"),
            });
        }
    }
}

fn validate_asset_ref(
    diagnostics: &mut Vec<ValidationDiagnostic>,
    entity_id: Option<&String>,
    field: &str,
    path: &str,
    ctx: &ValidationContext,
) {
    if !is_safe_relative_asset_path(path) {
        diagnostics.push(ValidationDiagnostic {
            code: ValidationCode::InvalidAssetPath,
            entity_id: entity_id.cloned(),
            field: field.to_string(),
            message: format!("unsafe or invalid relative asset path '{path}'"),
        });
        return;
    }
    if let Some(catalog) = &ctx.available_assets
        && !catalog.contains(path)
    {
        diagnostics.push(ValidationDiagnostic {
            code: ValidationCode::MissingAsset,
            entity_id: entity_id.cloned(),
            field: field.to_string(),
            message: format!("missing referenced asset '{path}'"),
        });
    }
}
