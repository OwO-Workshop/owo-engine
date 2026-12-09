//! Tier 3 (Sim, 2–10 s) verification for CTRL-01 (`RULE-030`).
//!
//! Verifies repeated `owo-ctl/v1` handshake and `~/.config/owo/engine.toml` (`local_only = true`)
//! validation cycles are 100% deterministic.

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use common::TempTestDir;
use owo_ctl::{
    ClientIdentity, CtlClient, HelloParams, PROTOCOL_NAME, PROTOCOL_VERSION, PeerAuthPolicy,
    PeerRole,
};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use serde_json::{Map, json};

#[test]
fn repeated_handshake_and_config_validation_cycles_are_deterministic() {
    let tmp = TempTestDir::new("t3-sim");
    let cfg_path = tmp.path().join("engine.toml");
    let toml_body = r#"
schema_version = 1
local_only = true

[sim]
tick_rate_hz = 60
max_entities = 2048

[render]
target_fps = 120
internal_width = 320
internal_height = 240
max_visible_tris = 15000

[telemetry]
enabled = false
local_only = true
"#;
    fs::write(&cfg_path, toml_body).expect("write engine.toml");
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");

    let baseline_cfg = EngineConfig::load_from_file(&cfg_path).expect("load baseline config");
    let baseline_cfg_json =
        serde_json::to_string(&baseline_cfg).expect("serialize baseline config");
    for _ in 0..50 {
        let loaded = EngineConfig::load_from_file(&cfg_path).expect("reload config");
        assert_eq!(loaded, baseline_cfg);
        assert_eq!(
            serde_json::to_string(&loaded).expect("serialize"),
            baseline_cfg_json
        );
    }

    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");
    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: baseline_cfg,
            runtime_dir,
            control_socket_path: sock_path.clone(),
            owod_socket_path: None,
            peer_policy: PeerAuthPolicy::default(),
        })
        .expect("bind DaemonServer"),
    );
    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    let mut expected_abilities_json = None;
    let mut expected_config_json = None;
    let mut expected_version_json = None;

    for cycle in 0..25 {
        let mut client =
            CtlClient::connect(&sock_path, Duration::from_secs(2)).expect("connect cycle");
        let hello = HelloParams {
            protocol: PROTOCOL_NAME.to_owned(),
            protocol_version: PROTOCOL_VERSION,
            min_version: PROTOCOL_VERSION,
            max_frame_bytes: 262_144,
            role: PeerRole::Client,
            client: ClientIdentity {
                service_id: None,
                version: "0.1.0".into(),
                pid: std::process::id(),
                instance_id: format!("sim-cycle-{cycle}"),
            },
            capabilities: vec!["commands".into()],
        };
        let hello_res = client.handshake(&hello).expect("handshake");
        assert_eq!(hello_res.negotiated_version, 1);
        assert_eq!(hello_res.max_frame_bytes, 262_144);

        let abilities = serde_json::to_string(
            &client
                .call("abilities.get", Map::new())
                .expect("abilities.get"),
        )
        .expect("ser abilities");

        let mut cfg_req = Map::new();
        cfg_req.insert("file".into(), json!("engine.toml"));
        let cfg = serde_json::to_string(&client.call("config.get", cfg_req).expect("config.get"))
            .expect("ser config");

        let mut ver_params = Map::new();
        ver_params.insert("command".into(), json!("engine.version"));
        ver_params.insert("arguments".into(), json!({}));
        let version = serde_json::to_string(
            &client
                .call("command.invoke", ver_params)
                .expect("engine.version"),
        )
        .expect("ser version");

        if let Some(ref exp) = expected_abilities_json {
            assert_eq!(&abilities, exp, "abilities.get drifted on cycle {cycle}");
        } else {
            expected_abilities_json = Some(abilities);
        }
        if let Some(ref exp) = expected_config_json {
            assert_eq!(&cfg, exp, "config.get drifted on cycle {cycle}");
        } else {
            expected_config_json = Some(cfg);
        }
        if let Some(ref exp) = expected_version_json {
            assert_eq!(&version, exp, "engine.version drifted on cycle {cycle}");
        } else {
            expected_version_json = Some(version);
        }
    }

    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server thread");
}
