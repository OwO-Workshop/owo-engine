//! Argument specifications for CTRL-07 agent-user parity commands (GAP-01..GAP-15).

use super::{ArgSpec, ArgType};

const SCENE_FORMATS: &[&str] = &["ron", "toml"];
const SCRIPT_MODES: &[&str] = &["eval", "hook", "procgen", "bot"];
const SCRIPT_HOOKS: &[&str] = &["on_init", "on_tick", "on_trigger", "on_input"];
const JOB_KINDS: &[&str] = &["build", "bake", "soak", "subprocess"];
const JOB_STATUSES: &[&str] = &["queued", "running", "succeeded", "failed", "cancelled"];
const ALLOWED_BINARIES: &[&str] = &["blender", "cargo", "wasm-opt"];
const PIE_ACTIONS: &[&str] = &[
    "play",
    "pause",
    "resume",
    "step_forward",
    "step_backward",
    "stop",
    "status",
];
const SCRUB_ACTIONS: &[&str] = &["load", "seek", "edit_resim", "status"];
const MIRROR_ACTIONS: &[&str] = &["watch_agent", "take_over", "set_camera", "set_selection"];

// ---------------------------------------------------------------------------
// CTRL-07: 100% Agent-User Action Parity ArgSpecs (GAP-01..GAP-15)
// ---------------------------------------------------------------------------

pub(super) const ARGS_SCENE_LOAD: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative .ron or .toml Scene IR path inside artifacts (mutually exclusive with content).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "content",
        cli_flag: "content",
        description: "Inline .ron or .toml Scene IR text (mutually exclusive with path).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 196_608,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "format",
        cli_flag: "format",
        description: "Scene IR serialization format (ron or toml; inferred from path extension if omitted).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 8,
        },
        required: false,
        allowed_values: Some(SCENE_FORMATS),
    },
];

pub(super) const ARGS_SCENE_SAVE: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative output path inside artifacts/scenes/ (e.g. scenes/level.ron or scenes/level.toml).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "format",
        cli_flag: "format",
        description: "Scene IR serialization format (ron or toml; inferred from path extension if omitted).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 8,
        },
        required: false,
        allowed_values: Some(SCENE_FORMATS),
    },
];

pub(super) const ARGS_SCRIPT_COMPILE: &[ArgSpec] = &[
    ArgSpec {
        key: "source",
        cli_flag: "source",
        description: "Inline no_float Rhai script source (mutually exclusive with path).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 65_536,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative .rhai script path inside artifacts (mutually exclusive with source).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "script_id",
        cli_flag: "script-id",
        description: "Optional logical script identifier (default inline).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_SCRIPT_RUN: &[ArgSpec] = &[
    ArgSpec {
        key: "source",
        cli_flag: "source",
        description: "Inline no_float Rhai script source (mutually exclusive with path).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 65_536,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative .rhai script path inside artifacts (mutually exclusive with source).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "script_id",
        cli_flag: "script-id",
        description: "Optional logical script identifier (default script_0).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "mode",
        cli_flag: "mode",
        description: "Execution mode: eval (default), hook, procgen, or bot.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: false,
        allowed_values: Some(SCRIPT_MODES),
    },
    ArgSpec {
        key: "hook",
        cli_flag: "hook",
        description: "Lifecycle hook name when mode=hook (on_init, on_tick, on_trigger, on_input).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: false,
        allowed_values: Some(SCRIPT_HOOKS),
    },
    ArgSpec {
        key: "seed",
        cli_flag: "seed",
        description: "Deterministic 64-bit world seed for procgen/bot runs.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u64::MAX,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "ticks",
        cli_flag: "ticks",
        description: "Number of ticks to execute when mode=bot (1..=10000, default 10).",
        arg_type: ArgType::Uint {
            min: 1,
            max: 10_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "params",
        cli_flag: "params",
        description: "Optional JSON object of integer/string/bool scope variables.",
        arg_type: ArgType::JsonObject,
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_SCRIPT_HOT_RELOAD: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative .rhai script path inside artifacts to validate and hot-reload.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "script_id",
        cli_flag: "script-id",
        description: "Optional logical script identifier (defaults to file stem).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "tick",
        cli_flag: "tick",
        description: "Simulation tick index at which the reload is staged (default 0).",
        arg_type: ArgType::Uint {
            min: 0,
            max: u64::MAX,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_ASSET_BAKE: &[ArgSpec] = &[
    ArgSpec {
        key: "project_name",
        cli_flag: "project-name",
        description: "Logical project name for the bake (default default).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "scene_path",
        cli_flag: "scene-path",
        description: "Optional relative .ron/.toml Scene IR path inside artifacts; defaults to live EditorBus scene.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "glb_path",
        cli_flag: "glb-path",
        description: "Optional relative .glb mesh path inside artifacts for SIM collider extraction.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "output_dir",
        cli_flag: "output-dir",
        description: "Relative output directory inside artifacts/bakes/ (default bakes/default).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "world_seed",
        cli_flag: "world-seed",
        description: "Optional deterministic 64-bit world seed override.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u64::MAX,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_ASSET_INSPECT: &[ArgSpec] = &[ArgSpec {
    key: "path",
    cli_flag: "path",
    description: "Relative .lpak archive path inside artifacts to decode and inspect.",
    arg_type: ArgType::String {
        min_len: 1,
        max_len: 256,
    },
    required: true,
    allowed_values: None,
}];

pub(super) const ARGS_JOB_SUBMIT: &[ArgSpec] = &[
    ArgSpec {
        key: "kind",
        cli_flag: "kind",
        description: "Job class: build, bake, soak, or subprocess.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: true,
        allowed_values: Some(JOB_KINDS),
    },
    ArgSpec {
        key: "label",
        cli_flag: "label",
        description: "Human-readable job label (1..=128 chars).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 128,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "binary",
        cli_flag: "binary",
        description: "Allowlisted binary when kind=subprocess (blender, cargo, wasm-opt).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: false,
        allowed_values: Some(ALLOWED_BINARIES),
    },
    ArgSpec {
        key: "args",
        cli_flag: "args",
        description: "Optional JSON object carrying argv array or soak/bake parameters.",
        arg_type: ArgType::JsonObject,
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "timeout_ms",
        cli_flag: "timeout-ms",
        description: "Subprocess timeout in milliseconds (100..=600000, default 30000).",
        arg_type: ArgType::Uint {
            min: 100,
            max: 600_000,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_JOB_ID: &[ArgSpec] = &[ArgSpec {
    key: "job_id",
    cli_flag: "job-id",
    description: "Job identifier returned by engine.job_submit.",
    arg_type: ArgType::String {
        min_len: 1,
        max_len: 64,
    },
    required: true,
    allowed_values: None,
}];

pub(super) const ARGS_JOB_LIST: &[ArgSpec] = &[ArgSpec {
    key: "status",
    cli_flag: "status",
    description: "Optional status filter (queued, running, succeeded, failed, cancelled).",
    arg_type: ArgType::String {
        min_len: 1,
        max_len: 16,
    },
    required: false,
    allowed_values: Some(JOB_STATUSES),
}];

pub(super) const ARGS_BLENDER_EXPORT: &[ArgSpec] = &[
    ArgSpec {
        key: "blend_path",
        cli_flag: "blend-path",
        description: "Relative .blend input path inside artifacts.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "output_path",
        cli_flag: "output-path",
        description: "Relative .glb output path inside artifacts/meshes/.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "timeout_ms",
        cli_flag: "timeout-ms",
        description: "Blender subprocess timeout in milliseconds (100..=600000).",
        arg_type: ArgType::Uint {
            min: 100,
            max: 600_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "dry_run",
        cli_flag: "dry-run",
        description: "When true, validate argv and Blender path without spawning Blender.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_WATCHER_RELOAD: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Optional relative .ron/.toml scene path inside artifacts to atomically reload.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "debounce_ms",
        cli_flag: "debounce-ms",
        description: "Optional watcher debounce window in milliseconds (10..=5000, default 50).",
        arg_type: ArgType::Uint {
            min: 10,
            max: 5_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "start",
        cli_flag: "start",
        description: "When true, start or restart the live WorkspaceWatcher on the artifacts directory.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_PIE_CONTROL: &[ArgSpec] = &[
    ArgSpec {
        key: "action",
        cli_flag: "action",
        description: "PIE lifecycle action (play, pause, resume, step_forward, step_backward, stop, status).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: true,
        allowed_values: Some(PIE_ACTIONS),
    },
    ArgSpec {
        key: "move_x",
        cli_flag: "move-x",
        description: "Optional BakedInput lateral axis for step_forward (-32767..=32767).",
        arg_type: ArgType::Int {
            min: -32_767,
            max: 32_767,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "move_z",
        cli_flag: "move-z",
        description: "Optional BakedInput forward axis for step_forward (-32767..=32767).",
        arg_type: ArgType::Int {
            min: -32_767,
            max: 32_767,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "input_ref_yaw",
        cli_flag: "input-ref-yaw",
        description: "Optional BakedInput camera-relative yaw in u32 BAM.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u32::MAX as u64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "buttons",
        cli_flag: "buttons",
        description: "Optional BakedInput 32-bit button bitmask.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u32::MAX as u64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "ticks",
        cli_flag: "ticks",
        description: "Number of ticks to step forward (1..=1000, default 1).",
        arg_type: ArgType::Uint { min: 1, max: 1_000 },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_REPLAY_SCRUB: &[ArgSpec] = &[
    ArgSpec {
        key: "action",
        cli_flag: "action",
        description: "Scrubber action: load, seek, edit_resim, or status.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: true,
        allowed_values: Some(SCRUB_ACTIONS),
    },
    ArgSpec {
        key: "target_tick",
        cli_flag: "target-tick",
        description: "Target tick index for seek or edit_resim.",
        arg_type: ArgType::Uint {
            min: 0,
            max: 100_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "ticks",
        cli_flag: "ticks",
        description: "Timeline length in ticks when action=load (1..=10000, default 60).",
        arg_type: ArgType::Uint {
            min: 1,
            max: 10_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "tick_rate_hz",
        cli_flag: "tick-rate-hz",
        description: "Tick rate in Hz when action=load (15..=240, default 60).",
        arg_type: ArgType::Uint { min: 15, max: 240 },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "move_x",
        cli_flag: "move-x",
        description: "Edited lateral axis for edit_resim (-32767..=32767).",
        arg_type: ArgType::Int {
            min: -32_767,
            max: 32_767,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "move_z",
        cli_flag: "move-z",
        description: "Edited forward axis for edit_resim (-32767..=32767).",
        arg_type: ArgType::Int {
            min: -32_767,
            max: 32_767,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "input_ref_yaw",
        cli_flag: "input-ref-yaw",
        description: "Edited camera-relative yaw in u32 BAM for edit_resim.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u32::MAX as u64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "buttons",
        cli_flag: "buttons",
        description: "Edited 32-bit button bitmask for edit_resim.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u32::MAX as u64,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_MIRROR_CONTROL: &[ArgSpec] = &[
    ArgSpec {
        key: "action",
        cli_flag: "action",
        description: "Mirror action: watch_agent, take_over, set_camera, or set_selection.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: true,
        allowed_values: Some(MIRROR_ACTIONS),
    },
    ArgSpec {
        key: "agent_id",
        cli_flag: "agent-id",
        description: "Logical agent identifier for watch_agent (default agent).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "entity_id",
        cli_flag: "entity-id",
        description: "Target entity identifier for set_selection / set_camera.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 128,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "position_x_bits",
        cli_flag: "position-x-bits",
        description: "Camera X position in I48F16 bits for set_camera.",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "position_y_bits",
        cli_flag: "position-y-bits",
        description: "Camera Y position in I48F16 bits for set_camera.",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "position_z_bits",
        cli_flag: "position-z-bits",
        description: "Camera Z position in I48F16 bits for set_camera.",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "yaw_bam",
        cli_flag: "yaw-bam",
        description: "Camera yaw in u32 BAM for set_camera.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u32::MAX as u64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "buttons",
        cli_flag: "buttons",
        description: "Optional override InputSnapshot buttons bitmask for take_over.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u32::MAX as u64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "move_x",
        cli_flag: "move-x",
        description: "Optional override InputSnapshot move_x for take_over (-32767..=32767).",
        arg_type: ArgType::Int {
            min: -32_767,
            max: 32_767,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "move_z",
        cli_flag: "move-z",
        description: "Optional override InputSnapshot move_z for take_over (-32767..=32767).",
        arg_type: ArgType::Int {
            min: -32_767,
            max: 32_767,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_VIEWPORT_PICK: &[ArgSpec] = &[
    ArgSpec {
        key: "origin_x_bits",
        cli_flag: "origin-x-bits",
        description: "Ray origin X in I48F16 bits (default 0).",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "origin_y_bits",
        cli_flag: "origin-y-bits",
        description: "Ray origin Y in I48F16 bits (default 0).",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "origin_z_bits",
        cli_flag: "origin-z-bits",
        description: "Ray origin Z in I48F16 bits (default -327680 = -5.0).",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "dir_x_bits",
        cli_flag: "dir-x-bits",
        description: "Ray direction X in I16F16 bits (default 0).",
        arg_type: ArgType::Int {
            min: i32::MIN as i64,
            max: i32::MAX as i64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "dir_y_bits",
        cli_flag: "dir-y-bits",
        description: "Ray direction Y in I16F16 bits (default 0).",
        arg_type: ArgType::Int {
            min: i32::MIN as i64,
            max: i32::MAX as i64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "dir_z_bits",
        cli_flag: "dir-z-bits",
        description: "Ray direction Z in I16F16 bits (default 65536 = +1.0).",
        arg_type: ArgType::Int {
            min: i32::MIN as i64,
            max: i32::MAX as i64,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_ARTIFACTS_LIST: &[ArgSpec] = &[
    ArgSpec {
        key: "subdir",
        cli_flag: "subdir",
        description: "Optional relative subdirectory inside artifacts to list.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "limit",
        cli_flag: "limit",
        description: "Maximum number of artifact entries to return (1..=1024, default 256).",
        arg_type: ArgType::Uint { min: 1, max: 1_024 },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_APPROVAL_DENY: &[ArgSpec] = &[ArgSpec {
    key: "approval_id",
    cli_flag: "approval-id",
    description: "Pending Micro-Approval Card identifier (apr_...) to deny.",
    arg_type: ArgType::String {
        min_len: 1,
        max_len: 128,
    },
    required: true,
    allowed_values: None,
}];
