//! Tier 1 (Unit, < 1 s) verification for CTRL-01 (`RULE-030`).

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use owo_ctl::{
    AuditToken, CtlError, INVALID_AUDIT_TOKEN, MAX_FRAME_BYTES, PeerCodeSigningIdentity,
    validate_audit_token_fields, validate_frame_len, validate_peer_code_signing,
};
use owo_engine_daemon::config::{EngineConfig, validate_config_path};
use owo_engine_daemon::error::DaemonError;
use owo_engine_daemon::limits::{
    MAX_COMMAND_TIMEOUT_MS, MAX_EVENT_PAYLOAD_BYTES, MAX_RPC_FRAME_BYTES,
    validate_command_timeout_ms, validate_event_payload, validate_rpc_payload_len,
};
use owo_engine_daemon::paths::{DataPlaneDirs, reject_traversal_or_control, validate_contained_path};
use serde_json::json;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Self {
        let base = owo_ctl::darwin_user_temp_dir().unwrap_or_else(std::env::temp_dir);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = base.join(format!("oe-t1-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn peer_auth_rejects_wrong_uid_and_invalid_audit_tokens() {
    // 1. All-zero LOCAL_PEERTOKEN rejected
    let zero: AuditToken = [0; 8];
    assert!(matches!(
        validate_audit_token_fields(&zero, 501, Some(20), Some(1234)),
        Err(CtlError::PeerAuth(_))
    ));

    // 2. Sentinel INVALID_AUDIT_TOKEN ([u32::MAX; 8]) rejected
    assert!(matches!(
        validate_audit_token_fields(&INVALID_AUDIT_TOKEN, 501, Some(20), Some(1234)),
        Err(CtlError::PeerAuth(_))
    ));

    // 3. Mismatched peer EUID rejected fail-closed
    let mut wrong_uid: AuditToken = [0; 8];
    wrong_uid[1] = 502; // euid
    wrong_uid[2] = 20; // egid
    wrong_uid[5] = 1234; // pid
    assert!(matches!(
        validate_audit_token_fields(&wrong_uid, 501, Some(20), Some(1234)),
        Err(CtlError::PeerUidMismatch {
            peer_uid: 502,
            expected_uid: 501
        })
    ));

    // 4. Mismatched LOCAL_PEERPID rejected
    let mut wrong_pid: AuditToken = [0; 8];
    wrong_pid[1] = 501;
    wrong_pid[2] = 20;
    wrong_pid[5] = 9999;
    assert!(matches!(
        validate_audit_token_fields(&wrong_pid, 501, Some(20), Some(1234)),
        Err(CtlError::PeerAuth(_))
    ));

    // 5. Valid matching token passes
    let mut valid: AuditToken = [0; 8];
    valid[1] = 501;
    valid[2] = 20;
    valid[5] = 1234;
    valid[7] = 7;
    assert!(validate_audit_token_fields(&valid, 501, Some(20), Some(1234)).is_ok());

    // 6. Unsigned / invalid code signature rejected
    let self_id = PeerCodeSigningIdentity {
        signing_identifier: Some("dev.constdecimalserrno.owo-engined".into()),
        team_identifier: Some("TEAM123456".into()),
        is_adhoc: false,
        is_valid: true,
    };
    let unsigned_peer = PeerCodeSigningIdentity {
        signing_identifier: None,
        team_identifier: None,
        is_adhoc: true,
        is_valid: false,
    };
    assert!(matches!(
        validate_peer_code_signing(&self_id, &unsigned_peer, Some("TEAM123456")),
        Err(CtlError::PeerAuth(_))
    ));
}

#[test]
fn rpc_frame_and_event_payload_caps_fail_closed() {
    assert_eq!(MAX_RPC_FRAME_BYTES, 262_144);
    assert_eq!(MAX_EVENT_PAYLOAD_BYTES, 4_096);

    // Zero-length and > 256 KiB rejected before allocation
    assert!(matches!(
        validate_frame_len(0, MAX_FRAME_BYTES),
        Err(CtlError::InvalidFrame(_))
    ));
    assert!(matches!(
        validate_frame_len((MAX_RPC_FRAME_BYTES + 1) as u32, MAX_FRAME_BYTES),
        Err(CtlError::FrameTooLarge { .. })
    ));
    assert!(validate_frame_len(MAX_RPC_FRAME_BYTES as u32, MAX_FRAME_BYTES).is_ok());

    assert!(matches!(
        validate_rpc_payload_len(MAX_RPC_FRAME_BYTES + 1),
        Err(DaemonError::LimitExceeded { .. })
    ));

    // Event payload > 4 KiB rejected
    let huge = json!({ "blob": "x".repeat(MAX_EVENT_PAYLOAD_BYTES + 16) });
    assert!(matches!(
        validate_event_payload(&huge),
        Err(DaemonError::LimitExceeded { .. })
    ));

    // Secret in event payload rejected (RULE-036)
    let secret = json!({ "note": "ghp_0123456789abcdef0123456789abcdef0123" });
    assert!(matches!(
        validate_event_payload(&secret),
        Err(DaemonError::SecretRejected(_))
    ));

    // Bounded non-secret event accepted
    let ok_ev = json!({ "tick": 42, "state": "running" });
    assert!(validate_event_payload(&ok_ev).is_ok());
}

#[test]
fn command_timeout_bounds_fail_closed() {
    assert_eq!(MAX_COMMAND_TIMEOUT_MS, 30_000);
    assert_eq!(
        validate_command_timeout_ms(None)
            .expect("default timeout")
            .as_millis(),
        30_000
    );
    assert!(validate_command_timeout_ms(Some(1)).is_ok());
    assert!(validate_command_timeout_ms(Some(30_000)).is_ok());

    assert!(matches!(
        validate_command_timeout_ms(Some(0)),
        Err(DaemonError::TimeoutBounds { .. })
    ));
    assert!(matches!(
        validate_command_timeout_ms(Some(30_001)),
        Err(DaemonError::TimeoutBounds { .. })
    ));
    assert!(matches!(
        validate_command_timeout_ms(Some(u64::MAX)),
        Err(DaemonError::TimeoutBounds { .. })
    ));
}

#[test]
fn path_traversal_nul_and_symlink_escape_fail_closed() {
    for bad in [
        "../etc/passwd",
        "/tmp/../etc/passwd",
        "~/../../etc/shadow",
        "/var/folders//double/slash",
        "/path/with\0nul",
        "/path/with\nnewline",
        "/trailing/slash/",
        "relative/path.sock",
        "/",
    ] {
        assert!(
            validate_config_path(bad, "test_path").is_err(),
            "expected config path `{bad}` to fail closed"
        );
    }

    assert!(validate_config_path("~/Library/Application Support/owo/engine/control.sock", "ok").is_ok());

    let tmp = TempTestDir::new("paths");
    let dirs = DataPlaneDirs::ensure(tmp.path()).expect("ensure 0700 dirs");

    assert!(reject_traversal_or_control(Path::new("../escape")).is_err());
    assert!(dirs.resolve_artifact_path(Path::new("../escape.lpak")).is_err());
    assert!(dirs.resolve_artifact_path(Path::new("/etc/passwd")).is_err());

    // Symlink escape inside artifacts dir must be refused
    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, b"secret").expect("write outside");
    let link = dirs.artifacts.join("escape-link");
    symlink(&outside, &link).expect("create symlink");
    assert!(matches!(
        validate_contained_path(&dirs.artifacts, Path::new("escape-link")),
        Err(DaemonError::SymlinkRefused(_))
    ));

    // Safe relative artifact path passes
    let safe = dirs
        .resolve_artifact_path(Path::new("chunks/core.lpak"))
        .expect("safe relative path");
    assert!(safe.starts_with(fs::canonicalize(&dirs.artifacts).expect("canon")));
}

#[test]
fn engine_toml_validation_enforces_zone_b1_and_schema_bounds() {
    let valid = r#"
schema_version = 1
local_only = true

[sim]
tick_rate_hz = 60
max_entities = 4096
snapshot_ring_len = 300
rhai_max_operations = 50000
rhai_max_call_depth = 16

[render]
target_fps = 120
internal_width = 640
internal_height = 360
max_visible_tris = 30000
vertex_snap = true
bayer_dither = true
stream_cache_mb = 128
frame_decode_budget_ms = 2

[telemetry]
enabled = false
local_only = true
"#;
    let parsed = EngineConfig::parse_toml(valid).expect("valid engine.toml");
    assert!(parsed.local_only);
    assert_eq!(parsed.sim.tick_rate_hz, 60);

    // Zone B1 violation: local_only = false
    assert!(matches!(
        EngineConfig::parse_toml("schema_version = 1\nlocal_only = false\n"),
        Err(DaemonError::ZoneB1Violation(_))
    ));

    // Zone B1 violation: telemetry.local_only = false
    assert!(matches!(
        EngineConfig::parse_toml("schema_version = 1\n[telemetry]\nlocal_only = false\n"),
        Err(DaemonError::ZoneB1Violation(_))
    ));

    // Unknown key rejected (additionalProperties: false)
    assert!(EngineConfig::parse_toml("schema_version = 1\ncloud_sync = true\n").is_err());

    // Wrong schema_version rejected
    assert!(EngineConfig::parse_toml("schema_version = 2\n").is_err());

    // Out-of-bounds sim.tick_rate_hz rejected
    assert!(EngineConfig::parse_toml("schema_version = 1\n[sim]\ntick_rate_hz = 999\n").is_err());

    // Group/world-writable config file rejected
    let tmp = TempTestDir::new("cfg");
    let cfg_path = tmp.path().join("engine.toml");
    fs::write(&cfg_path, "schema_version = 1\nlocal_only = true\n").expect("write cfg");
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o666)).expect("chmod 0666");
    assert!(matches!(
        EngineConfig::load_from_file(&cfg_path),
        Err(DaemonError::InsecurePermissions { .. })
    ));

    // Tightening to 0600 succeeds
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    assert!(EngineConfig::load_from_file(&cfg_path).is_ok());

    // Symlink config file rejected
    let link_path = tmp.path().join("link.toml");
    symlink(&cfg_path, &link_path).expect("symlink cfg");
    assert!(matches!(
        EngineConfig::load_from_file(&link_path),
        Err(DaemonError::SymlinkRefused(_))
    ));
}
