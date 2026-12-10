//! Pillar 5 MCP Governance & `owo_engine_*` tool router.
//!
//! Enforces the Start-Free Default (`allow`) driven by opt-in `~/.config/owo/mcp-policy.toml`:
//! - When `mcp-policy.toml` is absent, `services.engine` resolves to [`McpPolicyMode::Allow`].
//! - Users may opt into `prompt-user`, `read-only`, `deny` (`off`), `tool_overrides`, and
//!   `tool_denylist` with precedence `tool_denylist > tool_overrides > mode`.
//! - Existing malformed, symlinked, TOCTOU-swapped, oversized, secret-bearing, or non-`0600`
//!   `mcp-policy.toml` files fail closed.
//! - 1:1 execution parity with `bin/owo engine <action>` through `command.invoke`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use owo_ctl::{
    ClientIdentity, CtlClient, CtlError, ErrorCode, ErrorObject, HelloParams, MIN_PROTOCOL_VERSION,
    PROTOCOL_NAME, PROTOCOL_VERSION, PeerRole, RiskTier,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::abilities::{
    ENGINE_SERVICE_ID, EngineToolSpec, engine_tool_specs, find_tool_by_mcp_name,
};
use crate::control::{DAEMON_VERSION, DaemonState, dispatch_request};
use crate::engine_ops::build_approval_preview;
use crate::error::DaemonError;
use crate::limits::{MAX_COMMAND_TIMEOUT_MS, MAX_RPC_FRAME_BYTES, contains_secret_pattern};
use crate::paths::{read_secure_toml_file, reject_traversal_or_control};

/// Opt-in policy mode for `services.engine` (`~/.config/owo/mcp-policy.toml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpPolicyMode {
    /// Default start-free mode: all engine tools execute directly without approval prompts.
    #[default]
    Allow,
    /// Opt-in approval mode: tools stage a 1-click Pillar 5 Micro-Approval Card before execution.
    PromptUser,
    /// Opt-in read-only mode: Tier-1 `ReadOnly` tools execute; `Write`/`Privileged` return `PolicyDenied`.
    ReadOnly,
    /// Opt-in deny mode: blocks all engine tools with `PolicyDenied` (also accepts `"off"`).
    #[serde(alias = "off")]
    Deny,
}

/// Normative per-action decision (`mcp-policy.schema.json` `#/$defs/actionDecision`):
/// excludes `read-only`, which is only valid at the service tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ActionDecision {
    Allow,
    PromptUser,
    #[serde(alias = "off")]
    Deny,
}

impl From<ActionDecision> for McpPolicyMode {
    fn from(value: ActionDecision) -> Self {
        match value {
            ActionDecision::Allow => Self::Allow,
            ActionDecision::PromptUser => Self::PromptUser,
            ActionDecision::Deny => Self::Deny,
        }
    }
}

/// Result of evaluating an [`EngineToolSpec`] against an active [`McpPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Execute immediately without approval prompts.
    Allow,
    /// Stage a single-use digest-bound Pillar 5 Micro-Approval Card (`APPROVAL_REQUIRED`).
    PromptUser,
    /// Block execution fail-closed with `POLICY_DENIED` and the given reason.
    Deny(String),
}

impl PolicyDecision {
    #[must_use]
    const fn strictness_rank(&self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::PromptUser => 1,
            Self::Deny(_) => 2,
        }
    }
}

/// Active MCP policy for `services.engine`, loaded from `~/.config/owo/mcp-policy.toml`
/// (defaulting to [`McpPolicyMode::Allow`] when the policy file is absent).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPolicy {
    #[serde(default)]
    pub mode: McpPolicyMode,
    #[serde(default)]
    pub tool_overrides: BTreeMap<String, McpPolicyMode>,
    #[serde(default)]
    pub tool_denylist: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpPolicyFile {
    schema_version: u32,
    #[serde(default)]
    default_action: Option<McpPolicyMode>,
    #[serde(default)]
    fail_closed_on_invalid: Option<bool>,
    #[serde(default)]
    #[allow(dead_code)]
    immutable_via_mcp: Option<bool>,
    #[serde(default)]
    services: BTreeMap<String, toml::Value>,
    #[serde(default)]
    actions: BTreeMap<String, ActionDecision>,
    #[serde(default)]
    #[allow(dead_code)]
    profiles: Option<BTreeMap<String, toml::Value>>,
    #[serde(default)]
    #[allow(dead_code)]
    audit: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServiceEnginePolicy {
    #[serde(default)]
    mode: Option<McpPolicyMode>,
    #[serde(default)]
    actions: BTreeMap<String, ActionDecision>,
    #[serde(default)]
    tool_overrides: BTreeMap<String, McpPolicyMode>,
    #[serde(default)]
    tool_denylist: BTreeSet<String>,
    #[serde(default)]
    #[allow(dead_code)]
    require_touch_id: Option<bool>,
    #[serde(default)]
    #[allow(dead_code)]
    deny_pty_descendants: Option<bool>,
}

impl McpPolicy {
    /// Returns a policy with the specified top-level `mode` and empty overrides/denylist.
    #[must_use]
    pub fn with_mode(mode: McpPolicyMode) -> Self {
        Self {
            mode,
            tool_overrides: BTreeMap::new(),
            tool_denylist: BTreeSet::new(),
        }
    }

    /// Parses and validates `mcp-policy.toml` content, extracting the active `services.engine` policy.
    ///
    /// Fails closed on `RULE-036` secrets, malformed TOML, unsupported `schema_version`,
    /// `fail_closed_on_invalid = false`, invalid key patterns, or unknown fields.
    pub fn parse_toml(raw: &str) -> Result<Self, DaemonError> {
        if contains_secret_pattern(raw) {
            return Err(DaemonError::SecretRejected("mcp-policy.toml".into()));
        }
        let parsed: RawMcpPolicyFile = toml::from_str(raw).map_err(|err| {
            DaemonError::ConfigParse(format!("mcp-policy.toml parse error: {err}"))
        })?;

        if parsed.schema_version != 1 {
            return Err(DaemonError::ConfigValidation {
                field: "schema_version".into(),
                reason: format!("must be 1, got {}", parsed.schema_version),
            });
        }
        if parsed.fail_closed_on_invalid == Some(false) {
            return Err(DaemonError::ConfigValidation {
                field: "fail_closed_on_invalid".into(),
                reason: "must not be false".into(),
            });
        }

        // Validate normative key patterns per mcp-policy.schema.json.
        for service_id in parsed.services.keys() {
            if !is_valid_service_id(service_id) {
                return Err(DaemonError::ConfigValidation {
                    field: format!("services.{service_id}"),
                    reason: "invalid service_id pattern (expected ^[a-z0-9][a-z0-9_-]{0,31}$)"
                        .into(),
                });
            }
        }
        for action_key in parsed.actions.keys() {
            if !is_valid_wire_action_key(action_key) {
                return Err(DaemonError::ConfigValidation {
                    field: format!("actions.{action_key}"),
                    reason: "invalid wire tool name (expected ^owo_[a-z0-9]+_[a-z0-9_]+$)".into(),
                });
            }
        }

        let engine_raw: RawServiceEnginePolicy = match parsed.services.get(ENGINE_SERVICE_ID) {
            Some(val) => val.clone().try_into().map_err(|err| {
                DaemonError::ConfigParse(format!(
                    "mcp-policy.toml services.engine parse error: {err}"
                ))
            })?,
            None => RawServiceEnginePolicy::default(),
        };

        let mode = engine_raw
            .mode
            .or(parsed.default_action)
            .unwrap_or(McpPolicyMode::Allow);

        let mut tool_overrides = BTreeMap::new();

        // Merge [services.engine.actions] (keyed by action name, e.g. `baseline_update`)
        for (action, decision) in engine_raw.actions {
            if !is_valid_action_name(&action) {
                return Err(DaemonError::ConfigValidation {
                    field: format!("services.engine.actions.{action}"),
                    reason: "invalid action name (expected ^[a-z][a-z0-9_]{0,63}$)".into(),
                });
            }
            let key = normalize_engine_tool_key(&action);
            merge_override(&mut tool_overrides, key, decision.into());
        }

        // Merge [services.engine.tool_overrides] (accepts mcp_name, command, or action suffix)
        for (tool, decision) in engine_raw.tool_overrides {
            let key = normalize_engine_tool_key(&tool);
            merge_override(&mut tool_overrides, key, decision);
        }

        // Merge top-level [actions] entries targeting `owo_engine_*` (stricter wins)
        for (tool, decision) in parsed.actions {
            if tool.starts_with("owo_engine_") {
                merge_override(&mut tool_overrides, tool, decision.into());
            }
        }

        let tool_denylist: BTreeSet<String> = engine_raw
            .tool_denylist
            .into_iter()
            .map(|entry| normalize_engine_tool_key(&entry))
            .collect();

        Ok(Self {
            mode,
            tool_overrides,
            tool_denylist,
        })
    }

    /// Loads and validates an existing `mcp-policy.toml` from disk, rejecting path traversal,
    /// symlinks, non-regular files, TOCTOU inode swaps, non-`0600` permissions, oversized files
    /// (`> 256 KiB`), and `RULE-036` secret literals.
    pub fn load_from_file(path: &Path) -> Result<Self, DaemonError> {
        let raw = read_secure_toml_file(path, "mcp-policy.toml", "mcp_policy_toml_bytes")?;
        Self::parse_toml(&raw)
    }

    /// Loads `mcp-policy.toml` if present, or returns the Start-Free Default (`Allow`) when absent.
    ///
    /// Existing malformed or insecure policy files always fail closed.
    pub fn load_or_default(path: &Path) -> Result<Self, DaemonError> {
        reject_traversal_or_control(path)?;
        match fs::symlink_metadata(path) {
            Ok(_) => Self::load_from_file(path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(DaemonError::io(format!("lstat {}", path.display()), err)),
        }
    }

    /// Evaluates `spec` against this policy with precedence:
    /// `tool_denylist` > `tool_overrides` > `self.mode`.
    ///
    /// When multiple override keys match the same tool, the strictest effective
    /// [`PolicyDecision`] wins (`Deny > PromptUser > Allow`).
    #[must_use]
    pub fn evaluate(&self, spec: &EngineToolSpec) -> PolicyDecision {
        let action_suffix = spec.command.strip_prefix("engine.").unwrap_or(spec.command);

        if self.tool_denylist.contains(spec.mcp_name)
            || self.tool_denylist.contains(spec.command)
            || self.tool_denylist.contains(action_suffix)
        {
            return PolicyDecision::Deny(format!(
                "tool `{}` (`{}`) is blocked by tool_denylist in mcp-policy.toml",
                spec.mcp_name, spec.command
            ));
        }

        let mut strictest_override: Option<PolicyDecision> = None;
        for key in [spec.mcp_name, spec.command, action_suffix] {
            if let Some(&override_mode) = self.tool_overrides.get(key) {
                let candidate = evaluate_mode_for_spec(override_mode, spec);
                strictest_override = Some(match strictest_override {
                    Some(prev) if prev.strictness_rank() >= candidate.strictness_rank() => prev,
                    _ => candidate,
                });
            }
        }

        strictest_override.unwrap_or_else(|| evaluate_mode_for_spec(self.mode, spec))
    }
}

fn is_valid_service_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn is_valid_action_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_valid_wire_action_key(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("owo_") else {
        return false;
    };
    let Some((svc, act)) = rest.split_once('_') else {
        return false;
    };
    !svc.is_empty()
        && svc
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !act.is_empty()
        && act
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn normalize_engine_tool_key(raw: &str) -> String {
    if raw.starts_with("owo_engine_") {
        raw.to_owned()
    } else if let Some(rest) = raw.strip_prefix("engine.") {
        format!("owo_engine_{rest}")
    } else {
        format!("owo_engine_{raw}")
    }
}

fn merge_override(
    overrides: &mut BTreeMap<String, McpPolicyMode>,
    key: String,
    incoming: McpPolicyMode,
) {
    let spec_opt = find_tool_by_mcp_name(&key);
    overrides
        .entry(key)
        .and_modify(|existing| {
            let keep_incoming = match spec_opt {
                Some(spec) => {
                    evaluate_mode_for_spec(incoming, spec).strictness_rank()
                        > evaluate_mode_for_spec(*existing, spec).strictness_rank()
                }
                None => fallback_mode_rank(incoming) > fallback_mode_rank(*existing),
            };
            if keep_incoming {
                *existing = incoming;
            }
        })
        .or_insert(incoming);
}

const fn fallback_mode_rank(mode: McpPolicyMode) -> u8 {
    match mode {
        McpPolicyMode::Allow => 0,
        McpPolicyMode::ReadOnly => 1,
        McpPolicyMode::PromptUser => 2,
        McpPolicyMode::Deny => 3,
    }
}

fn evaluate_mode_for_spec(mode: McpPolicyMode, spec: &EngineToolSpec) -> PolicyDecision {
    match mode {
        McpPolicyMode::Allow => PolicyDecision::Allow,
        McpPolicyMode::PromptUser => PolicyDecision::PromptUser,
        McpPolicyMode::ReadOnly => match spec.risk_tier {
            RiskTier::ReadOnly => PolicyDecision::Allow,
            _ => PolicyDecision::Deny(format!(
                "tool `{}` (`{}`) is blocked by read-only policy in mcp-policy.toml",
                spec.mcp_name, spec.command
            )),
        },
        McpPolicyMode::Deny => PolicyDecision::Deny(format!(
            "tool `{}` (`{}`) is blocked by deny policy in mcp-policy.toml",
            spec.mcp_name, spec.command
        )),
    }
}

/// Wire descriptor for an `owo_engine_*` MCP tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolDefinition {
    pub name: String,
    pub command: String,
    pub description: String,
    pub input_schema: Map<String, Value>,
    pub risk_tier: RiskTier,
    pub requires_approval: bool,
}

/// Lists all registered `owo_engine_*` MCP tools under the default Start-Free (`Allow`) policy.
#[must_use]
pub fn list_mcp_tools() -> Vec<McpToolDefinition> {
    list_mcp_tools_for_policy(&McpPolicy::default())
}

/// Lists all registered `owo_engine_*` MCP tools with `requires_approval` computed from `policy`.
#[must_use]
pub fn list_mcp_tools_for_policy(policy: &McpPolicy) -> Vec<McpToolDefinition> {
    engine_tool_specs()
        .iter()
        .map(|spec| McpToolDefinition {
            name: spec.mcp_name.to_owned(),
            command: spec.command.to_owned(),
            description: spec.description.to_owned(),
            input_schema: spec.input_schema(),
            risk_tier: spec.risk_tier,
            requires_approval: matches!(policy.evaluate(spec), PolicyDecision::PromptUser),
        })
        .collect()
}

/// Evaluates `tool_name` against `policy` and returns its spec + [`PolicyDecision`],
/// returning `MethodNotFound` for unknown tools.
pub fn evaluate_mcp_tool(
    policy: &McpPolicy,
    tool_name: &str,
) -> Result<(&'static EngineToolSpec, PolicyDecision), ErrorObject> {
    let Some(spec) = find_tool_by_mcp_name(tool_name) else {
        return Err(ErrorObject::new(
            ErrorCode::MethodNotFound,
            format!("unknown MCP tool `{tool_name}`"),
        ));
    };
    let decision = policy.evaluate(spec);
    Ok((spec, decision))
}

/// Invokes an `owo_engine_*` MCP tool in-process against `state`, enforcing `policy` and
/// dispatching through the exact same `command.invoke` path as `bin/owo engine`.
pub fn invoke_mcp_tool(
    state: &DaemonState,
    policy: &McpPolicy,
    tool_name: &str,
    arguments: Map<String, Value>,
    approval_token: Option<String>,
) -> Result<Map<String, Value>, ErrorObject> {
    let (spec, decision) = evaluate_mcp_tool(policy, tool_name)?;
    match decision {
        PolicyDecision::Deny(reason) => {
            return Err(ErrorObject::new(ErrorCode::PolicyDenied, reason));
        }
        PolicyDecision::PromptUser
            if matches!(
                state.mcp_policy_snapshot().evaluate(spec),
                PolicyDecision::Allow
            ) =>
        {
            match approval_token.as_deref() {
                None => {
                    let preview = build_approval_preview(spec.command, &arguments);
                    let card = state.approvals.stage(spec.command, &arguments, preview);
                    let mut data = Map::new();
                    data.insert("command".into(), Value::String(card.command.clone()));
                    data.insert("args_digest".into(), Value::String(card.args_digest));
                    data.insert("preview".into(), card.preview);
                    return Err(ErrorObject::new(
                        ErrorCode::ApprovalRequired,
                        format!(
                            "command `{}` requires human confirmation via Pillar 5 Micro-Approval Card",
                            spec.command
                        ),
                    )
                    .with_approval_id(card.approval_id)
                    .with_data(data));
                }
                Some(token) => {
                    let _ = state
                        .approvals
                        .verify_and_consume(token, spec.command, &arguments)?;
                }
            }
        }
        PolicyDecision::Allow | PolicyDecision::PromptUser => {}
    }
    let params = build_invoke_params(spec.command, arguments, approval_token);
    dispatch_request("command.invoke", params, state)
}

/// Invokes an `owo_engine_*` MCP tool over a live `0600` `control.sock` connection.
pub fn invoke_mcp_tool_over_socket(
    socket_path: &Path,
    policy: &McpPolicy,
    tool_name: &str,
    arguments: Map<String, Value>,
    approval_token: Option<String>,
) -> Result<Map<String, Value>, ErrorObject> {
    let (spec, decision) = evaluate_mcp_tool(policy, tool_name)?;
    if let PolicyDecision::Deny(reason) = decision {
        return Err(ErrorObject::new(ErrorCode::PolicyDenied, reason));
    }
    let params = build_invoke_params(spec.command, arguments, approval_token);
    call_socket_method(socket_path, "command.invoke", params)
}

/// Confirms a staged Pillar 5 Micro-Approval Card over `control.sock` (simulates human 1-click UI confirmation).
pub fn confirm_approval_over_socket(
    socket_path: &Path,
    approval_id: &str,
) -> Result<Map<String, Value>, ErrorObject> {
    let mut params = Map::new();
    params.insert("approval_id".into(), Value::String(approval_id.to_owned()));
    call_socket_method(socket_path, "approval.confirm", params)
}

pub(crate) fn build_invoke_params(
    command: &str,
    arguments: Map<String, Value>,
    approval_token: Option<String>,
) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("command".into(), Value::String(command.to_owned()));
    params.insert("arguments".into(), Value::Object(arguments));
    if let Some(token) = approval_token {
        params.insert("approval_token".into(), Value::String(token));
    }
    params
}

pub(crate) fn call_socket_method(
    socket_path: &Path,
    method: &str,
    params: Map<String, Value>,
) -> Result<Map<String, Value>, ErrorObject> {
    let timeout = Duration::from_millis(MAX_COMMAND_TIMEOUT_MS);
    let mut client = CtlClient::connect(socket_path, timeout).map_err(|err| {
        ErrorObject::new(
            ErrorCode::Unavailable,
            format!("failed to connect to {}: {err}", socket_path.display()),
        )
    })?;

    let pid = std::process::id();
    let hello = HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: MAX_RPC_FRAME_BYTES as u32,
        role: PeerRole::Client,
        client: ClientIdentity {
            service_id: Some(ENGINE_SERVICE_ID.to_owned()),
            version: DAEMON_VERSION.to_owned(),
            pid,
            instance_id: format!("owo-engine-client-{pid}"),
        },
        capabilities: vec!["commands".into()],
    };
    client.handshake(&hello).map_err(|err| match err {
        CtlError::Remote(obj) => obj,
        err @ CtlError::UnsupportedVersion(_) => err.to_error_object(),
        other => ErrorObject::new(
            ErrorCode::Unavailable,
            format!("control.sock handshake failed: {other}"),
        ),
    })?;

    client.call(method, params).map_err(|err| match err {
        CtlError::Remote(obj) => obj,
        other => ErrorObject::new(ErrorCode::InternalError, other.to_string()),
    })
}
