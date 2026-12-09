//! Editable git-friendly Scene/Project IR (`.ron`/`.toml`), `schemars` component reflection,
//! transactional `EditorCommand`/`EditorEvent` undo/redo bus, static `level_validate`, and
//! byte-reproducible live bake to runtime [`BakedWorld`].
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]

pub mod bake;
pub mod bus;
pub mod error;
pub mod ir;
pub mod schema;
pub mod validate;

pub use bake::{
    BakedEntity, BakedInput, BakedScene, BakedWorld, ENTITY_FLAG_COLLIDER_STATIC,
    ENTITY_FLAG_ENABLED, ENTITY_FLAG_HAS_COLLIDER, ENTITY_FLAG_HAS_MESH, ENTITY_FLAG_HAS_SCRIPT,
    ENTITY_FLAG_HAS_TRIGGER, MAX_BAKED_ENTITIES, bake_scene,
};
pub use bus::{DEFAULT_MAX_HISTORY, EditorBus, EditorCommand, EditorEvent, MAX_BATCH_DEPTH};
pub use error::{BakeError, EditorError, IrError};
pub use ir::{
    ComponentIr, DEFAULT_MAX_LOCAL_COORD, EntityIr, IrFixedVec3, IrWorldVec3,
    MAX_COMPONENTS_PER_ENTITY, MAX_IR_BYTES, MAX_LOCAL_COORD_BITS, MAX_SCENE_ENTITIES,
    SCENE_IR_VERSION, SceneFormat, SceneIr, TransformIr,
};
pub use schema::{
    component_ir_schema, editor_command_schema, editor_event_schema, entity_ir_schema,
    reflect_schemas_json, scene_ir_schema, schema_to_json, transform_ir_schema,
    validation_report_schema,
};
pub use validate::{
    ValidationCode, ValidationContext, ValidationDiagnostic, ValidationReport,
    is_safe_relative_asset_path, level_validate,
};
