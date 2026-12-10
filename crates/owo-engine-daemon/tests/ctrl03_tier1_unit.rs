//! Tier 1 (Unit, < 1 s) verification for CTRL-03 (`RULE-030`).
//!
//! Verifies:
//! - All 16 CTRL-03 MCP tools are registered with strict `additionalProperties: false` schemas.
//! - Exact Pillar 5 tier classification (8 Read-Only, 5 Workspace Write, 3 `prompt-user` Privileged).
//! - Default `services.engine` policy is `read-only` and blocks Workspace Write tools fail-closed.
//! - 1:1 `bin/owo engine <group> <verb>` CLI flag parity with every MCP tool schema.
//! - Single-use, command+args-bound `ApprovalStore` rejects forged, unconfirmed, mismatched, and replayed tokens.

#![cfg(unix)]

use std::collections::BTreeSet;

use owo_ctl::{ErrorCode, RiskTier};
use owo_engine_daemon::abilities::{
    ArgType, command_requires_approval, command_risk_tier, engine_ability_manifest,
    engine_tool_specs, find_tool_by_cli, find_tool_by_command, find_tool_by_mcp_name,
    validate_tool_arguments,
};
use owo_engine_daemon::approval::ApprovalStore;
use owo_engine_daemon::cli::{CliParseOutcome, parse_cli_args};
use owo_engine_daemon::mcp::{McpPolicy, McpPolicyMode, authorize_mcp_call, list_mcp_tools};
use serde_json::{Map, Value, json};

const TIER1_READ_ONLY: &[&str] = &[
    "scene_query",
    "entity_inspect",
    "level_validate",
    "sim_run",
    "replay_verify",
    "replay_bisect",
    "viewport_capture",
    "telemetry_summary",
];

const TIER2_WORKSPACE_WRITE: &[&str] = &[
    "scene_mutate",
    "palette_generate",
    "mesh_generate",
    "audio_generate",
    "tape_record_bot",
];

const TIER3_PROMPT_USER: &[&str] = &["baseline_update", "build_publish_wasm", "config_write"];

#[test]
fn pillar5_tier_classification_and_strict_schemas_hold_for_all_16_tools() {
    let manifest = engine_ability_manifest();
    let mcp_tools = list_mcp_tools();

    for action in TIER1_READ_ONLY {
        let cmd = format!("engine.{action}");
        let mcp = format!("owo_engine_{action}");
        let spec = find_tool_by_command(&cmd).expect("tier1 spec registered");
        assert_eq!(spec.mcp_name, mcp);
        assert_eq!(command_risk_tier(&cmd), Some(RiskTier::ReadOnly));
        assert!(!command_requires_approval(&cmd));
        assert!(
            manifest.commands.iter().any(|c| c.name == cmd
                && c.risk_tier == RiskTier::ReadOnly
                && !c.requires_approval)
        );
        assert!(
            mcp_tools.iter().any(|t| t.name == mcp
                && t.risk_tier == RiskTier::ReadOnly
                && !t.requires_approval)
        );
    }

    for action in TIER2_WORKSPACE_WRITE {
        let cmd = format!("engine.{action}");
        let mcp = format!("owo_engine_{action}");
        let spec = find_tool_by_command(&cmd).expect("tier2 spec registered");
        assert_eq!(spec.mcp_name, mcp);
        assert_eq!(command_risk_tier(&cmd), Some(RiskTier::Write));
        assert!(!command_requires_approval(&cmd));
        assert!(
            manifest
                .commands
                .iter()
                .any(|c| c.name == cmd && c.risk_tier == RiskTier::Write && !c.requires_approval)
        );
        assert!(
            mcp_tools
                .iter()
                .any(|t| t.name == mcp && t.risk_tier == RiskTier::Write && !t.requires_approval)
        );
    }

    for action in TIER3_PROMPT_USER {
        let cmd = format!("engine.{action}");
        let mcp = format!("owo_engine_{action}");
        let spec = find_tool_by_command(&cmd).expect("tier3 spec registered");
        assert_eq!(spec.mcp_name, mcp);
        assert_eq!(command_risk_tier(&cmd), Some(RiskTier::Privileged));
        assert!(command_requires_approval(&cmd));
        assert!(
            manifest.commands.iter().any(|c| c.name == cmd
                && c.risk_tier == RiskTier::Privileged
                && c.requires_approval)
        );
        assert!(
            mcp_tools.iter().any(|t| t.name == mcp
                && t.risk_tier == RiskTier::Privileged
                && t.requires_approval)
        );
    }

    // Every registered tool schema must be a strict object (`additionalProperties: false`).
    for spec in engine_tool_specs() {
        let schema = spec.input_schema();
        assert_eq!(schema.get("type").and_then(Value::as_str), Some("object"));
        assert_eq!(
            schema.get("additionalProperties").and_then(Value::as_bool),
            Some(false),
            "tool `{}` must reject unknown fields",
            spec.command
        );

        let mut extra = Map::new();
        extra.insert("unexpected_extra_field".into(), json!(true));
        assert!(
            validate_tool_arguments(spec, &extra, false).is_err(),
            "tool `{}` must reject extra field",
            spec.command
        );
    }
}

#[test]
fn mcp_policy_defaults_to_read_only_and_enforces_pillar5_boundaries() {
    let default_policy = McpPolicy::default();
    assert_eq!(default_policy.mode, McpPolicyMode::ReadOnly);
    assert!(!default_policy.allow_unapproved_writes);

    // Read-Only tools are allowed under default policy.
    for action in TIER1_READ_ONLY {
        let mcp = format!("owo_engine_{action}");
        assert!(authorize_mcp_call(&default_policy, &mcp).is_ok());
    }

    // Workspace Write and Privileged Tier-3 tools are both blocked under default read-only policy.
    for action in TIER2_WORKSPACE_WRITE.iter().chain(TIER3_PROMPT_USER.iter()) {
        let mcp = format!("owo_engine_{action}");
        let err = authorize_mcp_call(&default_policy, &mcp)
            .expect_err("non-read-only tool must be blocked in read-only mode");
        assert_eq!(err.code, ErrorCode::Unauthorized);
    }

    // Workspace Write policy unlocks Tier-2 tools and allows Tier-3 to reach the Micro-Approval gate.
    let write_policy = McpPolicy::workspace_write();
    for action in TIER2_WORKSPACE_WRITE.iter().chain(TIER3_PROMPT_USER.iter()) {
        let mcp = format!("owo_engine_{action}");
        assert!(authorize_mcp_call(&write_policy, &mcp).is_ok());
    }

    // Unknown tool fails closed with MethodNotFound.
    let unknown = authorize_mcp_call(&write_policy, "owo_engine_nonexistent")
        .expect_err("unknown tool must fail");
    assert_eq!(unknown.code, ErrorCode::MethodNotFound);
}

#[test]
fn cli_flag_parity_matches_mcp_specs_one_to_one() {
    let mut seen_cli = BTreeSet::new();
    let mut seen_mcp = BTreeSet::new();

    for spec in engine_tool_specs() {
        assert!(
            seen_mcp.insert(spec.mcp_name),
            "duplicate MCP name {}",
            spec.mcp_name
        );
        let cli_key = (spec.cli_group, spec.cli_verb);
        assert!(seen_cli.insert(cli_key), "duplicate CLI route {cli_key:?}");

        let verb_opt = if spec.cli_verb.is_empty() {
            None
        } else {
            Some(spec.cli_verb)
        };
        assert_eq!(find_tool_by_cli(spec.cli_group, verb_opt), Some(spec));
        assert_eq!(find_tool_by_mcp_name(spec.mcp_name), Some(spec));

        // Build a synthetic valid CLI invocation containing every flag defined in `spec.args`.
        let mut argv = vec!["engine".to_owned(), spec.cli_group.to_owned()];
        if !spec.cli_verb.is_empty() {
            argv.push(spec.cli_verb.to_owned());
        }
        let mut seen_flags = BTreeSet::new();
        for arg in spec.args {
            assert!(
                seen_flags.insert(arg.cli_flag),
                "duplicate CLI flag --{} on {}",
                arg.cli_flag,
                spec.command
            );
            argv.push(format!("--{}", arg.cli_flag));
            match arg.arg_type {
                ArgType::String { min_len, .. } => {
                    let sample = if let Some(allowed) = arg.allowed_values {
                        allowed[0].to_owned()
                    } else if min_len == 64 {
                        "0".repeat(64)
                    } else if min_len >= 8 {
                        "abcdefgh".to_owned()
                    } else {
                        "sample".to_owned()
                    };
                    argv.push(sample);
                }
                ArgType::Uint { min, .. } => argv.push(min.to_string()),
                ArgType::Int { min, .. } => argv.push(min.to_string()),
                ArgType::Bool => argv.push("true".to_owned()),
                ArgType::JsonObject => {
                    argv.push(r#"{"op":"set_scene_meta","name":"demo"}"#.to_owned())
                }
            }
        }

        let parsed = parse_cli_args(&argv).unwrap_or_else(|e| {
            panic!("failed to parse parity CLI args for {}: {e}", spec.command)
        });
        let CliParseOutcome::Invoke(inv) = parsed else {
            panic!("expected Invoke for {}", spec.command);
        };
        assert_eq!(inv.spec.command, spec.command);
        for arg in spec.args {
            assert!(
                inv.arguments.contains_key(arg.key),
                "CLI flag --{} did not populate JSON key `{}` for {}",
                arg.cli_flag,
                arg.key,
                spec.command
            );
        }

        // Verify `--help` works for every action.
        let mut help_argv = vec!["engine".to_owned(), spec.cli_group.to_owned()];
        if !spec.cli_verb.is_empty() {
            help_argv.push(spec.cli_verb.to_owned());
        }
        help_argv.push("--help".to_owned());
        let help = parse_cli_args(&help_argv).expect("action --help");
        assert!(matches!(help, CliParseOutcome::Help(text) if text.contains(spec.mcp_name)));
    }

    // `--help` as a flag value must bind to the flag rather than triggering help output.
    let help_val = parse_cli_args(&[
        "engine".into(),
        "baseline".into(),
        "update".into(),
        "--scene-id".into(),
        "canyon".into(),
        "--source-path".into(),
        "captures/a.png".into(),
        "--reason".into(),
        "--help".into(),
    ])
    .expect("--help as flag value must parse");
    let CliParseOutcome::Invoke(inv) = help_val else {
        panic!("expected Invoke when --help is a flag value");
    };
    assert_eq!(inv.arguments.get("reason"), Some(&json!("--help")));

    // Unknown group `--help` must fail closed instead of printing empty group help.
    assert!(parse_cli_args(&["engine".into(), "bogus".into(), "--help".into()]).is_err());
}

#[test]
fn approval_store_enforces_confirmation_binding_and_single_use() {
    let store = ApprovalStore::new();
    let mut args = Map::new();
    args.insert("path".into(), json!("dist/sxs"));

    let card = store.stage("engine.build_publish_wasm", &args, json!({"dry_run": true}));
    assert!(!card.confirmed);

    // Unconfirmed token fails closed with ApprovalRequired.
    let err = store
        .verify_and_consume(&card.approval_id, "engine.build_publish_wasm", &args)
        .expect_err("unconfirmed token must fail");
    assert_eq!(err.code, ErrorCode::ApprovalRequired);

    // Forged token fails closed with Unauthorized.
    let forged = store
        .verify_and_consume(
            "apr_0123456789abcdef0123456789abcdef",
            "engine.build_publish_wasm",
            &args,
        )
        .expect_err("forged token must fail");
    assert_eq!(forged.code, ErrorCode::Unauthorized);

    // Confirm the card.
    let confirmed = store.confirm(&card.approval_id).expect("confirm card");
    assert!(confirmed.confirmed);

    // Wrong command with confirmed token fails closed with Unauthorized.
    let wrong_cmd = store
        .verify_and_consume(&card.approval_id, "engine.config_write", &args)
        .expect_err("cross-command token must fail");
    assert_eq!(wrong_cmd.code, ErrorCode::Unauthorized);

    // Mutated arguments with confirmed token fails closed with Unauthorized.
    let mut mutated_args = args.clone();
    mutated_args.insert("path".into(), json!("dist/other"));
    let wrong_args = store
        .verify_and_consume(
            &card.approval_id,
            "engine.build_publish_wasm",
            &mutated_args,
        )
        .expect_err("mutated args token must fail");
    assert_eq!(wrong_args.code, ErrorCode::Unauthorized);

    // Matching command + args succeeds once.
    let ok = store
        .verify_and_consume(&card.approval_id, "engine.build_publish_wasm", &args)
        .expect("valid confirmed token succeeds");
    assert_eq!(ok.approval_id, card.approval_id);

    // Replaying the consumed token fails closed with Unauthorized.
    let replay = store
        .verify_and_consume(&card.approval_id, "engine.build_publish_wasm", &args)
        .expect_err("replayed token must fail");
    assert_eq!(replay.code, ErrorCode::Unauthorized);
}
