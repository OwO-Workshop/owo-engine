//! Pillar 5 MCP Governance & `owo_engine_*` tool router.
//!
//! Enforces:
//! - `services.engine` defaults to [`McpPolicyMode::ReadOnly`].
//! - Tier-2 (`Write`) tools require explicit opt-in (`McpPolicyMode::WorkspaceWrite`).
//! - Tier-3 (`Privileged`: `baseline_update`, `build_publish_wasm`, `config_write`) ALWAYS
//!   require a human-confirmed Micro-Approval Card (`allow_unapproved_writes` is always `false`).
//! - 1:1 execution parity with `bin/owo engine <action>` through `command.invoke`.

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
use crate::limits::{MAX_COMMAND_TIMEOUT_MS, MAX_RPC_FRAME_BYTES};

/// Pillar 5 policy mode for `services.engine` (`~/.config/owo/mcp-policy.toml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpPolicyMode {
    /// Default fail-closed mode: only Tier-1 `ReadOnly` tools may execute.
    #[default]
    ReadOnly,
    /// Opt-in workspace write mode: Tier-1 + Tier-2 tools execute; Tier-3 still requires Micro-Approval.
    WorkspaceWrite,
}

/// Pillar 5 MCP policy configuration for `services.engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPolicy {
    pub mode: McpPolicyMode,
    /// Always `false` for Tier-3 privileged actions (`baseline_update`, `build_publish_wasm`, `config_write`).
    pub allow_unapproved_writes: bool,
}

impl Default for McpPolicy {
    fn default() -> Self {
        Self {
            mode: McpPolicyMode::ReadOnly,
            allow_unapproved_writes: false,
        }
    }
}

impl McpPolicy {
    /// Returns a policy allowing Tier-1 and Tier-2 workspace-write tools while still requiring
    /// Pillar 5 Micro-Approval Cards for Tier-3 privileged commands.
    #[must_use]
    pub const fn workspace_write() -> Self {
        Self {
            mode: McpPolicyMode::WorkspaceWrite,
            allow_unapproved_writes: false,
        }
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

/// Lists all registered `owo_engine_*` MCP tools with strict JSON Schemas and Pillar 5 tiers.
#[must_use]
pub fn list_mcp_tools() -> Vec<McpToolDefinition> {
    engine_tool_specs()
        .iter()
        .map(|spec| McpToolDefinition {
            name: spec.mcp_name.to_owned(),
            command: spec.command.to_owned(),
            description: spec.description.to_owned(),
            input_schema: spec.input_schema(),
            risk_tier: spec.risk_tier,
            requires_approval: spec.requires_approval,
        })
        .collect()
}

/// Checks whether `tool_name` is authorized under `policy` before invoking `command.invoke`.
pub fn authorize_mcp_call(
    policy: &McpPolicy,
    tool_name: &str,
) -> Result<&'static EngineToolSpec, ErrorObject> {
    let Some(spec) = find_tool_by_mcp_name(tool_name) else {
        return Err(ErrorObject::new(
            ErrorCode::MethodNotFound,
            format!("unknown MCP tool `{tool_name}`"),
        ));
    };

    match spec.risk_tier {
        RiskTier::ReadOnly => Ok(spec),
        RiskTier::Write => {
            if policy.mode == McpPolicyMode::ReadOnly {
                return Err(ErrorObject::new(
                    ErrorCode::Unauthorized,
                    format!(
                        "MCP tool `{tool_name}` requires workspace-write policy (services.engine defaults to read-only)"
                    ),
                ));
            }
            Ok(spec)
        }
        RiskTier::Privileged => {
            if policy.mode == McpPolicyMode::ReadOnly {
                return Err(ErrorObject::new(
                    ErrorCode::Unauthorized,
                    format!(
                        "MCP tool `{tool_name}` requires workspace-write policy plus Pillar 5 Micro-Approval (services.engine defaults to read-only)"
                    ),
                ));
            }
            // Under WorkspaceWrite, Tier-3 commands ALWAYS pass through to the daemon's Pillar 5
            // Micro-Approval gate (which fails closed with ApprovalRequired or Unauthorized unless
            // a valid confirmed single-use token is supplied). `allow_unapproved_writes` can never bypass this.
            Ok(spec)
        }
        _ => Err(ErrorObject::new(
            ErrorCode::Unauthorized,
            format!("unsupported risk tier for MCP tool `{tool_name}`"),
        )),
    }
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
    let spec = authorize_mcp_call(policy, tool_name)?;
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
    let spec = authorize_mcp_call(policy, tool_name)?;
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
        CtlError::UnsupportedVersion(data) => CtlError::UnsupportedVersion(data).to_error_object(),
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
