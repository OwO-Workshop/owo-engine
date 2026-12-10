use super::*;
use owo_ctl::{ClientIdentity, HelloParams, PeerRole, ProtocolVersion, negotiate_hello};

static TEST_STATE_SEQ: AtomicU64 = AtomicU64::new(0);

struct TestStateGuard {
    base: PathBuf,
    state: DaemonState,
}

impl Drop for TestStateGuard {
    fn drop(&mut self) {
        self.state.job_pool.shutdown();
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn test_state() -> TestStateGuard {
    let seq = TEST_STATE_SEQ.fetch_add(1, Ordering::Relaxed);
    let base =
        std::env::temp_dir().join(format!("owo-engine-ctrl-unit-{}-{seq}", std::process::id(),));
    let dirs = DataPlaneDirs::ensure(&base).expect("create test dirs");
    let cfg = EngineConfig::default();
    let state = DaemonState {
        config: Mutex::new(cfg),
        config_path: Mutex::new(None),
        owo_config_path: Mutex::new(None),
        logger: Mutex::new(None),
        mcp_policy: Mutex::new(McpPolicy::default()),
        dirs,
        control_socket_path: base.join("control.sock"),
        started_at: Instant::now(),
        shutdown: Arc::new(AtomicBool::new(false)),
        active_connections: Arc::new(AtomicUsize::new(0)),
        job_pool: Arc::new(JobPool::new(JobPoolConfig::default()).expect("init job pool")),
        editor_bus: Arc::new(Mutex::new(EditorBus::new(SceneIr::default()))),
        pie_session: Mutex::new(PieSession::new(PIE_DEFAULT_SNAPSHOT_CAPACITY).expect("init pie")),
        replay_scrubber: Mutex::new(None),
        mirror: Mutex::new(AgentMirrorSession::new(SceneIr::default())),
        watcher: Mutex::new(None),
        script_lkg: Mutex::new(BTreeMap::new()),
        approvals: ApprovalStore::new(),
        play_sessions: PlaySessionStore::new(),
        config_generation: AtomicU64::new(1),
        next_session_seq: AtomicU64::new(0),
    };
    TestStateGuard { base, state }
}

fn sample_hello(ver: ProtocolVersion, min_ver: ProtocolVersion) -> HelloParams {
    HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: ver,
        min_protocol_version: min_ver,
        spec_version: None,
        max_frame_bytes: MAX_RPC_FRAME_BYTES as u32,
        role: PeerRole::Client,
        client: ClientIdentity {
            service_id: None,
            version: DAEMON_VERSION.to_owned(),
            pid: std::process::id(),
            instance_id: "unit-test".into(),
        },
        capabilities: vec!["commands".into()],
    }
}

#[test]
fn engine_server_config_advertises_semver_2_and_fail_closed_legacy() {
    let cfg = engine_server_config();
    assert_eq!(cfg.protocol_version, ProtocolVersion::new(2, 0, 0));
    assert_eq!(cfg.min_protocol_version, ProtocolVersion::new(2, 0, 0));
    assert!(!cfg.allow_legacy_v1);
    assert_eq!(cfg.capabilities, engine_capabilities());
}

#[test]
fn engine_version_and_abilities_advertise_semver_2_and_matching_capabilities() {
    let guard = test_state();
    let state = &guard.state;
    let mut params = Map::new();
    params.insert("command".into(), Value::String("engine.version".into()));
    params.insert("arguments".into(), Value::Object(Map::new()));
    let inv = dispatch_request("command.invoke", params, state).expect("engine.version");
    let output = inv
        .get("output")
        .and_then(Value::as_object)
        .expect("output object");
    assert_eq!(
        output.get("protocol").and_then(Value::as_str),
        Some("owo-ctl")
    );
    assert_eq!(
        output.get("protocol_version").and_then(Value::as_str),
        Some("2.0.0")
    );
    assert_eq!(
        output.get("min_protocol_version").and_then(Value::as_str),
        Some("2.0.0")
    );

    let abilities_raw =
        dispatch_request("abilities.get", Map::new(), state).expect("abilities.get");
    let abilities: AbilitiesGetResult =
        serde_json::from_value(Value::Object(abilities_raw)).expect("parse abilities");
    assert_eq!(abilities.products[0].capabilities, engine_capabilities());
    assert_eq!(
        abilities.products[0].protocol_version.as_deref(),
        Some("2.0.0")
    );
}

#[test]
fn negotiate_hello_accepts_minor_and_rejects_incompatible_versions() {
    let cfg = engine_server_config();
    let snap = HelloSnapshot {
        theme_preset: ThemePreset::OwoBrass,
        config_rev: 1,
    };

    // Compatible minor ahead (2.1.0, min 2.0.0) -> 2.0.0
    let minor = sample_hello(ProtocolVersion::new(2, 1, 0), ProtocolVersion::new(2, 0, 0));
    let ok = negotiate_hello(&cfg, &minor, "ses_0000000000000001".into(), snap.clone())
        .expect("2.1.0 with min 2.0.0 should negotiate 2.0.0");
    assert_eq!(
        ok.negotiated_protocol_version,
        ProtocolVersion::new(2, 0, 0)
    );
    assert_eq!(ok.protocol_compat, Some(ProtocolCompat::MinorAhead));

    // Major mismatch (1.0.0, 3.0.0) and out-of-range min (2.1.0) -> UnsupportedVersion
    for (ver, min_ver) in [
        (ProtocolVersion::new(1, 0, 0), ProtocolVersion::new(1, 0, 0)),
        (ProtocolVersion::new(3, 0, 0), ProtocolVersion::new(3, 0, 0)),
        (ProtocolVersion::new(2, 1, 0), ProtocolVersion::new(2, 1, 0)),
    ] {
        let err = negotiate_hello(
            &cfg,
            &sample_hello(ver, min_ver),
            "ses_0000000000000002".into(),
            snap.clone(),
        )
        .expect_err("incompatible version must fail closed");
        assert_eq!(err.error_code(), ErrorCode::UnsupportedVersion);
    }
}

#[test]
fn engine_capabilities_include_lifecycle() {
    let caps = engine_capabilities();
    assert!(
        caps.iter().any(|c| c == "lifecycle"),
        "engine_capabilities must advertise `lifecycle`: {caps:?}"
    );
    assert!(
        engine_server_config()
            .capabilities
            .iter()
            .any(|c| c == "lifecycle")
    );
}

#[test]
fn lifecycle_close_windows_returns_zero_and_validates_params() {
    let guard = test_state();
    let state = &guard.state;

    for valid in [
        json!({ "all": true }),
        json!({ "surface": "engine" }),
        json!({ "surface": "engine", "all": false }),
    ] {
        let params = valid.as_object().cloned().expect("object params");
        let res = dispatch_request("lifecycle.close_windows", params, state)
            .expect("valid lifecycle.close_windows must succeed");
        assert_eq!(res.get("closed_count").and_then(Value::as_u64), Some(0));
        assert!(
            !state.shutdown.load(Ordering::SeqCst),
            "lifecycle.close_windows must not trigger daemon shutdown"
        );
    }

    let health = dispatch_request("health.get", Map::new(), state).expect("health.get");
    assert_eq!(
        health.get("daemon_status").and_then(Value::as_str),
        Some("healthy")
    );

    for invalid in [
        json!({}),
        json!({ "all": false }),
        json!({ "surface": "engine", "all": true }),
        json!({ "surface": "INVALID SURFACE!" }),
        json!({ "all": true, "unexpected": 1 }),
    ] {
        let params = invalid.as_object().cloned().expect("object params");
        let err = dispatch_request("lifecycle.close_windows", params, state)
            .expect_err("invalid lifecycle.close_windows must fail closed");
        assert_eq!(err.code, ErrorCode::InvalidParams, "params={invalid}");
    }
}

#[test]
fn lifecycle_quit_validates_params_and_flushes_ack_before_shutdown() {
    struct AckOrderStream {
        rx: std::io::Cursor<Vec<u8>>,
        tx: Vec<u8>,
        shutdown: Arc<AtomicBool>,
        flushed: bool,
        shutdown_was_false_at_flush: bool,
    }

    impl Read for AckOrderStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.rx.read(buf)
        }
    }

    impl Write for AckOrderStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.tx.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.flushed = true;
            self.shutdown_was_false_at_flush = !self.shutdown.load(Ordering::SeqCst);
            Ok(())
        }
    }

    let guard = test_state();
    let state = &guard.state;

    // Invalid params fail closed without setting shutdown.
    let too_long_reason = "r".repeat(129);
    for invalid in [
        json!({ "reason": "" }),
        json!({ "reason": too_long_reason }),
        json!({ "deadline_ms": 499 }),
        json!({ "deadline_ms": 60_001 }),
        json!({ "extra": true }),
    ] {
        let params = invalid.as_object().cloned().expect("object params");
        let err = dispatch_request("lifecycle.quit", params, state)
            .expect_err("invalid lifecycle.quit must fail closed");
        assert_eq!(err.code, ErrorCode::InvalidParams, "params={invalid}");
        assert!(!state.shutdown.load(Ordering::SeqCst));
    }

    // Empty {} params are valid per LIFE-01 (reason and deadline_ms are both optional).
    let empty_ack = dispatch_request("lifecycle.quit", Map::new(), state)
        .expect("empty lifecycle.quit params must succeed");
    assert_eq!(
        empty_ack.get("accepted").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        empty_ack.get("exiting").and_then(Value::as_bool),
        Some(true)
    );
    assert!(
        !state.shutdown.load(Ordering::SeqCst),
        "dispatch_request alone must not flip shutdown before caller flushes ACK"
    );

    // Valid lifecycle.quit over serve_handshaken_stream MUST flush ACK before flipping shutdown.
    let req = Envelope::Req {
        id: 42,
        method: "lifecycle.quit".into(),
        params: json!({ "reason": "unit_test", "deadline_ms": 5000 })
            .as_object()
            .cloned()
            .expect("params object"),
    };
    let req_bytes = owo_ctl::encode_frame(&req, MAX_RPC_FRAME_BYTES).expect("encode req");
    let mut stream = AckOrderStream {
        rx: std::io::Cursor::new(req_bytes),
        tx: Vec::new(),
        shutdown: Arc::clone(&state.shutdown),
        flushed: false,
        shutdown_was_false_at_flush: false,
    };

    serve_handshaken_stream(&mut stream, MAX_RPC_FRAME_BYTES, state)
        .expect("serve_handshaken_stream");

    assert!(stream.flushed, "ACK frame must be flushed");
    assert!(
        stream.shutdown_was_false_at_flush,
        "state.shutdown must still be false when ACK is flushed"
    );
    assert!(
        state.shutdown.load(Ordering::SeqCst),
        "state.shutdown must be true after ACK flush"
    );

    let mut resp_cursor = std::io::Cursor::new(stream.tx);
    let resp = owo_ctl::read_frame(&mut resp_cursor, MAX_RPC_FRAME_BYTES).expect("decode ACK");
    match resp {
        Envelope::ResOk { id, result } => {
            assert_eq!(id, 42);
            assert_eq!(result.get("accepted").and_then(Value::as_bool), Some(true));
            assert_eq!(result.get("exiting").and_then(Value::as_bool), Some(true));
        }
        other => panic!("expected ResOk ACK, got {other:?}"),
    }
}
