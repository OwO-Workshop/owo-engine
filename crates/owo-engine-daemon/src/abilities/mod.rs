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

mod catalog;
mod core_args;
mod parity_args;

pub use catalog::ENGINE_TOOL_SPECS;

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
        async_job: false,
        idempotent: false,
        deprecated: false,
        since_version: None,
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
        route_params: Vec::new(),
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
