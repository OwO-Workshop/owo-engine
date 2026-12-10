//! Deterministic implementations of all 16 CTRL-03 `engine.*` actions across
//! Pillar 5 Tiers 1 (Read-Only), 2 (Workspace Write), and 3 (`prompt-user` Micro-Approval).

mod admin_ops;
mod io_helpers;
mod read_ops;
mod write_ops;

use owo_ctl::{ErrorCode, ErrorObject};
use serde_json::{Map, Value, json};

use crate::control::DaemonState;

use admin_ops::{op_baseline_update, op_build_publish_wasm, op_config_write};
pub(crate) use io_helpers::{
    export_tape_payload, read_bounded_bytes, read_bounded_utf8, req_str, resolve_artifact,
    resolve_scoped_artifact, validate_safe_identifier, write_artifact_bytes,
};
pub(crate) use read_ops::capture_viewport_artifact;
use read_ops::{
    op_entity_inspect, op_level_validate, op_replay_bisect, op_replay_verify, op_scene_query,
    op_sim_run, op_telemetry_summary, op_viewport_capture,
};
use write_ops::{
    op_audio_generate, op_mesh_generate, op_palette_generate, op_scene_mutate, op_tape_record_bot,
};

/// Dispatches an active CTRL-03 `engine.*` command after schema, path, secret, and Pillar 5
/// approval checks have passed.
pub(crate) fn execute_engine_command(
    command: &str,
    args: &Map<String, Value>,
    state: &DaemonState,
    approved_id: Option<&str>,
) -> Result<Map<String, Value>, ErrorObject> {
    match command {
        // Tier 1: Read-Only
        "engine.scene_query" => op_scene_query(args, state),
        "engine.entity_inspect" => op_entity_inspect(args, state),
        "engine.level_validate" => op_level_validate(args, state),
        "engine.sim_run" => op_sim_run(args, state),
        "engine.replay_verify" => op_replay_verify(args, state),
        "engine.replay_bisect" => op_replay_bisect(args, state),
        "engine.viewport_capture" => op_viewport_capture(args, state),
        "engine.telemetry_summary" => op_telemetry_summary(args, state),
        // Tier 2: Workspace Write
        "engine.scene_mutate" => op_scene_mutate(args, state),
        "engine.palette_generate" => op_palette_generate(args, state),
        "engine.mesh_generate" => op_mesh_generate(args, state),
        "engine.audio_generate" => op_audio_generate(args, state),
        "engine.tape_record_bot" => op_tape_record_bot(args, state),
        // Tier 3: prompt-user Micro-Approval Card
        "engine.baseline_update" => op_baseline_update(args, state, approved_id),
        "engine.build_publish_wasm" => op_build_publish_wasm(args, state, approved_id),
        "engine.config_write" => op_config_write(args, state, approved_id),
        // CTRL-04: First-Class Agent Play Surface
        "engine.play_session_start" => crate::play::op_play_session_start(args, state),
        "engine.play_observe" => crate::play::op_play_observe(args, state),
        "engine.play_act" => crate::play::op_play_act(args, state),
        "engine.play_rewind" => crate::play::op_play_rewind(args, state),
        "engine.play_session_list" => crate::play::op_play_session_list(state),
        // CTRL-07: 100% Agent-User Action Parity
        "engine.scene_load" => crate::parity_ops::op_scene_load(args, state),
        "engine.scene_save" => crate::parity_ops::op_scene_save(args, state),
        "engine.script_compile" => crate::parity_ops::op_script_compile(args, state),
        "engine.script_run" => crate::parity_ops::op_script_run(args, state),
        "engine.script_hot_reload" => crate::parity_ops::op_script_hot_reload(args, state),
        "engine.asset_bake" => crate::parity_ops::op_asset_bake(args, state),
        "engine.asset_inspect" => crate::parity_ops::op_asset_inspect(args, state),
        "engine.job_submit" => crate::parity_ops::op_job_submit(args, state),
        "engine.job_status" => crate::parity_ops::op_job_status(args, state),
        "engine.job_list" => crate::parity_ops::op_job_list(args, state),
        "engine.job_cancel" => crate::parity_ops::op_job_cancel(args, state),
        "engine.blender_export" => crate::parity_ops::op_blender_export(args, state),
        "engine.watcher_status" => crate::parity_ops::op_watcher_status(state),
        "engine.watcher_reload" => crate::parity_ops::op_watcher_reload(args, state),
        "engine.pie_control" => crate::parity_ops::op_pie_control(args, state),
        "engine.replay_scrub" => crate::parity_ops::op_replay_scrub(args, state),
        "engine.mirror_status" => crate::parity_ops::op_mirror_status(state),
        "engine.mirror_control" => crate::parity_ops::op_mirror_control(args, state),
        "engine.viewport_pick" => crate::parity_ops::op_viewport_pick(args, state),
        "engine.kit_list" => crate::parity_ops::op_kit_list(),
        "engine.artifacts_list" => crate::parity_ops::op_artifacts_list(args, state),
        "engine.approval_list" => crate::parity_ops::op_approval_list(state),
        "engine.approval_deny" => crate::parity_ops::op_approval_deny(args, state),
        other => Err(ErrorObject::new(
            ErrorCode::MethodNotFound,
            format!("unknown engine command `{other}`"),
        )),
    }
}

/// Builds a compact, secret-free preview object attached to Pillar 5 Micro-Approval Cards.
#[must_use]
pub(crate) fn build_approval_preview(command: &str, args: &Map<String, Value>) -> Value {
    match command {
        "engine.baseline_update" => json!({
            "action": "baseline_update",
            "scene_id": args.get("scene_id").and_then(Value::as_str).unwrap_or(""),
            "source_path": args.get("source_path").and_then(Value::as_str).unwrap_or(""),
            "target_path": args.get("target_path").and_then(Value::as_str).unwrap_or(""),
            "reason": args.get("reason").and_then(Value::as_str).unwrap_or(""),
        }),
        "engine.build_publish_wasm" => json!({
            "action": "build_publish_wasm",
            "game": args.get("game").and_then(Value::as_str).unwrap_or("sxs-sandbox"),
            "path": args.get("path").and_then(Value::as_str).unwrap_or(""),
            "dry_run": args.get("dry_run").and_then(Value::as_bool).unwrap_or(true),
            "workspace_root": args.get("workspace_root").and_then(Value::as_str).unwrap_or(""),
        }),
        "engine.config_write" => json!({
            "action": "config_write",
            "toml_bytes": args.get("toml").and_then(Value::as_str).map_or(0, str::len),
            "target": args.get("target").and_then(Value::as_str).unwrap_or("artifact"),
            "output_path": args.get("output_path").and_then(Value::as_str).unwrap_or("engine.toml"),
        }),
        _ => json!({ "action": command }),
    }
}
