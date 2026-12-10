//! CTRL-07 Tier 3 (Sim) tests:
//! Deterministic replay scrub seek, edit-input-and-resimulate, and Rhai bot tape recording
//! parity across repeated runs verifying bit-identical `state_hash` and `chain_hash`.

#![cfg(unix)]

mod common;

use common::TempTestDir;
use owo_ctl::PeerAuthPolicy;
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer, dispatch_request};
use owo_engine_daemon::mcp::McpPolicy;
use owo_engine_editor_ir::{EntityIr, SceneFormat, SceneIr};
use serde_json::{Map, Value, json};

fn invoke(
    state: &owo_engine_daemon::control::DaemonState,
    cmd: &str,
    args: Value,
) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("command".into(), Value::String(cmd.to_owned()));
    params.insert("arguments".into(), args);
    let res = dispatch_request("command.invoke", params, state)
        .unwrap_or_else(|err| panic!("command `{cmd}` failed: {err:?}"));
    res.get("output")
        .and_then(Value::as_object)
        .cloned()
        .expect("output object")
}

#[test]
fn ctrl07_replay_scrubber_seek_and_edit_resim_are_bit_identical() {
    let dir = TempTestDir::new("c07-sim-scrub");
    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::default(),
        runtime_dir: dir.path().to_path_buf(),
        control_socket_path: dir.path().join("control.sock"),
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind");
    let state = server.state();

    let mut scene = SceneIr::new("scrub_level", 99);
    scene.entities.push(EntityIr::new("rover"));
    let ron = scene.to_format(SceneFormat::Ron).expect("ron");
    let _ = invoke(
        state,
        "engine.scene_load",
        json!({ "content": ron, "format": "ron" }),
    );

    let load1 = invoke(
        state,
        "engine.replay_scrub",
        json!({ "action": "load", "ticks": 40 }),
    );
    let seek_mid_1 = invoke(
        state,
        "engine.replay_scrub",
        json!({ "action": "seek", "target_tick": 20 }),
    );
    let edit_1 = invoke(
        state,
        "engine.replay_scrub",
        json!({ "action": "edit_resim", "target_tick": 10, "move_x": 16_000, "move_z": 24_000, "buttons": 3 }),
    );

    // Reload and repeat exact sequence -> hashes must be bit-identical.
    let load2 = invoke(
        state,
        "engine.replay_scrub",
        json!({ "action": "load", "ticks": 40 }),
    );
    let seek_mid_2 = invoke(
        state,
        "engine.replay_scrub",
        json!({ "action": "seek", "target_tick": 20 }),
    );
    let edit_2 = invoke(
        state,
        "engine.replay_scrub",
        json!({ "action": "edit_resim", "target_tick": 10, "move_x": 16_000, "move_z": 24_000, "buttons": 3 }),
    );

    assert_eq!(load1.get("state_hash"), load2.get("state_hash"));
    assert_eq!(load1.get("chain_hash"), load2.get("chain_hash"));
    assert_eq!(seek_mid_1.get("state_hash"), seek_mid_2.get("state_hash"));
    assert_eq!(edit_1.get("state_hash"), edit_2.get("state_hash"));
    assert_eq!(edit_1.get("chain_hash"), edit_2.get("chain_hash"));
}

#[test]
fn ctrl07_rhai_bot_tape_recording_is_bit_identical_and_verifies() {
    let dir = TempTestDir::new("c07-sim-bot");
    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::default(),
        runtime_dir: dir.path().to_path_buf(),
        control_socket_path: dir.path().join("control.sock"),
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind");
    let state = server.state();

    let bot_src = r#"
        fn on_input(query, input, cmds) {
            let t = input["tick"];
            let steer = if (t % 4) < 2 { 12000 } else { -12000 };
            cmds.emit("bot_input", #{ buttons: 1, move_x: steer, move_z: 20000 });
        }
    "#;

    let run_a = invoke(
        state,
        "engine.tape_record_bot",
        json!({
            "name": "bot_run_a",
            "seed": 1234,
            "ticks": 50,
            "script_source": bot_src
        }),
    );
    let run_b = invoke(
        state,
        "engine.tape_record_bot",
        json!({
            "name": "bot_run_b",
            "seed": 1234,
            "ticks": 50,
            "script_source": bot_src
        }),
    );

    assert_eq!(run_a.get("bot_script"), Some(&json!(true)));
    assert_eq!(run_a.get("state_hash"), run_b.get("state_hash"));
    assert_eq!(run_a.get("chain_hash"), run_b.get("chain_hash"));
    assert_eq!(run_a.get("tape_bytes"), run_b.get("tape_bytes"));

    // Recorded Rhai bot tape must pass headless engine.replay_verify bit-for-bit.
    let verified = invoke(
        state,
        "engine.replay_verify",
        json!({
            "path": "tapes/bot_run_a.tape",
            "expected_state_hash": run_a.get("state_hash").unwrap(),
            "expected_chain_hash": run_a.get("chain_hash").unwrap()
        }),
    );
    assert_eq!(verified.get("verified"), Some(&json!(true)));
}
