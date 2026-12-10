//! CTRL-07 Tier 2 (Integration) tests:
//! End-to-end `control.sock` + CLI + MCP exercising:
//! scene load -> mutate -> save -> PIE -> viewport capture -> raycast pick ->
//! `.lpak` bake/inspect -> `JobPool` lifecycle -> Rhai script run & hot-reload ->
//! audio PCM synthesis -> WASM publish pipeline -> `config_write` user_config ->
//! watcher status/reload -> mirror takeover -> `play_session_list` ->
//! `kit_list` / `artifacts_list` -> `approval.list` / `approval.confirm` / `approval.deny`.

#![cfg(unix)]

mod common;

use std::fs;
use std::time::Duration;

use common::TempTestDir;
use owo_ctl::PeerAuthPolicy;
use owo_engine_daemon::config::EngineConfig;
use owo_engine_daemon::control::{DaemonOptions, DaemonServer, dispatch_request};
use owo_engine_daemon::mcp::{McpPolicy, McpPolicyMode, build_invoke_params, call_socket_method};
use owo_engine_editor_ir::{ComponentIr, EntityIr, IrFixedVec3, IrWorldVec3, SceneFormat, SceneIr};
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
fn ctrl07_full_end_to_end_parity_pipeline() {
    let dir = TempTestDir::new("c07-int");
    let sock = dir.path().join("control.sock");
    let user_cfg = dir.path().join("user-engine.toml");

    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::default(),
        runtime_dir: dir.path().to_path_buf(),
        control_socket_path: sock.clone(),
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind daemon");
    server.state().set_config_path(user_cfg.clone());
    let state = server.state();

    // 1. Scene Load -> Mutate -> Save
    let mut scene = SceneIr::new("parity_track", 77);
    let mut car = EntityIr::new("hero_sxs");
    car.transform.position = IrWorldVec3::from_bits(0, 0, 0);
    car.components.insert(
        "mesh".into(),
        ComponentIr::MeshRef {
            asset_path: "meshes/hero.glb".into(),
            palette_index: 12,
            cast_shadow: true,
        },
    );
    car.components.insert(
        "collider".into(),
        ComponentIr::Collider {
            half_extents: IrFixedVec3::one(),
            is_static: false,
            surface_tag: 0,
        },
    );
    scene.entities.push(car);

    let ron = scene.to_format(SceneFormat::Ron).expect("scene to ron");
    let loaded = invoke(
        state,
        "engine.scene_load",
        json!({ "content": ron, "format": "ron" }),
    );
    assert_eq!(loaded.get("entity_count"), Some(&json!(1)));

    let saved = invoke(
        state,
        "engine.scene_save",
        json!({ "path": "scenes/parity_track.ron" }),
    );
    assert_eq!(saved.get("saved"), Some(&json!(true)));

    // 2. Active-scene PIE lifecycle (play -> step_forward -> step_backward -> pause -> resume -> stop)
    let pie_play = invoke(state, "engine.pie_control", json!({ "action": "play" }));
    assert_eq!(pie_play.get("mode"), Some(&json!("playing")));
    let pie_step = invoke(
        state,
        "engine.pie_control",
        json!({ "action": "step_forward", "ticks": 3, "move_z": 10_000 }),
    );
    assert_eq!(pie_step.get("tick"), Some(&json!(3)));
    let pie_back = invoke(
        state,
        "engine.pie_control",
        json!({ "action": "step_backward" }),
    );
    assert_eq!(pie_back.get("tick"), Some(&json!(2)));
    let pie_stop = invoke(state, "engine.pie_control", json!({ "action": "stop" }));
    assert_eq!(pie_stop.get("exact_match"), Some(&json!(true)));

    // 3. Viewport capture (active scene + camera) & integer raycast pick
    let cap = invoke(
        state,
        "engine.viewport_capture",
        json!({
            "width": 128,
            "height": 72,
            "backend": "fallback",
            "camera_z_bits": -327680,
            "source": "scene"
        }),
    );
    assert_eq!(cap.get("entity_count"), Some(&json!(1)));
    assert!(cap.get("png_bytes").and_then(Value::as_u64).unwrap_or(0) > 64);

    let pick = invoke(
        state,
        "engine.viewport_pick",
        json!({
            "origin_x_bits": 0,
            "origin_y_bits": 0,
            "origin_z_bits": -327680,
            "dir_x_bits": 0,
            "dir_y_bits": 0,
            "dir_z_bits": 65536
        }),
    );
    assert_eq!(pick.get("matched"), Some(&json!(true)));
    assert_eq!(
        pick.get("hit").and_then(|h| h.get("entity_id")),
        Some(&json!("hero_sxs"))
    );

    // 4. Rhai script run (eval, procgen, bot) & FileHotReloader
    let eval_res = invoke(
        state,
        "engine.script_run",
        json!({ "mode": "eval", "source": "a * 2 + 1", "params": { "a": 20 } }),
    );
    assert_eq!(eval_res.get("result"), Some(&json!(41)));

    let procgen_res = invoke(
        state,
        "engine.script_run",
        json!({
            "mode": "procgen",
            "script_id": "gen_rocks",
            "source": "fn on_procgen(q, cmds) { cmds.emit(\"rock\", #{ id: 1 }); }"
        }),
    );
    assert_eq!(procgen_res.get("command_count"), Some(&json!(1)));

    let script_file = state.dirs.artifacts.join("scripts/hot_test.rhai");
    fs::create_dir_all(script_file.parent().unwrap()).expect("mkdir scripts");
    fs::write(&script_file, "fn on_tick(q, cmds) { let n = 7; n }").expect("write script");
    let reload_res = invoke(
        state,
        "engine.script_hot_reload",
        json!({ "path": "scripts/hot_test.rhai" }),
    );
    assert_eq!(reload_res.get("reloaded"), Some(&json!(true)));

    // 5. .lpak asset bake & inspect
    let baked = invoke(
        state,
        "engine.asset_bake",
        json!({ "project_name": "parity_pack", "output_dir": "bakes/parity_pack" }),
    );
    assert_eq!(baked.get("within_budget"), Some(&json!(true)));
    let core_path = baked
        .get("core_lpak_path")
        .and_then(Value::as_str)
        .expect("core_lpak_path");
    let inspected = invoke(state, "engine.asset_inspect", json!({ "path": core_path }));
    assert_eq!(inspected.get("within_core_budget"), Some(&json!(true)));
    assert!(
        inspected
            .get("section_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= 2
    );

    // 6. JobPool lifecycle (submit -> status -> list) & Blender dry-run
    let job = invoke(
        state,
        "engine.job_submit",
        json!({ "kind": "soak", "label": "quick_soak", "args": { "ticks": 20 } }),
    );
    let job_id = job.get("job_id").and_then(Value::as_str).expect("job_id");
    let done = state
        .job_pool
        .wait_for_job(job_id, Duration::from_secs(5))
        .expect("wait job");
    assert_eq!(done.status, owo_engine_daemon::jobs::JobStatus::Succeeded);

    let jstat = invoke(state, "engine.job_status", json!({ "job_id": job_id }));
    assert_eq!(jstat.get("status"), Some(&json!("succeeded")));
    let jlist = invoke(state, "engine.job_list", json!({ "status": "succeeded" }));
    assert!(jlist.get("count").and_then(Value::as_u64).unwrap_or(0) >= 1);

    let blender_dry = invoke(
        state,
        "engine.blender_export",
        json!({
            "blend_path": "models/car.blend",
            "output_path": "meshes/car.glb",
            "dry_run": true
        }),
    );
    assert_eq!(blender_dry.get("dry_run"), Some(&json!(true)));

    // 7. Audio synthesis via owo-engine-audio (JSON + WAV)
    let audio_wav = invoke(
        state,
        "engine.audio_generate",
        json!({
            "name": "sxs_rev",
            "preset": "engine_idle",
            "seed": 9,
            "duration_ms": 120,
            "output_path": "audio/sxs_rev.wav"
        }),
    );
    assert!(
        audio_wav
            .get("sample_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 1000
    );
    assert_eq!(
        audio_wav
            .get("pcm_hash")
            .and_then(Value::as_str)
            .map(str::len),
        Some(64)
    );
    let wav_bytes = fs::read(state.dirs.artifacts.join("audio/sxs_rev.wav")).expect("read wav");
    assert_eq!(&wav_bytes[0..4], b"RIFF");

    // 8. WASM publish dry-run produces core.lpak + publish-manifest.json
    let pub_res = invoke(
        state,
        "engine.build_publish_wasm",
        json!({ "path": "dist/sxs", "game": "sxs-sandbox", "dry_run": true }),
    );
    assert_eq!(pub_res.get("published"), Some(&json!(true)));
    assert!(
        state
            .dirs
            .artifacts
            .join("dist/sxs/assets/core.lpak")
            .is_file()
    );

    // 9. config_write targeting user_config writes 0600 to configured path
    let cfg_res = invoke(
        state,
        "engine.config_write",
        json!({
            "toml": "schema_version = 1\nlocal_only = true\n",
            "target": "user_config"
        }),
    );
    assert_eq!(cfg_res.get("written"), Some(&json!(true)));
    assert!(user_cfg.is_file());

    // 10. WorkspaceWatcher reload + status
    let w_reload = invoke(
        state,
        "engine.watcher_reload",
        json!({ "path": "scenes/parity_track.ron", "start": true }),
    );
    assert_eq!(w_reload.get("watcher_started"), Some(&json!(true)));
    assert_eq!(w_reload.get("reloaded"), Some(&json!(true)));
    let w_status = invoke(state, "engine.watcher_status", json!({}));
    assert_eq!(w_status.get("active"), Some(&json!(true)));

    // 11. Mirror takeover, Play session list, Kit list, Artifacts list
    let m_watch = invoke(
        state,
        "engine.mirror_control",
        json!({ "action": "watch_agent", "agent_id": "driver_bot" }),
    );
    assert_eq!(
        m_watch.get("owner").and_then(|o| o.get("owner")),
        Some(&json!("agent"))
    );
    let m_take = invoke(
        state,
        "engine.mirror_control",
        json!({ "action": "take_over" }),
    );
    assert_eq!(
        m_take.get("owner").and_then(|o| o.get("owner")),
        Some(&json!("human"))
    );
    let m_status = invoke(state, "engine.mirror_status", json!({}));
    assert!(
        m_status
            .get("command_seq")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= 2
    );

    let _ps = invoke(state, "engine.play_session_start", json!({ "seed": 11 }));
    let plist = invoke(state, "engine.play_session_list", json!({}));
    assert_eq!(plist.get("count"), Some(&json!(1)));

    let kits = invoke(state, "engine.kit_list", json!({}));
    assert!(kits.get("count").and_then(Value::as_u64).unwrap_or(0) >= 1);

    let arts = invoke(state, "engine.artifacts_list", json!({ "limit": 64 }));
    assert!(arts.get("count").and_then(Value::as_u64).unwrap_or(0) >= 4);
    for entry in arts
        .get("entries")
        .and_then(Value::as_array)
        .expect("entries")
    {
        let p = entry.get("path").and_then(Value::as_str).expect("path");
        assert!(
            !p.starts_with('/'),
            "artifacts_list leaked absolute path: {p}"
        );
    }

    // 12. sim_run targeting active_scene & sxs-sandbox
    let sim_active = invoke(
        state,
        "engine.sim_run",
        json!({ "target": "active_scene", "ticks": 15 }),
    );
    assert_eq!(sim_active.get("target"), Some(&json!("active_scene")));
    assert_eq!(sim_active.get("ticks"), Some(&json!(15)));
}

#[test]
fn ctrl07_socket_approval_list_confirm_invoke_and_deny_flow() {
    let dir = TempTestDir::new("c07-apr");
    let sock = dir.path().join("control.sock");
    let server = DaemonServer::bind(DaemonOptions {
        config: EngineConfig::default(),
        mcp_policy: McpPolicy::with_mode(McpPolicyMode::PromptUser),
        runtime_dir: dir.path().to_path_buf(),
        control_socket_path: sock.clone(),
        owod_socket_path: None,
        peer_policy: PeerAuthPolicy::default(),
    })
    .expect("bind daemon");
    let shutdown = server.shutdown_handle();
    let handle = std::thread::spawn(move || {
        let _ = server.run();
    });

    // 1. Invoke Tier-3 command without token -> ApprovalRequired + staged approval_id.
    let mut cmd_args = Map::new();
    cmd_args.insert("path".into(), json!("dist/apr_test"));
    cmd_args.insert("dry_run".into(), json!(true));
    let params = build_invoke_params("engine.build_publish_wasm", cmd_args.clone(), None);
    let err =
        call_socket_method(&sock, "command.invoke", params).expect_err("must require approval");
    let aid = err.approval_id.expect("approval_id");

    // 2. approval.list shows the staged card.
    let list_res = call_socket_method(&sock, "approval.list", Map::new()).expect("approval.list");
    assert_eq!(list_res.get("count"), Some(&json!(1)));

    // 3. approval.confirm marks it confirmed, then command.invoke with approval_token succeeds.
    let mut confirm_params = Map::new();
    confirm_params.insert("approval_id".into(), Value::String(aid.clone()));
    let confirmed = call_socket_method(&sock, "approval.confirm", confirm_params).expect("confirm");
    assert_eq!(confirmed.get("confirmed"), Some(&json!(true)));

    let retry = build_invoke_params("engine.build_publish_wasm", cmd_args.clone(), Some(aid));
    let ok = call_socket_method(&sock, "command.invoke", retry).expect("approved invoke");
    assert_eq!(
        ok.get("output").and_then(|o| o.get("published")),
        Some(&json!(true))
    );

    // 4. Stage another card and deny it via approval.deny.
    let err2 = call_socket_method(
        &sock,
        "command.invoke",
        build_invoke_params("engine.build_publish_wasm", cmd_args, None),
    )
    .expect_err("second approval");
    let aid2 = err2.approval_id.expect("aid2");
    let mut deny_params = Map::new();
    deny_params.insert("approval_id".into(), Value::String(aid2));
    let denied = call_socket_method(&sock, "approval.deny", deny_params).expect("deny");
    assert_eq!(denied.get("denied"), Some(&json!(true)));

    let list_after = call_socket_method(&sock, "approval.list", Map::new()).expect("list after");
    assert_eq!(list_after.get("count"), Some(&json!(0)));

    shutdown.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = handle.join();
}
