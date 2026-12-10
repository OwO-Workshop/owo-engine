//! Tier 1 (Read-Only) `engine.*` handlers: scene query, level validation, sim/replay, viewport capture, telemetry.

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_editor_ir::{
    BakedInput, BakedWorld, ComponentIr, SceneFormat, SceneIr, ValidationContext, bake_scene,
    baked_input_from_le_bytes, baked_input_to_le_bytes, level_validate,
};
use owo_engine_math::{Angle, FxQuat, WorldCoord, WorldVec3};
use owo_engine_render::{
    CameraState, CoreRenderer, DirectionalLight, DrawInstance, HeadlessBackend, PackedVertex12,
    RendererConfig, RgbaImage, SceneFrame, viewport_capture,
};
use owo_engine_sim::{
    BisectOutcome, CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ,
    CoreParityInput, CoreParityWorld, SimDriver, Tape, TapeBuilder, ceil_log2,
    decode_tape_fragment, hex_decode_32, hex_encode_32, record_core_parity_tape, replay_bisect,
    verify_core_parity_tape, verify_replay,
};
use serde_json::{Map, Value, json};

use crate::control::DaemonState;
use crate::limits::{MAX_CONFIG_BYTES, bytes_digest_hex, lock_unpoisoned};
use crate::logging::{LogLevel, fields, log_state_event};
use crate::paths::DataPlaneDirs;

use super::io_helpers::{
    read_bounded_bytes, read_bounded_utf8, req_str, resolve_artifact, resolve_scoped_artifact,
    validate_safe_identifier, write_artifact_bytes,
};

pub(super) const DEFAULT_SIM_TICKS: u64 = 600;
const MAX_TAPE_FILE_BYTES: usize = 2 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Tier 1: Read-Only
// ---------------------------------------------------------------------------

pub(super) fn op_scene_query(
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

pub(super) fn op_entity_inspect(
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

pub(super) fn op_level_validate(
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

pub(super) fn op_sim_run(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("core_parity");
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

    if target == "active_scene" {
        let (scene, baked) = bake_active_scene(state)?;
        let mut driver = SimDriver::new(baked.world, BakedInput::default()).map_err(|err| {
            ErrorObject::new(ErrorCode::InternalError, format!("sim_run driver: {err}"))
        })?;
        let scene_seed_u64 = scene.world_seed.cast_unsigned();
        let mut builder = TapeBuilder::new(tick_rate_hz, 16, scene_seed_u64, baked.map_hash)
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
        let default_in = BakedInput::default();
        let frame_bytes = baked_input_to_le_bytes(default_in);
        for _ in 0..ticks {
            driver.set_input(default_in);
            let _ = driver
                .try_tick()
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            builder
                .push_frame(&frame_bytes)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
        }
        let tape = builder.finish(driver.chain_hash());
        let encoded = tape
            .encode()
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
        let mut out = Map::new();
        out.insert("target".into(), Value::String("active_scene".into()));
        out.insert("scene_name".into(), Value::String(scene.name));
        out.insert("seed".into(), Value::from(scene_seed_u64));
        out.insert("ticks".into(), Value::from(driver.tick_count()));
        out.insert("tick_rate_hz".into(), Value::from(tick_rate_hz));
        out.insert(
            "map_hash".into(),
            Value::String(hex_encode_32(&baked.map_hash)),
        );
        out.insert(
            "state_hash".into(),
            Value::String(hex_encode_32(&driver.state_hash())),
        );
        out.insert(
            "chain_hash".into(),
            Value::String(hex_encode_32(&driver.chain_hash())),
        );
        out.insert("tape_bytes".into(), Value::from(encoded.len() as u64));
        log_state_event(
            state,
            LogLevel::Info,
            "engine::sim",
            "sim.run_completed",
            fields(&[
                ("target", json!("active_scene")),
                ("ticks", json!(driver.tick_count())),
                ("tape_bytes", json!(encoded.len() as u64)),
            ]),
        );
        return Ok(out);
    }

    let map_hash = match args.get("map_hash").and_then(Value::as_str) {
        Some(hex) => hex_decode_32(hex).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid map_hash hex: {err}"),
            )
        })?,
        None => target_default_map_hash(target),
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
    out.insert("target".into(), Value::String(target.to_owned()));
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
    log_state_event(
        state,
        LogLevel::Info,
        "engine::sim",
        "sim.run_completed",
        fields(&[
            ("target", json!(target)),
            ("ticks", json!(report.ticks_verified)),
            ("tape_bytes", json!(encoded.len() as u64)),
        ]),
    );
    Ok(out)
}

fn bake_active_scene(
    state: &DaemonState,
) -> Result<(SceneIr, owo_engine_editor_ir::BakedScene), ErrorObject> {
    let scene = lock_unpoisoned(&state.editor_bus).scene().clone();
    let baked = bake_scene(&scene, &ValidationContext::default()).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("active_scene bake failed: {err}"),
        )
    })?;
    Ok((scene, baked))
}

fn target_default_map_hash(target: &str) -> [u8; 32] {
    match target {
        "sxs-sandbox" => [0x53u8; 32],
        "phys06_soak" => [0x60u8; 32],
        _ => CORE_PARITY_MAP_HASH,
    }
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

pub(super) fn op_replay_verify(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("core_parity");
    let tape = load_tape_from_args(args, &state.dirs)?;
    let report = if target == "active_scene" {
        let (_, baked) = bake_active_scene(state)?;
        let base_world = baked.world;
        verify_replay(&tape, |_, _| base_world, baked_input_from_le_bytes).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("active_scene replay verification failed: {err}"),
            )
        })?
    } else {
        verify_core_parity_tape(&tape).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("replay verification failed: {err}"),
            )
        })?
    };

    let actual_state = hex_encode_32(&report.final_state_hash);
    let actual_chain = hex_encode_32(&report.final_chain_hash);

    if let Some(exp_state) = args.get("expected_state_hash").and_then(Value::as_str)
        && exp_state != actual_state
    {
        log_state_event(
            state,
            LogLevel::Warn,
            "engine::replay",
            "replay.verify_failed",
            fields(&[
                ("target", json!(target)),
                ("reason", json!("state_hash_mismatch")),
            ]),
        );
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("state_hash mismatch: expected {exp_state}, got {actual_state}"),
        ));
    }
    if let Some(exp_chain) = args.get("expected_chain_hash").and_then(Value::as_str)
        && exp_chain != actual_chain
    {
        log_state_event(
            state,
            LogLevel::Warn,
            "engine::replay",
            "replay.verify_failed",
            fields(&[
                ("target", json!(target)),
                ("reason", json!("chain_hash_mismatch")),
            ]),
        );
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("chain_hash mismatch: expected {exp_chain}, got {actual_chain}"),
        ));
    }

    log_state_event(
        state,
        LogLevel::Info,
        "engine::replay",
        "replay.verified",
        fields(&[
            ("target", json!(target)),
            ("ticks", json!(report.ticks_verified)),
            ("state_hash", json!(actual_state)),
            ("chain_hash", json!(actual_chain)),
        ]),
    );

    let mut out = Map::new();
    out.insert("target".into(), Value::String(target.to_owned()));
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

pub(super) fn op_replay_bisect(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("core_parity");
    let tape = load_tape_from_args(args, &state.dirs)?;
    let corrupt_tick = args.get("corrupt_tick").and_then(Value::as_u64);

    let report = if target == "active_scene" {
        let (_, baked) = bake_active_scene(state)?;
        let base_world: BakedWorld = baked.world;
        replay_bisect(
            &tape,
            |_, _| base_world,
            baked_input_from_le_bytes,
            |tick, world| {
                if let Some(fault_tick) = corrupt_tick
                    && tick == fault_tick
                {
                    world.header.world_seed = world.header.world_seed.wrapping_add(1);
                }
            },
        )
        .map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("active_scene replay_bisect failed: {err}"),
            )
        })?
    } else {
        replay_bisect(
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
        })?
    };

    let max_probes = ceil_log2(report.total_ticks).saturating_add(1);
    let mut out = Map::new();
    out.insert("target".into(), Value::String(target.to_owned()));
    out.insert("total_ticks".into(), Value::from(report.total_ticks));
    out.insert("probes".into(), Value::from(report.probes));
    out.insert("max_probes".into(), Value::from(max_probes));
    match report.outcome {
        BisectOutcome::NoDivergence => {
            log_state_event(
                state,
                LogLevel::Info,
                "engine::replay",
                "replay.bisect_completed",
                fields(&[
                    ("target", json!(target)),
                    ("outcome", json!("identical")),
                    ("total_ticks", json!(report.total_ticks)),
                    ("probes", json!(report.probes)),
                ]),
            );
            out.insert("outcome".into(), Value::String("identical".into()));
            out.insert("divergent_tick".into(), Value::Null);
            out.insert("diffs".into(), Value::Array(Vec::new()));
        }
        BisectOutcome::Diverged(detail) => {
            log_state_event(
                state,
                LogLevel::Warn,
                "engine::replay",
                "replay.bisect_completed",
                fields(&[
                    ("target", json!(target)),
                    ("outcome", json!("diverged")),
                    ("divergent_tick", json!(detail.tick)),
                    ("probes", json!(report.probes)),
                ]),
            );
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

pub(super) fn op_viewport_capture(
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
    let cam_x = args
        .get("camera_x_bits")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cam_y = args
        .get("camera_y_bits")
        .and_then(Value::as_i64)
        .unwrap_or(2 * 65_536);
    let cam_z = args
        .get("camera_z_bits")
        .and_then(Value::as_i64)
        .unwrap_or(-6 * 65_536);
    let cam_yaw_bam = args
        .get("camera_yaw_bam")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let source = args
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("scene");
    capture_viewport_artifact_with_camera(
        width,
        height,
        rel_out,
        backend,
        [cam_x, cam_y, cam_z],
        cam_yaw_bam,
        source,
        state,
    )
}

pub(crate) fn capture_viewport_artifact(
    width: u32,
    height: u32,
    rel_out: &str,
    backend: &str,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    capture_viewport_artifact_with_camera(
        width,
        height,
        rel_out,
        backend,
        [0, 2 * 65_536, -6 * 65_536],
        0,
        "scene",
        state,
    )
}

#[allow(clippy::too_many_arguments)]
fn capture_viewport_artifact_with_camera(
    width: u32,
    height: u32,
    rel_out: &str,
    backend: &str,
    camera_pos_bits: [i64; 3],
    camera_yaw_bam: u32,
    source: &str,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let backend_pref = match backend {
        "metal" => HeadlessBackend::Metal,
        "vulkan" => HeadlessBackend::Vulkan,
        "fallback" => HeadlessBackend::Fallback,
        _ => HeadlessBackend::Auto,
    };

    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "captures")?;
    let entity_transforms = collect_render_transforms(source, state);
    let entity_count = entity_transforms.len() as u64;

    let cam_pos = WorldVec3::new(
        WorldCoord::from_bits(camera_pos_bits[0]),
        WorldCoord::from_bits(camera_pos_bits[1]),
        WorldCoord::from_bits(camera_pos_bits[2]),
    );
    let cam_rot = FxQuat::from_rotation_y(Angle::from_bits(camera_yaw_bam));

    let gpu_result =
        CoreRenderer::init_headless_with_backend_sync(RendererConfig::default(), backend_pref)
            .and_then(|mut renderer| {
                let mesh_handle = upload_unit_box_mesh(&mut renderer)?;
                let instances: Vec<DrawInstance> = entity_transforms
                    .iter()
                    .map(|(pos, yaw_bam, scale, pal_idx)| DrawInstance {
                        mesh: mesh_handle,
                        world_pos: *pos,
                        rotation: FxQuat::from_rotation_y(Angle::from_bits(*yaw_bam)),
                        scale: *scale,
                        palette_offset: *pal_idx,
                    })
                    .collect();
                let frame = SceneFrame {
                    camera: CameraState::new(cam_pos, cam_rot, [width, height]),
                    light: DirectionalLight::default(),
                    clear_color: [0.08, 0.10, 0.14, 1.0],
                    instances: &instances,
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
            let img = deterministic_fallback_image(
                width,
                height,
                entity_count,
                camera_pos_bits,
                camera_yaw_bam,
            )?;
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
    let cap_level = if backend_name == "SoftwareFallback" {
        LogLevel::Warn
    } else {
        LogLevel::Debug
    };
    log_state_event(
        state,
        cap_level,
        "engine::viewport",
        "viewport.captured",
        fields(&[
            ("width", json!(width)),
            ("height", json!(height)),
            ("backend", json!(backend_name)),
            ("source", json!(source)),
            ("entity_count", json!(entity_count)),
            ("png_bytes", json!(png_bytes.len() as u64)),
        ]),
    );

    let mut out = Map::new();
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("width".into(), Value::from(width));
    out.insert("height".into(), Value::from(height));
    out.insert("png_bytes".into(), Value::from(png_bytes.len() as u64));
    out.insert("digest".into(), Value::String(digest));
    out.insert("backend".into(), Value::String(backend_name));
    out.insert("adapter_name".into(), Value::String(adapter_name));
    out.insert("source".into(), Value::String(source.to_owned()));
    out.insert("entity_count".into(), Value::from(entity_count));
    out.insert(
        "camera".into(),
        json!({
            "position_bits": camera_pos_bits,
            "yaw_bam": camera_yaw_bam,
        }),
    );
    Ok(out)
}

fn collect_render_transforms(
    source: &str,
    state: &DaemonState,
) -> Vec<(WorldVec3, u32, [f32; 3], u8)> {
    if source == "pie" {
        let pie = lock_unpoisoned(&state.pie_session);
        if let Some(world) = pie.world() {
            return world
                .entities
                .iter()
                .map(|(_, ent)| {
                    (
                        WorldVec3::new(
                            WorldCoord::from_bits(ent.pos_x),
                            WorldCoord::from_bits(ent.pos_y),
                            WorldCoord::from_bits(ent.pos_z),
                        ),
                        ent.yaw_bam,
                        [
                            (ent.scale_x as f32) / 65_536.0,
                            (ent.scale_y as f32) / 65_536.0,
                            (ent.scale_z as f32) / 65_536.0,
                        ],
                        0u8,
                    )
                })
                .collect();
        }
    }

    let bus = lock_unpoisoned(&state.editor_bus);
    bus.scene()
        .entities
        .iter()
        .filter(|e| e.enabled)
        .map(|e| {
            let pal = e
                .components
                .values()
                .find_map(|c| match c {
                    ComponentIr::MeshRef { palette_index, .. } => Some(*palette_index),
                    _ => None,
                })
                .unwrap_or(0);
            (
                WorldVec3::new(
                    WorldCoord::from_bits(e.transform.position.x_bits),
                    WorldCoord::from_bits(e.transform.position.y_bits),
                    WorldCoord::from_bits(e.transform.position.z_bits),
                ),
                e.transform.yaw_bam,
                [
                    (e.transform.scale.x_bits as f32) / 65_536.0,
                    (e.transform.scale.y_bits as f32) / 65_536.0,
                    (e.transform.scale.z_bits as f32) / 65_536.0,
                ],
                pal,
            )
        })
        .collect()
}

fn upload_unit_box_mesh(
    renderer: &mut CoreRenderer,
) -> Result<owo_engine_render::MeshHandle, owo_engine_render::RenderError> {
    let corners: [[i16; 3]; 8] = [
        [-1024, -1024, -1024],
        [1024, -1024, -1024],
        [1024, 1024, -1024],
        [-1024, 1024, -1024],
        [-1024, -1024, 1024],
        [1024, -1024, 1024],
        [1024, 1024, 1024],
        [-1024, 1024, 1024],
    ];
    let verts: Vec<PackedVertex12> = corners
        .iter()
        .map(|&pos| PackedVertex12 {
            pos,
            normal_oct: [0, 127],
            uv: [0, 0],
            palette_idx: 0,
            flags: 0,
        })
        .collect();
    let indices: [u16; 36] = [
        0, 1, 2, 0, 2, 3, 4, 6, 5, 4, 7, 6, 0, 4, 5, 0, 5, 1, 2, 6, 7, 2, 7, 3, 0, 3, 7, 0, 7, 4,
        1, 5, 6, 1, 6, 2,
    ];
    renderer
        .mega_buffer_mut()
        .push_mesh_12(&verts, &indices, 1.0)
}

fn deterministic_fallback_image(
    width: u32,
    height: u32,
    entity_count: u64,
    camera_pos_bits: [i64; 3],
    camera_yaw_bam: u32,
) -> Result<RgbaImage, ErrorObject> {
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ErrorObject::new(ErrorCode::InvalidParams, "capture dimensions overflow"))?;
    let tint = ((entity_count.wrapping_mul(17)
        ^ (camera_pos_bits[0].unsigned_abs() >> 16)
        ^ u64::from(camera_yaw_bam >> 24))
        & 0x3F) as u8;
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for y in 0..height {
        for x in 0..width {
            let checker = ((x >> 4) ^ (y >> 4)) & 1;
            let base = if checker == 0 { 28u8 } else { 44u8 };
            rgba.extend_from_slice(&[
                base.saturating_add(tint / 2),
                base.saturating_add(8),
                base.saturating_add(18).saturating_add(tint / 3),
                255,
            ]);
        }
    }
    RgbaImage::new(width, height, rgba)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))
}

pub(super) fn op_telemetry_summary(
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
