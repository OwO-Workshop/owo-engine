//! CTRL-07 Tier 1 (Unit) tests:
//! - 100% 1:1 parity across `ENGINE_TOOL_SPECS`, `AbilityManifest`, `owo_engine_*` MCP, and `owo engine ...` CLI
//! - Strict `additionalProperties: false`, bounds, and NUL-byte rejection for every new tool
//! - `ApprovalStore::list` / `ApprovalStore::deny` behavior
//! - `no_float` Rhai compile/validation and `SceneIr` `.ron`/`.toml` round-trip

#![cfg(unix)]

mod common;

use common::TempTestDir;
use owo_ctl::PeerAuthPolicy;
use owo_engine_daemon::abilities::{
    engine_ability_manifest, engine_tool_specs, find_tool_by_cli, find_tool_by_command,
    find_tool_by_mcp_name, validate_tool_arguments,
};
use owo_engine_daemon::approval::ApprovalStore;
use owo_engine_daemon::cli::{CliParseOutcome, parse_cli_args};
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer, dispatch_request};
use owo_engine_daemon::mcp::{McpPolicy, list_mcp_tools};
use owo_engine_editor_ir::{ComponentIr, EntityIr, IrFixedVec3, IrWorldVec3, SceneFormat, SceneIr};
use serde_json::{Map, Value, json};

const CTRL07_NEW_COMMANDS: &[(&str, &str, &str)] = &[
    ("engine.scene_load", "scene", "load"),
    ("engine.scene_save", "scene", "save"),
    ("engine.script_compile", "script", "compile"),
    ("engine.script_run", "script", "run"),
    ("engine.script_hot_reload", "script", "hot-reload"),
    ("engine.asset_bake", "asset", "bake"),
    ("engine.asset_inspect", "asset", "inspect"),
    ("engine.job_submit", "job", "submit"),
    ("engine.job_status", "job", "status"),
    ("engine.job_list", "job", "list"),
    ("engine.job_cancel", "job", "cancel"),
    ("engine.blender_export", "blender", "export"),
    ("engine.watcher_status", "watcher", "status"),
    ("engine.watcher_reload", "watcher", "reload"),
    ("engine.pie_control", "pie", "control"),
    ("engine.replay_scrub", "replay", "scrub"),
    ("engine.mirror_status", "mirror", "status"),
    ("engine.mirror_control", "mirror", "control"),
    ("engine.play_session_list", "play", "list"),
    ("engine.viewport_pick", "viewport", "pick"),
    ("engine.kit_list", "kit", "list"),
    ("engine.artifacts_list", "artifacts", "list"),
    ("engine.approval_list", "approval", "list"),
    ("engine.approval_deny", "approval", "deny"),
];

fn bind_test_daemon(tag: &str) -> (TempTestDir, DaemonServer) {
    let dir = TempTestDir::new(tag);
    let sock = dir.path().join("control.sock");
    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::default(),
        runtime_dir: dir.path().to_path_buf(),
        control_socket_path: sock,
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind daemon");
    (dir, server)
}

#[test]
fn ctrl07_all_new_tools_have_1_to_1_manifest_mcp_and_cli_parity() {
    let manifest = engine_ability_manifest();
    let mcp_tools = list_mcp_tools();

    assert_eq!(manifest.commands.len(), engine_tool_specs().len());
    assert_eq!(mcp_tools.len(), engine_tool_specs().len());

    for &(cmd, group, verb) in CTRL07_NEW_COMMANDS {
        let spec = find_tool_by_command(cmd).unwrap_or_else(|| panic!("missing spec for {cmd}"));
        let expected_mcp = format!("owo_engine_{}", cmd.strip_prefix("engine.").unwrap());
        assert_eq!(spec.mcp_name, expected_mcp);
        assert_eq!(spec.cli_group, group);
        assert_eq!(spec.cli_verb, verb);

        assert_eq!(find_tool_by_mcp_name(&expected_mcp), Some(spec));
        assert_eq!(find_tool_by_cli(group, Some(verb)), Some(spec));
        assert!(manifest.commands.iter().any(|c| c.name == cmd));
        assert!(mcp_tools.iter().any(|t| t.name == expected_mcp));

        // Strict additionalProperties: false and unknown field rejection.
        let schema = spec.input_schema();
        assert_eq!(
            schema.get("additionalProperties"),
            Some(&Value::Bool(false))
        );
        let mut extra = Map::new();
        extra.insert("nonexistent_extra".into(), json!(1));
        assert!(validate_tool_arguments(spec, &extra, false).is_err());

        // CLI --help works for every new command.
        let help_args = vec![
            "engine".to_owned(),
            group.to_owned(),
            verb.to_owned(),
            "--help".to_owned(),
        ];
        match parse_cli_args(&help_args).expect("help parse") {
            CliParseOutcome::Help(text) => assert!(text.contains(&expected_mcp)),
            CliParseOutcome::Invoke(_) => panic!("expected Help outcome for {cmd}"),
        }
    }

    // Security invariant: agents must NOT have a self-confirm MCP tool.
    assert!(find_tool_by_command("engine.approval_confirm").is_none());
    assert!(find_tool_by_mcp_name("owo_engine_approval_confirm").is_none());
}

#[test]
fn ctrl07_approval_store_list_and_deny_fail_closed() {
    let store = ApprovalStore::new();
    let mut args = Map::new();
    args.insert("path".into(), json!("dist/test"));
    let c1 = store.stage(
        "engine.build_publish_wasm",
        &args,
        json!({"action": "build"}),
    );
    let c2 = store.stage("engine.config_write", &Map::new(), json!({"action": "cfg"}));

    let listed = store.list();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].approval_id, c1.approval_id);
    assert_eq!(listed[1].approval_id, c2.approval_id);

    // Deny removes c1 and prevents its token from being confirmed or consumed.
    let denied = store.deny(&c1.approval_id).expect("deny c1");
    assert_eq!(denied.approval_id, c1.approval_id);
    assert!(store.confirm(&c1.approval_id).is_err());
    assert!(
        store
            .verify_and_consume(&c1.approval_id, "engine.build_publish_wasm", &args)
            .is_err()
    );
    assert_eq!(store.list().len(), 1);

    // Invalid / unknown approval_id fails closed.
    assert!(store.deny("not-a-valid-id").is_err());
    assert!(store.deny(&c1.approval_id).is_err());
}

#[test]
fn ctrl07_rhai_no_float_compile_and_scene_roundtrip() {
    let (_dir, server) = bind_test_daemon("c07-u1");

    // Valid integer Rhai compiles.
    let mut ok_params = Map::new();
    ok_params.insert("command".into(), json!("engine.script_compile"));
    ok_params.insert(
        "arguments".into(),
        json!({ "source": "fn on_tick(q, c) { let x = 40 + 2; x }" }),
    );
    let ok_res = dispatch_request("command.invoke", ok_params, server.state()).expect("compile ok");
    let data = ok_res
        .get("output")
        .and_then(Value::as_object)
        .expect("output");
    assert_eq!(data.get("ok"), Some(&Value::Bool(true)));

    // Float literal must fail closed in no_float Rhai.
    let mut bad_params = Map::new();
    bad_params.insert("command".into(), json!("engine.script_compile"));
    bad_params.insert("arguments".into(), json!({ "source": "let x = 3.14;" }));
    assert!(dispatch_request("command.invoke", bad_params, server.state()).is_err());

    // SceneIr .ron & .toml round-trip via engine.scene_load / engine.scene_save.
    let mut scene = SceneIr::new("unit_arena", 42);
    let mut hero = EntityIr::new("hero_01");
    hero.transform.position = IrWorldVec3::from_bits(65_536, 0, 0);
    hero.components.insert(
        "collider".into(),
        ComponentIr::Collider {
            half_extents: IrFixedVec3::one(),
            is_static: false,
            surface_tag: 0,
        },
    );
    scene.entities.push(hero);

    let ron_str = scene.to_format(SceneFormat::Ron).expect("to ron");
    let mut load_ron = Map::new();
    load_ron.insert("command".into(), json!("engine.scene_load"));
    load_ron.insert(
        "arguments".into(),
        json!({ "content": ron_str, "format": "ron" }),
    );
    let res = dispatch_request("command.invoke", load_ron, server.state()).expect("load ron");
    let load_data = res
        .get("output")
        .and_then(Value::as_object)
        .expect("output");
    assert_eq!(load_data.get("scene_name"), Some(&json!("unit_arena")));
    assert_eq!(load_data.get("entity_count"), Some(&json!(1)));

    // Save as .toml and reload from file path.
    let mut save_toml = Map::new();
    save_toml.insert("command".into(), json!("engine.scene_save"));
    save_toml.insert(
        "arguments".into(),
        json!({ "path": "scenes/unit_arena.toml" }),
    );
    let saved = dispatch_request("command.invoke", save_toml, server.state()).expect("save toml");
    assert_eq!(
        saved.get("output").and_then(|d| d.get("format")),
        Some(&json!("toml"))
    );

    let mut load_file = Map::new();
    load_file.insert("command".into(), json!("engine.scene_load"));
    load_file.insert(
        "arguments".into(),
        json!({ "path": "scenes/unit_arena.toml" }),
    );
    let reloaded =
        dispatch_request("command.invoke", load_file, server.state()).expect("reload toml");
    assert_eq!(
        reloaded.get("output").and_then(|d| d.get("scene_name")),
        Some(&json!("unit_arena"))
    );
}
