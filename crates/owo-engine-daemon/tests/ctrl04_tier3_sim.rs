//! Tier 3 (Sim, 2–10 s) verification for CTRL-04 (`RULE-030`).
//!
//! Verifies that a branched ghost `.tape` exported from an agent play session replays bit-exact
//! in headless `engine.replay_verify` AND across native and `wasm32-unknown-unknown` via
//! `scripts/run-wasm-parity.py`.

#![cfg(unix)]

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use common::TempTestDir;
use owo_ctl::PeerAuthPolicy;
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::{McpPolicy, invoke_mcp_tool_over_socket};
use serde_json::{Map, Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repo root")
}

fn obj(val: Value) -> Map<String, Value> {
    val.as_object().cloned().expect("JSON object")
}

#[test]
fn exported_ghost_tape_replays_bit_exact_across_native_and_wasm32() {
    let tmp = TempTestDir::new("c04-t3-sim");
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
        .expect("bind DaemonServer"),
    );
    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    let ro = McpPolicy::default();

    // Drive a 600-tick session, rewind 120 ticks, branch 120 ticks, export ghost .tape.
    let started = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_session_start",
        obj(json!({ "seed": 0x0E16_0004u64, "tick_rate_hz": 60, "snapshot_capacity": 256 })),
        None,
    )
    .expect("start session");
    let sid = started["output"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_owned();

    let _ = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_act",
        obj(json!({ "session_id": sid, "buttons": 1, "move_x": 6000, "move_z": 12000, "ticks": 300 })),
        None,
    )
    .expect("act 0->300");
    let _ = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_act",
        obj(json!({ "session_id": sid, "buttons": 2, "move_x": -9000, "move_z": 18000, "ticks": 300 })),
        None,
    )
    .expect("act 300->600");
    let _ = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_rewind",
        obj(json!({ "session_id": sid, "ticks_back": 120 })),
        None,
    )
    .expect("rewind 600->480");
    let branched = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_act",
        obj(json!({ "session_id": sid, "buttons": 3, "move_x": 16384, "move_z": -16384, "ticks": 120 })),
        None,
    )
    .expect("branch 480->600");

    let expected_state = branched["output"]["state_hash"]
        .as_str()
        .expect("state_hash")
        .to_owned();
    let expected_chain = branched["output"]["chain_hash"]
        .as_str()
        .expect("chain_hash")
        .to_owned();

    let _ = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_observe",
        obj(json!({
            "session_id": sid,
            "export_tape_path": "tapes/sim_wasm_ghost.tape",
            "close": true,
        })),
        None,
    )
    .expect("export ghost tape");

    // 1. Verify via headless `owo_engine_replay_verify`.
    let verified = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_replay_verify",
        obj(json!({
            "path": "tapes/sim_wasm_ghost.tape",
            "expected_state_hash": expected_state,
            "expected_chain_hash": expected_chain,
        })),
        None,
    )
    .expect("replay_verify");
    assert_eq!(verified["output"]["verified"], json!(true));
    assert_eq!(verified["output"]["ticks"], json!(600));

    // 2. Verify bit-exact native == wasm32 parity via `scripts/run-wasm-parity.py`.
    let root = repo_root();
    let ghost_tape_abs = server.dirs().artifacts.join("tapes/sim_wasm_ghost.tape");
    let parity_out = Command::new("python3")
        .arg(root.join("scripts/run-wasm-parity.py"))
        .arg("--repo-root")
        .arg(&root)
        .arg("--tape")
        .arg(&ghost_tape_abs)
        .arg("--runtime")
        .arg("auto")
        .arg("--offline")
        .output()
        .expect("run scripts/run-wasm-parity.py");

    assert!(
        parity_out.status.success(),
        "wasm32 parity failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&parity_out.stdout),
        String::from_utf8_lossy(&parity_out.stderr)
    );

    let summary: Value =
        serde_json::from_slice(&parity_out.stdout).expect("parse wasm parity JSON summary");
    assert_eq!(summary["status"], json!("pass"));
    assert_eq!(summary["ticks_verified"], json!(600));
    assert_eq!(summary["wasm_imports"], json!(0));
    assert_eq!(summary["state_hash"], json!(expected_state));
    assert_eq!(summary["chain_hash"], json!(expected_chain));

    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server");
}
