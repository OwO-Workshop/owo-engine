//! Tier 2 (Integration, 1–5 s) verification for CTRL-01 (`RULE-030`).
//!
//! Verifies `libexec/owo-engined` boots cleanly in standalone `0600` `control.sock` mode
//! and `owod.sock` bridge mode with `0700` data-plane dirs and zero listening TCP/UDP sockets.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    ClientIdentity, CtlClient, CtlError, CtlServerSession, CtlUnixListener, Envelope, ErrorCode,
    HelloParams, HelloSnapshot, PROTOCOL_NAME, PROTOCOL_VERSION, PeerAuthPolicy, PeerRole,
    ServerConfig, ThemePreset,
};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use serde_json::{Map, Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Self {
        let base = owo_ctl::darwin_user_temp_dir().unwrap_or_else(std::env::temp_dir);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = base.join(format!("oe-t2-{tag}-{}-{id}", std::process::id()));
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

fn client_hello() -> HelloParams {
    HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_version: PROTOCOL_VERSION,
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

#[test]
fn standalone_control_sock_boots_enforces_perms_and_has_zero_network_sockets() {
    let tmp = TempTestDir::new("standalone");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            runtime_dir: runtime_dir.clone(),
            control_socket_path: sock_path.clone(),
            owod_socket_path: None,
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind standalone DaemonServer"),
    );

    // Verify 0700 data-plane dirs and 0600 socket permissions
    for dir in [
        &server.dirs().runtime,
        &server.dirs().cache,
        &server.dirs().artifacts,
        &server.dirs().jobs,
    ] {
        let mode = fs::symlink_metadata(dir).expect("stat dir").permissions().mode() & 0o7777;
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

    // Connect with mutual peer auth (getpeereid + LOCAL_PEERTOKEN)
    let mut client =
        CtlClient::connect(&sock_path, Duration::from_secs(2)).expect("connect to control.sock");
    let hello_res = client.handshake(&client_hello()).expect("hello handshake");
    assert_eq!(hello_res.negotiated_version, 1);
    assert_eq!(hello_res.max_frame_bytes, 262_144);

    // abilities.get
    let abilities = client.call("abilities.get", Map::new()).expect("abilities.get");
    assert_eq!(
        abilities.get("service_id").and_then(Value::as_str),
        Some("engine")
    );

    // health.get
    let health = client.call("health.get", Map::new()).expect("health.get");
    assert_eq!(health.get("status").and_then(Value::as_str), Some("healthy"));
    assert_eq!(health.get("local_only").and_then(Value::as_bool), Some(true));

    // config.get
    let cfg = client.call("config.get", Map::new()).expect("config.get");
    assert_eq!(cfg.get("local_only").and_then(Value::as_bool), Some(true));

    // command.invoke -> engine.version
    let mut invoke_params = Map::new();
    invoke_params.insert("command".into(), json!("engine.version"));
    invoke_params.insert("arguments".into(), json!({}));
    let inv = client
        .call("command.invoke", invoke_params)
        .expect("command.invoke engine.version");
    assert_eq!(inv.get("service_id").and_then(Value::as_str), Some("engine"));

    // Pillar 5: privileged command without approval_token fails closed with APPROVAL_REQUIRED
    let mut priv_params = Map::new();
    priv_params.insert("command".into(), json!("engine.config_write"));
    priv_params.insert("arguments".into(), json!({}));
    let priv_err = client
        .call("command.invoke", priv_params)
        .expect_err("privileged command without approval token must fail closed");
    assert!(matches!(
        priv_err,
        CtlError::Remote(ref obj) if obj.code == ErrorCode::ApprovalRequired
    ));

    // Path traversal in command.invoke arguments fails closed with INVALID_PARAMS
    let mut trav_params = Map::new();
    trav_params.insert("command".into(), json!("engine.level_validate"));
    trav_params.insert("arguments".into(), json!({ "path": "../../etc/passwd" }));
    let trav_err = client
        .call("command.invoke", trav_params)
        .expect_err("path traversal must fail closed");
    assert!(matches!(
        trav_err,
        CtlError::Remote(ref obj) if obj.code == ErrorCode::InvalidParams
    ));

    // Timeout > 30 s fails closed with INVALID_PARAMS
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

    // Event > 4 KiB fails closed with FRAME_TOO_LARGE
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
    let tmp = TempTestDir::new("owod");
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

        // Expect `register`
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

        // Expect `health.report` notify
        let health_env = session.recv_envelope().expect("recv health.report");
        assert!(matches!(
            health_env,
            Envelope::Notify { ref method, .. } if method == "health.report"
        ));

        // Send hub-initiated `command.invoke` -> `engine.version`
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
                assert_eq!(result.get("service_id").and_then(Value::as_str), Some("engine"));
            }
            other => panic!("expected ResOk, got {other:?}"),
        }

        // Send `update.drain` to gracefully stop owo-engined
        let drain_id = session
            .send_request("update.drain", Map::new())
            .expect("send update.drain");
        let drain_resp = session.recv_envelope().expect("recv update.drain res");
        assert!(matches!(drain_resp, Envelope::ResOk { id, .. } if id == drain_id));
    });

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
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
