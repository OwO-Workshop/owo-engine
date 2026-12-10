//! Tier 3 (Sim, 2–10 s) verification for CTRL-03 (`RULE-030`).
//!
//! Verifies headless `sim_run`, `replay_verify`, and `replay_bisect` MCP calls match
//! direct `bin/owo engine` CLI hashes and `owo_engine_sim` direct API hashes bit-for-bit.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use common::TempTestDir;
use owo_ctl::PeerAuthPolicy;
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::{McpPolicy, invoke_mcp_tool_over_socket};
use owo_engine_sim::{
    CORE_PARITY_MAP_HASH, CORE_PARITY_TICK_RATE_HZ, hex_encode_32, record_core_parity_tape,
    verify_core_parity_tape,
};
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
fn sim_run_replay_verify_and_replay_bisect_match_cli_and_sim_bit_for_bit() {
    let tmp = TempTestDir::new("c03-t3-sim");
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
    let rw = McpPolicy::default();

    for &(seed, ticks, fault_tick) in &[(1u64, 600u64, 137u64), (0xCAFE_BABE, 1_200, 999)] {
        // Direct in-process owo-engine-sim baseline
        let direct_tape =
            record_core_parity_tape(seed, CORE_PARITY_MAP_HASH, CORE_PARITY_TICK_RATE_HZ, ticks)
                .expect("direct record tape");
        let direct_rep = verify_core_parity_tape(&direct_tape).expect("direct verify tape");
        let expected_state = hex_encode_32(&direct_rep.final_state_hash);
        let expected_chain = hex_encode_32(&direct_rep.final_chain_hash);

        // 1. sim_run: MCP vs CLI vs direct sim
        let mcp_sim = invoke_mcp_tool_over_socket(
            &sock_path,
            &ro,
            "owo_engine_sim_run",
            obj(json!({ "seed": seed, "ticks": ticks })),
            None,
        )
        .expect("mcp sim_run");
        let seed_s = seed.to_string();
        let ticks_s = ticks.to_string();
        let cli_sim = run_bin_owo(
            &sock_path,
            &[
                "engine", "sim", "run", "--seed", &seed_s, "--ticks", &ticks_s,
            ],
        );

        assert_eq!(mcp_sim["output"], cli_sim["output"]);
        assert_eq!(mcp_sim["output"]["state_hash"], json!(expected_state));
        assert_eq!(mcp_sim["output"]["chain_hash"], json!(expected_chain));

        // 2. Record bot tape + replay_verify: MCP vs CLI vs direct sim
        let tape_name = format!("sim_{seed}");
        let tape_rel = format!("tapes/{tape_name}.tape");
        let _ = invoke_mcp_tool_over_socket(
            &sock_path,
            &rw,
            "owo_engine_tape_record_bot",
            obj(json!({ "name": tape_name, "seed": seed, "ticks": ticks })),
            None,
        )
        .expect("record bot tape");

        let mcp_ver = invoke_mcp_tool_over_socket(
            &sock_path,
            &ro,
            "owo_engine_replay_verify",
            obj(json!({
                "path": tape_rel,
                "expected_state_hash": expected_state,
                "expected_chain_hash": expected_chain,
            })),
            None,
        )
        .expect("mcp replay_verify");
        let cli_ver = run_bin_owo(
            &sock_path,
            &[
                "engine",
                "replay",
                "verify",
                "--path",
                &tape_rel,
                "--expected-state-hash",
                &expected_state,
                "--expected-chain-hash",
                &expected_chain,
            ],
        );
        assert_eq!(mcp_ver["output"], cli_ver["output"]);
        assert_eq!(mcp_ver["output"]["verified"], json!(true));

        // 3. replay_bisect (clean + fault-injected): MCP vs CLI bit-for-bit
        let mcp_clean = invoke_mcp_tool_over_socket(
            &sock_path,
            &ro,
            "owo_engine_replay_bisect",
            obj(json!({ "path": tape_rel })),
            None,
        )
        .expect("mcp bisect clean");
        let cli_clean = run_bin_owo(
            &sock_path,
            &["engine", "replay", "bisect", "--path", &tape_rel],
        );
        assert_eq!(mcp_clean["output"], cli_clean["output"]);
        assert_eq!(mcp_clean["output"]["outcome"], json!("identical"));

        let fault_s = fault_tick.to_string();
        let mcp_div = invoke_mcp_tool_over_socket(
            &sock_path,
            &ro,
            "owo_engine_replay_bisect",
            obj(json!({ "path": tape_rel, "corrupt_tick": fault_tick })),
            None,
        )
        .expect("mcp bisect diverged");
        let cli_div = run_bin_owo(
            &sock_path,
            &[
                "engine",
                "replay",
                "bisect",
                "--path",
                &tape_rel,
                "--corrupt-tick",
                &fault_s,
            ],
        );
        assert_eq!(mcp_div["output"], cli_div["output"]);
        assert_eq!(mcp_div["output"]["outcome"], json!("diverged"));
        assert_eq!(mcp_div["output"]["divergent_tick"], json!(fault_tick));
        assert!(
            mcp_div["output"]["probes"].as_u64().expect("probes")
                <= mcp_div["output"]["max_probes"]
                    .as_u64()
                    .expect("max_probes")
        );
    }

    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server");
}
