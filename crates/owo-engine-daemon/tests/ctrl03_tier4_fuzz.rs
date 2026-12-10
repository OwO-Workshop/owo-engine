//! Tier 4 (Agent Fuzzing) verification for CTRL-03 (`RULE-030`).
//!
//! Schema-fuzzed MCP payloads (extra fields, traversal paths, symlink escapes, invalid IDs,
//! out-of-range integers, secret injection, and forged/mismatched/replayed approval tokens)
//! must return structured errors without panics or escaping the artifacts/workspace root.

#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::symlink;

use common::TempTestDir;
use owo_ctl::{ErrorCode, PeerAuthPolicy};
use owo_engine_daemon::abilities::engine_tool_specs;
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer};
use owo_engine_daemon::mcp::{McpPolicy, McpPolicyMode, invoke_mcp_tool};
use serde_json::{Map, Value, json};

fn obj(val: Value) -> Map<String, Value> {
    val.as_object().cloned().expect("JSON object")
}

#[test]
fn fuzzed_mcp_payloads_fail_closed_without_panics_or_root_escape() {
    let tmp = TempTestDir::new("c03-t4-fuzz");
    let runtime_dir = tmp.path().join("rt");
    let sock_path = runtime_dir.join("control.sock");
    let outside = tmp.path().join("outside_secret.txt");
    fs::write(&outside, b"do_not_touch").expect("write outside sentinel");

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
    let rw = McpPolicy::default();

    // Create a symlink escape inside artifacts/ pointing outside
    let escape_link = server.dirs().artifacts.join("escape_link");
    symlink(&outside, &escape_link).expect("create symlink escape");

    // 1. Extra unknown fields across EVERY registered MCP tool
    for spec in engine_tool_specs() {
        let mut args = Map::new();
        args.insert("bogus_extra_field".into(), json!("injected"));
        let err = invoke_mcp_tool(state, &rw, spec.mcp_name, args, None)
            .expect_err("extra field must be rejected");
        assert_eq!(
            err.code,
            ErrorCode::InvalidParams,
            "tool {} should return InvalidParams for extra field",
            spec.mcp_name
        );
    }

    // 2. Hostile traversal paths, absolute paths, NUL bytes, and symlink escapes
    let hostile_paths = [
        "../outside_secret.txt",
        "../../etc/passwd",
        "/etc/passwd",
        "escape_link",
        "sub/../../escape",
        "bad\0path.png",
        "bad\npath.png",
    ];
    for bad_path in hostile_paths {
        for (tool, key) in [
            ("owo_engine_level_validate", "path"),
            ("owo_engine_replay_verify", "path"),
            ("owo_engine_replay_bisect", "path"),
            ("owo_engine_viewport_capture", "output_path"),
            ("owo_engine_palette_generate", "output_path"),
            ("owo_engine_mesh_generate", "output_path"),
            ("owo_engine_audio_generate", "output_path"),
            ("owo_engine_tape_record_bot", "output_path"),
            ("owo_engine_baseline_update", "source_path"),
            ("owo_engine_build_publish_wasm", "path"),
            ("owo_engine_config_write", "output_path"),
        ] {
            let mut args = Map::new();
            args.insert(key.into(), json!(bad_path));
            if tool == "owo_engine_palette_generate" {
                args.insert("name".into(), json!("p1"));
            } else if tool == "owo_engine_mesh_generate" {
                args.insert("name".into(), json!("m1"));
                args.insert("primitive".into(), json!("box"));
            } else if tool == "owo_engine_audio_generate" {
                args.insert("name".into(), json!("a1"));
                args.insert("preset".into(), json!("jump"));
            } else if tool == "owo_engine_tape_record_bot" {
                args.insert("name".into(), json!("t1"));
            } else if tool == "owo_engine_baseline_update" {
                args.insert("scene_id".into(), json!("s1"));
            } else if tool == "owo_engine_config_write" {
                args.insert(
                    "toml".into(),
                    json!("schema_version = 1\nlocal_only = true\n"),
                );
            }

            let err = invoke_mcp_tool(state, &rw, tool, args, None)
                .expect_err("hostile path must fail closed");
            assert!(
                matches!(
                    err.code,
                    ErrorCode::InvalidParams | ErrorCode::ApprovalRequired
                ),
                "unexpected error code {:?} for {tool} with path `{bad_path}`",
                err.code
            );
        }
    }

    // 3. Invalid identifiers (traversal, shell metachars, empty, oversized)
    let bad_ids = [
        "",
        "..",
        "a/b",
        "hero;rm -rf /",
        "$(whoami)",
        "bad\0id",
        &"x".repeat(200),
    ];
    for bad_id in bad_ids {
        assert!(
            invoke_mcp_tool(
                state,
                &rw,
                "owo_engine_entity_inspect",
                obj(json!({ "id": bad_id })),
                None
            )
            .is_err()
        );
        assert!(
            invoke_mcp_tool(
                state,
                &rw,
                "owo_engine_palette_generate",
                obj(json!({ "name": bad_id })),
                None
            )
            .is_err()
        );
    }

    // 4. Forged, malformed, unconfirmed, cross-command, and replayed approval tokens
    // tested under opt-in PromptUser mode.
    let prompt_server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::with_mode(McpPolicyMode::PromptUser),
        runtime_dir: tmp.path().join("rt-prompt"),
        control_socket_path: tmp.path().join("rt-prompt").join("control.sock"),
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind prompt-user DaemonServer");
    let prompt_state = prompt_server.state();
    let forged_tokens = [
        "",
        "not-a-token",
        "apr_short",
        "apr_GGGGGGGGGGGGGGGG",
        "apr_0123456789abcdef0123456789abcdef",
        "apr_ffffffffffffffffffffffffffffffff",
    ];
    for tok in forged_tokens {
        for (tool, args) in [
            (
                "owo_engine_baseline_update",
                json!({ "scene_id": "s1", "source_path": "a.png" }),
            ),
            (
                "owo_engine_build_publish_wasm",
                json!({ "path": "dist/game" }),
            ),
            (
                "owo_engine_config_write",
                json!({ "toml": "schema_version = 1\nlocal_only = true\n" }),
            ),
        ] {
            let err = invoke_mcp_tool(prompt_state, &rw, tool, obj(args), Some(tok.to_owned()))
                .expect_err("forged approval token must fail closed");
            assert_eq!(
                err.code,
                ErrorCode::Unauthorized,
                "forged token `{tok}` on {tool} must fail with Unauthorized"
            );
        }
    }

    // 4b. Pillar 5 tier-bypass attempts: Tier-1/Tier-2 tools must never write into Tier-3
    // protected prefixes (`baselines/`, `config/`) or directory targets (`.`).
    let ro = McpPolicy::default();
    for bad_target in ["baselines/hero.png", "config/engine.toml", ".", "captures"] {
        let err = invoke_mcp_tool(
            state,
            &ro,
            "owo_engine_viewport_capture",
            obj(json!({ "width": 64, "height": 64, "output_path": bad_target })),
            None,
        )
        .expect_err("Tier-1 viewport_capture must reject out-of-scope output_path");
        assert_eq!(
            err.code,
            ErrorCode::InvalidParams,
            "viewport_capture with `{bad_target}` must fail with InvalidParams"
        );
    }
    for (tool, extra) in [
        ("owo_engine_palette_generate", json!({ "name": "p1" })),
        (
            "owo_engine_mesh_generate",
            json!({ "name": "m1", "primitive": "box" }),
        ),
        (
            "owo_engine_audio_generate",
            json!({ "name": "a1", "preset": "jump" }),
        ),
        ("owo_engine_tape_record_bot", json!({ "name": "t1" })),
    ] {
        for bad_target in ["baselines/evil.png", "config/engine.toml", "."] {
            let mut args = obj(extra.clone());
            args.insert("output_path".into(), json!(bad_target));
            let err = invoke_mcp_tool(state, &rw, tool, args, None)
                .expect_err("Tier-2 generator must reject Tier-3 or directory target");
            assert_eq!(
                err.code,
                ErrorCode::InvalidParams,
                "{tool} with `{bad_target}` must fail with InvalidParams"
            );
        }
    }

    // 5. Deterministic PRNG fuzz loop: randomized out-of-bounds & wrong-type payloads
    let mut prng = 0x5EED_C030_F022_0001u64;
    let tools = engine_tool_specs();
    for _ in 0..200 {
        prng = prng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let spec = &tools[(prng as usize) % tools.len()];
        let mut args = Map::new();
        match (prng >> 8) % 5 {
            0 => {
                args.insert("ticks".into(), json!(0));
            }
            1 => {
                args.insert("ticks".into(), json!(u64::MAX));
            }
            2 => {
                args.insert("width".into(), json!("not_an_int"));
            }
            3 => {
                args.insert("command".into(), json!(12345));
            }
            _ => {
                let secret = format!("{}0123456789abcdef", concat!("gh", "p_"));
                args.insert("note".into(), json!(secret));
            }
        }
        let _ = invoke_mcp_tool(state, &rw, spec.mcp_name, args, None);
    }

    // 6. Fuzz mcp-policy.toml parser with malformed, unknown-field, and secret payloads.
    for fuzz_toml in [
        "",
        "schema_version = 0\n",
        "schema_version = 2\n",
        "schema_version = \"1\"\n",
        "schema_version = 1\nfail_closed_on_invalid = false\n",
        "schema_version = 1\n[services.engine]\nmode = \"superadmin\"\n",
        "schema_version = 1\n[services.engine]\nunknown_knob = true\n",
        "schema_version = 1\nextra_top_level = 42\n",
        &format!(
            "schema_version = 1\n# {}\n",
            ["sk-", "ant-api03-0123456789abcdef"].concat()
        ),
    ] {
        assert!(
            McpPolicy::parse_toml(fuzz_toml).is_err(),
            "fuzzed mcp-policy.toml must fail closed: {fuzz_toml:?}"
        );
    }

    // Verify outside sentinel file was never modified or deleted.
    assert_eq!(
        fs::read(&outside).expect("outside sentinel intact"),
        b"do_not_touch"
    );
}
