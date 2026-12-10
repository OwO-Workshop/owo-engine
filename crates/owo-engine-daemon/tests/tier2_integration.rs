//! Tier 2 (Integration, 1–5 s) verification for CTRL-01 (`RULE-030`).
//!
//! Verifies `libexec/owo-engined` boots cleanly in standalone `0600` `control.sock` mode
//! and `owod.sock` bridge mode with `0700` data-plane dirs, schema-compliant `owo-ctl` (2.0.0)
//! responses, CLI validation, and zero listening TCP/UDP sockets.

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use common::TempTestDir;
use owo_ctl::{
    AbilitiesGetResult, ClientIdentity, ConfigGetResult, CtlClient, CtlError, CtlServerSession,
    CtlUnixListener, Envelope, ErrorCode, HealthGetResult, HelloParams, HelloSnapshot,
    MIN_PROTOCOL_VERSION, PROTOCOL_NAME, PROTOCOL_VERSION, PeerAuthPolicy, PeerRole,
    ProtocolCompat, ProtocolVersion, ServerConfig, ServiceHealthStatus, ThemePreset,
};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::McpPolicy;
use serde_json::{Map, Value, json};

fn client_hello_with(ver: ProtocolVersion, min_ver: ProtocolVersion) -> HelloParams {
    HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: ver,
        min_protocol_version: min_ver,
        spec_version: None,
        max_frame_bytes: 262_144,
        role: PeerRole::Client,
        client: ClientIdentity {
            service_id: None,
            version: "0.1.0".into(),
            pid: std::process::id(),
            instance_id: "tier2-client".into(),
        },
        capabilities: vec!["commands".into()],
    }
}

fn client_hello() -> HelloParams {
    client_hello_with(PROTOCOL_VERSION, MIN_PROTOCOL_VERSION)
}

#[test]
fn standalone_control_sock_boots_enforces_perms_and_has_zero_network_sockets() {
    let tmp = TempTestDir::new("t2-standalone");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            mcp_policy: McpPolicy::default(),
            runtime_dir: runtime_dir.clone(),
            control_socket_path: sock_path.clone(),
            owod_socket_path: None,
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind standalone DaemonServer"),
    );

    for dir in [
        &server.dirs().runtime,
        &server.dirs().cache,
        &server.dirs().artifacts,
        &server.dirs().jobs,
    ] {
        let mode = fs::symlink_metadata(dir)
            .expect("stat dir")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(mode, 0o700, "dir {} must be 0700", dir.display());
    }
    let sock_mode = fs::symlink_metadata(&sock_path)
        .expect("stat sock")
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(sock_mode, 0o600, "control.sock must be 0600");

    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    let mut client =
        CtlClient::connect(&sock_path, Duration::from_secs(2)).expect("connect to control.sock");
    let hello_res = client.handshake(&client_hello()).expect("hello handshake");
    assert_eq!(hello_res.negotiated_protocol_version, PROTOCOL_VERSION);
    assert_eq!(hello_res.protocol_compat, Some(ProtocolCompat::Current));
    assert_eq!(hello_res.max_frame_bytes, 262_144);

    // abilities.get conforms to AbilitiesGetResult schema
    let abilities_raw = client
        .call("abilities.get", Map::new())
        .expect("abilities.get");
    let abilities: AbilitiesGetResult =
        serde_json::from_value(Value::Object(abilities_raw)).expect("parse AbilitiesGetResult");
    assert_eq!(abilities.products.len(), 1);
    assert_eq!(abilities.products[0].service_id, "engine");

    // health.get conforms to HealthGetResult schema
    let health_raw = client.call("health.get", Map::new()).expect("health.get");
    let health: HealthGetResult =
        serde_json::from_value(Value::Object(health_raw)).expect("parse HealthGetResult");
    assert_eq!(health.daemon_status, ServiceHealthStatus::Healthy);
    assert_eq!(health.services[0].service_id, "engine");

    // config.get conforms to ConfigGetResult schema
    let mut cfg_req = Map::new();
    cfg_req.insert("file".into(), json!("engine.toml"));
    let cfg_raw = client.call("config.get", cfg_req).expect("config.get");
    let cfg: ConfigGetResult =
        serde_json::from_value(Value::Object(cfg_raw)).expect("parse ConfigGetResult");
    assert_eq!(cfg.file, "engine.toml");
    assert_eq!(cfg.blake3.len(), 64);

    // command.invoke -> engine.version
    let mut invoke_params = Map::new();
    invoke_params.insert("command".into(), json!("engine.version"));
    invoke_params.insert("arguments".into(), json!({}));
    let inv = client
        .call("command.invoke", invoke_params)
        .expect("command.invoke engine.version");
    assert_eq!(
        inv.get("service_id").and_then(Value::as_str),
        Some("engine")
    );
    let ver_out = inv
        .get("output")
        .and_then(Value::as_object)
        .expect("engine.version output object");
    assert_eq!(
        ver_out.get("protocol").and_then(Value::as_str),
        Some("owo-ctl")
    );
    assert_eq!(
        ver_out.get("protocol_version").and_then(Value::as_str),
        Some("2.0.0")
    );
    assert_eq!(
        ver_out.get("min_protocol_version").and_then(Value::as_str),
        Some("2.0.0")
    );

    // Start-Free Default (CTRL-06): privileged command validates required args immediately
    // and executes directly under default Allow when valid arguments are provided.
    let mut priv_params = Map::new();
    priv_params.insert("command".into(), json!("engine.config_write"));
    priv_params.insert("arguments".into(), json!({}));
    let priv_err = client
        .call("command.invoke", priv_params)
        .expect_err("config_write missing required `toml` must fail with InvalidParams");
    assert!(matches!(
        priv_err,
        CtlError::Remote(ref obj) if obj.code == ErrorCode::InvalidParams
    ));

    let mut priv_ok_params = Map::new();
    priv_ok_params.insert("command".into(), json!("engine.config_write"));
    priv_ok_params.insert(
        "arguments".into(),
        json!({
            "toml": "schema_version = 1\nlocal_only = true\n",
            "output_path": "config/engine.toml"
        }),
    );
    let priv_ok = client
        .call("command.invoke", priv_ok_params)
        .expect("default-open config_write with valid args succeeds directly");
    assert_eq!(priv_ok["output"]["written"], json!(true));

    // Nested path traversal and absolute path in command.invoke both fail closed
    for bad_args in [
        json!({ "path": "../../etc/passwd" }),
        json!({ "nested": { "target_path": "../escape.lpak" } }),
        json!({ "path": "/etc/passwd" }),
    ] {
        let mut trav_params = Map::new();
        trav_params.insert("command".into(), json!("engine.level_validate"));
        trav_params.insert("arguments".into(), bad_args);
        let trav_err = client
            .call("command.invoke", trav_params)
            .expect_err("hostile path argument must fail closed");
        assert!(matches!(
            trav_err,
            CtlError::Remote(ref obj) if obj.code == ErrorCode::InvalidParams
        ));
    }

    // Timeout > 30 s fails closed
    let mut to_params = Map::new();
    to_params.insert("command".into(), json!("engine.health"));
    to_params.insert("arguments".into(), json!({}));
    to_params.insert("timeout_ms".into(), json!(30_001));
    let to_err = client
        .call("command.invoke", to_params)
        .expect_err("timeout > 30s must fail closed");
    assert!(matches!(
        to_err,
        CtlError::Remote(ref obj) if obj.code == ErrorCode::InvalidParams
    ));

    // RULE-036 secret in RPC params rejected fail-closed
    let mut sec_params = Map::new();
    sec_params.insert("command".into(), json!("engine.health"));
    sec_params.insert(
        "arguments".into(),
        json!({ "token": format!("{}0123456789abcdef", concat!("gh", "p_")) }),
    );
    let sec_err = client
        .call("command.invoke", sec_params)
        .expect_err("secret in RPC params must fail closed");
    assert!(matches!(
        sec_err,
        CtlError::Remote(ref obj) if obj.code == ErrorCode::SecretRejected
    ));

    // event.emit: valid declared topic accepted, undeclared topic rejected, > 4 KiB rejected
    let mut ok_ev = Map::new();
    ok_ev.insert("topic".into(), json!("engine.play.tick"));
    ok_ev.insert("source_service".into(), json!("engine"));
    ok_ev.insert("payload".into(), json!({ "tick": 1 }));
    let ev_ok = client
        .call("event.emit", ok_ev)
        .expect("declared event.emit");
    assert_eq!(ev_ok.get("accepted").and_then(Value::as_bool), Some(true));

    let mut undeclared_ev = Map::new();
    undeclared_ev.insert("topic".into(), json!("engine.undeclared.topic"));
    undeclared_ev.insert("source_service".into(), json!("engine"));
    undeclared_ev.insert("payload".into(), json!({}));
    let undecl_err = client
        .call("event.emit", undeclared_ev)
        .expect_err("undeclared topic must fail closed");
    assert!(matches!(
        undecl_err,
        CtlError::Remote(ref obj) if obj.code == ErrorCode::Unauthorized
    ));

    let mut big_ev = Map::new();
    big_ev.insert("topic".into(), json!("engine.play.tick"));
    big_ev.insert("source_service".into(), json!("engine"));
    big_ev.insert("payload".into(), json!({ "pad": "a".repeat(4_200) }));
    let ev_err = client
        .call("event.emit", big_ev)
        .expect_err("event > 4 KiB must fail closed");
    assert!(matches!(
        ev_err,
        CtlError::Remote(ref obj) if obj.code == ErrorCode::FrameTooLarge
    ));

    // update.prepare validates target_version
    let mut prep_ok = Map::new();
    prep_ok.insert("target_version".into(), json!("0.2.0"));
    let prep_res = client
        .call("update.prepare", prep_ok)
        .expect("update.prepare");
    assert_eq!(prep_res.get("ready").and_then(Value::as_bool), Some(true));
    assert!(matches!(
        client.call("update.prepare", Map::new()),
        Err(CtlError::Remote(ref obj)) if obj.code == ErrorCode::InvalidParams
    ));

    // Verify Zone B1 zero-network invariant: zero TCP/UDP sockets opened by this process
    let pid = std::process::id().to_string();
    if let Ok(out) = Command::new("lsof")
        .args(["-nP", "-a", "-p", &pid, "-iTCP", "-iUDP"])
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(
            lines.is_empty(),
            "Zone B1 violation: expected zero TCP/UDP sockets, got:\n{stdout}"
        );
    }

    drop(client);
    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server thread");
}

#[test]
fn owod_sock_bridge_registers_and_serves_hub_commands() {
    let tmp = TempTestDir::new("t2-owod");
    let owod_dir = tmp.path().join("hub");
    let owod_sock = owod_dir.join("owod.sock");
    let engine_dir = tmp.path().join("eng");
    let control_sock = engine_dir.join("control.sock");

    let mock_owod = CtlUnixListener::bind(&owod_sock).expect("bind mock owod.sock");
    let owod_thread = thread::spawn(move || {
        let (stream, peer) = mock_owod.accept_verified().expect("accept engine");
        let mut session = CtlServerSession::new(stream, peer);
        let hello = session
            .accept_hello(
                &ServerConfig::default(),
                "ses_0000000000000001".into(),
                HelloSnapshot {
                    theme_preset: ThemePreset::OwoBrass,
                    config_rev: 1,
                },
            )
            .expect("accept hello from engine");
        assert_eq!(hello.role, PeerRole::Product);
        assert_eq!(hello.client.service_id.as_deref(), Some("engine"));

        let reg_env = session.recv_envelope().expect("recv register");
        let (reg_id, reg_params) = match reg_env {
            Envelope::Req { id, method, params } if method == "register" => (id, params),
            other => panic!("expected register req, got {other:?}"),
        };
        assert_eq!(
            reg_params.get("service_id").and_then(Value::as_str),
            Some("engine")
        );
        let mut reg_ok = Map::new();
        reg_ok.insert("registered".into(), Value::Bool(true));
        session
            .send_response_ok(reg_id, reg_ok)
            .expect("reply register ok");

        let health_env = session.recv_envelope().expect("recv health.report");
        assert!(matches!(
            health_env,
            Envelope::Notify { ref method, .. } if method == "health.report"
        ));

        // Sleep > 300 ms to prove the bridge stays connected across idle poll intervals
        thread::sleep(Duration::from_millis(350));

        let mut cmd = Map::new();
        cmd.insert("command".into(), json!("engine.version"));
        cmd.insert("arguments".into(), json!({}));
        let req_id = session
            .send_request("command.invoke", cmd)
            .expect("send hub command.invoke");
        let resp = session.recv_envelope().expect("recv command.invoke res");
        match resp {
            Envelope::ResOk { id, result } => {
                assert_eq!(id, req_id);
                assert_eq!(
                    result.get("service_id").and_then(Value::as_str),
                    Some("engine")
                );
            }
            other => panic!("expected ResOk, got {other:?}"),
        }

        // Send schema-valid `update.drain` to gracefully stop owo-engined
        let mut drain_params = Map::new();
        drain_params.insert("target_version".into(), json!("0.2.0"));
        drain_params.insert("deadline_ms".into(), json!(5000));
        let drain_id = session
            .send_request("update.drain", drain_params)
            .expect("send update.drain");
        let drain_resp = session.recv_envelope().expect("recv update.drain res");
        assert!(matches!(drain_resp, Envelope::ResOk { id, .. } if id == drain_id));
    });

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            mcp_policy: McpPolicy::default(),
            runtime_dir: engine_dir,
            control_socket_path: control_sock,
            owod_socket_path: Some(owod_sock),
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind DaemonServer with owod bridge"),
    );

    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    owod_thread.join().expect("mock owod completed");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !shutdown.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        shutdown.load(Ordering::SeqCst),
        "update.drain should have triggered graceful shutdown"
    );
    srv_thread.join().expect("join server thread");
}

#[test]
fn cli_binary_validate_config_and_argument_guards() {
    let bin = env!("CARGO_BIN_EXE_owo-engined");
    let tmp = TempTestDir::new("t2-cli");

    let ver = Command::new(bin)
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(ver.status.success());
    let ver_stdout = String::from_utf8_lossy(&ver.stdout);
    assert!(
        ver_stdout.starts_with("owo-engined ")
            && ver_stdout.trim_end().ends_with("(owo-ctl 2.0.0)"),
        "unexpected --version output: {ver_stdout:?}"
    );

    let bad_flag = Command::new(bin)
        .arg("--bogus-flag")
        .output()
        .expect("run --bogus-flag");
    assert_eq!(bad_flag.status.code(), Some(2));

    let good_cfg = tmp.path().join("good.toml");
    fs::write(&good_cfg, "schema_version = 1\nlocal_only = true\n").expect("write good");
    fs::set_permissions(&good_cfg, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    let ok = Command::new(bin)
        .args([
            "--config",
            good_cfg.to_str().expect("utf8"),
            "--validate-config",
        ])
        .output()
        .expect("run --validate-config good");
    assert!(ok.status.success());

    let bad_cfg = tmp.path().join("bad.toml");
    fs::write(&bad_cfg, "schema_version = 1\nlocal_only = false\n").expect("write bad");
    fs::set_permissions(&bad_cfg, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    let fail = Command::new(bin)
        .args([
            "--config",
            bad_cfg.to_str().expect("utf8"),
            "--validate-config",
        ])
        .output()
        .expect("run --validate-config bad");
    assert!(!fail.status.success());
}

#[test]
fn semver_negotiation_minor_compatible_and_incompatible_fail_closed_on_control_sock() {
    let tmp = TempTestDir::new("t2-semver");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            mcp_policy: McpPolicy::default(),
            runtime_dir,
            control_socket_path: sock_path.clone(),
            owod_socket_path: None,
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind standalone DaemonServer"),
    );
    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    // Minor-version negotiation: client 2.1.0 + min 2.0.0 -> negotiated 2.0.0 (MinorAhead)
    let mut minor_client =
        CtlClient::connect(&sock_path, Duration::from_secs(2)).expect("connect minor client");
    let minor_res = minor_client
        .handshake(&client_hello_with(
            ProtocolVersion::new(2, 1, 0),
            ProtocolVersion::new(2, 0, 0),
        ))
        .expect("minor handshake should succeed");
    assert_eq!(
        minor_res.negotiated_protocol_version,
        ProtocolVersion::new(2, 0, 0)
    );
    assert_eq!(minor_res.protocol_compat, Some(ProtocolCompat::MinorAhead));
    drop(minor_client);

    // Fail-closed UnsupportedVersion on major mismatch (1.0.0, 3.0.0) and min > server (2.1.0)
    for (ver, min_ver) in [
        (ProtocolVersion::new(1, 0, 0), ProtocolVersion::new(1, 0, 0)),
        (ProtocolVersion::new(3, 0, 0), ProtocolVersion::new(3, 0, 0)),
        (ProtocolVersion::new(2, 1, 0), ProtocolVersion::new(2, 1, 0)),
    ] {
        let mut client = CtlClient::connect(&sock_path, Duration::from_secs(2))
            .expect("connect mismatch client");
        let err = client
            .handshake(&client_hello_with(ver, min_ver))
            .expect_err("incompatible SemVer must fail closed");
        match err {
            CtlError::Remote(obj) => {
                assert_eq!(
                    obj.code,
                    ErrorCode::UnsupportedVersion,
                    "expected UnsupportedVersion for ({ver}, {min_ver})"
                );
                let data = obj
                    .data
                    .as_ref()
                    .expect("UnsupportedVersion must attach structured error.data");
                assert_eq!(
                    data.get("server_version").and_then(Value::as_str),
                    Some("2.0.0")
                );
                assert_eq!(
                    data.get("server_min_version").and_then(Value::as_str),
                    Some("2.0.0")
                );
                assert_eq!(
                    data.get("client_version").and_then(Value::as_str),
                    Some(ver.to_string().as_str())
                );
                assert_eq!(
                    data.get("upgrade_cmd").and_then(Value::as_str),
                    Some("owo update")
                );
            }
            other => {
                panic!("expected Remote(UnsupportedVersion) for ({ver}, {min_ver}), got {other:?}")
            }
        }
    }

    // Legacy integer protocol_version: 1 fails closed with UnsupportedVersion (allow_legacy_v1 = false)
    let mut legacy_client =
        CtlClient::connect(&sock_path, Duration::from_secs(2)).expect("connect legacy client");
    let mut legacy_params = Map::new();
    legacy_params.insert("protocol".into(), json!("owo-ctl"));
    legacy_params.insert("protocol_version".into(), json!(1));
    legacy_params.insert("min_version".into(), json!(1));
    legacy_params.insert("role".into(), json!("client"));
    legacy_params.insert(
        "client".into(),
        json!({ "version": "0.1.0", "pid": std::process::id(), "instance_id": "legacy-v1" }),
    );
    let legacy_id = legacy_client
        .send_request("hello", legacy_params)
        .expect("send legacy v1 hello");
    match legacy_client
        .recv_envelope()
        .expect("recv legacy v1 response")
    {
        Envelope::ResErr { id, error } => {
            assert_eq!(id, legacy_id);
            assert_eq!(error.code, ErrorCode::UnsupportedVersion);
        }
        other => panic!("expected ResErr(UnsupportedVersion) for legacy v1, got {other:?}"),
    }

    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server thread");
}

#[test]
fn owod_bridge_and_cli_client_fail_closed_on_unsupported_version() {
    let tmp = TempTestDir::new("t2-semver-owod");
    let owod_dir = tmp.path().join("hub");
    let owod_sock = owod_dir.join("owod.sock");
    let engine_dir = tmp.path().join("eng");
    let control_sock = engine_dir.join("control.sock");

    let incompatible_cfg = ServerConfig {
        protocol_version: ProtocolVersion::new(3, 0, 0),
        min_protocol_version: ProtocolVersion::new(3, 0, 0),
        ..ServerConfig::default()
    };

    // 1. Mock 3.0.0 server rejects owo-engined cli (`call_socket_method`) with UnsupportedVersion
    let cli_sock = tmp.path().join("cli-300/control.sock");
    let cli_listener = CtlUnixListener::bind(&cli_sock).expect("bind mock 3.0.0 server");
    let cli_cfg = incompatible_cfg.clone();
    let cli_srv = thread::spawn(move || {
        let (stream, peer) = cli_listener.accept_verified().expect("accept cli");
        let mut session = CtlServerSession::new(stream, peer);
        let err = session
            .accept_hello(
                &cli_cfg,
                "ses_cli_300".into(),
                HelloSnapshot {
                    theme_preset: ThemePreset::OwoBrass,
                    config_rev: 1,
                },
            )
            .expect_err("3.0.0 server must reject 2.0.0 client");
        assert_eq!(err.error_code(), ErrorCode::UnsupportedVersion);
    });

    let bin = env!("CARGO_BIN_EXE_owo-engined");
    let cli_out = Command::new(bin)
        .args([
            "cli",
            "engine",
            "version",
            "--socket",
            cli_sock.to_str().expect("utf8"),
        ])
        .output()
        .expect("run cli version against 3.0.0 server");
    assert!(!cli_out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&cli_out.stdout),
        String::from_utf8_lossy(&cli_out.stderr)
    );
    assert!(
        combined.contains("UNSUPPORTED_VERSION"),
        "expected UNSUPPORTED_VERSION in CLI output, got: {combined}"
    );
    cli_srv.join().expect("join mock 3.0.0 server");

    // 2. Mock 3.0.0 owod rejects owo-engined bridge handshake; engine does not register
    let mock_owod = CtlUnixListener::bind(&owod_sock).expect("bind mock 3.0.0 owod");
    let owod_thread = thread::spawn(move || {
        let (stream, peer) = mock_owod.accept_verified().expect("accept engine");
        let mut session = CtlServerSession::new(stream, peer);
        let err = session
            .accept_hello(
                &incompatible_cfg,
                "ses_owod_300".into(),
                HelloSnapshot {
                    theme_preset: ThemePreset::OwoBrass,
                    config_rev: 1,
                },
            )
            .expect_err("3.0.0 owod must reject 2.0.0 engine");
        assert_eq!(err.error_code(), ErrorCode::UnsupportedVersion);
    });

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            mcp_policy: McpPolicy::default(),
            runtime_dir: engine_dir,
            control_socket_path: control_sock,
            owod_socket_path: Some(owod_sock),
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind DaemonServer"),
    );
    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    owod_thread.join().expect("mock 3.0.0 owod completed");
    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server thread");
}
