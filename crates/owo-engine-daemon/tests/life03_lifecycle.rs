//! `[LIFE-03]` Integration tests for `lifecycle.quit` (ACK-before-exit) and
//! `lifecycle.close_windows` over both `control.sock` and `owod.sock`.

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use common::TempTestDir;
use owo_ctl::{
    ClientIdentity, CtlClient, CtlServerSession, CtlUnixListener, Envelope, HelloParams,
    HelloSnapshot, MIN_PROTOCOL_VERSION, PROTOCOL_NAME, PROTOCOL_VERSION, PeerAuthPolicy, PeerRole,
    ServerConfig, ThemePreset,
};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DAEMON_VERSION, DaemonOptions, DaemonServer};
use owo_engine_daemon::error::DaemonError;
use owo_engine_daemon::jobs::{JobKind, JobOutcome};
use owo_engine_daemon::mcp::McpPolicy;
use serde_json::{Map, Value, json};

fn sample_client_hello() -> HelloParams {
    HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: 262_144,
        role: PeerRole::Client,
        client: ClientIdentity {
            service_id: None,
            version: DAEMON_VERSION.to_owned(),
            pid: std::process::id(),
            instance_id: "life03-test-client".into(),
        },
        capabilities: vec!["commands".into(), "health".into(), "lifecycle".into()],
    }
}

fn assert_subsystems_torn_down(server: &DaemonServer) {
    assert!(
        server.shutdown_handle().load(Ordering::SeqCst),
        "state.shutdown must be true after lifecycle.quit"
    );
    assert!(
        server
            .state()
            .watcher
            .lock()
            .expect("watcher lock")
            .is_none(),
        "workspace watcher must be shut down and cleared on daemon exit"
    );
    let submit_res = server
        .state()
        .job_pool
        .submit(JobKind::Bake, "post-quit-check", |_ctx| {
            Ok(JobOutcome {
                summary: "unreachable".into(),
                exit_code: Some(0),
            })
        });
    assert!(
        matches!(submit_res, Err(DaemonError::JobCancelled(_))),
        "job_pool must reject submissions after shutdown, got {submit_res:?}"
    );
}

#[test]
fn control_sock_lifecycle_close_windows_and_quit_ack_before_exit() {
    let tmp = TempTestDir::new("life03-ctrl");
    let control_sock = tmp.path().join("control.sock");

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
            mcp_policy: McpPolicy::default(),
            runtime_dir: tmp.path().to_path_buf(),
            control_socket_path: control_sock.clone(),
            owod_socket_path: None,
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind DaemonServer"),
    );

    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    let mut client =
        CtlClient::connect(&control_sock, Duration::from_secs(2)).expect("connect control.sock");
    let hello_res = client
        .handshake(&sample_client_hello())
        .expect("hello handshake");
    assert!(
        hello_res.capabilities.iter().any(|c| c == "lifecycle"),
        "control.sock hello must advertise `lifecycle`, got {:?}",
        hello_res.capabilities
    );

    // 1. lifecycle.close_windows returns { closed_count: 0 } and keeps daemon healthy.
    let close_res = client
        .call(
            "lifecycle.close_windows",
            json!({ "all": true }).as_object().cloned().expect("map"),
        )
        .expect("lifecycle.close_windows");
    assert_eq!(
        close_res.get("closed_count").and_then(Value::as_u64),
        Some(0)
    );
    assert!(!server.shutdown_handle().load(Ordering::SeqCst));

    let health_res = client.call("health.get", Map::new()).expect("health.get");
    assert_eq!(
        health_res.get("daemon_status").and_then(Value::as_str),
        Some("healthy")
    );

    // 2. lifecycle.quit flushes { accepted: true, exiting: true } before shutdown/teardown.
    let quit_res = client
        .call(
            "lifecycle.quit",
            json!({ "reason": "life03_control_sock", "deadline_ms": 5000 })
                .as_object()
                .cloned()
                .expect("map"),
        )
        .expect("lifecycle.quit must flush ACK before exit");
    assert_eq!(
        quit_res.get("accepted").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(quit_res.get("exiting").and_then(Value::as_bool), Some(true));
    drop(client);

    let deadline = Instant::now() + Duration::from_secs(3);
    while !server.shutdown_handle().load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    srv_thread.join().expect("server exits cleanly");
    assert_subsystems_torn_down(&server);
}

#[test]
fn owod_sock_lifecycle_close_windows_and_quit_ack_before_exit() {
    let tmp = TempTestDir::new("life03-owod");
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
                "ses_0000000000000011".into(),
                HelloSnapshot {
                    theme_preset: ThemePreset::OwoBrass,
                    config_rev: 1,
                },
            )
            .expect("accept hello");
        assert!(
            hello.capabilities.iter().any(|c| c == "lifecycle"),
            "owod hello must advertise `lifecycle`, got {:?}",
            hello.capabilities
        );

        let (reg_id, reg_params) = match session.recv_envelope().expect("recv register") {
            Envelope::Req { id, method, params } if method == "register" => (id, params),
            other => panic!("expected register req, got {other:?}"),
        };
        let reg_caps = reg_params
            .get("capabilities")
            .and_then(Value::as_array)
            .expect("register capabilities array");
        assert!(
            reg_caps.iter().any(|v| v.as_str() == Some("lifecycle")),
            "owod register must advertise `lifecycle`, got {reg_caps:?}"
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

        // 1. lifecycle.close_windows returns { closed_count: 0 } and leaves daemon healthy.
        let close_id = session
            .send_request(
                "lifecycle.close_windows",
                json!({ "surface": "engine" })
                    .as_object()
                    .cloned()
                    .expect("map"),
            )
            .expect("send lifecycle.close_windows");
        match session.recv_envelope().expect("recv close_windows res") {
            Envelope::ResOk { id, result } => {
                assert_eq!(id, close_id);
                assert_eq!(result.get("closed_count").and_then(Value::as_u64), Some(0));
            }
            other => panic!("expected ResOk for lifecycle.close_windows, got {other:?}"),
        }

        let health_id = session
            .send_request("health.get", Map::new())
            .expect("send health.get");
        match session.recv_envelope().expect("recv health.get res") {
            Envelope::ResOk { id, result } => {
                assert_eq!(id, health_id);
                assert_eq!(
                    result.get("daemon_status").and_then(Value::as_str),
                    Some("healthy")
                );
            }
            other => panic!("expected ResOk for health.get, got {other:?}"),
        }

        // 2. lifecycle.quit flushes { accepted: true, exiting: true } before shutdown/teardown.
        let quit_id = session
            .send_request(
                "lifecycle.quit",
                json!({ "reason": "life03_owod_sock", "deadline_ms": 5000 })
                    .as_object()
                    .cloned()
                    .expect("map"),
            )
            .expect("send lifecycle.quit");
        match session.recv_envelope().expect("recv lifecycle.quit ACK") {
            Envelope::ResOk { id, result } => {
                assert_eq!(id, quit_id);
                assert_eq!(result.get("accepted").and_then(Value::as_bool), Some(true));
                assert_eq!(result.get("exiting").and_then(Value::as_bool), Some(true));
            }
            other => panic!("expected ResOk ACK for lifecycle.quit, got {other:?}"),
        }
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

    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    owod_thread.join().expect("mock owod completed");
    srv_thread.join().expect("server exits cleanly");
    assert_subsystems_torn_down(&server);
}
