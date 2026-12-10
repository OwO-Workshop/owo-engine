//! Argument specifications for core engine, simulation, generation, and play commands.

use super::{ArgSpec, ArgType};

const COMPONENT_KINDS: &[&str] = &["mesh", "collider", "trigger", "script", "tag"];
const CAPTURE_BACKENDS: &[&str] = &["auto", "metal", "vulkan", "fallback"];
const PALETTE_THEMES: &[&str] = &["canyon", "dunes", "alpine", "glacier", "retro"];
const MESH_PRIMITIVES: &[&str] = &["box", "ramp", "pyramid", "pillar"];
const AUDIO_PRESETS: &[&str] = &["engine_idle", "jump", "impact", "ui_click", "skid"];
const SIM_TARGETS: &[&str] = &["core_parity", "active_scene", "sxs-sandbox", "phys06_soak"];
const VIEWPORT_SOURCES: &[&str] = &["scene", "pie"];
const CONFIG_TARGETS: &[&str] = &["artifact", "user_config"];

pub(super) const ARGS_EMPTY: &[ArgSpec] = &[];

pub(super) const ARGS_SCENE_QUERY: &[ArgSpec] = &[
    ArgSpec {
        key: "filter_name",
        cli_flag: "filter-name",
        description: "Optional substring filter matched against entity IDs.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 128,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "component",
        cli_flag: "component",
        description: "Optional component kind filter (mesh, collider, trigger, script, tag).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 32,
        },
        required: false,
        allowed_values: Some(COMPONENT_KINDS),
    },
    ArgSpec {
        key: "enabled_only",
        cli_flag: "enabled-only",
        description: "When true, return only enabled entities.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "limit",
        cli_flag: "limit",
        description: "Maximum number of entities to return (1..=4096).",
        arg_type: ArgType::Uint { min: 1, max: 4096 },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_ENTITY_INSPECT: &[ArgSpec] = &[ArgSpec {
    key: "id",
    cli_flag: "id",
    description: "Canonical entity identifier in the active Scene IR.",
    arg_type: ArgType::String {
        min_len: 1,
        max_len: 128,
    },
    required: true,
    allowed_values: None,
}];

pub(super) const ARGS_LEVEL_VALIDATE: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Optional relative Scene IR path (.ron/.toml) inside artifacts; defaults to live scene.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "max_local_coord",
        cli_flag: "max-local-coord",
        description: "Optional local coordinate ceiling in integer meters (1..=16384).",
        arg_type: ArgType::Uint { min: 1, max: 16384 },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_SIM_RUN: &[ArgSpec] = &[
    ArgSpec {
        key: "seed",
        cli_flag: "seed",
        description: "Deterministic 64-bit world seed (defaults to CORE_PARITY_SEED).",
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
        description: "Number of fixed-point simulation ticks to execute (1..=100000).",
        arg_type: ArgType::Uint {
            min: 1,
            max: 100_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "tick_rate_hz",
        cli_flag: "tick-rate-hz",
        description: "Fixed simulation tick rate in Hz (15..=240).",
        arg_type: ArgType::Uint { min: 15, max: 240 },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "map_hash",
        cli_flag: "map-hash",
        description: "Optional 64-hex map digest (defaults to CORE_PARITY_MAP_HASH).",
        arg_type: ArgType::String {
            min_len: 64,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "target",
        cli_flag: "target",
        description: "Simulation target (core_parity, active_scene, sxs-sandbox, phys06_soak).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 32,
        },
        required: false,
        allowed_values: Some(SIM_TARGETS),
    },
];

pub(super) const ARGS_REPLAY_VERIFY: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative .tape artifact path inside artifacts.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "tape_b64",
        cli_flag: "tape-b64",
        description: "Inline base64url-encoded .tape payload.",
        arg_type: ArgType::String {
            min_len: 8,
            max_len: 196_608,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "expected_state_hash",
        cli_flag: "expected-state-hash",
        description: "Optional 64-hex expected final state_hash.",
        arg_type: ArgType::String {
            min_len: 64,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "expected_chain_hash",
        cli_flag: "expected-chain-hash",
        description: "Optional 64-hex expected final chain_hash.",
        arg_type: ArgType::String {
            min_len: 64,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "target",
        cli_flag: "target",
        description: "Replay verification target (core_parity, active_scene, sxs-sandbox, phys06_soak).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 32,
        },
        required: false,
        allowed_values: Some(SIM_TARGETS),
    },
];

pub(super) const ARGS_REPLAY_BISECT: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative .tape artifact path inside artifacts.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "tape_b64",
        cli_flag: "tape-b64",
        description: "Inline base64url-encoded .tape payload.",
        arg_type: ArgType::String {
            min_len: 8,
            max_len: 196_608,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "corrupt_tick",
        cli_flag: "corrupt-tick",
        description: "Optional 1-indexed tick at which to inject a deterministic candidate perturbation.",
        arg_type: ArgType::Uint {
            min: 1,
            max: 100_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "target",
        cli_flag: "target",
        description: "Replay bisect target (core_parity, active_scene, sxs-sandbox, phys06_soak).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 32,
        },
        required: false,
        allowed_values: Some(SIM_TARGETS),
    },
];

pub(super) const ARGS_VIEWPORT_CAPTURE: &[ArgSpec] = &[
    ArgSpec {
        key: "width",
        cli_flag: "width",
        description: "Capture width in pixels (64..=1920, default 320).",
        arg_type: ArgType::Uint { min: 64, max: 1920 },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "height",
        cli_flag: "height",
        description: "Capture height in pixels (64..=1080, default 180).",
        arg_type: ArgType::Uint { min: 64, max: 1080 },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "output_path",
        cli_flag: "output-path",
        description: "Relative PNG output path inside artifacts (default captures/viewport.png).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "backend",
        cli_flag: "backend",
        description: "Preferred headless capture backend (auto, metal, vulkan, fallback).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: false,
        allowed_values: Some(CAPTURE_BACKENDS),
    },
    ArgSpec {
        key: "camera_x_bits",
        cli_flag: "camera-x-bits",
        description: "Optional camera X position in I48F16 raw bits.",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "camera_y_bits",
        cli_flag: "camera-y-bits",
        description: "Optional camera Y position in I48F16 raw bits.",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "camera_z_bits",
        cli_flag: "camera-z-bits",
        description: "Optional camera Z position in I48F16 raw bits.",
        arg_type: ArgType::Int {
            min: -1_073_741_824,
            max: 1_073_741_824,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "camera_yaw_bam",
        cli_flag: "camera-yaw-bam",
        description: "Optional camera yaw in u32 BAM angle units.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u32::MAX as u64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "source",
        cli_flag: "source",
        description: "Scene source to render (scene, pie, play; default scene).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: false,
        allowed_values: Some(VIEWPORT_SOURCES),
    },
];

pub(super) const ARGS_TELEMETRY_SUMMARY: &[ArgSpec] = &[ArgSpec {
    key: "path",
    cli_flag: "path",
    description: "Optional relative JSONL telemetry path inside artifacts.",
    arg_type: ArgType::String {
        min_len: 1,
        max_len: 256,
    },
    required: false,
    allowed_values: None,
}];

pub(super) const ARGS_SCENE_MUTATE: &[ArgSpec] = &[
    ArgSpec {
        key: "command",
        cli_flag: "command",
        description: "JSON-encoded EditorCommand object to apply transactionally.",
        arg_type: ArgType::JsonObject,
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "undo",
        cli_flag: "undo",
        description: "Undo the most recent EditorBus transaction.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "redo",
        cli_flag: "redo",
        description: "Redo the most recently undone EditorBus transaction.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_PALETTE_GENERATE: &[ArgSpec] = &[
    ArgSpec {
        key: "name",
        cli_flag: "name",
        description: "Palette asset identifier (1..=64 safe chars).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "seed",
        cli_flag: "seed",
        description: "Deterministic 64-bit palette seed.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u64::MAX,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "theme",
        cli_flag: "theme",
        description: "Biome palette theme (canyon, dunes, alpine, glacier, retro).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 32,
        },
        required: false,
        allowed_values: Some(PALETTE_THEMES),
    },
    ArgSpec {
        key: "output_path",
        cli_flag: "output-path",
        description: "Relative output path inside artifacts (default palettes/<name>.json).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_MESH_GENERATE: &[ArgSpec] = &[
    ArgSpec {
        key: "name",
        cli_flag: "name",
        description: "Procedural mesh asset identifier (1..=64 safe chars).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "primitive",
        cli_flag: "primitive",
        description: "Low-poly primitive shape (box, ramp, pyramid, pillar).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 32,
        },
        required: true,
        allowed_values: Some(MESH_PRIMITIVES),
    },
    ArgSpec {
        key: "scale_mm",
        cli_flag: "scale-mm",
        description: "Uniform mesh scale in millimeters (100..=16384000, default 1000).",
        arg_type: ArgType::Uint {
            min: 100,
            max: 16_384_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "output_path",
        cli_flag: "output-path",
        description: "Relative output path inside artifacts (default meshes/<name>.json).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_AUDIO_GENERATE: &[ArgSpec] = &[
    ArgSpec {
        key: "name",
        cli_flag: "name",
        description: "Procedural audio patch identifier (1..=64 safe chars).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "preset",
        cli_flag: "preset",
        description: "Procedural sfxr preset (engine_idle, jump, impact, ui_click, skid).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 32,
        },
        required: true,
        allowed_values: Some(AUDIO_PRESETS),
    },
    ArgSpec {
        key: "seed",
        cli_flag: "seed",
        description: "Deterministic 64-bit synthesis seed.",
        arg_type: ArgType::Uint {
            min: 0,
            max: u64::MAX,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "duration_ms",
        cli_flag: "duration-ms",
        description: "Patch duration in milliseconds (20..=5000, default 250).",
        arg_type: ArgType::Uint { min: 20, max: 5000 },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "output_path",
        cli_flag: "output-path",
        description: "Relative output path inside artifacts (default audio/<name>.sfxr.json).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_TAPE_RECORD_BOT: &[ArgSpec] = &[
    ArgSpec {
        key: "name",
        cli_flag: "name",
        description: "Bot tape identifier (1..=64 safe chars).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "seed",
        cli_flag: "seed",
        description: "Deterministic 64-bit world seed (defaults to CORE_PARITY_SEED).",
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
        description: "Number of ticks to record (1..=100000, default 600).",
        arg_type: ArgType::Uint {
            min: 1,
            max: 100_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "tick_rate_hz",
        cli_flag: "tick-rate-hz",
        description: "Fixed simulation tick rate in Hz (15..=240, default 60).",
        arg_type: ArgType::Uint { min: 15, max: 240 },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "output_path",
        cli_flag: "output-path",
        description: "Relative .tape output path inside artifacts (default tapes/<name>.tape).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "script_path",
        cli_flag: "script-path",
        description: "Optional relative .rhai bot script path inside artifacts defining fn on_input.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "script_source",
        cli_flag: "script-source",
        description: "Optional inline no_float Rhai bot script defining fn on_input(query, input, cmds).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 65_536,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_BASELINE_UPDATE: &[ArgSpec] = &[
    ArgSpec {
        key: "scene_id",
        cli_flag: "scene-id",
        description: "Golden baseline scene identifier (1..=64 safe chars).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "source_path",
        cli_flag: "source-path",
        description: "Relative candidate artifact path inside artifacts.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "target_path",
        cli_flag: "target-path",
        description: "Relative golden baseline destination inside artifacts (default baselines/<scene_id>.png).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "reason",
        cli_flag: "reason",
        description: "Short human-readable rationale shown in the Micro-Approval Card.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_BUILD_PUBLISH_WASM: &[ArgSpec] = &[
    ArgSpec {
        key: "path",
        cli_flag: "path",
        description: "Relative publish bundle directory inside artifacts.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "game",
        cli_flag: "game",
        description: "Target game identifier (default sxs-sandbox).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "dry_run",
        cli_flag: "dry-run",
        description: "When true, stage publish manifest and baked core.lpak without invoking cargo/wasm-opt.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "workspace_root",
        cli_flag: "workspace-root",
        description: "Optional absolute path to the OwO Engine repo root for cargo wasm32 build and web packaging.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 512,
        },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_CONFIG_WRITE: &[ArgSpec] = &[
    ArgSpec {
        key: "toml",
        cli_flag: "toml",
        description: "Validated ~/.config/owo/engine.toml content (must preserve local_only = true).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 65_536,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "output_path",
        cli_flag: "output-path",
        description: "Optional relative path inside artifacts/config/ (or ~/... or /... when target=user_config).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "target",
        cli_flag: "target",
        description: "Write target: artifact (default) or user_config (~/.config/owo/engine.toml).",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 16,
        },
        required: false,
        allowed_values: Some(CONFIG_TARGETS),
    },
];

pub(super) const ARGS_PLAY_SESSION_START: &[ArgSpec] = &[
    ArgSpec {
        key: "seed",
        cli_flag: "seed",
        description: "Deterministic 64-bit world seed (defaults to CORE_PARITY_SEED).",
        arg_type: ArgType::Uint {
            min: 0,
            max: u64::MAX,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "tick_rate_hz",
        cli_flag: "tick-rate-hz",
        description: "Fixed simulation tick rate in Hz (15..=240, default 60).",
        arg_type: ArgType::Uint { min: 15, max: 240 },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "map_hash",
        cli_flag: "map-hash",
        description: "Optional 64-hex map digest (defaults to CORE_PARITY_MAP_HASH).",
        arg_type: ArgType::String {
            min_len: 64,
            max_len: 64,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "snapshot_capacity",
        cli_flag: "snapshot-capacity",
        description: "Bounded SnapshotRing capacity in ticks (1..=4096, default config snapshot_ring_len).",
        arg_type: ArgType::Uint { min: 1, max: 4096 },
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_PLAY_OBSERVE: &[ArgSpec] = &[
    ArgSpec {
        key: "session_id",
        cli_flag: "session-id",
        description: "Active play session identifier returned by play_session_start.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "capture_viewport",
        cli_flag: "capture-viewport",
        description: "When true, render a deterministic offscreen viewport capture PNG.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "export_tape_path",
        cli_flag: "export-tape-path",
        description: "Optional relative ghost .tape output path inside artifacts/tapes/.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "include_tape_b64",
        cli_flag: "include-tape-b64",
        description: "When true, include inline base64url ghost .tape payload.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "close",
        cli_flag: "close",
        description: "When true, cleanly tear down the play session after observing.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_PLAY_ACT: &[ArgSpec] = &[
    ArgSpec {
        key: "session_id",
        cli_flag: "session-id",
        description: "Active play session identifier returned by play_session_start.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "buttons",
        cli_flag: "buttons",
        description: "Canonical InputSnapshot 32-bit button bitmask (0..=4294967295).",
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
        description: "Canonical InputSnapshot lateral axis (-32767..=32767).",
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
        description: "Canonical InputSnapshot forward/back axis (-32767..=32767).",
        arg_type: ArgType::Int {
            min: -32_767,
            max: 32_767,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "ticks",
        cli_flag: "ticks",
        description: "Number of deterministic ticks to hold this InputSnapshot (1..=10000, default 1).",
        arg_type: ArgType::Uint {
            min: 1,
            max: 10_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "expected_tick",
        cli_flag: "expected-tick",
        description: "Optional expected current tick guard; rejects out-of-order act calls.",
        arg_type: ArgType::Uint {
            min: 0,
            max: 100_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "input",
        cli_flag: "input",
        description: "Optional canonical InputSnapshot JSON object {buttons, move_x, move_z}.",
        arg_type: ArgType::JsonObject,
        required: false,
        allowed_values: None,
    },
];

pub(super) const ARGS_PLAY_REWIND: &[ArgSpec] = &[
    ArgSpec {
        key: "session_id",
        cli_flag: "session-id",
        description: "Active play session identifier returned by play_session_start.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 64,
        },
        required: true,
        allowed_values: None,
    },
    ArgSpec {
        key: "target_tick",
        cli_flag: "target-tick",
        description: "Exact target tick to restore from SnapshotRing (mutually exclusive with ticks_back).",
        arg_type: ArgType::Uint {
            min: 0,
            max: 100_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "ticks_back",
        cli_flag: "ticks-back",
        description: "Relative ticks to rewind from current tick (mutually exclusive with target_tick).",
        arg_type: ArgType::Uint {
            min: 1,
            max: 100_000,
        },
        required: false,
        allowed_values: None,
    },
    ArgSpec {
        key: "export_tape_path",
        cli_flag: "export-tape-path",
        description: "Optional relative ghost .tape output path inside artifacts/tapes/ after rewind.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
];
