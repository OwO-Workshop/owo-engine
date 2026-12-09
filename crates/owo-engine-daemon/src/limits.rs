//! Control-plane resource caps (`256 KiB` / `4 KiB` / `30 s`) and `RULE-036` secret guards.

use std::time::Duration;

use serde_json::Value;

use crate::error::DaemonError;

/// Maximum control-plane RPC frame payload size (`256 KiB`, `owo-ctl/v1` `SPEC.md` §8).
pub const MAX_RPC_FRAME_BYTES: usize = 262_144;

/// Maximum `event.emit` / `state.publish` payload size (`4 KiB`, `owo-ctl/v1` `SPEC.md` §6.7–6.8).
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 4_096;

/// Hard upper bound on a single `command.invoke` timeout (`30 s`, `owo-engine.md` §7).
pub const MAX_COMMAND_TIMEOUT_MS: u64 = 30_000;

/// Mandatory frame #1 `hello` handshake deadline (`2 s`, `owo-ctl/v1` `SPEC.md` §8).
pub const HANDSHAKE_TIMEOUT_MS: u64 = 2_000;

/// Maximum concurrent client connections served by `control.sock`.
pub const MAX_CONCURRENT_CONNECTIONS: usize = 64;

/// Validates a `command.invoke` timeout in milliseconds (`1..=30_000`, defaulting to `30_000`).
pub fn validate_command_timeout_ms(timeout_ms: Option<u64>) -> Result<Duration, DaemonError> {
    let effective = timeout_ms.unwrap_or(MAX_COMMAND_TIMEOUT_MS);
    if effective == 0 || effective > MAX_COMMAND_TIMEOUT_MS {
        return Err(DaemonError::TimeoutBounds {
            timeout_ms: effective,
            max_ms: MAX_COMMAND_TIMEOUT_MS,
        });
    }
    Ok(Duration::from_millis(effective))
}

/// Validates that an RPC payload byte length does not exceed `MAX_RPC_FRAME_BYTES` (`256 KiB`).
pub fn validate_rpc_payload_len(len: usize) -> Result<(), DaemonError> {
    if len == 0 || len > MAX_RPC_FRAME_BYTES {
        return Err(DaemonError::LimitExceeded {
            limit: "rpc_frame_bytes",
            actual: len,
            max: MAX_RPC_FRAME_BYTES,
        });
    }
    Ok(())
}

/// Validates that an event/state JSON payload serializes within `MAX_EVENT_PAYLOAD_BYTES` (`4 KiB`)
/// and contains zero `RULE-036` secret patterns.
pub fn validate_event_payload(payload: &Value) -> Result<usize, DaemonError> {
    validate_no_secrets_json(payload, "event.payload")?;
    let bytes = serde_json::to_vec(payload)
        .map_err(|err| DaemonError::ConfigParse(format!("serialize event payload: {err}")))?;
    if bytes.len() > MAX_EVENT_PAYLOAD_BYTES {
        return Err(DaemonError::LimitExceeded {
            limit: "event_payload_bytes",
            actual: bytes.len(),
            max: MAX_EVENT_PAYLOAD_BYTES,
        });
    }
    Ok(bytes.len())
}

/// Returns `true` if `text` contains a known `RULE-036` secret/credential prefix or PEM block.
#[must_use]
pub fn contains_secret_pattern(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "-----BEGIN ",
        "PRIVATE KEY-----",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "sk-ant-",
        "sk-proj-",
        "AKIA",
    ];
    PREFIXES.iter().any(|needle| text.contains(needle))
}

/// Recursively scans a JSON value for `RULE-036` secret patterns without echoing secret content.
pub fn validate_no_secrets_json(value: &Value, context: &str) -> Result<(), DaemonError> {
    match value {
        Value::String(s) => {
            if contains_secret_pattern(s) {
                return Err(DaemonError::SecretRejected(context.to_owned()));
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                validate_no_secrets_json(item, context)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, v) in map {
                if contains_secret_pattern(k) {
                    return Err(DaemonError::SecretRejected(context.to_owned()));
                }
                validate_no_secrets_json(v, context)?;
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}
