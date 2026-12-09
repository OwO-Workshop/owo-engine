//! Tier 1 (Unit, < 1 s) verification for CTRL-01 (`RULE-030`).

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use common::TempTestDir;
use owo_ctl::{
    AuditToken, CtlError, INVALID_AUDIT_TOKEN, MAX_FRAME_BYTES, PeerCodeSigningIdentity,
    validate_audit_token_fields, validate_frame_len, validate_peer_code_signing,
};
use owo_engine_daemon::config::{EngineConfig, validate_config_path};
use owo_engine_daemon::error::DaemonError;
use owo_engine_daemon::limits::{
    DEFAULT_COMMAND_TIMEOUT_MS, MAX_COMMAND_TIMEOUT_MS, MAX_EVENT_PAYLOAD_BYTES,
    MAX_RPC_FRAME_BYTES, MIN_COMMAND_TIMEOUT_MS, validate_command_timeout_ms,
    validate_event_payload,
};
use owo_engine_daemon::paths::{
    DataPlaneDirs, reject_traversal_or_control, resolve_direct_socket_path, resolve_tilde_path,
    validate_contained_path,
};
use serde_json::json;

#[test]
fn peer_auth_rejects_wrong_uid_and_invalid_audit_tokens() {
    let zero: AuditToken = [0; 8];
    assert!(matches!(
        validate_audit_token_fields(&zero, 501, Some(20), Some(1234)),
        Err(CtlError::PeerAuth(_))
    ));

    assert!(matches!(
        validate_audit_token_fields(&INVALID_AUDIT_TOKEN, 501, Some(20), Some(1234)),
        Err(CtlError::PeerAuth(_))
    ));

    let mut wrong_uid: AuditToken = [0; 8];
    wrong_uid[1] = 502;
    wrong_uid[2] = 20;
    wrong_uid[5] = 1234;
    assert!(matches!(
        validate_audit_token_fields(&wrong_uid, 501, Some(20), Some(1234)),
        Err(CtlError::PeerUidMismatch {
            peer_uid: 502,
            expected_uid: 501
        })
    ));

    let mut wrong_pid: AuditToken = [0; 8];
    wrong_pid[1] = 501;
    wrong_pid[2] = 20;
    wrong_pid[5] = 9999;
    assert!(matches!(
        validate_audit_token_fields(&wrong_pid, 501, Some(20), Some(1234)),
        Err(CtlError::PeerAuth(_))
    ));

    let mut valid: AuditToken = [0; 8];
    valid[1] = 501;
    valid[2] = 20;
    valid[5] = 1234;
    valid[7] = 7;
    assert!(validate_audit_token_fields(&valid, 501, Some(20), Some(1234)).is_ok());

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

    assert!(matches!(
        validate_frame_len(0, MAX_FRAME_BYTES),
        Err(CtlError::InvalidFrame(_))
    ));
    assert!(matches!(
        validate_frame_len((MAX_RPC_FRAME_BYTES + 1) as u32, MAX_FRAME_BYTES),
        Err(CtlError::FrameTooLarge { .. })
    ));
    assert!(validate_frame_len(MAX_RPC_FRAME_BYTES as u32, MAX_FRAME_BYTES).is_ok());

    let huge = json!({ "blob": "x".repeat(MAX_EVENT_PAYLOAD_BYTES + 16) });
    assert!(matches!(
        validate_event_payload(&huge),
        Err(DaemonError::LimitExceeded { .. })
    ));

    // Assembled dynamically to stay clean under ADR-0002 literal-prefix scanning
    let synthetic_secret = format!("{}0123456789abcdef", concat!("gh", "p_"));
    let secret = json!({ "note": synthetic_secret });
    assert!(matches!(
        validate_event_payload(&secret),
        Err(DaemonError::SecretRejected(_))
    ));

    let ok_ev = json!({ "tick": 42, "state": "running" });
    assert!(validate_event_payload(&ok_ev).is_ok());
}

#[test]
fn command_timeout_bounds_fail_closed() {
    assert_eq!(MIN_COMMAND_TIMEOUT_MS, 100);
    assert_eq!(DEFAULT_COMMAND_TIMEOUT_MS, 2_500);
    assert_eq!(MAX_COMMAND_TIMEOUT_MS, 30_000);

    assert_eq!(
        validate_command_timeout_ms(None).expect("default timeout"),
        std::time::Duration::from_millis(DEFAULT_COMMAND_TIMEOUT_MS)
    );
    assert!(validate_command_timeout_ms(Some(100)).is_ok());
    assert!(validate_command_timeout_ms(Some(30_000)).is_ok());

    for bad in [0, 1, 99, 30_001, u64::MAX] {
        assert!(
            matches!(
                validate_command_timeout_ms(Some(bad)),
                Err(DaemonError::TimeoutBounds { .. })
            ),
            "expected timeout {bad} ms to fail closed"
        );
    }
}

#[test]
fn path_traversal_nul_tilde_and_symlink_escape_fail_closed() {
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

    assert!(
        validate_config_path(
            "~/Library/Application Support/owo/engine/control.sock",
            "ok"
        )
        .is_ok()
    );

    // Relative HOME must be rejected fail-closed
    assert!(resolve_tilde_path("~/foo/bar", Some(Path::new("relative/home"))).is_err());

    // SUN_LEN > 103 bytes falls back to Darwin user temp dir on macOS; non-macOS fails closed.
    let long_home = Path::new(
        "/a/very/long/home/directory/path/that/definitely/exceeds/sixty/one/bytes/for/sun/len",
    );
    #[cfg(target_os = "macos")]
    {
        let resolved = resolve_direct_socket_path(&EngineConfig::default(), Some(long_home))
            .expect("fallback socket path within 103 bytes");
        assert!(resolved.as_os_str().len() <= owo_ctl::MAX_SUN_PATH_BYTES);
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert!(matches!(
            resolve_direct_socket_path(&EngineConfig::default(), Some(long_home)),
            Err(DaemonError::InvalidPath { .. })
        ));
    }

    let tmp = TempTestDir::new("t1-paths");
    let dirs = DataPlaneDirs::ensure(tmp.path()).expect("ensure 0700 dirs");

    assert!(reject_traversal_or_control(Path::new("../escape")).is_err());
    assert!(
        dirs.resolve_artifact_path(Path::new("../escape.lpak"))
            .is_err()
    );
    assert!(
        dirs.resolve_artifact_path(Path::new("/etc/passwd"))
            .is_err()
    );

    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, b"secret").expect("write outside");
    let link = dirs.artifacts.join("escape-link");
    symlink(&outside, &link).expect("create symlink");
    assert!(matches!(
        validate_contained_path(&dirs.artifacts, Path::new("escape-link")),
        Err(DaemonError::SymlinkRefused(_))
    ));

    let safe = dirs
        .resolve_artifact_path(Path::new("chunks/core.lpak"))
        .expect("safe relative path");
    assert!(safe.starts_with(fs::canonicalize(&dirs.artifacts).expect("canon")));
}

#[test]
fn engine_toml_validation_enforces_zone_b1_permissions_and_schema_bounds() {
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

    assert!(matches!(
        EngineConfig::parse_toml("schema_version = 1\nlocal_only = false\n"),
        Err(DaemonError::ZoneB1Violation(_))
    ));
    assert!(matches!(
        EngineConfig::parse_toml("schema_version = 1\n[telemetry]\nlocal_only = false\n"),
        Err(DaemonError::ZoneB1Violation(_))
    ));
    assert!(EngineConfig::parse_toml("schema_version = 1\ncloud_sync = true\n").is_err());
    assert!(EngineConfig::parse_toml("schema_version = 2\n").is_err());
    assert!(EngineConfig::parse_toml("schema_version = 1\n[sim]\ntick_rate_hz = 999\n").is_err());

    let tmp = TempTestDir::new("t1-cfg");
    let cfg_path = tmp.path().join("engine.toml");
    fs::write(&cfg_path, "schema_version = 1\nlocal_only = true\n").expect("write cfg");

    // Both 0666 and 0644 expose group/world bits and must fail closed (0600 required)
    for bad_mode in [0o666, 0o644] {
        fs::set_permissions(&cfg_path, fs::Permissions::from_mode(bad_mode)).expect("chmod");
        assert!(matches!(
            EngineConfig::load_from_file(&cfg_path),
            Err(DaemonError::InsecurePermissions { .. })
        ));
    }

    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    assert!(EngineConfig::load_from_file(&cfg_path).is_ok());

    let link_path = tmp.path().join("link.toml");
    symlink(&cfg_path, &link_path).expect("symlink cfg");
    assert!(matches!(
        EngineConfig::load_from_file(&link_path),
        Err(DaemonError::SymlinkRefused(_))
    ));
}
