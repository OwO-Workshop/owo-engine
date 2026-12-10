//! CTRL-07 Tier 4 (Fuzz) tests:
//! Fuzz malformed `.ron`/`.toml` scene inputs, adversarial Rhai scripts (infinite loops,
//! deep recursion, floats), path-traversal in asset/bake/config/script paths, and
//! concurrent approval confirm/deny races without panics (`RULE-025`).

#![cfg(unix)]

mod common;

use std::sync::Arc;
use std::thread;

use common::TempTestDir;
use owo_ctl::PeerAuthPolicy;
use owo_engine_daemon::approval::ApprovalStore;
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer, dispatch_request};
use owo_engine_daemon::mcp::McpPolicy;
use serde_json::{Map, Value, json};

fn try_invoke(
    state: &owo_engine_daemon::control::DaemonState,
    cmd: &str,
    args: Value,
) -> Result<Map<String, Value>, owo_ctl::ErrorObject> {
    let mut params = Map::new();
    params.insert("command".into(), Value::String(cmd.to_owned()));
    params.insert("arguments".into(), args);
    dispatch_request("command.invoke", params, state)
}

#[test]
fn ctrl07_fuzz_malformed_scenes_adversarial_rhai_and_path_traversal() {
    let dir = TempTestDir::new("c07-fuzz");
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

    // 1. Malformed .ron / .toml scenes must fail closed without panicking.
    for payload in [
        "",
        "{{{broken",
        "version = \"not_a_number\"",
        "(version: 99999, name: \"x\", entities: [invalid])",
        "sk-ant-api03-secret-token-should-be-rejected",
    ] {
        for fmt in ["ron", "toml"] {
            assert!(
                try_invoke(
                    state,
                    "engine.scene_load",
                    json!({ "content": payload, "format": fmt })
                )
                .is_err()
            );
        }
    }

    // 2. Adversarial Rhai scripts (op-limit DoS, recursion overflow, float literal, eval).
    for bad_script in [
        "loop { }",
        "fn f(n) { f(n + 1) } f(0)",
        "let pi = 3.14159;",
        "eval(\"1 + 1\")",
        "let s = \"a\"; for i in 0..100000 { s += s; }",
    ] {
        assert!(
            try_invoke(
                state,
                "engine.script_run",
                json!({ "mode": "eval", "source": bad_script })
            )
            .is_err(),
            "adversarial script must fail closed: {bad_script}"
        );
    }

    // 3. Path traversal & NUL bytes across scene, script, bake, inspect, blender, config.
    for bad_path in [
        "../escape.ron",
        "scenes/../../etc/passwd",
        "/etc/passwd",
        "bad\0path.ron",
    ] {
        assert!(try_invoke(state, "engine.scene_load", json!({ "path": bad_path })).is_err());
        assert!(try_invoke(state, "engine.scene_save", json!({ "path": bad_path })).is_err());
        assert!(try_invoke(state, "engine.script_compile", json!({ "path": bad_path })).is_err());
        assert!(try_invoke(state, "engine.asset_inspect", json!({ "path": bad_path })).is_err());
        assert!(
            try_invoke(
                state,
                "engine.asset_bake",
                json!({ "output_dir": bad_path })
            )
            .is_err()
        );
        assert!(
            try_invoke(
                state,
                "engine.blender_export",
                json!({ "blend_path": bad_path, "output_path": "meshes/x.glb", "dry_run": true })
            )
            .is_err()
        );
        assert!(
            try_invoke(
                state,
                "engine.config_write",
                json!({ "toml": "schema_version = 1\nlocal_only = true\n", "output_path": bad_path })
            )
            .is_err()
        );
    }

    // 4. Pillar 5 security boundaries: user_config rejects explicit output_path (e.g. ~/.ssh/config),
    // and job_submit subprocess rejects arbitrary build/run subcommands.
    assert!(
        try_invoke(
            state,
            "engine.config_write",
            json!({
                "toml": "schema_version = 1\nlocal_only = true\n",
                "target": "user_config",
                "output_path": "~/.ssh/config"
            })
        )
        .is_err()
    );
    assert!(
        try_invoke(
            state,
            "engine.job_submit",
            json!({
                "kind": "subprocess",
                "binary": "cargo",
                "args": { "argv": ["run"] }
            })
        )
        .is_err()
    );
}

#[test]
fn ctrl07_fuzz_concurrent_approval_confirm_deny_races_never_double_consume() {
    let store = Arc::new(ApprovalStore::new());
    for round in 0..32u32 {
        let mut args = Map::new();
        args.insert("round".into(), json!(round));
        let card = store.stage("engine.config_write", &args, json!({ "round": round }));
        let id_a = card.approval_id.clone();
        let id_b = card.approval_id.clone();
        let id_c = card.approval_id.clone();
        let s_a = Arc::clone(&store);
        let s_b = Arc::clone(&store);
        let s_c = Arc::clone(&store);
        let args_c = args.clone();

        let t1 = thread::spawn(move || s_a.confirm(&id_a));
        let t2 = thread::spawn(move || s_b.deny(&id_b));
        let t3 =
            thread::spawn(move || s_c.verify_and_consume(&id_c, "engine.config_write", &args_c));

        let _ = t1.join().expect("t1");
        let _ = t2.join().expect("t2");
        let consumed = t3.join().expect("t3");

        // After racing confirm/deny/consume, token must never be consumable a second time.
        if consumed.is_ok() {
            assert!(
                store
                    .verify_and_consume(&card.approval_id, "engine.config_write", &args)
                    .is_err()
            );
        }
    }
}
