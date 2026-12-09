//! `schemars` JSON Schema reflection for Scene IR, components, and editor commands/events.

use std::collections::BTreeMap;

use schemars::{Schema, schema_for};

use crate::bus::{EditorCommand, EditorEvent};
use crate::error::IrError;
use crate::ir::{ComponentIr, EntityIr, SceneIr, TransformIr};
use crate::validate::ValidationReport;

/// JSON Schema for the root [`SceneIr`] document.
pub fn scene_ir_schema() -> Schema {
    schema_for!(SceneIr)
}

/// JSON Schema for [`EntityIr`].
pub fn entity_ir_schema() -> Schema {
    schema_for!(EntityIr)
}

/// JSON Schema for [`TransformIr`].
pub fn transform_ir_schema() -> Schema {
    schema_for!(TransformIr)
}

/// JSON Schema for reflected [`ComponentIr`] variants.
pub fn component_ir_schema() -> Schema {
    schema_for!(ComponentIr)
}

/// JSON Schema for [`EditorCommand`].
pub fn editor_command_schema() -> Schema {
    schema_for!(EditorCommand)
}

/// JSON Schema for [`EditorEvent`].
pub fn editor_event_schema() -> Schema {
    schema_for!(EditorEvent)
}

/// JSON Schema for [`ValidationReport`].
pub fn validation_report_schema() -> Schema {
    schema_for!(ValidationReport)
}

/// Serialize a [`Schema`] to pretty-printed deterministic JSON.
pub fn schema_to_json(schema: &Schema) -> Result<String, IrError> {
    serde_json::to_string_pretty(schema).map_err(|err| IrError::JsonEncode(err.to_string()))
}

/// Export all reflected editor IR JSON Schemas keyed by canonical type name.
pub fn reflect_schemas_json() -> Result<BTreeMap<String, String>, IrError> {
    let mut out = BTreeMap::new();
    let entries: [(&str, Schema); 7] = [
        ("ComponentIr", component_ir_schema()),
        ("EditorCommand", editor_command_schema()),
        ("EditorEvent", editor_event_schema()),
        ("EntityIr", entity_ir_schema()),
        ("SceneIr", scene_ir_schema()),
        ("TransformIr", transform_ir_schema()),
        ("ValidationReport", validation_report_schema()),
    ];
    for (name, schema) in entries {
        out.insert(name.to_string(), schema_to_json(&schema)?);
    }
    Ok(out)
}
