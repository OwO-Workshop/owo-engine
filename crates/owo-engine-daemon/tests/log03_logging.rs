//! LOG-03 verification: `owo_ctl::logging` adoption (`~/Library/Logs/OwO/engine.jsonl`),
//! `[logging]` precedence, `ADR-0002` redaction, live `set_level()` reload via `owod`
//! `config.changed` and standalone `owo.toml` watcher, and structured daemon events.

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use common::TempTestDir;
use owo_ctl::{
    ConfigChangedParams, CtlServerSession, CtlUnixListener, Envelope, HelloSnapshot,
    PeerAuthPolicy, ServerConfig, ThemePreset,
};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer, dispatch_request};
use owo_engine_daemon::logging::{
    LOG_SERVICE_ID, LogLevel, LoggerConfig, OwoConfigWatcher, OwoLogger, OwoLoggingSettings,
    handle_config_changed, load_owo_toml_logging, parse_owo_toml_logging,
    reload_logger_from_owo_toml,
};
use owo_engine_daemon::mcp::McpPolicy;
use serde_json::{Map, Value, json};

fn write_private_file(path: &Path, content: &str) {
    let tmp_path = path.with_extension("toml.tmp");
    fs::write(&tmp_path, content).expect("write temp private file");
    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    fs::rename(&tmp_path, path).expect("atomic rename private file");
}

fn read_jsonl_records(path: &Path) -> Vec<Value> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).expect("valid JSONL line"))
        .collect()
}

fn assert_valid_engine_jsonl_record(rec: &Value) {
    let obj = rec.as_object().expect("JSONL record must be object");
    assert!(
        obj.get("ts")
            .and_then(Value::as_str)
            .is_some_and(|s| s.ends_with('Z'))
    );
    let lvl = obj.get("level").and_then(Value::as_str).expect("level");
    assert!(matches!(lvl, "trace" | "debug" | "info" | "warn" | "error"));
    assert_eq!(obj.get("service").and_then(Value::as_str), Some("engine"));
    assert!(
        obj.get("target")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        obj.get("event")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    assert!(obj.get("fields").and_then(Value::as_object).is_some());
}

#[test]
fn parses_owo_toml_logging_precedence_and_rejects_insecure_files() {
    // Missing [logging] -> defaults
    let def = parse_owo_toml_logging("schema_version = 1\n", LOG_SERVICE_ID).expect("default");
    assert_eq!(def, OwoLoggingSettings::default());

    // Global logging.level applies when no service override exists
    let global = parse_owo_toml_logging(
        "[logging]\nlevel = \"warn\"\nmax_file_mb = 20\nmax_rotated_files = 8\n",
        LOG_SERVICE_ID,
    )
    .expect("global");
    assert_eq!(global.level, LogLevel::Warn);
    assert_eq!(global.max_file_mb, 20);
    assert_eq!(global.max_rotated_files, 8);

    // Per-service logging.services.engine overrides logging.level
    let svc = parse_owo_toml_logging(
        "[logging]\nlevel = \"warn\"\n[logging.services]\nengine = \"debug\"\nmux = \"trace\"\n",
        LOG_SERVICE_ID,
    )
    .expect("service override");
    assert_eq!(svc.level, LogLevel::Debug);

    // Invalid level fails closed
    assert!(parse_owo_toml_logging("[logging]\nlevel = \"noisy\"\n", LOG_SERVICE_ID).is_err());

    // Symlink and group-readable owo.toml fail closed
    let tmp = TempTestDir::new("log03-sec");
    let cfg = tmp.path().join("owo.toml");
    fs::write(&cfg, "[logging]\nlevel = \"debug\"\n").expect("write");
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
    assert!(load_owo_toml_logging(&cfg, LOG_SERVICE_ID).is_err());

    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    assert_eq!(
        load_owo_toml_logging(&cfg, LOG_SERVICE_ID)
            .expect("0600 ok")
            .level,
        LogLevel::Debug
    );

    let link = tmp.path().join("owo-link.toml");
    symlink(&cfg, &link).expect("symlink");
    assert!(load_owo_toml_logging(&link, LOG_SERVICE_ID).is_err());

    // Missing path containing '..' traversal must fail closed (not return defaults)
    let traversal = tmp.path().join("../nonexistent-owo.toml");
    assert!(load_owo_toml_logging(&traversal, LOG_SERVICE_ID).is_err());

    // Symlinked parent directory must be rejected by OwoConfigWatcher::start
    let real_dir = tmp.path().join("real_cfg_dir");
    fs::create_dir_all(&real_dir).expect("mkdir real_cfg_dir");
    let link_dir = tmp.path().join("link_cfg_dir");
    symlink(&real_dir, &link_dir).expect("symlink dir");
    assert!(OwoConfigWatcher::start(link_dir.join("owo.toml"), None).is_err());
}

#[test]
fn owo_log_env_override_takes_precedence_over_configured_level() {
    let tmp = TempTestDir::new("log03-env");
    let logger = OwoLogger::new(LoggerConfig {
        service: LOG_SERVICE_ID.into(),
        level: LogLevel::Error,
        log_dir: Some(tmp.path().join("logs")),
        max_file_bytes: 1024 * 1024,
        max_rotated_files: 2,
        env_override: Some(LogLevel::Debug),
    })
    .expect("logger");

    assert_eq!(logger.level(), LogLevel::Error);
    assert_eq!(logger.effective_level(), LogLevel::Debug);
    assert!(logger.is_enabled(LogLevel::Debug));

    // Even after set_level(Off), OWO_LOG override wins per policies/logging.md §2.2
    logger.set_level(LogLevel::Off);
    assert_eq!(logger.effective_level(), LogLevel::Debug);
}

#[test]
fn emits_schema_compliant_redacted_jsonl_and_reloads_live_via_config_changed() {
    let tmp = TempTestDir::new("log03-live");
    let log_dir = tmp.path().join("logs");
    let owo_toml = tmp.path().join("owo.toml");
    write_private_file(&owo_toml, "[logging]\nlevel = \"info\"\n");

    let logger = Arc::new(
        OwoLogger::new(LoggerConfig {
            service: LOG_SERVICE_ID.into(),
            level: LogLevel::Info,
            log_dir: Some(log_dir.clone()),
            max_file_bytes: 1024 * 1024,
            max_rotated_files: 3,
            env_override: None,
        })
        .expect("logger"),
    );

    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::default(),
        runtime_dir: tmp.path().join("rt"),
        control_socket_path: tmp.path().join("rt").join("control.sock"),
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind");
    server.state().set_logger(Arc::clone(&logger));
    server.state().set_owo_config_path(owo_toml.clone());

    // 1. At Info level, Debug events (like viewport_pick / ipc.command_invoked) are filtered out,
    //    while Info events (like sim.run_completed / pie.play) are written.
    let sim_res = dispatch_request(
        "command.invoke",
        Map::from_iter([
            ("command".into(), json!("engine.sim_run")),
            ("arguments".into(), json!({ "ticks": 10 })),
        ]),
        server.state(),
    );
    assert!(sim_res.is_ok(), "sim_run failed: {sim_res:?}");

    let pick_res = dispatch_request(
        "command.invoke",
        Map::from_iter([
            ("command".into(), json!("engine.viewport_pick")),
            ("arguments".into(), json!({})),
        ]),
        server.state(),
    );
    assert!(pick_res.is_ok(), "viewport_pick failed: {pick_res:?}");

    let before = read_jsonl_records(&logger.log_path());
    assert!(
        before.iter().any(|r| r["event"] == "sim.run_completed"),
        "expected sim.run_completed at Info level"
    );
    assert!(
        !before.iter().any(|r| r["event"] == "viewport.pick"),
        "viewport.pick is Debug and must be filtered at Info level"
    );

    // Verify 0700 dir and 0600 file permissions
    let dir_mode = fs::metadata(&log_dir)
        .expect("dir meta")
        .permissions()
        .mode()
        & 0o777;
    let file_mode = fs::metadata(logger.log_path())
        .expect("file meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(file_mode, 0o600);

    // 2. Update owo.toml to logging.services.engine = "debug" and trigger config.changed
    write_private_file(
        &owo_toml,
        "[logging]\nlevel = \"warn\"\n[logging.services]\nengine = \"debug\"\n",
    );
    let params_val = serde_json::to_value(ConfigChangedParams {
        file: "owo.toml".into(),
        generation: 2,
        blake3: "0".repeat(64),
        changed_keys: vec!["logging.services.engine".into()],
    })
    .expect("serialize ConfigChangedParams");
    let params_map = params_val.as_object().expect("object").clone();
    assert!(handle_config_changed(
        &params_map,
        server.state(),
        "owod.config.changed"
    ));
    assert_eq!(logger.level(), LogLevel::Debug);

    // 3. Now Debug events (viewport.pick, ipc.command_invoked, play.tick_advanced) are emitted
    let _ = dispatch_request(
        "command.invoke",
        Map::from_iter([
            ("command".into(), json!("engine.viewport_pick")),
            ("arguments".into(), json!({})),
        ]),
        server.state(),
    )
    .expect("viewport_pick");

    // Exercise PIE + Play + Replay logging
    let _ = dispatch_request(
        "command.invoke",
        Map::from_iter([
            ("command".into(), json!("engine.pie_control")),
            ("arguments".into(), json!({ "action": "play" })),
        ]),
        server.state(),
    )
    .expect("pie play");
    let _ = dispatch_request(
        "command.invoke",
        Map::from_iter([
            ("command".into(), json!("engine.pie_control")),
            ("arguments".into(), json!({ "action": "stop" })),
        ]),
        server.state(),
    )
    .expect("pie stop");

    let start = dispatch_request(
        "command.invoke",
        Map::from_iter([
            ("command".into(), json!("engine.play_session_start")),
            ("arguments".into(), json!({})),
        ]),
        server.state(),
    )
    .expect("play start");
    let session_id = start["output"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_owned();
    let _ = dispatch_request(
        "command.invoke",
        Map::from_iter([
            ("command".into(), json!("engine.play_act")),
            (
                "arguments".into(),
                json!({ "session_id": session_id, "ticks": 3 }),
            ),
        ]),
        server.state(),
    )
    .expect("play act");

    // Verify ADR-0002 redaction at Debug level
    let fake_token = ["ghp", "_1234567890abcdef12345678"].concat();
    logger
        .log(
            LogLevel::Debug,
            "engine::test",
            "test.redaction",
            Map::from_iter([
                ("api_key".into(), json!("super-secret")),
                ("note".into(), json!(fake_token)),
            ]),
        )
        .expect("log redaction");

    let after = read_jsonl_records(&logger.log_path());
    for rec in &after {
        assert_valid_engine_jsonl_record(rec);
    }
    assert!(
        after
            .iter()
            .any(|r| r["event"] == "config.logging_reloaded")
    );
    assert!(after.iter().any(|r| r["event"] == "viewport.pick"));
    assert!(after.iter().any(|r| r["event"] == "ipc.command_invoked"));
    assert!(after.iter().any(|r| r["event"] == "pie.play"));
    assert!(after.iter().any(|r| r["event"] == "pie.stop"));
    assert!(after.iter().any(|r| r["event"] == "play.session_started"));
    assert!(after.iter().any(|r| r["event"] == "play.tick_advanced"));

    let redacted = after
        .iter()
        .find(|r| r["event"] == "test.redaction")
        .expect("redaction record");
    assert_eq!(redacted["fields"]["api_key"], "[REDACTED]");
    assert_eq!(redacted["fields"]["note"], "[REDACTED]");
}

#[test]
fn standalone_owo_toml_watcher_reloads_level_without_owod() {
    let tmp = TempTestDir::new("log03-standalone");
    let log_dir = tmp.path().join("logs");
    let owo_toml = tmp.path().join("owo.toml");
    write_private_file(&owo_toml, "[logging]\nlevel = \"info\"\n");

    let logger = Arc::new(
        OwoLogger::new(LoggerConfig {
            service: LOG_SERVICE_ID.into(),
            level: LogLevel::Info,
            log_dir: Some(log_dir),
            max_file_bytes: 1024 * 1024,
            max_rotated_files: 2,
            env_override: None,
        })
        .expect("logger"),
    );

    let watcher = OwoConfigWatcher::start(owo_toml.clone(), Some(Arc::clone(&logger)))
        .expect("start standalone owo.toml watcher");

    // Atomic-style overwrite of owo.toml
    let tmp_cfg = tmp.path().join("owo.toml.tmp");
    write_private_file(
        &tmp_cfg,
        "[logging]\nlevel = \"warn\"\n[logging.services]\nengine = \"trace\"\n",
    );
    fs::rename(&tmp_cfg, &owo_toml).expect("atomic rename owo.toml");

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && logger.level() != LogLevel::Trace {
        thread::sleep(Duration::from_millis(20));
    }
    watcher.shutdown();

    assert_eq!(
        logger.level(),
        LogLevel::Trace,
        "standalone watcher must apply logging.services.engine=trace live"
    );

    // Also verify direct reload helper resets back to Error
    write_private_file(&owo_toml, "[logging]\nlevel = \"error\"\n");
    let (prev, next) = reload_logger_from_owo_toml(&logger, &owo_toml).expect("reload");
    assert_eq!(prev, LogLevel::Trace);
    assert_eq!(next, LogLevel::Error);
    assert_eq!(logger.level(), LogLevel::Error);
}

#[test]
fn owod_bridge_applies_live_config_changed_notification() {
    let tmp = TempTestDir::new("log03-owod");
    let log_dir = tmp.path().join("logs");
    let owo_toml = tmp.path().join("owo.toml");
    write_private_file(&owo_toml, "[logging]\nlevel = \"info\"\n");

    let owod_sock = tmp.path().join("owod.sock");
    let listener = CtlUnixListener::bind_with_policy(&owod_sock, PeerAuthPolicy::default())
        .expect("bind mock owod");

    let logger = Arc::new(
        OwoLogger::new(LoggerConfig {
            service: LOG_SERVICE_ID.into(),
            level: LogLevel::Info,
            log_dir: Some(log_dir),
            max_file_bytes: 1024 * 1024,
            max_rotated_files: 2,
            env_override: None,
        })
        .expect("logger"),
    );

    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::default(),
        runtime_dir: tmp.path().join("rt"),
        control_socket_path: tmp.path().join("rt").join("control.sock"),
        owod_socket_path: Some(owod_sock),
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind daemon");
    server.state().set_logger(Arc::clone(&logger));
    server.state().set_owo_config_path(owo_toml.clone());
    let shutdown = server.shutdown_handle();

    let daemon_thread = thread::spawn(move || server.run());

    // Mock owod accepts bridge connection, handles hello + register, then sends config.changed
    let (stream, peer) = listener.accept_verified().expect("accept bridge");
    let mut session = CtlServerSession::new(stream, peer);
    let cfg = ServerConfig {
        daemon_version: "0.1.0-test".into(),
        ..ServerConfig::default()
    };
    session
        .accept_hello(
            &cfg,
            "ses_0000000100000001".into(),
            HelloSnapshot {
                theme_preset: ThemePreset::OwoBrass,
                config_rev: 1,
            },
        )
        .expect("accept hello");
    let mut raw = session.into_inner();
    raw.set_read_timeout(Some(Duration::from_secs(3))).ok();
    raw.set_write_timeout(Some(Duration::from_secs(3))).ok();

    // Expect `register` request
    let frame = owo_ctl::read_frame(&mut raw, 256 * 1024).expect("read register");
    if let Envelope::Req { id, method, .. } = frame {
        assert_eq!(method, "register");
        owo_ctl::write_frame(
            &mut raw,
            &Envelope::ResOk {
                id,
                result: Map::new(),
            },
            256 * 1024,
        )
        .expect("ack register");
    } else {
        panic!("expected register req, got {frame:?}");
    }

    // Update owo.toml and push config.changed notification over owod.sock
    write_private_file(&owo_toml, "[logging]\nlevel = \"debug\"\n");
    let notify = Envelope::Notify {
        method: "config.changed".into(),
        seq: Some(1),
        ts_ms: None,
        params: Map::from_iter([
            ("file".into(), json!("owo.toml")),
            ("generation".into(), json!(2)),
            ("blake3".into(), json!("a".repeat(64))),
            ("changed_keys".into(), json!(["logging.level"])),
        ]),
    };
    owo_ctl::write_frame(&mut raw, &notify, 256 * 1024).expect("send config.changed");

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let records = read_jsonl_records(&logger.log_path());
        if logger.level() == LogLevel::Debug
            && records.iter().any(|r| {
                r["event"] == "config.logging_reloaded"
                    && r["fields"]["source"] == "owod.config.changed"
            })
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    shutdown.store(true, Ordering::SeqCst);
    drop(raw);
    let _ = daemon_thread.join();

    assert_eq!(logger.level(), LogLevel::Debug);
    let records = read_jsonl_records(&logger.log_path());
    assert!(
        records.iter().any(|r| {
            r["event"] == "config.logging_reloaded"
                && r["fields"]["source"] == "owod.config.changed"
        }),
        "expected config.logging_reloaded event from owod.config.changed in engine.jsonl"
    );
}
