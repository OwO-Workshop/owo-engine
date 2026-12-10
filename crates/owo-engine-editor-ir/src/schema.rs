//! `schemars` JSON Schema reflection for Scene IR, components, and editor commands/events.

use std::collections::BTreeMap;

use schemars::{Schema, schema_for};

use crate::bus::{EditorCommand, EditorEvent};
use crate::error::IrError;
use crate::inspector::{EntityInspectorView, InspectorPatch, ModularKitItem, Palette256};
use crate::ir::{ComponentIr, EntityIr, SceneIr, TransformIr};
use crate::validate::ValidationReport;
use crate::viewport::{GizmoDragInput, PickHit, StageRectSnapshot, ViewportState};

/// JSON Schema for the root [`SceneIr`] document.
pub fn scene_ir_schema() -> Schema {
    schema_for!(SceneIr)
}

/// JSON Schema for reflected [`ComponentIr`] variants.
pub fn component_ir_schema() -> Schema {
    schema_for!(ComponentIr)
}

/// JSON Schema for [`EditorCommand`].
pub fn editor_command_schema() -> Schema {
    schema_for!(EditorCommand)
}

/// Export all reflected editor IR JSON Schemas keyed by canonical type name.
pub fn reflect_schemas_json() -> Result<BTreeMap<String, String>, IrError> {
    let entries: [(&str, Schema); 7] = [
        ("ComponentIr", component_ir_schema()),
        ("EditorCommand", editor_command_schema()),
        ("EditorEvent", schema_for!(EditorEvent)),
        ("EntityIr", schema_for!(EntityIr)),
        ("SceneIr", scene_ir_schema()),
        ("TransformIr", schema_for!(TransformIr)),
        ("ValidationReport", schema_for!(ValidationReport)),
    ];
    let mut out = BTreeMap::new();
    for (name, schema) in entries {
        let json = serde_json::to_string_pretty(&schema)
            .map_err(|err| IrError::JsonEncode(err.to_string()))?;
        out.insert(name.to_string(), json);
    }
    Ok(out)
}

/// Export reflected JSON Schemas for `owo ui engine` viewport, gizmo, inspector, and catalog types.
pub fn reflect_editor_ui_schemas_json() -> Result<BTreeMap<String, String>, IrError> {
    let entries: [(&str, Schema); 8] = [
        ("EntityInspectorView", schema_for!(EntityInspectorView)),
        ("GizmoDragInput", schema_for!(GizmoDragInput)),
        ("InspectorPatch", schema_for!(InspectorPatch)),
        ("ModularKitItem", schema_for!(ModularKitItem)),
        ("Palette256", schema_for!(Palette256)),
        ("PickHit", schema_for!(PickHit)),
        ("StageRectSnapshot", schema_for!(StageRectSnapshot)),
        ("ViewportState", schema_for!(ViewportState)),
    ];
    let mut out = BTreeMap::new();
    for (name, schema) in entries {
        let json = serde_json::to_string_pretty(&schema)
            .map_err(|err| IrError::JsonEncode(err.to_string()))?;
        out.insert(name.to_string(), json);
    }
    Ok(out)
}
