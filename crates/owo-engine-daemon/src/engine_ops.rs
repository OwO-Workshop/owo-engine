//! Deterministic implementations of all 16 CTRL-03 `engine.*` actions across
//! Pillar 5 Tiers 1 (Read-Only), 2 (Workspace Write), and 3 (`prompt-user` Micro-Approval).

use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_asset::DEFAULT_MAX_PROP_TRIS;
use owo_engine_editor_ir::{
    ComponentIr, EditorCommand, SceneFormat, SceneIr, ValidationContext, level_validate,
};
use owo_engine_math::{FxQuat, WorldVec3};
use owo_engine_render::{
    CameraState, CoreRenderer, DirectionalLight, HeadlessBackend, RendererConfig, RgbaImage,
    SceneFrame, viewport_capture,
};
use owo_engine_sim::{
    BisectOutcome, CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ,
    CoreParityInput, CoreParityWorld, Tape, ceil_log2, decode_tape_fragment, hex_decode_32,
    hex_encode_32, record_core_parity_tape, replay_bisect, verify_core_parity_tape,
};
use serde_json::{Map, Value, json};

use crate::config::EngineConfig;
use crate::control::DaemonState;
use crate::limits::{MAX_CONFIG_BYTES, bytes_digest_hex, lock_unpoisoned};
use crate::paths::DataPlaneDirs;

const DEFAULT_SIM_TICKS: u64 = 600;
const MAX_TAPE_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ASSET_FILE_BYTES: usize = 8 * 1024 * 1024;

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
        "engine.sim_run" => op_sim_run(args),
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
        }),
        "engine.config_write" => json!({
            "action": "config_write",
            "toml_bytes": args.get("toml").and_then(Value::as_str).map_or(0, str::len),
            "output_path": args.get("output_path").and_then(Value::as_str).unwrap_or("engine.toml"),
        }),
        _ => json!({ "action": command }),
    }
}

// ---------------------------------------------------------------------------
// Tier 1: Read-Only
// ---------------------------------------------------------------------------

fn op_scene_query(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let filter_name = args.get("filter_name").and_then(Value::as_str);
    let component = args.get("component").and_then(Value::as_str);
    let enabled_only = args
        .get("enabled_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(usize::MAX, |v| usize::try_from(v).unwrap_or(usize::MAX));

    let bus = lock_unpoisoned(&state.editor_bus);
    let scene = bus.scene();
    let mut matched = Vec::new();

    for entity in &scene.entities {
        if enabled_only && !entity.enabled {
            continue;
        }
        if let Some(substr) = filter_name
            && !entity.id.contains(substr)
        {
            continue;
        }
        if let Some(kind) = component
            && !entity
                .components
                .values()
                .any(|c| component_kind(c) == kind)
        {
            continue;
        }
        if matched.len() >= limit {
            break;
        }
        let comp_keys: Vec<Value> = entity
            .components
            .keys()
            .map(|k| Value::String(k.clone()))
            .collect();
        matched.push(json!({
            "id": entity.id,
            "enabled": entity.enabled,
            "components": comp_keys,
        }));
    }

    let mut out = Map::new();
    out.insert("scene_name".into(), Value::String(scene.name.clone()));
    out.insert("world_seed".into(), Value::from(scene.world_seed));
    out.insert("revision".into(), Value::from(bus.undo_len() as u64));
    out.insert(
        "total_entities".into(),
        Value::from(scene.entities.len() as u64),
    );
    out.insert("entity_count".into(), Value::from(matched.len() as u64));
    out.insert("entities".into(), Value::Array(matched));
    Ok(out)
}

fn component_kind(comp: &ComponentIr) -> &'static str {
    match comp {
        ComponentIr::MeshRef { .. } => "mesh",
        ComponentIr::ScriptRef { .. } => "script",
        ComponentIr::Collider { .. } => "collider",
        ComponentIr::Trigger { .. } => "trigger",
        ComponentIr::Tag { .. } => "tag",
    }
}

fn op_entity_inspect(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let id = req_str(args, "id")?;
    validate_safe_identifier(id, "id")?;

    let bus = lock_unpoisoned(&state.editor_bus);
    let Some(entity) = bus.scene().entities.iter().find(|e| e.id == id) else {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("entity `{id}` not found in active scene"),
        ));
    };

    let entity_json = serde_json::to_value(entity)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("revision".into(), Value::from(bus.undo_len() as u64));
    out.insert("entity".into(), entity_json);
    Ok(out)
}

fn op_level_validate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let scene = if let Some(rel) = args.get("path").and_then(Value::as_str) {
        let resolved = resolve_artifact(&state.dirs, rel)?;
        let raw = read_bounded_utf8(&resolved, MAX_CONFIG_BYTES)?;
        let format = if rel.ends_with(".toml") {
            SceneFormat::Toml
        } else {
            SceneFormat::Ron
        };
        SceneIr::from_format(&raw, format).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("failed to parse Scene IR `{rel}`: {err}"),
            )
        })?
    } else {
        lock_unpoisoned(&state.editor_bus).scene().clone()
    };

    let mut ctx = ValidationContext::default();
    if let Some(max_coord) = args.get("max_local_coord").and_then(Value::as_u64) {
        ctx.max_local_coord = i32::try_from(max_coord).unwrap_or(ctx.max_local_coord);
    }

    let report = level_validate(&scene, &ctx);
    let diag_val = serde_json::to_value(&report.diagnostics)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(report.ok));
    out.insert("scene_name".into(), Value::String(scene.name));
    out.insert(
        "diagnostic_count".into(),
        Value::from(report.diagnostics.len() as u64),
    );
    out.insert("diagnostics".into(), diag_val);
    Ok(out)
}

fn op_sim_run(args: &Map<String, Value>) -> Result<Map<String, Value>, ErrorObject> {
    let seed = args
        .get("seed")
        .and_then(Value::as_u64)
        .unwrap_or(CORE_PARITY_SEED);
    let ticks = args
        .get("ticks")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_SIM_TICKS);
    let tick_rate_hz = args
        .get("tick_rate_hz")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .unwrap_or(CORE_PARITY_TICK_RATE_HZ);
    let map_hash = match args.get("map_hash").and_then(Value::as_str) {
        Some(hex) => hex_decode_32(hex).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid map_hash hex: {err}"),
            )
        })?,
        None => CORE_PARITY_MAP_HASH,
    };

    let tape = record_core_parity_tape(seed, map_hash, tick_rate_hz, ticks).map_err(|err| {
        ErrorObject::new(ErrorCode::InternalError, format!("sim_run failed: {err}"))
    })?;
    let report = verify_core_parity_tape(&tape).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("sim_run verify failed: {err}"),
        )
    })?;
    let encoded = tape.encode().map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("sim_run tape encode failed: {err}"),
        )
    })?;

    let mut out = Map::new();
    out.insert("seed".into(), Value::from(seed));
    out.insert("ticks".into(), Value::from(report.ticks_verified));
    out.insert("tick_rate_hz".into(), Value::from(tick_rate_hz));
    out.insert("map_hash".into(), Value::String(hex_encode_32(&map_hash)));
    out.insert(
        "state_hash".into(),
        Value::String(hex_encode_32(&report.final_state_hash)),
    );
    out.insert(
        "chain_hash".into(),
        Value::String(hex_encode_32(&report.final_chain_hash)),
    );
    out.insert("tape_bytes".into(), Value::from(encoded.len() as u64));
    Ok(out)
}

fn load_tape_from_args(
    args: &Map<String, Value>,
    dirs: &DataPlaneDirs,
) -> Result<Tape, ErrorObject> {
    let path_opt = args.get("path").and_then(Value::as_str);
    let b64_opt = args.get("tape_b64").and_then(Value::as_str);

    match (path_opt, b64_opt) {
        (Some(rel), None) => {
            let resolved = resolve_artifact(dirs, rel)?;
            let raw = read_bounded_bytes(&resolved, MAX_TAPE_FILE_BYTES)?;
            Tape::decode(&raw).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("failed to decode .tape `{rel}`: {err}"),
                )
            })
        }
        (None, Some(b64)) => decode_tape_fragment(b64).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("failed to decode inline tape_b64: {err}"),
            )
        }),
        (Some(_), Some(_)) => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "provide either `path` or `tape_b64`, not both",
        )),
        (None, None) => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "replay command requires either `path` or `tape_b64`",
        )),
    }
}

fn op_replay_verify(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let tape = load_tape_from_args(args, &state.dirs)?;
    let report = verify_core_parity_tape(&tape).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("replay verification failed: {err}"),
        )
    })?;

    let actual_state = hex_encode_32(&report.final_state_hash);
    let actual_chain = hex_encode_32(&report.final_chain_hash);

    if let Some(exp_state) = args.get("expected_state_hash").and_then(Value::as_str)
        && exp_state != actual_state
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("state_hash mismatch: expected {exp_state}, got {actual_state}"),
        ));
    }
    if let Some(exp_chain) = args.get("expected_chain_hash").and_then(Value::as_str)
        && exp_chain != actual_chain
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("chain_hash mismatch: expected {exp_chain}, got {actual_chain}"),
        ));
    }

    let mut out = Map::new();
    out.insert("verified".into(), Value::Bool(true));
    out.insert("ticks".into(), Value::from(report.ticks_verified));
    out.insert("world_seed".into(), Value::from(tape.header().world_seed));
    out.insert(
        "map_hash".into(),
        Value::String(hex_encode_32(&tape.header().map_hash)),
    );
    out.insert("state_hash".into(), Value::String(actual_state));
    out.insert("chain_hash".into(), Value::String(actual_chain));
    Ok(out)
}

fn op_replay_bisect(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let tape = load_tape_from_args(args, &state.dirs)?;
    let corrupt_tick = args.get("corrupt_tick").and_then(Value::as_u64);

    let report = replay_bisect(
        &tape,
        CoreParityWorld::new,
        CoreParityInput::from_le_bytes,
        |tick, world| {
            if let Some(fault_tick) = corrupt_tick
                && tick == fault_tick
            {
                world.score = world.score.wrapping_add(1);
            }
        },
    )
    .map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("replay_bisect failed: {err}"),
        )
    })?;

    let max_probes = ceil_log2(report.total_ticks).saturating_add(1);
    let mut out = Map::new();
    out.insert("total_ticks".into(), Value::from(report.total_ticks));
    out.insert("probes".into(), Value::from(report.probes));
    out.insert("max_probes".into(), Value::from(max_probes));
    match report.outcome {
        BisectOutcome::NoDivergence => {
            out.insert("outcome".into(), Value::String("identical".into()));
            out.insert("divergent_tick".into(), Value::Null);
            out.insert("diffs".into(), Value::Array(Vec::new()));
        }
        BisectOutcome::Diverged(detail) => {
            out.insert("outcome".into(), Value::String("diverged".into()));
            out.insert("divergent_tick".into(), Value::from(detail.tick));
            out.insert(
                "expected_state_hash".into(),
                Value::String(hex_encode_32(&detail.expected_state_hash)),
            );
            out.insert(
                "actual_state_hash".into(),
                Value::String(hex_encode_32(&detail.actual_state_hash)),
            );
            out.insert(
                "expected_chain_hash".into(),
                Value::String(hex_encode_32(&detail.expected_chain_hash)),
            );
            out.insert(
                "actual_chain_hash".into(),
                Value::String(hex_encode_32(&detail.actual_chain_hash)),
            );
            let diffs: Vec<Value> = detail
                .diffs
                .iter()
                .map(|d| {
                    json!({
                        "system": d.system,
                        "field": d.field,
                        "expected": d.expected,
                        "actual": d.actual,
                    })
                })
                .collect();
            out.insert("diffs".into(), Value::Array(diffs));
        }
    }
    Ok(out)
}

fn op_viewport_capture(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let width = args
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(320);
    let height = args
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(180);
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or("captures/viewport.png");
    let backend = args
        .get("backend")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    capture_viewport_artifact(width, height, rel_out, backend, state)
}

pub(crate) fn capture_viewport_artifact(
    width: u32,
    height: u32,
    rel_out: &str,
    backend: &str,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let backend_pref = match backend {
        "metal" => HeadlessBackend::Metal,
        "vulkan" => HeadlessBackend::Vulkan,
        "fallback" => HeadlessBackend::Fallback,
        _ => HeadlessBackend::Auto,
    };

    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "captures")?;

    let gpu_result =
        CoreRenderer::init_headless_with_backend_sync(RendererConfig::default(), backend_pref)
            .and_then(|mut renderer| {
                let frame = SceneFrame {
                    camera: CameraState::new(WorldVec3::ZERO, FxQuat::IDENTITY, [width, height]),
                    light: DirectionalLight::default(),
                    clear_color: [0.08, 0.10, 0.14, 1.0],
                    instances: &[],
                };
                viewport_capture(&mut renderer, &frame)
            });

    let (png_bytes, backend_name, adapter_name) = match gpu_result {
        Ok(cap) => {
            let png = cap.image.encode_png().map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InternalError,
                    format!("PNG encode failed: {err}"),
                )
            })?;
            (png, format!("{:?}", cap.adapter_backend), cap.adapter_name)
        }
        Err(_) => {
            let img = deterministic_fallback_image(width, height)?;
            let png = img.encode_png().map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InternalError,
                    format!("fallback PNG encode failed: {err}"),
                )
            })?;
            (
                png,
                "SoftwareFallback".into(),
                "owo-deterministic-sw-fallback".into(),
            )
        }
    };

    write_artifact_bytes(&dest, &png_bytes, 0o600)?;
    let digest = bytes_digest_hex(&png_bytes);

    let mut out = Map::new();
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("width".into(), Value::from(width));
    out.insert("height".into(), Value::from(height));
    out.insert("png_bytes".into(), Value::from(png_bytes.len() as u64));
    out.insert("digest".into(), Value::String(digest));
    out.insert("backend".into(), Value::String(backend_name));
    out.insert("adapter_name".into(), Value::String(adapter_name));
    Ok(out)
}

fn deterministic_fallback_image(width: u32, height: u32) -> Result<RgbaImage, ErrorObject> {
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ErrorObject::new(ErrorCode::InvalidParams, "capture dimensions overflow"))?;
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for y in 0..height {
        for x in 0..width {
            let checker = ((x >> 4) ^ (y >> 4)) & 1;
            let base = if checker == 0 { 28u8 } else { 44u8 };
            rgba.extend_from_slice(&[base, base.saturating_add(8), base.saturating_add(18), 255]);
        }
    }
    RgbaImage::new(width, height, rgba)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))
}

fn op_telemetry_summary(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let cfg = state.config_snapshot();
    let mut records_count = 0u64;
    let mut bytes_read = 0u64;

    if let Some(rel) = args.get("path").and_then(Value::as_str) {
        let resolved = resolve_artifact(&state.dirs, rel)?;
        if resolved.exists() {
            let text = read_bounded_utf8(&resolved, MAX_CONFIG_BYTES)?;
            bytes_read = text.len() as u64;
            records_count = text.lines().filter(|line| !line.trim().is_empty()).count() as u64;
        }
    }

    let pool_stats = serde_json::to_value(state.job_pool.stats())
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("enabled".into(), Value::Bool(cfg.telemetry.enabled));
    out.insert("local_only".into(), Value::Bool(cfg.telemetry.local_only));
    out.insert("records_count".into(), Value::from(records_count));
    out.insert("bytes_read".into(), Value::from(bytes_read));
    out.insert("job_pool".into(), pool_stats);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tier 2: Workspace Write
// ---------------------------------------------------------------------------

fn op_scene_mutate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let want_undo = args.get("undo").and_then(Value::as_bool).unwrap_or(false);
    let want_redo = args.get("redo").and_then(Value::as_bool).unwrap_or(false);
    let cmd_val = args.get("command");

    let mode_count =
        usize::from(want_undo) + usize::from(want_redo) + usize::from(cmd_val.is_some());
    if mode_count != 1 {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "scene_mutate requires exactly one of `command`, `undo: true`, or `redo: true`",
        ));
    }

    let mut bus = lock_unpoisoned(&state.editor_bus);
    let event = if want_undo {
        bus.undo().map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("scene undo failed: {err}"),
            )
        })?
    } else if want_redo {
        bus.redo().map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("scene redo failed: {err}"),
            )
        })?
    } else if let Some(raw_cmd) = cmd_val {
        let parsed_cmd: EditorCommand = serde_json::from_value(raw_cmd.clone()).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid EditorCommand JSON: {err}"),
            )
        })?;
        bus.apply(parsed_cmd).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("scene mutation rejected: {err}"),
            )
        })?
    } else {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "missing scene_mutate operation",
        ));
    };

    let event_json = serde_json::to_value(&event)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("revision".into(), Value::from(bus.undo_len() as u64));
    out.insert("undo_depth".into(), Value::from(bus.undo_len() as u64));
    out.insert("redo_depth".into(), Value::from(bus.redo_len() as u64));
    out.insert(
        "entity_count".into(),
        Value::from(bus.scene().entities.len() as u64),
    );
    out.insert("event".into(), event_json);
    Ok(out)
}

fn op_palette_generate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let theme = args.get("theme").and_then(Value::as_str).unwrap_or("retro");
    let default_rel = format!("palettes/{name}.json");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "palettes")?;

    let (base_r, base_g, base_b): (u8, u8, u8) = match theme {
        "canyon" => (176, 84, 52),
        "dunes" => (214, 178, 108),
        "alpine" => (56, 112, 68),
        "glacier" => (132, 184, 218),
        _ => (96, 118, 148),
    };

    let mut prng = seed ^ 0xA5A5_5A5A_1234_5678;
    let mut entries = Vec::with_capacity(256);
    for idx in 0u32..256u32 {
        prng = prng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let jitter = ((prng >> 56) & 0x1F) as u8;
        let ramp = (idx & 0xFF) as u8;
        let r = base_r.saturating_add(ramp / 4).wrapping_add(jitter);
        let g = base_g.saturating_add(ramp / 5).wrapping_add(jitter / 2);
        let b = base_b.saturating_add(ramp / 6).wrapping_add(jitter / 3);
        entries.push(json!([r, g, b, 255u8]));
    }

    let doc = json!({
        "schema_version": 1,
        "name": name,
        "theme": theme,
        "seed": seed,
        "entries": entries,
    });
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    write_artifact_bytes(&dest, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("theme".into(), Value::String(theme.to_owned()));
    out.insert("entries".into(), Value::from(256u64));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    Ok(out)
}

fn op_mesh_generate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let primitive = req_str(args, "primitive")?;
    let scale_mm = args
        .get("scale_mm")
        .and_then(Value::as_u64)
        .unwrap_or(1_000);
    let default_rel = format!("meshes/{name}.json");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "meshes")?;

    let half = i64::try_from(scale_mm / 2).unwrap_or(500);
    let (vertices, indices): (Vec<[i64; 3]>, Vec<[u16; 3]>) = match primitive {
        "box" => (
            vec![
                [-half, -half, -half],
                [half, -half, -half],
                [half, half, -half],
                [-half, half, -half],
                [-half, -half, half],
                [half, -half, half],
                [half, half, half],
                [-half, half, half],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [4, 6, 5],
                [4, 7, 6],
                [0, 4, 5],
                [0, 5, 1],
                [2, 6, 7],
                [2, 7, 3],
                [0, 3, 7],
                [0, 7, 4],
                [1, 5, 6],
                [1, 6, 2],
            ],
        ),
        "ramp" => (
            vec![
                [-half, 0, -half],
                [half, 0, -half],
                [half, 0, half],
                [-half, 0, half],
                [-half, half, half],
                [half, half, half],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [0, 5, 1],
                [0, 4, 5],
                [3, 2, 5],
                [3, 5, 4],
                [0, 3, 4],
                [1, 5, 2],
            ],
        ),
        "pyramid" => (
            vec![
                [-half, 0, -half],
                [half, 0, -half],
                [half, 0, half],
                [-half, 0, half],
                [0, scale_mm as i64, 0],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [0, 4, 1],
                [1, 4, 2],
                [2, 4, 3],
                [3, 4, 0],
            ],
        ),
        "pillar" => (
            vec![
                [-half / 2, 0, -half / 2],
                [half / 2, 0, -half / 2],
                [half / 2, 0, half / 2],
                [-half / 2, 0, half / 2],
                [-half / 2, scale_mm as i64, -half / 2],
                [half / 2, scale_mm as i64, -half / 2],
                [half / 2, scale_mm as i64, half / 2],
                [-half / 2, scale_mm as i64, half / 2],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [4, 6, 5],
                [4, 7, 6],
                [0, 4, 5],
                [0, 5, 1],
                [1, 5, 6],
                [1, 6, 2],
                [2, 6, 7],
                [2, 7, 3],
                [3, 7, 4],
                [3, 4, 0],
            ],
        ),
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported mesh primitive `{other}`"),
            ));
        }
    };

    let tri_count = u32::try_from(indices.len()).unwrap_or(u32::MAX);
    let within_budget = tri_count <= DEFAULT_MAX_PROP_TRIS;

    let doc = json!({
        "schema_version": 1,
        "name": name,
        "primitive": primitive,
        "scale_mm": scale_mm,
        "vertices_mm": vertices,
        "triangles": indices,
        "within_budget": within_budget,
    });
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    write_artifact_bytes(&dest, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("primitive".into(), Value::String(primitive.to_owned()));
    out.insert("vertex_count".into(), Value::from(vertices.len() as u64));
    out.insert("triangle_count".into(), Value::from(tri_count));
    out.insert("within_budget".into(), Value::Bool(within_budget));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    Ok(out)
}

fn op_audio_generate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let preset = req_str(args, "preset")?;
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let duration_ms = args
        .get("duration_ms")
        .and_then(Value::as_u64)
        .unwrap_or(250);
    let default_rel = format!("audio/{name}.sfxr.json");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "audio")?;

    let (waveform, base_freq_hz, decay_ms): (&str, u32, u32) = match preset {
        "engine_idle" => ("sawtooth", 72, 240),
        "jump" => ("square", 320, 180),
        "impact" => ("noise", 110, 140),
        "ui_click" => ("triangle", 880, 45),
        "skid" => ("noise", 640, 300),
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported audio preset `{other}`"),
            ));
        }
    };

    let doc = json!({
        "schema_version": 1,
        "name": name,
        "preset": preset,
        "seed": seed,
        "duration_ms": duration_ms,
        "waveform": waveform,
        "base_freq_hz": base_freq_hz,
        "decay_ms": decay_ms,
    });
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    write_artifact_bytes(&dest, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("preset".into(), Value::String(preset.to_owned()));
    out.insert("seed".into(), Value::from(seed));
    out.insert("duration_ms".into(), Value::from(duration_ms));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    Ok(out)
}

fn op_tape_record_bot(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let seed = args
        .get("seed")
        .and_then(Value::as_u64)
        .unwrap_or(CORE_PARITY_SEED);
    let ticks = args
        .get("ticks")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_SIM_TICKS);
    let tick_rate_hz = args
        .get("tick_rate_hz")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .unwrap_or(CORE_PARITY_TICK_RATE_HZ);
    let default_rel = format!("tapes/{name}.tape");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "tapes")?;

    let tape = record_core_parity_tape(seed, CORE_PARITY_MAP_HASH, tick_rate_hz, ticks).map_err(
        |err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("tape_record_bot failed: {err}"),
            )
        },
    )?;
    let report = verify_core_parity_tape(&tape).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("tape_record_bot verify failed: {err}"),
        )
    })?;
    let encoded = tape.encode().map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("tape encode failed: {err}"),
        )
    })?;
    write_artifact_bytes(&dest, &encoded, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("seed".into(), Value::from(seed));
    out.insert("ticks".into(), Value::from(report.ticks_verified));
    out.insert("tick_rate_hz".into(), Value::from(tick_rate_hz));
    out.insert(
        "state_hash".into(),
        Value::String(hex_encode_32(&report.final_state_hash)),
    );
    out.insert(
        "chain_hash".into(),
        Value::String(hex_encode_32(&report.final_chain_hash)),
    );
    out.insert("tape_bytes".into(), Value::from(encoded.len() as u64));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tier 3: prompt-user Micro-Approval Card
// ---------------------------------------------------------------------------

fn op_baseline_update(
    args: &Map<String, Value>,
    state: &DaemonState,
    approved_id: Option<&str>,
) -> Result<Map<String, Value>, ErrorObject> {
    let scene_id = req_str(args, "scene_id")?;
    validate_safe_identifier(scene_id, "scene_id")?;
    let source_rel = req_str(args, "source_path")?;
    let default_target = format!("baselines/{scene_id}.png");
    let target_rel = args
        .get("target_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_target);

    let source_path = resolve_artifact(&state.dirs, source_rel)?;
    let target_path = resolve_scoped_artifact(&state.dirs, target_rel, "baselines")?;

    let bytes = read_bounded_bytes(&source_path, MAX_ASSET_FILE_BYTES)?;
    write_artifact_bytes(&target_path, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("updated".into(), Value::Bool(true));
    out.insert("scene_id".into(), Value::String(scene_id.to_owned()));
    out.insert("target_path".into(), Value::String(target_rel.to_owned()));
    out.insert("bytes".into(), Value::from(bytes.len() as u64));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    if let Some(aid) = approved_id {
        out.insert("approval_id".into(), Value::String(aid.to_owned()));
    }
    Ok(out)
}

fn op_build_publish_wasm(
    args: &Map<String, Value>,
    state: &DaemonState,
    approved_id: Option<&str>,
) -> Result<Map<String, Value>, ErrorObject> {
    let rel_dir = req_str(args, "path")?;
    let game = args
        .get("game")
        .and_then(Value::as_str)
        .unwrap_or("sxs-sandbox");
    validate_safe_identifier(game, "game")?;
    let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(true);

    let manifest_rel = format!("{rel_dir}/publish-manifest.json");
    let manifest_path = resolve_artifact(&state.dirs, &manifest_rel)?;

    let manifest = json!({
        "schema_version": 1,
        "target": "wasm32-unknown-unknown",
        "game": game,
        "dry_run": dry_run,
        "dual_wasm_fallback": true,
        "approval_id": approved_id.unwrap_or(""),
    });
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    write_artifact_bytes(&manifest_path, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("published".into(), Value::Bool(true));
    out.insert("game".into(), Value::String(game.to_owned()));
    out.insert("path".into(), Value::String(rel_dir.to_owned()));
    out.insert("manifest_path".into(), Value::String(manifest_rel));
    out.insert("dry_run".into(), Value::Bool(dry_run));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    if let Some(aid) = approved_id {
        out.insert("approval_id".into(), Value::String(aid.to_owned()));
    }
    Ok(out)
}

fn op_config_write(
    args: &Map<String, Value>,
    state: &DaemonState,
    approved_id: Option<&str>,
) -> Result<Map<String, Value>, ErrorObject> {
    let raw_toml = req_str(args, "toml")?;
    let parsed = EngineConfig::parse_toml(raw_toml).map_err(|err| {
        let code = match err {
            crate::error::DaemonError::SecretRejected(_) => ErrorCode::SecretRejected,
            _ => ErrorCode::InvalidParams,
        };
        ErrorObject::new(code, err.to_string())
    })?;

    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or("config/engine.toml");
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "config")?;
    write_artifact_bytes(&dest, raw_toml.as_bytes(), 0o600)?;

    state.update_config(parsed.clone());

    let cfg_val = serde_json::to_value(&parsed)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("written".into(), Value::Bool(true));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert(
        "digest".into(),
        Value::String(bytes_digest_hex(raw_toml.as_bytes())),
    );
    out.insert("config".into(), cfg_val);
    if let Some(aid) = approved_id {
        out.insert("approval_id".into(), Value::String(aid.to_owned()));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Shared fail-closed helpers
// ---------------------------------------------------------------------------

fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, ErrorObject> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("missing required string argument `{key}`"),
        )
    })
}

fn validate_safe_identifier(value: &str, field: &str) -> Result<(), ErrorObject> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        || value == "."
        || value == ".."
        || value.contains("..")
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("invalid identifier for `{field}`: must match [A-Za-z0-9._-] without '..'"),
        ));
    }
    Ok(())
}

fn resolve_artifact(dirs: &DataPlaneDirs, rel: &str) -> Result<PathBuf, ErrorObject> {
    dirs.resolve_artifact_path(Path::new(rel))
        .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))
}

/// Resolves a write target strictly inside `dirs.artifacts/<scope_dir>/...` (Pillar 5 tier
/// confinement: prevents Tier-1/Tier-2 tools from overwriting Tier-3 `baselines/` or `config/`).
pub(crate) fn resolve_scoped_artifact(
    dirs: &DataPlaneDirs,
    rel: &str,
    scope_dir: &str,
) -> Result<PathBuf, ErrorObject> {
    let resolved = resolve_artifact(dirs, rel)?;
    let scope_root = resolve_artifact(dirs, scope_dir)?;
    if !resolved.starts_with(&scope_root) || resolved == scope_root {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("output path `{rel}` must be a file inside `{scope_dir}/`"),
        ));
    }
    Ok(resolved)
}

fn read_bounded_bytes(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ErrorObject> {
    let lmeta = fs::symlink_metadata(path).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("failed to access artifact `{}`: {err}", path.display()),
        )
    })?;
    if lmeta.file_type().is_symlink() || !lmeta.is_file() {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "artifact target must be a regular non-symlink file",
        ));
    }
    let file = fs::File::open(path).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("failed to open artifact `{}`: {err}", path.display()),
        )
    })?;
    let fmeta = file
        .metadata()
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    if !fmeta.is_file() || fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "artifact target changed or resolved through symlink during open",
        ));
    }
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    if buf.len() > max_bytes {
        return Err(ErrorObject::new(
            ErrorCode::FrameTooLarge,
            format!("artifact exceeds maximum size ({max_bytes} bytes)"),
        ));
    }
    Ok(buf)
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, ErrorObject> {
    let bytes = read_bounded_bytes(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("artifact is not valid UTF-8: {err}"),
        )
    })
}

pub(crate) fn write_artifact_bytes(
    path: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), ErrorObject> {
    if let Some(parent) = path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    }
    let existing = match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "artifact target must be a regular non-symlink file",
                ));
            }
            Some(meta)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(ErrorObject::new(ErrorCode::InvalidParams, err.to_string())),
    };
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(mode)
        .open(path)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let fmeta = file
        .metadata()
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    if !fmeta.is_file() {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "artifact target must be a regular file",
        ));
    }
    if let Some(lmeta) = existing
        && (fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino())
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "artifact target changed or resolved through symlink during write",
        ));
    }
    file.set_permissions(Permissions::from_mode(mode))
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    file.write_all(bytes)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    Ok(())
}
