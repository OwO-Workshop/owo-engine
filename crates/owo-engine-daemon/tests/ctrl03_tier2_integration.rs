//! Tier 2 (Integration, 1–5 s) verification for CTRL-03 (`RULE-030`).
//!
//! Verifies:
//! - Every `owo_engine_*` MCP tool executes identically via `bin/owo engine <action>` over live `0600` `control.sock`.
//! - Live `EditorBus` parity across `scene_mutate`, `scene_query`, `entity_inspect`, and `level_validate`.
//! - All Tier-3 calls (`baseline_update`, `build_publish_wasm`, `config_write`) fail closed without
//!   a confirmed approval token, and succeed once confirmed via Pillar 5 Micro-Approval Card.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use common::TempTestDir;
use owo_ctl::{ErrorCode, PeerAuthPolicy};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::{
    McpPolicy, confirm_approval_over_socket, invoke_mcp_tool_over_socket,
};
use serde_json::{Map, Value, json};

fn bin_owo_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("bin/owo")
}

fn run_bin_owo(sock: &Path, args: &[&str]) -> (bool, Value) {
    let out = Command::new(bin_owo_path())
        .env("OWO_ENGINED_BIN", env!("CARGO_BIN_EXE_owo-engined"))
        .env("OWO_ENGINE_SOCKET", sock)
        .args(args)
        .output()
        .expect("spawn bin/owo");

    let text = if out.status.success() {
        String::from_utf8_lossy(&out.stdout).to_string()
    } else {
        String::from_utf8_lossy(&out.stderr).to_string()
    };
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("bin/owo did not emit valid JSON ({e}): {text}"));
    (out.status.success(), parsed)
}

fn obj(val: Value) -> Map<String, Value> {
    val.as_object().cloned().expect("JSON object")
}

#[test]
fn all_16_mcp_tools_execute_identically_via_bin_owo_and_tier3_fails_closed() {
    let tmp = TempTestDir::new("c03-t2-parity");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");

    let server = Arc::new(
        DaemonServer::bind(DaemonOptions {
            config: EngineConfig::default(),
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
    let rw = McpPolicy::workspace_write();

    // 1. scene_mutate (Tier 2): blocked under default read-only MCP policy, succeeds under workspace-write.
    let spawn_cmd = json!({
        "command": owo_engine_editor_ir::EditorCommand::SpawnEntity {
            entity: owo_engine_editor_ir::EntityIr::new("hero_sxs"),
        }
    });
    let ro_err = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_scene_mutate",
        obj(spawn_cmd.clone()),
        None,
    )
    .expect_err("scene_mutate must be denied in default read-only mode");
    assert_eq!(ro_err.code, ErrorCode::Unauthorized);

    let mcp_mutate = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_scene_mutate",
        obj(spawn_cmd),
        None,
    )
    .expect("mcp scene_mutate spawn");
    assert_eq!(mcp_mutate["output"]["entity_count"], json!(1));

    // 2. scene_query (Tier 1): MCP vs bin/owo engine scene query -> identical output
    let mcp_query = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_scene_query",
        obj(json!({ "filter_name": "hero" })),
        None,
    )
    .expect("mcp scene_query");
    let (ok, cli_query) = run_bin_owo(
        &sock_path,
        &["engine", "scene", "query", "--filter-name", "hero"],
    );
    assert!(ok, "cli scene query failed: {cli_query}");
    assert_eq!(mcp_query["output"], cli_query["output"]);

    // 3. entity_inspect (Tier 1): MCP vs bin/owo engine entity inspect -> identical output
    let mcp_inspect = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_entity_inspect",
        obj(json!({ "id": "hero_sxs" })),
        None,
    )
    .expect("mcp entity_inspect");
    let (ok, cli_inspect) = run_bin_owo(
        &sock_path,
        &["engine", "entity", "inspect", "--id", "hero_sxs"],
    );
    assert!(ok, "cli entity inspect failed: {cli_inspect}");
    assert_eq!(mcp_inspect["output"], cli_inspect["output"]);

    // 4. level_validate (Tier 1): MCP vs bin/owo engine level validate -> identical output
    let mcp_validate = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_level_validate",
        Map::new(),
        None,
    )
    .expect("mcp level_validate");
    let (ok, cli_validate) = run_bin_owo(&sock_path, &["engine", "level", "validate"]);
    assert!(ok);
    assert_eq!(mcp_validate["output"], cli_validate["output"]);
    assert_eq!(mcp_validate["output"]["ok"], json!(true));

    // Undo & redo via CLI -> verify EditorBus parity
    let (ok, cli_undo) = run_bin_owo(&sock_path, &["engine", "scene", "mutate", "--undo"]);
    assert!(ok, "cli undo failed: {cli_undo}");
    assert_eq!(cli_undo["output"]["entity_count"], json!(0));
    let (ok, cli_redo) = run_bin_owo(&sock_path, &["engine", "scene", "mutate", "--redo"]);
    assert!(ok, "cli redo failed: {cli_redo}");
    assert_eq!(cli_redo["output"]["entity_count"], json!(1));

    // 5. palette_generate (Tier 2): MCP vs CLI -> identical digest
    let mcp_pal = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_palette_generate",
        obj(json!({ "name": "canyon_lut", "seed": 42, "theme": "canyon" })),
        None,
    )
    .expect("mcp palette_generate");
    let (ok, cli_pal) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "palette",
            "generate",
            "--name",
            "canyon_lut",
            "--seed",
            "42",
            "--theme",
            "canyon",
        ],
    );
    assert!(ok);
    assert_eq!(mcp_pal["output"], cli_pal["output"]);

    // 6. mesh_generate (Tier 2): MCP vs CLI -> identical digest & within_budget
    let mcp_mesh = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_mesh_generate",
        obj(json!({ "name": "ramp_01", "primitive": "ramp", "scale_mm": 2000 })),
        None,
    )
    .expect("mcp mesh_generate");
    let (ok, cli_mesh) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "mesh",
            "generate",
            "--name",
            "ramp_01",
            "--primitive",
            "ramp",
            "--scale-mm",
            "2000",
        ],
    );
    assert!(ok);
    assert_eq!(mcp_mesh["output"], cli_mesh["output"]);
    assert_eq!(mcp_mesh["output"]["within_budget"], json!(true));

    // 7. audio_generate (Tier 2): MCP vs CLI -> identical digest
    let mcp_audio = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_audio_generate",
        obj(json!({ "name": "jump_sfx", "preset": "jump", "seed": 7, "duration_ms": 180 })),
        None,
    )
    .expect("mcp audio_generate");
    let (ok, cli_audio) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "audio",
            "generate",
            "--name",
            "jump_sfx",
            "--preset",
            "jump",
            "--seed",
            "7",
            "--duration-ms",
            "180",
        ],
    );
    assert!(ok);
    assert_eq!(mcp_audio["output"], cli_audio["output"]);

    // 8. tape_record_bot (Tier 2) + sim_run + replay_verify + replay_bisect (Tier 1)
    let mcp_tape = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_tape_record_bot",
        obj(json!({ "name": "bot_run", "seed": 99, "ticks": 120 })),
        None,
    )
    .expect("mcp tape_record_bot");
    let (ok, cli_tape) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "tape",
            "record-bot",
            "--name",
            "bot_run",
            "--seed",
            "99",
            "--ticks",
            "120",
        ],
    );
    assert!(ok);
    assert_eq!(mcp_tape["output"], cli_tape["output"]);

    let mcp_sim = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_sim_run",
        obj(json!({ "seed": 99, "ticks": 120 })),
        None,
    )
    .expect("mcp sim_run");
    let (ok, cli_sim) = run_bin_owo(
        &sock_path,
        &["engine", "sim", "run", "--seed", "99", "--ticks", "120"],
    );
    assert!(ok);
    assert_eq!(mcp_sim["output"], cli_sim["output"]);

    let mcp_ver = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_replay_verify",
        obj(json!({ "path": "tapes/bot_run.tape" })),
        None,
    )
    .expect("mcp replay_verify");
    let (ok, cli_ver) = run_bin_owo(
        &sock_path,
        &["engine", "replay", "verify", "--path", "tapes/bot_run.tape"],
    );
    assert!(ok);
    assert_eq!(mcp_ver["output"], cli_ver["output"]);

    let mcp_bis = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_replay_bisect",
        obj(json!({ "path": "tapes/bot_run.tape", "corrupt_tick": 42 })),
        None,
    )
    .expect("mcp replay_bisect");
    let (ok, cli_bis) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "replay",
            "bisect",
            "--path",
            "tapes/bot_run.tape",
            "--corrupt-tick",
            "42",
        ],
    );
    assert!(ok);
    assert_eq!(mcp_bis["output"], cli_bis["output"]);

    // 9. viewport_capture (Tier 1): MCP vs CLI -> identical dimensions & digest
    let mcp_cap = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_viewport_capture",
        obj(json!({ "width": 128, "height": 96, "output_path": "captures/t2.png" })),
        None,
    )
    .expect("mcp viewport_capture");
    let (ok, cli_cap) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "viewport",
            "capture",
            "--width",
            "128",
            "--height",
            "96",
            "--output-path",
            "captures/t2.png",
        ],
    );
    assert!(ok);
    assert_eq!(mcp_cap["output"], cli_cap["output"]);

    // 10. telemetry_summary (Tier 1): MCP vs CLI
    let mcp_tel = invoke_mcp_tool_over_socket(
        &sock_path,
        &ro,
        "owo_engine_telemetry_summary",
        Map::new(),
        None,
    )
    .expect("mcp telemetry_summary");
    let (ok, cli_tel) = run_bin_owo(&sock_path, &["engine", "telemetry", "summary"]);
    assert!(ok);
    assert_eq!(mcp_tel["output"], cli_tel["output"]);

    // 11. Tier-3 Pillar 5 Micro-Approval Card commands:
    //     baseline_update, build_publish_wasm, config_write MUST fail closed without token,
    //     and succeed identically once confirmed.

    // 11a. baseline_update
    let base_args = json!({
        "scene_id": "canyon_01",
        "source_path": "captures/t2.png",
        "target_path": "baselines/canyon_01.png",
        "reason": "approve golden"
    });
    let base_err = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_baseline_update",
        obj(base_args.clone()),
        None,
    )
    .expect_err("baseline_update without token must fail closed");
    assert_eq!(base_err.code, ErrorCode::ApprovalRequired);
    let base_aid = base_err.approval_id.expect("staged approval_id");
    confirm_approval_over_socket(&sock_path, &base_aid).expect("confirm baseline_update");
    let mcp_base_ok = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_baseline_update",
        obj(base_args),
        Some(base_aid),
    )
    .expect("confirmed baseline_update succeeds");
    assert_eq!(mcp_base_ok["output"]["updated"], json!(true));

    // CLI baseline update without token fails closed with APPROVAL_REQUIRED, then succeeds once confirmed
    let (ok, cli_base_err) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "baseline",
            "update",
            "--scene-id",
            "canyon_01",
            "--source-path",
            "captures/t2.png",
            "--target-path",
            "baselines/canyon_01.png",
            "--reason",
            "approve golden",
        ],
    );
    assert!(!ok);
    assert_eq!(cli_base_err["code"], json!("APPROVAL_REQUIRED"));
    let cli_aid = cli_base_err["approval_id"]
        .as_str()
        .expect("cli approval_id")
        .to_owned();
    confirm_approval_over_socket(&sock_path, &cli_aid).expect("confirm cli baseline_update");
    let (ok, cli_base_ok) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "baseline",
            "update",
            "--scene-id",
            "canyon_01",
            "--source-path",
            "captures/t2.png",
            "--target-path",
            "baselines/canyon_01.png",
            "--reason",
            "approve golden",
            "--approval-token",
            &cli_aid,
        ],
    );
    assert!(ok, "confirmed cli baseline_update failed: {cli_base_ok}");
    assert_eq!(
        mcp_base_ok["output"]["digest"],
        cli_base_ok["output"]["digest"]
    );

    // 11b. build_publish_wasm
    let pub_args = json!({ "path": "dist/sxs", "game": "sxs-sandbox", "dry_run": true });
    let pub_err = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_build_publish_wasm",
        obj(pub_args.clone()),
        None,
    )
    .expect_err("build_publish_wasm without token must fail closed");
    assert_eq!(pub_err.code, ErrorCode::ApprovalRequired);
    let pub_aid = pub_err.approval_id.expect("staged pub approval_id");
    confirm_approval_over_socket(&sock_path, &pub_aid).expect("confirm build_publish_wasm");
    let pub_ok = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_build_publish_wasm",
        obj(pub_args),
        Some(pub_aid),
    )
    .expect("confirmed build_publish_wasm succeeds");
    assert_eq!(pub_ok["output"]["published"], json!(true));

    let (ok, cli_pub_err) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "build",
            "publish-wasm",
            "--path",
            "dist/sxs",
            "--game",
            "sxs-sandbox",
            "--dry-run",
            "true",
        ],
    );
    assert!(!ok, "unapproved cli build_publish_wasm must fail closed");
    assert_eq!(cli_pub_err["code"], json!("APPROVAL_REQUIRED"));
    let cli_pub_aid = cli_pub_err["approval_id"]
        .as_str()
        .expect("cli pub approval_id")
        .to_owned();
    confirm_approval_over_socket(&sock_path, &cli_pub_aid).expect("confirm cli build_publish_wasm");
    let (ok, cli_pub_ok) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "build",
            "publish-wasm",
            "--path",
            "dist/sxs",
            "--game",
            "sxs-sandbox",
            "--dry-run",
            "true",
            "--approval-token",
            &cli_pub_aid,
        ],
    );
    assert!(ok, "confirmed cli build_publish_wasm failed: {cli_pub_ok}");
    assert_eq!(cli_pub_ok["output"]["published"], json!(true));
    assert_eq!(cli_pub_ok["output"]["game"], pub_ok["output"]["game"]);

    // 11c. config_write
    let new_toml = "schema_version = 1\nlocal_only = true\n[sim]\ntick_rate_hz = 120\n";
    let cfg_args = json!({ "toml": new_toml, "output_path": "config/engine.toml" });
    let cfg_err = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_config_write",
        obj(cfg_args.clone()),
        None,
    )
    .expect_err("config_write without token must fail closed");
    assert_eq!(cfg_err.code, ErrorCode::ApprovalRequired);
    let cfg_aid = cfg_err.approval_id.expect("staged config approval_id");
    confirm_approval_over_socket(&sock_path, &cfg_aid).expect("confirm config_write");
    let cfg_ok = invoke_mcp_tool_over_socket(
        &sock_path,
        &rw,
        "owo_engine_config_write",
        obj(cfg_args),
        Some(cfg_aid),
    )
    .expect("confirmed config_write succeeds");
    assert_eq!(cfg_ok["output"]["written"], json!(true));
    assert_eq!(
        cfg_ok["output"]["config"]["sim"]["tick_rate_hz"],
        json!(120)
    );

    let (ok, cli_cfg_err) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "config",
            "write",
            "--toml",
            new_toml,
            "--output-path",
            "config/engine.toml",
        ],
    );
    assert!(!ok, "unapproved cli config_write must fail closed");
    assert_eq!(cli_cfg_err["code"], json!("APPROVAL_REQUIRED"));
    let cli_cfg_aid = cli_cfg_err["approval_id"]
        .as_str()
        .expect("cli cfg approval_id")
        .to_owned();
    confirm_approval_over_socket(&sock_path, &cli_cfg_aid).expect("confirm cli config_write");
    let (ok, cli_cfg_ok) = run_bin_owo(
        &sock_path,
        &[
            "engine",
            "config",
            "write",
            "--toml",
            new_toml,
            "--output-path",
            "config/engine.toml",
            "--approval-token",
            &cli_cfg_aid,
        ],
    );
    assert!(ok, "confirmed cli config_write failed: {cli_cfg_ok}");
    assert_eq!(cli_cfg_ok["output"]["digest"], cfg_ok["output"]["digest"]);
    assert_eq!(
        cli_cfg_ok["output"]["config"]["sim"]["tick_rate_hz"],
        json!(120)
    );

    shutdown.store(true, Ordering::SeqCst);
    srv_thread.join().expect("join server");
}
