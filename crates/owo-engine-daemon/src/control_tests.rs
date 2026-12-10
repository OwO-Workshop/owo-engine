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
