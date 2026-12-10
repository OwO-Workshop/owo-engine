//! Control-plane resource caps (`256 KiB` / `4 KiB` / `30 s`) and `RULE-036` secret guards.

use std::time::Duration;

use serde_json::{Map, Value};

use crate::error::DaemonError;

/// Maximum control-plane RPC frame payload size (`256 KiB`, `owo-ctl/v1` `SPEC.md` §8).
pub const MAX_RPC_FRAME_BYTES: usize = 262_144;

/// Maximum `engine.toml` file size read into memory (`256 KiB`).
pub const MAX_CONFIG_BYTES: usize = 262_144;

/// Maximum `event.emit` / `state.publish` payload size (`4 KiB`, `owo-ctl/v1` `SPEC.md` §6.7–6.8).
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 4_096;

/// Minimum `command.invoke` timeout (`100 ms`, `command.schema.json`).
pub const MIN_COMMAND_TIMEOUT_MS: u64 = 100;

/// Default `command.invoke` timeout (`2_500 ms`, `command.schema.json`).
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 2_500;

/// Hard upper bound on a single `command.invoke` timeout (`30 s`, `command.schema.json`).
pub const MAX_COMMAND_TIMEOUT_MS: u64 = 30_000;

/// Mandatory frame #1 `hello` handshake deadline (`2 s`, `owo-ctl/v1` `SPEC.md` §8).
pub const HANDSHAKE_TIMEOUT_MS: u64 = 2_000;

/// Per-frame write deadline (`2 s`, `owo-ctl/v1` `SPEC.md` §8).
pub const WRITE_TIMEOUT_MS: u64 = 2_000;

/// Maximum concurrent client connections served by `control.sock`.
pub const MAX_CONCURRENT_CONNECTIONS: usize = 64;

/// Validates a `command.invoke` timeout in milliseconds (`100..=30_000`, defaulting to `2_500`).
pub fn validate_command_timeout_ms(timeout_ms: Option<u64>) -> Result<Duration, DaemonError> {
    let effective = timeout_ms.unwrap_or(DEFAULT_COMMAND_TIMEOUT_MS);
    if !(MIN_COMMAND_TIMEOUT_MS..=MAX_COMMAND_TIMEOUT_MS).contains(&effective) {
        return Err(DaemonError::TimeoutBounds {
            timeout_ms: effective,
            min_ms: MIN_COMMAND_TIMEOUT_MS,
            max_ms: MAX_COMMAND_TIMEOUT_MS,
        });
    }
    Ok(Duration::from_millis(effective))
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
    // Assembled via `concat!` so tracked source satisfies the ADR-0002 literal-prefix privacy gate.
    const PREFIXES: &[&str] = &[
        concat!("-----BEGIN ", "RSA ", "PRIVATE KEY-----"),
        concat!("-----BEGIN ", "OPENSSH ", "PRIVATE KEY-----"),
        concat!("-----BEGIN ", "EC ", "PRIVATE KEY-----"),
        concat!("-----BEGIN ", "PRIVATE KEY-----"),
        concat!("gh", "p_"),
        concat!("gh", "o_"),
        concat!("gh", "u_"),
        concat!("gh", "s_"),
        concat!("gh", "r_"),
        concat!("github_", "pat_"),
        concat!("sk-", "ant-"),
        concat!("sk-", "proj-"),
        concat!("AK", "IA"),
    ];
    PREFIXES.iter().any(|needle| text.contains(needle))
}

/// Recursively scans a JSON object map for `RULE-036` secret patterns without cloning.
pub fn validate_no_secrets_map(map: &Map<String, Value>, context: &str) -> Result<(), DaemonError> {
    for (k, v) in map {
        if contains_secret_pattern(k) {
            return Err(DaemonError::SecretRejected(context.to_owned()));
        }
        validate_no_secrets_json(v, context)?;
    }
    Ok(())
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
        Value::Object(map) => validate_no_secrets_map(map, context),
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

/// Truncates `raw` to at most `max_bytes` on a valid UTF-8 char boundary.
#[cfg(unix)]
pub(crate) fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_owned()
}

/// Redacts `RULE-036` secret patterns and caps `raw` to `max_bytes`.
#[cfg(unix)]
pub(crate) fn sanitize_text(raw: &str, max_bytes: usize) -> String {
    if contains_secret_pattern(raw) {
        "[redacted: RULE-036 secret pattern]".into()
    } else {
        truncate_utf8(raw, max_bytes)
    }
}

/// Converts a `Duration` to milliseconds as `u64` without using disallowed `u128`.
#[cfg(unix)]
pub(crate) fn duration_to_ms(d: Duration) -> u64 {
    d.as_secs()
        .saturating_mul(1_000)
        .saturating_add(u64::from(d.subsec_millis()))
}

/// Locks a `Mutex`, recovering its inner guard if a previous holder panicked.
#[cfg(unix)]
pub(crate) fn lock_unpoisoned<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// shortcut: deterministic 64-hex 4-lane FNV-1a digest without adding a blake3 crate dependency;
// replace with blake3 once owo-config-core or owo-engine-sim exposes its blake3 hasher.
#[cfg(unix)]
pub(crate) fn bytes_digest_hex(bytes: &[u8]) -> String {
    let mut h: [u64; 4] = [
        0xcbf2_9ce4_8422_2325,
        0x1000_0000_01b3_0001,
        0x9e37_79b9_7f4a_7c15,
        0xbf58_476d_1ce4_e5b9,
    ];
    for (idx, &b) in bytes.iter().enumerate() {
        let lane = idx & 3;
        h[lane] ^= u64::from(b);
        h[lane] = h[lane].wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:016x}{:016x}{:016x}{:016x}", h[0], h[1], h[2], h[3])
}
