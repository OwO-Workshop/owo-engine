//! Canonical `owo-ctl/v1` `AbilityManifest`, MCP tool specs (`owo_engine_*`), and 1:1
//! `bin/owo engine <group> <verb>` CLI metadata for OwO Engine (`service_id = "engine"`).

use owo_ctl::{AbilityManifest, CommandSpec, EventSpec, RiskTier, SurfaceSpec};
use serde_json::{Map, Value};

use crate::mcp::{McpPolicy, PolicyDecision};

/// Canonical OwO Engine service identifier (`share/owo/components/engine.json`).
pub const ENGINE_SERVICE_ID: &str = "engine";

/// Argument value type shared 1:1 between JSON Schema validation and `bin/owo engine` CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgType {
    String { min_len: usize, max_len: usize },
    Uint { min: u64, max: u64 },
    Int { min: i64, max: i64 },
    Bool,
    JsonObject,
}

/// Single argument / CLI flag specification shared 1:1 across MCP and `bin/owo engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArgSpec {
    /// JSON argument key (e.g. `"output_path"`).
    pub key: &'static str,
    /// Canonical `bin/owo engine` CLI flag name without leading `--` (e.g. `"output-path"`).
    pub cli_flag: &'static str,
    /// Human-readable description for schema and `--help`.
    pub description: &'static str,
    /// Expected value type and bounds.
    pub arg_type: ArgType,
    /// Whether the argument is required when invoking the command.
    pub required: bool,
    /// Optional fixed set of allowed string values (`enum` in JSON Schema).
    pub allowed_values: Option<&'static [&'static str]>,
}

/// Canonical 1:1 definition binding an `engine.*` RPC command, `owo_engine_*` MCP tool,
/// `bin/owo engine <cli_group> <cli_verb>` CLI action, and Pillar 5 `RiskTier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineToolSpec {
    /// `owo-ctl/v1` command name (e.g. `"engine.scene_query"`).
    pub command: &'static str,
    /// MCP wire tool name (e.g. `"owo_engine_scene_query"`).
    pub mcp_name: &'static str,
    /// CLI group token in `bin/owo engine <group> <verb>` (e.g. `"scene"`).
    pub cli_group: &'static str,
    /// CLI verb token in `bin/owo engine <group> <verb>` (e.g. `"query"`). Empty for 1-token verbs.
    pub cli_verb: &'static str,
    /// Description shared across `AbilityManifest`, MCP, and CLI `--help`.
    pub description: &'static str,
    /// Pillar 5 risk tier (`ReadOnly`, `Write`, or `Privileged`).
    pub risk_tier: RiskTier,
    /// Whether Pillar 5 Micro-Approval Card confirmation is mandatory.
    pub requires_approval: bool,
    /// Strict argument/flag definitions (`additionalProperties: false`).
    pub args: &'static [ArgSpec],
}

impl EngineToolSpec {
    /// Builds a strict JSON Schema (`additionalProperties: false`) for this tool's input object.
    #[must_use]
    pub fn input_schema(&self) -> Map<String, Value> {
        let mut props = Map::new();
        let mut required = Vec::new();
        for arg in self.args {
            let mut prop = Map::new();
            prop.insert("description".into(), Value::String(arg.description.into()));
            match arg.arg_type {
                ArgType::String { min_len, max_len } => {
                    prop.insert("type".into(), Value::String("string".into()));
                    prop.insert("minLength".into(), Value::from(min_len as u64));
                    prop.insert("maxLength".into(), Value::from(max_len as u64));
                }
                ArgType::Uint { min, max } => {
                    prop.insert("type".into(), Value::String("integer".into()));
                    prop.insert("minimum".into(), Value::from(min));
                    prop.insert("maximum".into(), Value::from(max));
                }
                ArgType::Int { min, max } => {
                    prop.insert("type".into(), Value::String("integer".into()));
                    prop.insert("minimum".into(), Value::from(min));
                    prop.insert("maximum".into(), Value::from(max));
                }
                ArgType::Bool => {
                    prop.insert("type".into(), Value::String("boolean".into()));
                }
                ArgType::JsonObject => {
                    prop.insert("type".into(), Value::String("object".into()));
                }
            }
            if let Some(allowed) = arg.allowed_values {
                prop.insert(
                    "enum".into(),
                    Value::Array(allowed.iter().map(|s| Value::String((*s).into())).collect()),
                );
            }
            props.insert(arg.key.into(), Value::Object(prop));
            if arg.required {
                required.push(Value::String(arg.key.into()));
            }
        }

        let mut schema = Map::new();
        schema.insert("type".into(), Value::String("object".into()));
        schema.insert("properties".into(), Value::Object(props));
        if !required.is_empty() {
            schema.insert("required".into(), Value::Array(required));
        }
        schema.insert("additionalProperties".into(), Value::Bool(false));
        schema
    }
}

const COMPONENT_KINDS: &[&str] = &["mesh", "collider", "trigger", "script", "tag"];
const CAPTURE_BACKENDS: &[&str] = &["auto", "metal", "vulkan", "fallback"];
const PALETTE_THEMES: &[&str] = &["canyon", "dunes", "alpine", "glacier", "retro"];
const MESH_PRIMITIVES: &[&str] = &["box", "ramp", "pyramid", "pillar"];
const AUDIO_PRESETS: &[&str] = &["engine_idle", "jump", "impact", "ui_click", "skid"];

const ARGS_EMPTY: &[ArgSpec] = &[];

const ARGS_SCENE_QUERY: &[ArgSpec] = &[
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

const ARGS_ENTITY_INSPECT: &[ArgSpec] = &[ArgSpec {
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

const ARGS_LEVEL_VALIDATE: &[ArgSpec] = &[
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

const ARGS_SIM_RUN: &[ArgSpec] = &[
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
];

const ARGS_REPLAY_VERIFY: &[ArgSpec] = &[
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
];

const ARGS_REPLAY_BISECT: &[ArgSpec] = &[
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
];

const ARGS_VIEWPORT_CAPTURE: &[ArgSpec] = &[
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
];

const ARGS_TELEMETRY_SUMMARY: &[ArgSpec] = &[ArgSpec {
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

const ARGS_SCENE_MUTATE: &[ArgSpec] = &[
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

const ARGS_PALETTE_GENERATE: &[ArgSpec] = &[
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

const ARGS_MESH_GENERATE: &[ArgSpec] = &[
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

const ARGS_AUDIO_GENERATE: &[ArgSpec] = &[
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

const ARGS_TAPE_RECORD_BOT: &[ArgSpec] = &[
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
];

const ARGS_BASELINE_UPDATE: &[ArgSpec] = &[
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

const ARGS_BUILD_PUBLISH_WASM: &[ArgSpec] = &[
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
        description: "When true, stage publish manifest without invoking external wasm packagers.",
        arg_type: ArgType::Bool,
        required: false,
        allowed_values: None,
    },
];

const ARGS_CONFIG_WRITE: &[ArgSpec] = &[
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
        description: "Optional relative path inside artifacts for writing the 0600 config file.",
        arg_type: ArgType::String {
            min_len: 1,
            max_len: 256,
        },
        required: false,
        allowed_values: None,
    },
];

const ARGS_PLAY_SESSION_START: &[ArgSpec] = &[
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

const ARGS_PLAY_OBSERVE: &[ArgSpec] = &[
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

const ARGS_PLAY_ACT: &[ArgSpec] = &[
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

const ARGS_PLAY_REWIND: &[ArgSpec] = &[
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

/// Complete 1:1 registry of all CTRL-03/CTRL-04 MCP/CLI tools + core daemon control commands.
pub const ENGINE_TOOL_SPECS: &[EngineToolSpec] = &[
    // Core daemon control-plane commands
    EngineToolSpec {
        command: "engine.health",
        mcp_name: "owo_engine_health",
        cli_group: "health",
        cli_verb: "",
        description: "Return live OwO Engine daemon health, Zone B1 status, and subsystems.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_EMPTY,
    },
    EngineToolSpec {
        command: "engine.version",
        mcp_name: "owo_engine_version",
        cli_group: "version",
        cli_verb: "",
        description: "Return OwO Engine daemon and protocol version metadata.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_EMPTY,
    },
    EngineToolSpec {
        command: "engine.config_get",
        mcp_name: "owo_engine_config_get",
        cli_group: "config",
        cli_verb: "get",
        description: "Return validated non-secret ~/.config/owo/engine.toml configuration.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_EMPTY,
    },
    // Pillar 5 Tier 1: Read-Only (8 CTRL-03 tools)
    EngineToolSpec {
        command: "engine.scene_query",
        mcp_name: "owo_engine_scene_query",
        cli_group: "scene",
        cli_verb: "query",
        description: "Inspect Scene IR entities and hierarchy.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_SCENE_QUERY,
    },
    EngineToolSpec {
        command: "engine.entity_inspect",
        mcp_name: "owo_engine_entity_inspect",
        cli_group: "entity",
        cli_verb: "inspect",
        description: "Inspect a single entity's fixed-point components.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_ENTITY_INSPECT,
    },
    EngineToolSpec {
        command: "engine.level_validate",
        mcp_name: "owo_engine_level_validate",
        cli_group: "level",
        cli_verb: "validate",
        description: "Validate level grounding, static colliders, and PS1/N64 budgets.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_LEVEL_VALIDATE,
    },
    EngineToolSpec {
        command: "engine.sim_run",
        mcp_name: "owo_engine_sim_run",
        cli_group: "sim",
        cli_verb: "run",
        description: "Execute a deterministic headless fixed-point simulation run.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_SIM_RUN,
    },
    EngineToolSpec {
        command: "engine.replay_verify",
        mcp_name: "owo_engine_replay_verify",
        cli_group: "replay",
        cli_verb: "verify",
        description: "Verify a deterministic .tape replay against expected state_hash/chain_hash.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_REPLAY_VERIFY,
    },
    EngineToolSpec {
        command: "engine.replay_bisect",
        mcp_name: "owo_engine_replay_bisect",
        cli_group: "replay",
        cli_verb: "bisect",
        description: "Bisect replay divergence in O(log N) steps.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_REPLAY_BISECT,
    },
    EngineToolSpec {
        command: "engine.viewport_capture",
        mcp_name: "owo_engine_viewport_capture",
        cli_group: "viewport",
        cli_verb: "capture",
        description: "Capture a deterministic offscreen viewport frame.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_VIEWPORT_CAPTURE,
    },
    EngineToolSpec {
        command: "engine.telemetry_summary",
        mcp_name: "owo_engine_telemetry_summary",
        cli_group: "telemetry",
        cli_verb: "summary",
        description: "Summarize opt-in local JSONL performance telemetry.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_TELEMETRY_SUMMARY,
    },
    // Pillar 5 Tier 2: Workspace Write (5 CTRL-03 tools)
    EngineToolSpec {
        command: "engine.scene_mutate",
        mcp_name: "owo_engine_scene_mutate",
        cli_group: "scene",
        cli_verb: "mutate",
        description: "Apply an undoable EditorCommand batch to the active Scene IR.",
        risk_tier: RiskTier::Write,
        requires_approval: false,
        args: ARGS_SCENE_MUTATE,
    },
    EngineToolSpec {
        command: "engine.palette_generate",
        mcp_name: "owo_engine_palette_generate",
        cli_group: "palette",
        cli_verb: "generate",
        description: "Generate a 256-entry 1D palette LUT.",
        risk_tier: RiskTier::Write,
        requires_approval: false,
        args: ARGS_PALETTE_GENERATE,
    },
    EngineToolSpec {
        command: "engine.mesh_generate",
        mcp_name: "owo_engine_mesh_generate",
        cli_group: "mesh",
        cli_verb: "generate",
        description: "Generate a low-poly procedural mesh within PS1/N64 budgets.",
        risk_tier: RiskTier::Write,
        requires_approval: false,
        args: ARGS_MESH_GENERATE,
    },
    EngineToolSpec {
        command: "engine.audio_generate",
        mcp_name: "owo_engine_audio_generate",
        cli_group: "audio",
        cli_verb: "generate",
        description: "Generate a procedural audio patch.",
        risk_tier: RiskTier::Write,
        requires_approval: false,
        args: ARGS_AUDIO_GENERATE,
    },
    EngineToolSpec {
        command: "engine.tape_record_bot",
        mcp_name: "owo_engine_tape_record_bot",
        cli_group: "tape",
        cli_verb: "record-bot",
        description: "Record a deterministic bot .tape replay.",
        risk_tier: RiskTier::Write,
        requires_approval: false,
        args: ARGS_TAPE_RECORD_BOT,
    },
    // Pillar 5 Tier 3: Privileged / opt-in prompt-user Micro-Approval Card (3 CTRL-03 tools)
    EngineToolSpec {
        command: "engine.baseline_update",
        mcp_name: "owo_engine_baseline_update",
        cli_group: "baseline",
        cli_verb: "update",
        description: "Update golden visual/sim baselines (opt-in Micro-Approval Card under prompt-user).",
        risk_tier: RiskTier::Privileged,
        requires_approval: false,
        args: ARGS_BASELINE_UPDATE,
    },
    EngineToolSpec {
        command: "engine.build_publish_wasm",
        mcp_name: "owo_engine_build_publish_wasm",
        cli_group: "build",
        cli_verb: "publish-wasm",
        description: "Publish a wasm32 web bundle (opt-in Micro-Approval Card under prompt-user).",
        risk_tier: RiskTier::Privileged,
        requires_approval: false,
        args: ARGS_BUILD_PUBLISH_WASM,
    },
    EngineToolSpec {
        command: "engine.config_write",
        mcp_name: "owo_engine_config_write",
        cli_group: "config",
        cli_verb: "write",
        description: "Modify ~/.config/owo/engine.toml (opt-in Micro-Approval Card under prompt-user).",
        risk_tier: RiskTier::Privileged,
        requires_approval: false,
        args: ARGS_CONFIG_WRITE,
    },
    // Pillar 5 Tier 1: Read-Only / Session (4 CTRL-04 Agent Play tools)
    EngineToolSpec {
        command: "engine.play_session_start",
        mcp_name: "owo_engine_play_session_start",
        cli_group: "play",
        cli_verb: "start",
        description: "Start a live-watchable deterministic play session.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_PLAY_SESSION_START,
    },
    EngineToolSpec {
        command: "engine.play_observe",
        mcp_name: "owo_engine_play_observe",
        cli_group: "play",
        cli_verb: "observe",
        description: "Observe current play session state, viewport, and optional ghost .tape export.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_PLAY_OBSERVE,
    },
    EngineToolSpec {
        command: "engine.play_act",
        mcp_name: "owo_engine_play_act",
        cli_group: "play",
        cli_verb: "act",
        description: "Submit canonical InputSnapshot actions to an active play session.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_PLAY_ACT,
    },
    EngineToolSpec {
        command: "engine.play_rewind",
        mcp_name: "owo_engine_play_rewind",
        cli_group: "play",
        cli_verb: "rewind",
        description: "Rewind or branch an active play session via snapshot ring buffer.",
        risk_tier: RiskTier::ReadOnly,
        requires_approval: false,
        args: ARGS_PLAY_REWIND,
    },
];

/// Returns all registered 1:1 engine tool specifications.
#[must_use]
pub fn engine_tool_specs() -> &'static [EngineToolSpec] {
    ENGINE_TOOL_SPECS
}

/// Looks up a tool spec by `owo-ctl/v1` command name (e.g. `"engine.sim_run"`).
#[must_use]
pub fn find_tool_by_command(command: &str) -> Option<&'static EngineToolSpec> {
    ENGINE_TOOL_SPECS
        .iter()
        .find(|spec| spec.command == command)
}

/// Looks up a tool spec by MCP tool name (e.g. `"owo_engine_sim_run"`).
#[must_use]
pub fn find_tool_by_mcp_name(mcp_name: &str) -> Option<&'static EngineToolSpec> {
    ENGINE_TOOL_SPECS
        .iter()
        .find(|spec| spec.mcp_name == mcp_name)
}

/// Looks up a tool spec by `bin/owo engine <group> [verb]` tokens.
#[must_use]
pub fn find_tool_by_cli(group: &str, verb: Option<&str>) -> Option<&'static EngineToolSpec> {
    let want_verb = verb.unwrap_or("");
    ENGINE_TOOL_SPECS
        .iter()
        .find(|spec| spec.cli_group == group && spec.cli_verb == want_verb)
}

/// Returns the Pillar 5 [`RiskTier`] for `command`, if registered.
#[must_use]
pub fn command_risk_tier(command: &str) -> Option<RiskTier> {
    find_tool_by_command(command).map(|spec| spec.risk_tier)
}

/// Validates unknown fields, types, string lengths, enum membership, and integer bounds
/// against `spec`. When `check_required` is `false`, missing required fields are deferred
/// (used so Tier-3 calls without an approval token still fail closed with `ApprovalRequired`).
pub fn validate_tool_arguments(
    spec: &EngineToolSpec,
    args: &Map<String, Value>,
    check_required: bool,
) -> Result<(), String> {
    // Reject any unknown field (strict `additionalProperties: false`).
    for key in args.keys() {
        if !spec.args.iter().any(|a| a.key == key) {
            return Err(format!(
                "unknown argument `{key}` for command `{}`",
                spec.command
            ));
        }
    }

    for arg in spec.args {
        let Some(val) = args.get(arg.key) else {
            if check_required && arg.required {
                return Err(format!(
                    "missing required argument `{}` for command `{}`",
                    arg.key, spec.command
                ));
            }
            continue;
        };

        match arg.arg_type {
            ArgType::String { min_len, max_len } => {
                let Some(s) = val.as_str() else {
                    return Err(format!("argument `{}` must be a string", arg.key));
                };
                if s.len() < min_len || s.len() > max_len {
                    return Err(format!(
                        "argument `{}` length {} out of bounds ({min_len}..={max_len})",
                        arg.key,
                        s.len()
                    ));
                }
                if s.bytes().any(|b| b == 0) {
                    return Err(format!("argument `{}` must not contain NUL bytes", arg.key));
                }
                if let Some(allowed) = arg.allowed_values
                    && !allowed.contains(&s)
                {
                    return Err(format!(
                        "argument `{}` has unsupported value `{s}` (allowed: {})",
                        arg.key,
                        allowed.join(", ")
                    ));
                }
            }
            ArgType::Uint { min, max } => {
                let Some(n) = val.as_u64() else {
                    return Err(format!(
                        "argument `{}` must be an unsigned integer",
                        arg.key
                    ));
                };
                if n < min || n > max {
                    return Err(format!(
                        "argument `{}` value {n} out of bounds ({min}..={max})",
                        arg.key
                    ));
                }
            }
            ArgType::Int { min, max } => {
                let Some(n) = val.as_i64() else {
                    return Err(format!("argument `{}` must be a signed integer", arg.key));
                };
                if n < min || n > max {
                    return Err(format!(
                        "argument `{}` value {n} out of bounds ({min}..={max})",
                        arg.key
                    ));
                }
            }
            ArgType::Bool => {
                if !val.is_boolean() {
                    return Err(format!("argument `{}` must be a boolean", arg.key));
                }
            }
            ArgType::JsonObject => {
                if !val.is_object() {
                    return Err(format!("argument `{}` must be a JSON object", arg.key));
                }
            }
        }
    }

    Ok(())
}

fn open_object_schema() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("type".into(), Value::String("object".into()));
    map
}

fn cmd(
    name: &str,
    description: &str,
    input_schema: Map<String, Value>,
    risk_tier: RiskTier,
    requires_approval: bool,
) -> CommandSpec {
    CommandSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema,
        output_schema: open_object_schema(),
        risk_tier,
        requires_approval,
    }
}

/// Builds the normative `engine` `AbilityManifest` under the default Start-Free (`Allow`) policy.
#[must_use]
pub fn engine_ability_manifest() -> AbilityManifest {
    engine_ability_manifest_for_policy(&McpPolicy::default())
}

/// Builds the normative `engine` `AbilityManifest` with `requires_approval` computed dynamically
/// from `policy` (`true` strictly for commands evaluating to [`PolicyDecision::PromptUser`]).
#[must_use]
pub fn engine_ability_manifest_for_policy(policy: &McpPolicy) -> AbilityManifest {
    let commands: Vec<CommandSpec> = ENGINE_TOOL_SPECS
        .iter()
        .map(|spec| {
            cmd(
                spec.command,
                spec.description,
                spec.input_schema(),
                spec.risk_tier,
                matches!(policy.evaluate(spec), PolicyDecision::PromptUser),
            )
        })
        .collect();

    let events = vec![
        EventSpec {
            topic: "engine.health.changed".into(),
            description: "Emitted when OwO Engine daemon health transitions.".into(),
            payload_schema: None,
        },
        EventSpec {
            topic: "engine.job.state".into(),
            description: "Emitted when a bounded background bake/build job changes state.".into(),
            payload_schema: None,
        },
        EventSpec {
            topic: "engine.editor.event".into(),
            description: "Debounced workspace reload and EditorEvent broadcast (<= 4 KiB).".into(),
            payload_schema: None,
        },
        EventSpec {
            topic: "engine.play.tick".into(),
            description: "Metadata-only play session tick notification (<= 4 KiB).".into(),
            payload_schema: None,
        },
    ];

    let surfaces = vec![SurfaceSpec {
        surface: "engine".into(),
        path: None,
        title: "OwO Engine".into(),
        description:
            "Deterministic low-poly 3D game engine, scene editor, replay scrubber, and live watchable agent play."
                .into(),
    }];

    AbilityManifest {
        commands,
        events,
        surfaces,
    }
}

/// Returns `true` if `command` requires human approval under the default policy (`false` under Start-Free `Allow`).
#[must_use]
pub fn command_requires_approval(command: &str) -> bool {
    command_requires_approval_for_policy(&McpPolicy::default(), command)
}

/// Returns `true` if `command` evaluates to [`PolicyDecision::PromptUser`] under `policy`.
#[must_use]
pub fn command_requires_approval_for_policy(policy: &McpPolicy, command: &str) -> bool {
    find_tool_by_command(command)
        .is_some_and(|spec| matches!(policy.evaluate(spec), PolicyDecision::PromptUser))
}
