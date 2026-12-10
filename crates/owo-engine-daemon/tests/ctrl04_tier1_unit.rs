//! Tier 1 (Unit, < 1 s) verification for CTRL-04 (`RULE-030`).
//!
//! Verifies:
//! - Canonical 8-byte `InputSnapshot` encoding/decoding and bounds (zero OS synthetic input).
//! - 1:1 MCP / CLI / `AbilityManifest` parity for all 4 `play_*` tools.
//! - `SnapshotRing` rewind bounds (rewind-past-start, rewind-to-future, wrap-around eviction, branch).
//! - Ghost `.tape` export produces a valid `verify_core_parity_tape` replay.

#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;

use common::TempTestDir;
use owo_ctl::{ErrorCode, PeerAuthPolicy, RiskTier};
use owo_engine_daemon::abilities::{
    command_requires_approval, command_risk_tier, engine_ability_manifest, find_tool_by_cli,
    find_tool_by_command, find_tool_by_mcp_name,
};
use owo_engine_daemon::cli::{CliParseOutcome, parse_cli_args};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::{McpPolicy, authorize_mcp_call, invoke_mcp_tool, list_mcp_tools};
use owo_engine_daemon::play::{
    decode_input_snapshot, encode_input_snapshot, input_snapshot_to_core_parity,
    parse_input_snapshot_args,
};
use owo_engine_sim::{InputSnapshot, Tape, verify_core_parity_tape};
use serde_json::{Map, Value, json};

fn obj(val: Value) -> Map<String, Value> {
    val.as_object().cloned().expect("JSON object")
}

#[test]
fn canonical_input_snapshot_encoding_and_validation_hold() {
    let snap = InputSnapshot::new(
        InputSnapshot::BUTTON_JUMP | InputSnapshot::BUTTON_SPRINT,
        -12_345,
        32_767,
    );
    let encoded = encode_input_snapshot(snap);
    assert_eq!(encoded.len(), 8);
    let decoded = decode_input_snapshot(&encoded).expect("decode canonical 8-byte InputSnapshot");
    assert_eq!(decoded, snap);

    let core = input_snapshot_to_core_parity(snap);
    assert_eq!(core.to_le_bytes(), encoded);

    // Wrong length fails closed.
    assert_eq!(
        decode_input_snapshot(&[0u8; 7])
            .expect_err("short slice")
            .code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        decode_input_snapshot(&[0u8; 9])
            .expect_err("long slice")
            .code,
        ErrorCode::InvalidParams
    );

    // i16::MIN (-32768) fails closed.
    let mut bad_min = [0u8; 8];
    bad_min[4..6].copy_from_slice(&i16::MIN.to_le_bytes());
    assert_eq!(
        decode_input_snapshot(&bad_min)
            .expect_err("i16::MIN rejected")
            .code,
        ErrorCode::InvalidParams
    );

    // Argument parsing: direct flags vs `input` object vs mutual exclusion.
    let from_direct = parse_input_snapshot_args(&obj(json!({
        "buttons": 3,
        "move_x": -1000,
        "move_z": 2000,
    })))
    .expect("direct input args");
    assert_eq!(from_direct, InputSnapshot::new(3, -1000, 2000));

    let from_obj = parse_input_snapshot_args(&obj(json!({
        "input": { "buttons": 3, "move_x": -1000, "move_z": 2000 }
    })))
    .expect("object input args");
    assert_eq!(from_obj, from_direct);

    // Both direct and `input` object must fail closed.
    assert_eq!(
        parse_input_snapshot_args(&obj(json!({
            "buttons": 1,
            "input": { "buttons": 1 }
        })))
        .expect_err("mutual exclusion")
        .code,
        ErrorCode::InvalidParams
    );

    // Unknown field inside `input` object must fail closed.
    assert_eq!(
        parse_input_snapshot_args(&obj(json!({
            "input": { "buttons": 1, "os_key_code": 42 }
        })))
        .expect_err("unknown field in input")
        .code,
        ErrorCode::InvalidParams
    );

    // Out-of-bounds axis must fail closed.
    assert_eq!(
        parse_input_snapshot_args(&obj(json!({ "move_x": -32_768 })))
            .expect_err("axis below -32767")
            .code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        parse_input_snapshot_args(&obj(json!({ "move_z": 32_768 })))
            .expect_err("axis above 32767")
            .code,
        ErrorCode::InvalidParams
    );
}

#[test]
fn play_tools_have_one_to_one_mcp_cli_and_manifest_parity() {
    let manifest = engine_ability_manifest();
    let mcp_tools = list_mcp_tools();
    let ro = McpPolicy::default();

    let expected = [
        (
            "engine.play_session_start",
            "owo_engine_play_session_start",
            "start",
        ),
        ("engine.play_observe", "owo_engine_play_observe", "observe"),
        ("engine.play_act", "owo_engine_play_act", "act"),
        ("engine.play_rewind", "owo_engine_play_rewind", "rewind"),
    ];

    for (cmd, mcp, verb) in expected {
        let spec = find_tool_by_command(cmd).expect("play tool registered");
        assert_eq!(spec.mcp_name, mcp);
        assert_eq!(spec.cli_group, "play");
        assert_eq!(spec.cli_verb, verb);
        assert_eq!(command_risk_tier(cmd), Some(RiskTier::ReadOnly));
        assert!(!command_requires_approval(cmd));
        assert_eq!(find_tool_by_mcp_name(mcp), Some(spec));
        assert_eq!(find_tool_by_cli("play", Some(verb)), Some(spec));
        assert!(authorize_mcp_call(&ro, mcp).is_ok());

        let m_cmd = manifest
            .commands
            .iter()
            .find(|c| c.name == cmd)
            .expect("in manifest");
        assert_eq!(m_cmd.risk_tier, RiskTier::ReadOnly);
        assert_eq!(
            m_cmd
                .input_schema
                .get("additionalProperties")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert!(mcp_tools.iter().any(|t| t.name == mcp));
    }

    // CLI signed integer parsing for `play act --move-x -16384 --move-z 32767`.
    let parsed = parse_cli_args(&[
        "engine".into(),
        "play".into(),
        "act".into(),
        "--session-id".into(),
        "play_00000001".into(),
        "--buttons".into(),
        "3".into(),
        "--move-x".into(),
        "-16384".into(),
        "--move-z".into(),
        "32767".into(),
        "--ticks".into(),
        "10".into(),
    ])
    .expect("parse play act CLI args");
    let CliParseOutcome::Invoke(inv) = parsed else {
        panic!("expected Invoke");
    };
    assert_eq!(inv.arguments["move_x"], json!(-16384));
    assert_eq!(inv.arguments["move_z"], json!(32767));
    assert_eq!(inv.arguments["buttons"], json!(3));
    assert_eq!(inv.arguments["ticks"], json!(10));
}

#[test]
fn snapshot_ring_rewind_bounds_and_ghost_tape_export_unit() {
    let tmp = TempTestDir::new("c04-t1-unit");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");
    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        runtime_dir,
        control_socket_path: sock_path,
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind DaemonServer");
    let state = server.state();
    let ro = McpPolicy::default();

    // Start with small ring capacity = 16 so wrap-around eviction is exercised in < 1 ms.
    let started = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_session_start",
        obj(json!({ "seed": 77, "snapshot_capacity": 16 })),
        None,
    )
    .expect("start play session");
    let sid = started["output"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_owned();

    // Advance 30 ticks -> ring retains ticks 15..=30 (16 entries).
    let acted = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_act",
        obj(json!({
            "session_id": sid,
            "buttons": 1,
            "move_x": 4096,
            "move_z": 8192,
            "ticks": 30,
        })),
        None,
    )
    .expect("act 30 ticks");
    assert_eq!(acted["output"]["to_tick"], json!(30));

    // Rewind past start fails closed without mutating session.
    let past_start = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_rewind",
        obj(json!({ "session_id": sid, "ticks_back": 31 })),
        None,
    )
    .expect_err("rewind past start must fail");
    assert_eq!(past_start.code, ErrorCode::InvalidParams);

    // Rewind to evicted tick 5 (oldest is 15) fails closed without mutating session.
    let evicted = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_rewind",
        obj(json!({ "session_id": sid, "target_tick": 5 })),
        None,
    )
    .expect_err("rewind to evicted tick must fail");
    assert_eq!(evicted.code, ErrorCode::InvalidParams);

    // Rewind to future tick 31 fails closed.
    let future = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_rewind",
        obj(json!({ "session_id": sid, "target_tick": 31 })),
        None,
    )
    .expect_err("rewind to future must fail");
    assert_eq!(future.code, ErrorCode::InvalidParams);

    // Valid rewind to tick 20 succeeds and drops snapshots 21..=30.
    let rewound = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_rewind",
        obj(json!({ "session_id": sid, "target_tick": 20 })),
        None,
    )
    .expect("rewind to tick 20");
    assert_eq!(rewound["output"]["to_tick"], json!(20));
    assert_eq!(rewound["output"]["dropped_snapshots"], json!(10));

    // Branch 10 new ticks with opposite input -> tick 30.
    let branched = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_act",
        obj(json!({
            "session_id": sid,
            "buttons": 2,
            "move_x": -4096,
            "move_z": 16384,
            "ticks": 10,
            "expected_tick": 20,
        })),
        None,
    )
    .expect("branch 10 ticks");
    assert_eq!(branched["output"]["to_tick"], json!(30));
    assert_eq!(branched["output"]["branch_count"], json!(1));
    assert_ne!(
        branched["output"]["state_hash"],
        acted["output"]["state_hash"]
    );

    // Export ghost .tape and verify via direct `verify_core_parity_tape`.
    let obs = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_observe",
        obj(json!({
            "session_id": sid,
            "export_tape_path": "tapes/unit_ghost.tape",
            "include_tape_b64": true,
            "close": true,
        })),
        None,
    )
    .expect("observe and export tape");
    assert_eq!(obs["output"]["closed"], json!(true));
    assert_eq!(state.play_sessions.active_session_count(), 0);

    let tape_file = server.dirs().artifacts.join("tapes/unit_ghost.tape");
    let mode = std::fs::metadata(&tape_file)
        .expect("tape file exists")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let raw = std::fs::read(&tape_file).expect("read ghost tape");
    let tape = Tape::decode(&raw).expect("decode ghost tape");
    let rep = verify_core_parity_tape(&tape).expect("verify ghost tape");
    assert_eq!(rep.ticks_verified, 30);
    assert_eq!(
        owo_engine_sim::hex_encode_32(&rep.final_state_hash),
        branched["output"]["state_hash"]
            .as_str()
            .expect("state_hash")
    );
    assert_eq!(
        owo_engine_sim::hex_encode_32(&rep.final_chain_hash),
        branched["output"]["chain_hash"]
            .as_str()
            .expect("chain_hash")
    );
}
