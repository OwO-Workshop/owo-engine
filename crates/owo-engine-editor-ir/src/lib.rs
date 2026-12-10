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
#![deny(clippy::cast_possible_truncation)]

pub mod bake;
pub mod bus;
pub mod determinism;
pub mod error;
pub mod hud;
pub mod inspector;
pub mod ir;
pub mod mirror;
pub mod schema;
pub mod validate;
pub mod viewport;

pub use bake::{
    BakedEntity, BakedInput, BakedScene, BakedWorld, ENTITY_FLAG_COLLIDER_STATIC,
    ENTITY_FLAG_ENABLED, ENTITY_FLAG_HAS_COLLIDER, ENTITY_FLAG_HAS_MESH, ENTITY_FLAG_HAS_SCRIPT,
    ENTITY_FLAG_HAS_TRIGGER, MAX_BAKED_ENTITIES, bake_scene,
};
pub use bus::{
    DEFAULT_MAX_HISTORY, EditorBus, EditorCommand, EditorEvent, MAX_BATCH_DEPTH,
    MAX_HISTORY_CAPACITY,
};
pub use determinism::{
    ApprovalAction, ApprovalCardStatus, BAKED_INPUT_BYTE_WIDTH, BisectDiffView, BisectFieldDiff,
    DeterminismError, MAX_APPROVAL_CARDS, MAX_SCRUBBER_TICKS, MicroApprovalCard,
    MicroApprovalQueue, PIE_DEFAULT_SNAPSHOT_CAPACITY, PieMode, PieRestoreReport, PieSession,
    PieSnapshotSummary, ReplayScrubber, ResimulateReport, ScrubberSeekResult,
    baked_input_from_le_bytes, baked_input_to_le_bytes, run_baked_replay_bisect,
};
pub use error::{BakeError, EditorError, IrError};
pub use hud::{
    EDITOR_HUD_FLAG_DOCKED_METAL_STAGE, EDITOR_HUD_FLAG_PACING_OVER_BUDGET,
    EDITOR_HUD_FLAG_STRICT_CSP_UNMODIFIED, EDITOR_HUD_FLAG_VIEWPORT_VISIBLE,
    EDITOR_HUD_HASH_OFFSET, EDITOR_HUD_SCHEMA_VERSION, EDITOR_HUD_SLOT_COUNT, EditorHudSlot,
    EditorHudTelemetry,
};
pub use inspector::{
    EntityInspectorView, InspectorField, InspectorFieldKind, InspectorPatch, MAX_MODULAR_KIT_TRIS,
    ModularKitItem, PALETTE_LUT_LEN, Palette256, PaletteEntry, PalettePreset,
    build_inspector_command, default_modular_kit, generate_palette_256, inspect_entity,
};
pub use ir::{
    ComponentIr, DEFAULT_MAX_LOCAL_COORD, EntityIr, IrFixedVec3, IrWorldVec3,
    MAX_COMPONENTS_PER_ENTITY, MAX_IR_BYTES, MAX_LOCAL_COORD_BITS, MAX_SCENE_ENTITIES,
    SCENE_IR_VERSION, SceneFormat, SceneIr, TransformIr,
};
pub use mirror::{
    AgentCameraFocus, AgentMirrorSession, ControlOwner, MAX_ACTIVITY_FEED, MirrorActivityEntry,
    MirrorActivityKind, MirrorError, TakeoverReceipt,
};
pub use schema::{
    component_ir_schema, editor_command_schema, reflect_editor_ui_schemas_json,
    reflect_schemas_json, scene_ir_schema,
};
pub use validate::{
    ValidationCode, ValidationContext, ValidationDiagnostic, ValidationReport,
    is_safe_relative_asset_path, level_validate,
};
pub use viewport::{
    DEFAULT_PICK_HALF_EXTENT_BITS, DEFAULT_ROTATE_SNAP_BAM, DEFAULT_SCALE_SNAP_BITS,
    DEFAULT_TRANSLATE_SNAP_BITS, FRAME_BUDGET_60HZ_US, FRAME_BUDGET_120HZ_US, FramePacingStats,
    GizmoAxis, GizmoDragInput, GizmoMode, GizmoSnapConfig, IntAabb, IntRay,
    MAX_BACKING_SCALE_MILLI, MAX_GIZMO_SCALE_BITS, MAX_VIEWPORT_DIM_PX, MIN_BACKING_SCALE_MILLI,
    MIN_GIZMO_SCALE_BITS, PickHit, StageRectSnapshot, ViewportPath, ViewportState,
    quantize_gizmo_drag, raycast_pick_scene, snap_bam, snap_i32, snap_i64,
};
