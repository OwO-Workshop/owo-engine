//! Tier 2 (Integration, 1–5 s) verification for CTRL-04 (`RULE-030`).
//!
//! Verifies:
//! - Agent drives a 600-tick session via `play_session_start` / `play_observe` / `play_act` /
//!   `play_rewind` over live `0600` `control.sock` with 1:1 `bin/owo engine play ...` CLI parity.
//! - Rewinds 120 ticks (600 -> 480), branches input for 120 ticks (480 -> 600), streams live
//!   `<= 4 KiB` `engine.play.tick` events for `owo ui engine` mirroring, captures viewport,
//!   and exports a valid ghost `.tape`.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use common::TempTestDir;
use owo_ctl::PeerAuthPolicy;
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::limits::MAX_EVENT_PAYLOAD_BYTES;
use owo_engine_daemon::mcp::{McpPolicy, invoke_mcp_tool_over_socket};
use owo_engine_daemon::play::{PLAY_EVENT_TOPIC, PlayEventKind};
use serde_json::{Map, Value, json};

fn bin_owo_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("bin/owo")
}

fn run_bin_owo(sock: &Path, args: &[&str]) -> Value {
    let out = Command::new(bin_owo_path())
        .env("OWO_ENGINED_BIN", env!("CARGO_BIN_EXE_owo-engined"))
        .env("OWO_ENGINE_SOCKET", sock)
        .args(args)
        .output()
        .expect("spawn bin/owo");
    assert!(
        out.status.success(),
        "bin/owo failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse bin/owo stdout JSON")
}

fn obj(val: Value) -> Map<String, Value> {
    val.as_object().cloned().expect("JSON object")
}

#[test]
fn agent_drives_600_tick_session_rewinds_120_branches_streams_events_and_exports_tape() {
    let tmp = TempTestDir::new("c04-t2-int");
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

    // Subscribe as `owo ui engine` live mirror before starting the session.
    let event_rx = server.state().play_sessions.subscribe(128);

    let shutdown = server.shutdown_handle();
    let srv_thread = {
        let srv = Arc::clone(&server);
        thread::spawn(move || srv.run().expect("server run"))
    };

    let ro = McpPolicy::default();

    // 1. Start session via MCP with snapshot_capacity = 300 (enough to rewind 120 ticks).
    let start_res = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_session_start",
        obj(json!({ "seed": 2026, "tick_rate_hz": 60, "snapshot_capacity": 300 })),
        None,
    )
    .expect("play_session_start");
    let sid = start_res["output"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_owned();
    assert_eq!(start_res["output"]["tick"], json!(0));

    // 2. Drive 600 ticks across mixed MCP and `bin/owo engine play act` calls.
    let act1 = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_act",
        obj(json!({
            "session_id": sid,
            "buttons": 1,
            "move_x": 8192,
            "move_z": 16384,
            "ticks": 240,
            "expected_tick": 0,
        })),
        None,
    )
    .expect("act 0->240");
    assert_eq!(act1["output"]["to_tick"], json!(240));

    let act2 = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "play",
            "act",
            "--session-id",
            &sid,
            "--buttons",
            "3",
            "--move-x",
            "-4096",
            "--move-z",
            "24576",
            "--ticks",
            "240",
            "--expected-tick",
            "240",
        ],
    );
    assert_eq!(act2["output"]["to_tick"], json!(480));
    let hash_at_480 = act2["output"]["state_hash"]
        .as_str()
        .expect("hash at 480")
        .to_owned();
    let chain_at_480 = act2["output"]["chain_hash"]
        .as_str()
        .expect("chain at 480")
        .to_owned();

    let act3 = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_act",
        obj(json!({
            "session_id": sid,
            "input": { "buttons": 0, "move_x": 12000, "move_z": -8000 },
            "ticks": 120,
            "expected_tick": 480,
        })),
        None,
    )
    .expect("act 480->600");
    assert_eq!(act3["output"]["to_tick"], json!(600));
    let original_600_hash = act3["output"]["state_hash"]
        .as_str()
        .expect("orig 600 hash")
        .to_owned();

    // 3. Observe at tick 600 via `bin/owo engine play observe`.
    let obs_600 = run_bin_owo(
        &sock_path,
        &["engine", "play", "observe", "--session-id", &sid],
    );
    assert_eq!(obs_600["output"]["tick"], json!(600));
    assert_eq!(obs_600["output"]["history_ticks"], json!(600));

    // 4. Rewind 120 ticks (600 -> 480) via `bin/owo engine play rewind`.
    let rewind_res = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "play",
            "rewind",
            "--session-id",
            &sid,
            "--ticks-back",
            "120",
        ],
    );
    assert_eq!(rewind_res["output"]["from_tick"], json!(600));
    assert_eq!(rewind_res["output"]["to_tick"], json!(480));
    assert_eq!(rewind_res["output"]["ticks_rewound"], json!(120));
    assert_eq!(rewind_res["output"]["dropped_snapshots"], json!(120));
    assert_eq!(rewind_res["output"]["state_hash"], json!(hash_at_480));
    assert_eq!(rewind_res["output"]["chain_hash"], json!(chain_at_480));

    // 5. Branch input from tick 480 -> 600 with distinct canonical InputSnapshot.
    let branch_act = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_act",
        obj(json!({
            "session_id": sid,
            "buttons": 2,
            "move_x": -16384,
            "move_z": 32767,
            "ticks": 120,
            "expected_tick": 480,
        })),
        None,
    )
    .expect("branch act 480->600");
    assert_eq!(branch_act["output"]["to_tick"], json!(600));
    assert_eq!(branch_act["output"]["branch_count"], json!(1));
    assert_ne!(
        branch_act["output"]["state_hash"]
            .as_str()
            .expect("branch hash"),
        original_600_hash
    );

    // 6. Observe + capture viewport + export ghost .tape + close session cleanly.
    let final_obs = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_play_observe",
        obj(json!({
            "session_id": sid,
            "capture_viewport": true,
            "export_tape_path": "tapes/agent_branch_600.tape",
            "close": true,
        })),
        None,
    )
    .expect("final observe + export + close");
    assert_eq!(final_obs["output"]["tick"], json!(600));
    assert_eq!(final_obs["output"]["rewind_count"], json!(1));
    assert_eq!(final_obs["output"]["branch_count"], json!(1));
    assert_eq!(final_obs["output"]["closed"], json!(true));
    assert!(
        final_obs["output"]["capture"]["png_bytes"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert_eq!(
        final_obs["output"]["tape_export"]["output_path"],
        json!("tapes/agent_branch_600.tape")
    );
    assert_eq!(final_obs["output"]["tape_export"]["ticks"], json!(600));

    // 7. Verify exported ghost .tape via `owo_engine_replay_verify`.
    let verify_res = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_replay_verify",
        obj(json!({
            "path": "tapes/agent_branch_600.tape",
            "expected_state_hash": branch_act["output"]["state_hash"],
            "expected_chain_hash": branch_act["output"]["chain_hash"],
        })),
        None,
    )
    .expect("replay_verify ghost tape");
    assert_eq!(verify_res["output"]["verified"], json!(true));
    assert_eq!(verify_res["output"]["ticks"], json!(600));

    // 8. Verify live streamed `engine.play.tick` events for `owo ui engine` mirroring.
    let mut events = Vec::new();
    while let Ok(ev) = event_rx.recv_timeout(Duration::from_millis(50)) {
        let json_val = ev.to_validated_json().expect("event validates <= 4 KiB");
        let encoded_len = serde_json::to_vec(&json_val).expect("serialize").len();
        assert!(encoded_len <= MAX_EVENT_PAYLOAD_BYTES);
        assert_eq!(ev.topic, PLAY_EVENT_TOPIC);
        assert_eq!(ev.session_id, sid);
        events.push(ev);
    }

    let kinds: Vec<PlayEventKind> = events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            PlayEventKind::SessionStarted,
            PlayEventKind::TickAdvanced,   // 0->240
            PlayEventKind::TickAdvanced,   // 240->480
            PlayEventKind::TickAdvanced,   // 480->600
            PlayEventKind::SessionRewound, // 600->480
            PlayEventKind::TickAdvanced,   // 480->600 (branch)
            PlayEventKind::TapeExported,
            PlayEventKind::SessionClosed,
        ]
    );
    // Monotonic event sequence numbers.
    for pair in events.windows(2) {
        assert!(pair[1].seq > pair[0].seq);
    }

    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server");
}
