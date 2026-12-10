//! Tier 4 (Agent Fuzzing) verification for CTRL-04 (`RULE-030`).
//!
//! Fuzzes out-of-order `act`/`rewind` calls, invalid/closed session IDs, rewind-past-start,
//! rewind-before-oldest, path traversal on `export_tape_path`, and session-cap exhaustion to
//! verify deterministic `InvalidParams` errors, uncorrupted state, and clean teardown.

#![cfg(unix)]

mod common;

use common::TempTestDir;
use owo_ctl::{ErrorCode, PeerAuthPolicy};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::{McpPolicy, invoke_mcp_tool};
use owo_engine_daemon::play::MAX_PLAY_SESSIONS;
use serde_json::{Map, Value, json};

fn obj(val: Value) -> Map<String, Value> {
    val.as_object().cloned().expect("JSON object")
}

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn fuzz_invalid_sessions_out_of_order_act_rewind_and_clean_teardown() {
    let tmp = TempTestDir::new("c04-t4-fuzz");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");
    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::default(),
        runtime_dir,
        control_socket_path: sock_path,
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind DaemonServer");
    let state = server.state();
    let ro = McpPolicy::default();

    // 1. Invalid / malformed / nonexistent session IDs fail closed deterministically.
    for bad_sid in [
        "",
        "play_nonexistent",
        "../escape",
        "play\0nul",
        "play with spaces",
        "play_99999999",
    ] {
        for tool in [
            "owo_engine_play_observe",
            "owo_engine_play_act",
            "owo_engine_play_rewind",
        ] {
            let mut args = obj(json!({ "session_id": bad_sid }));
            if tool == "owo_engine_play_rewind" {
                args.insert("ticks_back".into(), json!(1));
            }
            let err = invoke_mcp_tool(state, &ro, tool, args, None)
                .expect_err("invalid session_id must fail closed");
            assert_eq!(err.code, ErrorCode::InvalidParams);
        }
    }

    // 2. Start a session with capacity = 32 and run 200 deterministic adversarial operations.
    let started = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_session_start",
        obj(json!({ "seed": 1337, "snapshot_capacity": 32 })),
        None,
    )
    .expect("start fuzz session");
    let sid = started["output"]["session_id"]
        .as_str()
        .expect("session_id")
        .to_owned();

    let mut rng = XorShift64(0xF022_C714_0004_0001);
    let mut expected_tick = 0u64;

    for _ in 0..200 {
        let op = rng.next_u64() % 8;
        match op {
            0 => {
                // Valid act advancing 1..=5 ticks.
                let step = 1 + (rng.next_u64() % 5);
                let mx = ((rng.next_u64() % 65_535) as i64) - 32_767;
                let mz = ((rng.next_u64() % 65_535) as i64) - 32_767;
                let btns = (rng.next_u64() & 0x0F) as u32;
                let res = invoke_mcp_tool(
                    state,
                    &ro,
                    "owo_engine_play_act",
                    obj(json!({
                        "session_id": sid,
                        "buttons": btns,
                        "move_x": mx,
                        "move_z": mz,
                        "ticks": step,
                        "expected_tick": expected_tick,
                    })),
                    None,
                )
                .expect("valid act succeeds");
                expected_tick += step;
                assert_eq!(res["output"]["to_tick"], json!(expected_tick));
            }
            1 => {
                // Out-of-order act (wrong expected_tick) must fail closed without mutating tick.
                let wrong_tick = expected_tick.saturating_add(1 + (rng.next_u64() % 10));
                let err = invoke_mcp_tool(
                    state,
                    &ro,
                    "owo_engine_play_act",
                    obj(json!({
                        "session_id": sid,
                        "ticks": 2,
                        "expected_tick": wrong_tick,
                    })),
                    None,
                )
                .expect_err("out-of-order act must fail");
                assert_eq!(err.code, ErrorCode::InvalidParams);
            }
            2 => {
                // Rewind-past-start must fail closed without mutating tick.
                let over = expected_tick + 1 + (rng.next_u64() % 20);
                let err = invoke_mcp_tool(
                    state,
                    &ro,
                    "owo_engine_play_rewind",
                    obj(json!({ "session_id": sid, "ticks_back": over })),
                    None,
                )
                .expect_err("rewind past start must fail");
                assert_eq!(err.code, ErrorCode::InvalidParams);
            }
            3 => {
                // Rewind to future must fail closed.
                let future = expected_tick + 1 + (rng.next_u64() % 50);
                let err = invoke_mcp_tool(
                    state,
                    &ro,
                    "owo_engine_play_rewind",
                    obj(json!({ "session_id": sid, "target_tick": future })),
                    None,
                )
                .expect_err("rewind to future must fail");
                assert_eq!(err.code, ErrorCode::InvalidParams);
            }
            4 => {
                // Both or neither target_tick / ticks_back must fail closed.
                let args = if rng.next_u64().is_multiple_of(2) {
                    obj(json!({ "session_id": sid }))
                } else {
                    obj(json!({ "session_id": sid, "target_tick": 0, "ticks_back": 1 }))
                };
                let err = invoke_mcp_tool(state, &ro, "owo_engine_play_rewind", args, None)
                    .expect_err("ambiguous rewind must fail");
                assert_eq!(err.code, ErrorCode::InvalidParams);
            }
            5 => {
                // Valid rewind within snapshot ring (or deterministic eviction error if outside).
                if expected_tick > 0 {
                    let back = 1 + (rng.next_u64() % expected_tick.min(40));
                    let res = invoke_mcp_tool(
                        state,
                        &ro,
                        "owo_engine_play_rewind",
                        obj(json!({ "session_id": sid, "ticks_back": back })),
                        None,
                    );
                    match res {
                        Ok(ok) => {
                            expected_tick -= back;
                            assert_eq!(ok["output"]["to_tick"], json!(expected_tick));
                        }
                        Err(err) => {
                            assert_eq!(err.code, ErrorCode::InvalidParams);
                        }
                    }
                }
            }
            6 => {
                // Path traversal / out-of-scope export_tape_path must fail closed.
                for bad_path in [
                    "../escape.tape",
                    "/etc/passwd",
                    "baselines/overwrite.tape",
                    "tapes/bad\0name.tape",
                ] {
                    let err = invoke_mcp_tool(
                        state,
                        &ro,
                        "owo_engine_play_observe",
                        obj(json!({
                            "session_id": sid,
                            "export_tape_path": bad_path,
                        })),
                        None,
                    )
                    .expect_err("unsafe export_tape_path must fail");
                    assert_eq!(err.code, ErrorCode::InvalidParams);
                }
                // Regression ratchet: out-of-scope export_tape_path on play_rewind must fail closed
                // without mutating session tick, history, or rewind_count.
                if expected_tick > 0 {
                    let before = invoke_mcp_tool(
                        state,
                        &ro,
                        "owo_engine_play_observe",
                        obj(json!({ "session_id": sid })),
                        None,
                    )
                    .expect("observe before bad rewind export");
                    let err = invoke_mcp_tool(
                        state,
                        &ro,
                        "owo_engine_play_rewind",
                        obj(json!({
                            "session_id": sid,
                            "ticks_back": 1,
                            "export_tape_path": "baselines/overwrite.tape",
                        })),
                        None,
                    )
                    .expect_err("out-of-scope rewind export_tape_path must fail closed");
                    assert_eq!(err.code, ErrorCode::InvalidParams);
                    let after = invoke_mcp_tool(
                        state,
                        &ro,
                        "owo_engine_play_observe",
                        obj(json!({ "session_id": sid })),
                        None,
                    )
                    .expect("observe after bad rewind export");
                    assert_eq!(after["output"]["tick"], before["output"]["tick"]);
                    assert_eq!(
                        after["output"]["rewind_count"],
                        before["output"]["rewind_count"]
                    );
                }
                // No-op rewind to current_tick must not inflate rewind_count.
                let before_noop = invoke_mcp_tool(
                    state,
                    &ro,
                    "owo_engine_play_observe",
                    obj(json!({ "session_id": sid })),
                    None,
                )
                .expect("observe before noop rewind");
                let noop = invoke_mcp_tool(
                    state,
                    &ro,
                    "owo_engine_play_rewind",
                    obj(json!({ "session_id": sid, "target_tick": expected_tick })),
                    None,
                )
                .expect("noop rewind succeeds");
                assert_eq!(noop["output"]["ticks_rewound"], json!(0));
                assert_eq!(
                    noop["output"]["rewind_count"],
                    before_noop["output"]["rewind_count"]
                );
            }
            _ => {
                // Observe always matches tracked expected_tick (no state corruption after errors).
                let obs = invoke_mcp_tool(
                    state,
                    &ro,
                    "owo_engine_play_observe",
                    obj(json!({ "session_id": sid })),
                    None,
                )
                .expect("observe remains consistent");
                assert_eq!(obs["output"]["tick"], json!(expected_tick));
                assert_eq!(obs["output"]["history_ticks"], json!(expected_tick));
            }
        }
    }

    // 3. Close the fuzz session and verify closed session rejects subsequent calls.
    let closed = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_observe",
        obj(json!({ "session_id": sid, "close": true })),
        None,
    )
    .expect("close fuzz session");
    assert_eq!(closed["output"]["closed"], json!(true));
    assert_eq!(state.play_sessions.active_session_count(), 0);

    let after_close = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_act",
        obj(json!({ "session_id": sid, "ticks": 1 })),
        None,
    )
    .expect_err("closed session must reject act");
    assert_eq!(after_close.code, ErrorCode::InvalidParams);

    // 4. Session cap exhaustion fails closed and `close_all()` tears down cleanly.
    let mut opened = Vec::new();
    for _ in 0..MAX_PLAY_SESSIONS {
        let s = invoke_mcp_tool(
            state,
            &ro,
            "owo_engine_play_session_start",
            obj(json!({})),
            None,
        )
        .expect("open session within cap");
        opened.push(s["output"]["session_id"].as_str().expect("id").to_owned());
    }
    assert_eq!(
        state.play_sessions.active_session_count(),
        MAX_PLAY_SESSIONS
    );

    let over_cap = invoke_mcp_tool(
        state,
        &ro,
        "owo_engine_play_session_start",
        obj(json!({})),
        None,
    )
    .expect_err("exceeding MAX_PLAY_SESSIONS must fail closed");
    assert_eq!(over_cap.code, ErrorCode::InvalidParams);

    state.play_sessions.close_all();
    assert_eq!(state.play_sessions.active_session_count(), 0);
}
