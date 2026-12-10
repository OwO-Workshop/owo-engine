//! CTRL-07 100% agent-user action parity handlers (`GAP-01..GAP-15`):
//! - Scene IR `.ron`/`.toml` load & save (`EditorBus` + `atomic_reload_scene`)
//! - Sandboxed `no_float` Rhai scripting (`ScriptHost`, `ScriptRuntime`, `FileHotReloader`,
//!   `ProcgenRunner`, `BotRunner`)
//! - `.lpak` asset baker & inspector (`bake_project`, `extract_sim_colliders_from_glb`, `LpakArchive`)
//! - `JobPool` lifecycle (`submit`, `status`, `list`, `cancel`) & Blender argv bridge
//! - `WorkspaceWatcher` live status & atomic reload
//! - Active-scene PIE (`PieSession`), Replay Scrubber (`ReplayScrubber`), Live Agent Mirror
//!   (`AgentMirrorSession`), Raycast Pick (`raycast_pick_scene`), Kit & Artifacts discovery,
//!   and Approval list/deny.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_asset::{
    BakeBudgets, BakerInput, DEFAULT_MAX_CORE_PACK_BYTES, LpakArchive, bake_project,
    extract_sim_colliders_from_glb,
};
use owo_engine_editor_ir::{
    AgentCameraFocus, BakedInput, ComponentIr, IrFixedVec3, IrWorldVec3,
    PIE_DEFAULT_SNAPSHOT_CAPACITY, ReplayScrubber, SceneFormat, SceneIr, ValidationContext,
    baked_input_to_le_bytes, default_modular_kit, raycast_pick_scene,
};
use owo_engine_script::{
    BotRunner, CommandBufferLimits, Dynamic, FileHotReloader, HookInvocation, OrderedMap,
    ProcgenRunner, ReloadStageOutcome, Scope, ScriptHost, ScriptId, ScriptLimits, ScriptRuntime,
    ScriptedInput,
};
use owo_engine_sim::{
    CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ, CoreParityInput,
    CoreParityWorld, InputSnapshot, SimDriver, SimHeader, SurfaceTag, TapeBuilder, World,
    hex_encode_32,
};
use serde_json::{Map, Value, json};

use crate::control::{DaemonState, to_object_map};
use crate::engine_ops::{
    read_bounded_bytes, read_bounded_utf8, req_str, resolve_artifact, resolve_scoped_artifact,
    validate_safe_identifier, write_artifact_bytes,
};
use crate::jobs::{JobKind, JobOutcome, JobStatus};
use crate::limits::{bytes_digest_hex, contains_secret_pattern, lock_unpoisoned};
use crate::subprocess::{AllowedBinary, SubprocessSpec, validate_binary_override};
use crate::watcher::{
    MAX_SCENE_FILE_BYTES, WorkspaceWatcher, WorkspaceWatcherConfig, atomic_reload_scene,
};

const MAX_SCRIPT_BYTES: usize = 64 * 1024;
const MAX_GLB_BYTES: usize = 16 * 1024 * 1024;
const MAX_LPAK_INSPECT_BYTES: usize = 32 * 1024 * 1024;

// ---------------------------------------------------------------------------
// GAP-01: Scene Load & Save (.ron / .toml)
// ---------------------------------------------------------------------------

pub(crate) fn op_scene_load(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let path_opt = args.get("path").and_then(Value::as_str);
    let content_opt = args.get("content").and_then(Value::as_str);
    let format_arg = args.get("format").and_then(Value::as_str);

    let (format, rev, loaded_path) = match (path_opt, content_opt) {
        (Some(rel), None) => {
            let format = infer_scene_format(Some(rel), format_arg)?;
            let ext_matches = (rel.ends_with(".ron") && format == SceneFormat::Ron)
                || (rel.ends_with(".toml") && format == SceneFormat::Toml);
            let rev = if ext_matches {
                let canonical_root = fs::canonicalize(&state.dirs.artifacts).map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InternalError,
                        format!("canonicalize artifacts root: {err}"),
                    )
                })?;
                atomic_reload_scene(&canonical_root, Path::new(rel), &state.editor_bus).map_err(
                    |err| {
                        let code = match err {
                            crate::error::DaemonError::SecretRejected(_) => {
                                ErrorCode::SecretRejected
                            }
                            _ => ErrorCode::InvalidParams,
                        };
                        ErrorObject::new(code, err.to_string())
                    },
                )?
            } else {
                let resolved = resolve_artifact(&state.dirs, rel)?;
                let raw = read_bounded_utf8(&resolved, MAX_SCENE_FILE_BYTES)?;
                if contains_secret_pattern(&raw) {
                    return Err(ErrorObject::new(
                        ErrorCode::SecretRejected,
                        "scene content rejected due to secret pattern",
                    ));
                }
                let mut bus = lock_unpoisoned(&state.editor_bus);
                bus.load_from_str(&raw, format).map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("failed to load Scene IR `{rel}`: {err}"),
                    )
                })?;
                bus.revision()
            };
            (format, rev, Some(rel.to_owned()))
        }
        (None, Some(raw)) => {
            if raw.len() > MAX_SCENE_FILE_BYTES {
                return Err(ErrorObject::new(
                    ErrorCode::FrameTooLarge,
                    format!("inline scene exceeds maximum size ({MAX_SCENE_FILE_BYTES} bytes)"),
                ));
            }
            if contains_secret_pattern(raw) {
                return Err(ErrorObject::new(
                    ErrorCode::SecretRejected,
                    "scene content rejected due to secret pattern",
                ));
            }
            let format = infer_scene_format(None, format_arg)?;
            let mut bus = lock_unpoisoned(&state.editor_bus);
            bus.load_from_str(raw, format).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("failed to parse inline Scene IR: {err}"),
                )
            })?;
            (format, bus.revision(), None)
        }
        (Some(_), Some(_)) => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "scene_load accepts either `path` or `content`, not both",
            ));
        }
        (None, None) => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "scene_load requires either `path` or `content`",
            ));
        }
    };

    let bus = lock_unpoisoned(&state.editor_bus);
    let scene = bus.scene();
    let mut out = Map::new();
    out.insert("loaded".into(), Value::Bool(true));
    if let Some(path) = loaded_path {
        out.insert("path".into(), Value::String(path));
    }
    out.insert(
        "format".into(),
        Value::String(scene_format_str(format).into()),
    );
    out.insert("scene_name".into(), Value::String(scene.name.clone()));
    out.insert("world_seed".into(), Value::from(scene.world_seed));
    out.insert(
        "entity_count".into(),
        Value::from(scene.entities.len() as u64),
    );
    out.insert("revision".into(), Value::from(rev));
    Ok(out)
}

pub(crate) fn op_scene_save(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let rel_out = req_str(args, "path")?;
    let format = infer_scene_format(Some(rel_out), args.get("format").and_then(Value::as_str))?;
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "scenes")?;

    let (scene_name, entity_count, revision, encoded) = {
        let bus = lock_unpoisoned(&state.editor_bus);
        let scene = bus.scene();
        let text = scene.to_format(format).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("failed to serialize Scene IR: {err}"),
            )
        })?;
        (
            scene.name.clone(),
            scene.entities.len() as u64,
            bus.revision(),
            text,
        )
    };

    let bytes = encoded.as_bytes();
    write_artifact_bytes(&dest, bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("saved".into(), Value::Bool(true));
    out.insert("scene_name".into(), Value::String(scene_name));
    out.insert("entity_count".into(), Value::from(entity_count));
    out.insert("revision".into(), Value::from(revision));
    out.insert(
        "format".into(),
        Value::String(scene_format_str(format).into()),
    );
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("bytes".into(), Value::from(bytes.len() as u64));
    out.insert("digest".into(), Value::String(bytes_digest_hex(bytes)));
    Ok(out)
}

fn infer_scene_format(
    path: Option<&str>,
    explicit: Option<&str>,
) -> Result<SceneFormat, ErrorObject> {
    match explicit {
        Some("ron") => Ok(SceneFormat::Ron),
        Some("toml") => Ok(SceneFormat::Toml),
        Some(other) => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("unsupported scene format `{other}` (expected `ron` or `toml`)"),
        )),
        None => match path {
            Some(p) if p.ends_with(".toml") => Ok(SceneFormat::Toml),
            _ => Ok(SceneFormat::Ron),
        },
    }
}

const fn scene_format_str(format: SceneFormat) -> &'static str {
    match format {
        SceneFormat::Ron => "ron",
        SceneFormat::Toml => "toml",
    }
}

// ---------------------------------------------------------------------------
// GAP-02: Sandboxed no_float Rhai Scripting + Bot Tape Support
// ---------------------------------------------------------------------------

fn daemon_script_limits(state: &DaemonState) -> ScriptLimits {
    let cfg = state.config_snapshot();
    ScriptLimits {
        max_operations: u64::from(cfg.sim.rhai_max_operations.max(1)),
        max_call_levels: usize::try_from(cfg.sim.rhai_max_call_depth.max(1)).unwrap_or(16),
        ..ScriptLimits::default()
    }
}

fn load_script_source(
    args: &Map<String, Value>,
    state: &DaemonState,
    source_key: &str,
    path_key: &str,
) -> Result<String, ErrorObject> {
    let src_opt = args.get(source_key).and_then(Value::as_str);
    let path_opt = args.get(path_key).and_then(Value::as_str);
    match (src_opt, path_opt) {
        (Some(src), None) => {
            if src.len() > MAX_SCRIPT_BYTES {
                return Err(ErrorObject::new(
                    ErrorCode::FrameTooLarge,
                    format!("script source exceeds {MAX_SCRIPT_BYTES} bytes"),
                ));
            }
            Ok(src.to_owned())
        }
        (None, Some(rel)) => {
            let resolved = resolve_artifact(&state.dirs, rel)?;
            read_bounded_utf8(&resolved, MAX_SCRIPT_BYTES)
        }
        (Some(_), Some(_)) => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("provide either `{source_key}` or `{path_key}`, not both"),
        )),
        (None, None) => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("requires either `{source_key}` or `{path_key}`"),
        )),
    }
}

pub(crate) fn op_script_compile(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let script_id = args
        .get("script_id")
        .and_then(Value::as_str)
        .unwrap_or("inline");
    validate_safe_identifier(script_id, "script_id")?;
    let source = load_script_source(args, state, "source", "path")?;
    let limits = daemon_script_limits(state);

    let host = ScriptHost::new(limits).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("script host init failed: {err}"),
        )
    })?;
    let compiled = host.compile(&source).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("Rhai no_float compile error [{}]: {err}", err.code()),
        )
    })?;

    let mut hooks = Vec::new();
    for hook in ["on_init", "on_tick", "on_trigger", "on_input", "on_procgen"] {
        if compiled.has_fn(hook) {
            hooks.push(Value::String(hook.into()));
        }
    }

    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(true));
    out.insert("script_id".into(), Value::String(script_id.to_owned()));
    out.insert(
        "source_digest".into(),
        Value::String(bytes_digest_hex(source.as_bytes())),
    );
    out.insert("hooks".into(), Value::Array(hooks));
    out.insert("max_operations".into(), Value::from(limits.max_operations));
    out.insert(
        "max_call_levels".into(),
        Value::from(limits.max_call_levels as u64),
    );
    Ok(out)
}

/// Minimal POD `World` wrapper adapting `CoreParityWorld` to `ScriptedInput<CoreParityInput>`
/// so `ScriptRuntime`, `ProcgenRunner`, and `BotRunner` run deterministically inside the daemon.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
struct DaemonScriptWorld {
    inner: CoreParityWorld,
    last_bot_buttons: u32,
    last_bot_move_x: i16,
    last_bot_move_y: i16,
}

impl DaemonScriptWorld {
    fn new(seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            inner: CoreParityWorld::new(seed, map_hash),
            last_bot_buttons: 0,
            last_bot_move_x: 0,
            last_bot_move_y: 0,
        }
    }

    const fn last_frame_input(&self) -> CoreParityInput {
        CoreParityInput {
            buttons: self.last_bot_buttons,
            move_x: self.last_bot_move_x,
            move_y: self.last_bot_move_y,
        }
    }
}

impl World for DaemonScriptWorld {
    type Input = ScriptedInput<CoreParityInput>;

    fn header(&self) -> &SimHeader {
        self.inner.header()
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        self.inner.header_mut()
    }

    fn step(&mut self, input: &Self::Input) {
        let mut combined = input.input;
        for stamped in input.commands.iter() {
            if stamped.command.kind == "bot_input" {
                let payload = &stamped.command.payload;
                if let Some(owo_engine_script::CommandValue::Int(b)) = payload.get("buttons") {
                    combined.buttons = u32::try_from((*b).max(0)).unwrap_or(u32::MAX);
                }
                if let Some(owo_engine_script::CommandValue::Int(mx)) = payload.get("move_x") {
                    combined.move_x = i16::try_from((*mx).clamp(-32_767, 32_767)).unwrap_or(0);
                }
                if let Some(owo_engine_script::CommandValue::Int(mz)) = payload.get("move_z") {
                    combined.move_y = i16::try_from((*mz).clamp(-32_767, 32_767)).unwrap_or(0);
                }
            }
        }
        self.last_bot_buttons = combined.buttons;
        self.last_bot_move_x = combined.move_x;
        self.last_bot_move_y = combined.move_y;
        self.inner.step(&combined);
    }
}

fn json_to_rhai_dynamic(val: &Value) -> Result<Dynamic, ErrorObject> {
    match val {
        Value::Null => Ok(Dynamic::UNIT),
        Value::Bool(b) => Ok(Dynamic::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Dynamic::from(i))
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).map(Dynamic::from).map_err(|_| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("integer `{u}` exceeds i64::MAX for no_float Rhai"),
                    )
                })
            } else {
                Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "floating-point parameters are forbidden in no_float Rhai scripts",
                ))
            }
        }
        Value::String(s) => Ok(Dynamic::from(s.clone())),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(json_to_rhai_dynamic(item)?);
            }
            Ok(Dynamic::from(out))
        }
        Value::Object(obj) => {
            let mut map = OrderedMap::new();
            for (k, v) in obj {
                map.insert(k.clone().into(), json_to_rhai_dynamic(v)?);
            }
            Ok(Dynamic::from(map))
        }
    }
}

fn rhai_dynamic_to_json(val: &Dynamic) -> Value {
    if val.is_unit() {
        Value::Null
    } else if let Ok(b) = val.as_bool() {
        Value::Bool(b)
    } else if let Ok(i) = val.as_int() {
        Value::from(i)
    } else if let Ok(s) = val.clone().into_immutable_string() {
        Value::String(s.to_string())
    } else {
        Value::String(val.to_string())
    }
}

pub(crate) fn op_script_run(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let script_id_str = args
        .get("script_id")
        .and_then(Value::as_str)
        .unwrap_or("script_0");
    validate_safe_identifier(script_id_str, "script_id")?;
    let source = load_script_source(args, state, "source", "path")?;
    let mode = args.get("mode").and_then(Value::as_str).unwrap_or("eval");
    let seed = args
        .get("seed")
        .and_then(Value::as_u64)
        .unwrap_or(CORE_PARITY_SEED);
    let ticks = args.get("ticks").and_then(Value::as_u64).unwrap_or(10);
    let limits = daemon_script_limits(state);

    let mut out = Map::new();
    out.insert("mode".into(), Value::String(mode.to_owned()));
    out.insert("script_id".into(), Value::String(script_id_str.to_owned()));

    match mode {
        "eval" => {
            let host = ScriptHost::new(limits).map_err(|err| {
                ErrorObject::new(ErrorCode::InternalError, format!("script host: {err}"))
            })?;
            let compiled = host.compile(&source).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("Rhai compile error [{}]: {err}", err.code()),
                )
            })?;
            let mut scope = Scope::new();
            if let Some(params_obj) = args.get("params").and_then(Value::as_object) {
                for (k, v) in params_obj {
                    scope.push_dynamic(k.clone(), json_to_rhai_dynamic(v)?);
                }
            }
            let report = host.eval_with_scope(&mut scope, &compiled).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("Rhai runtime error [{}]: {err}", err.code()),
                )
            })?;
            out.insert("result".into(), rhai_dynamic_to_json(&report.value));
            out.insert("ops_used".into(), Value::from(report.ops_executed));
            Ok(out)
        }
        "hook" => {
            let hook_name = args
                .get("hook")
                .and_then(Value::as_str)
                .unwrap_or("on_tick");
            let sid = ScriptId::try_new(script_id_str).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("invalid script_id: {err}"),
                )
            })?;
            let mut runtime = ScriptRuntime::new(limits, CommandBufferLimits::default())
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            runtime.register_script(sid, &source).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("Rhai register error [{}]: {err}", err.code()),
                )
            })?;
            let world = DaemonScriptWorld::new(seed, CORE_PARITY_MAP_HASH);
            let mut driver = SimDriver::new(world, ScriptedInput::default())
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

            let mut param_map = OrderedMap::new();
            if let Some(params_obj) = args.get("params").and_then(Value::as_object) {
                for (k, v) in params_obj {
                    param_map.insert(k.clone().into(), json_to_rhai_dynamic(v)?);
                }
            }
            let inv = match hook_name {
                "on_init" => HookInvocation::Init,
                "on_trigger" => HookInvocation::Trigger(param_map),
                "on_input" => HookInvocation::Input(param_map),
                _ => HookInvocation::Tick,
            };
            let receipt = runtime
                .step_driver(&mut driver, CoreParityInput::default(), &[inv], |w, q| {
                    q.set_int("tick", i64::try_from(w.header().tick_count).unwrap_or(0));
                    q.set_int("score", i64::from(w.inner.score));
                })
                .map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("Rhai hook error [{}]: {err}", err.code()),
                    )
                })?;

            out.insert("hook".into(), Value::String(hook_name.to_owned()));
            out.insert("tick".into(), Value::from(receipt.tick_receipt.tick));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&receipt.tick_receipt.state_hash)),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&receipt.tick_receipt.chain_hash)),
            );
            out.insert(
                "command_count".into(),
                Value::from(receipt.commands_emitted as u64),
            );
            out.insert("ops_used".into(), Value::from(receipt.total_ops));
            Ok(out)
        }
        "procgen" => {
            let sid = ScriptId::try_new(script_id_str).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("invalid script_id: {err}"),
                )
            })?;
            let mut runner = ProcgenRunner::new(limits, CommandBufferLimits::default())
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            runner.register_recipe(sid, &source).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("procgen recipe error [{}]: {err}", err.code()),
                )
            })?;
            let world = DaemonScriptWorld::new(seed, CORE_PARITY_MAP_HASH);
            let output = runner
                .run_on_world(&world, |w, q| {
                    q.set_int(
                        "world_seed",
                        i64::try_from(w.header().world_seed & 0x7FFF_FFFF_FFFF_FFFF).unwrap_or(0),
                    );
                })
                .map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("procgen run error [{}]: {err}", err.code()),
                    )
                })?;
            out.insert("world_seed".into(), Value::from(output.world_seed));
            out.insert(
                "recipes_executed".into(),
                Value::from(output.recipes_executed as u64),
            );
            out.insert(
                "command_count".into(),
                Value::from(output.commands.len() as u64),
            );
            out.insert("ops_used".into(), Value::from(output.total_ops));
            Ok(out)
        }
        "bot" => {
            let sid = ScriptId::try_new(script_id_str).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("invalid script_id: {err}"),
                )
            })?;
            let mut bot = BotRunner::new(sid, &source, limits, CommandBufferLimits::default())
                .map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("bot init error [{}]: {err}", err.code()),
                    )
                })?;
            let world = DaemonScriptWorld::new(seed, CORE_PARITY_MAP_HASH);
            let mut driver = SimDriver::new(world, ScriptedInput::default())
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            let report = bot
                .run_ticks(
                    &mut driver,
                    ticks,
                    script_id_str,
                    |w, q| {
                        q.set_int("tick", i64::try_from(w.header().tick_count).unwrap_or(0));
                        q.set_int("score", i64::from(w.inner.score));
                    },
                    |_, _| (CoreParityInput::default(), OrderedMap::new()),
                )
                .map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("bot run error [{}]: {err}", err.code()),
                    )
                })?;
            out.insert("ticks_executed".into(), Value::from(report.ticks_executed));
            out.insert("final_tick".into(), Value::from(report.final_tick));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&report.final_state_hash)),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&report.final_chain_hash)),
            );
            out.insert("total_commands".into(), Value::from(report.total_commands));
            out.insert("ops_used".into(), Value::from(report.total_ops));
            Ok(out)
        }
        other => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("unsupported script mode `{other}`"),
        )),
    }
}

pub(crate) fn op_script_hot_reload(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let rel_path = req_str(args, "path")?;
    let resolved = resolve_artifact(&state.dirs, rel_path)?;
    let default_stem = resolved
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("script");
    let script_id_str = args
        .get("script_id")
        .and_then(Value::as_str)
        .unwrap_or(default_stem);
    validate_safe_identifier(script_id_str, "script_id")?;
    let sid = ScriptId::try_new(script_id_str).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("invalid script_id: {err}"),
        )
    })?;

    let limits = daemon_script_limits(state);
    let prev_lkg = lock_unpoisoned(&state.script_lkg)
        .get(script_id_str)
        .cloned()
        .unwrap_or_else(|| "// lkg placeholder".to_owned());
    let mut runtime = ScriptRuntime::new(limits, CommandBufferLimits::default())
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    runtime
        .register_script(sid.clone(), &prev_lkg)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut reloader = FileHotReloader::new(&state.dirs.artifacts).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("FileHotReloader init: {err}"),
        )
    })?;
    reloader.watch_file(sid, rel_path).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("watch_file `{rel_path}` rejected: {err}"),
        )
    })?;

    let report = reloader.poll_and_swap(&mut runtime);
    let mut diagnostics = Vec::new();
    let mut reloaded = !report.applied.is_empty();
    for outcome in &report.staged {
        match outcome {
            ReloadStageOutcome::Staged {
                script_id,
                source_hash,
                ..
            } => {
                reloaded = true;
                diagnostics.push(json!({
                    "status": "staged",
                    "script_id": script_id.as_str(),
                    "source_hash": hex_encode_32(source_hash),
                }));
            }
            ReloadStageOutcome::Unchanged {
                script_id,
                source_hash,
                ..
            } => {
                diagnostics.push(json!({
                    "status": "unchanged",
                    "script_id": script_id.as_str(),
                    "source_hash": hex_encode_32(source_hash),
                }));
            }
            ReloadStageOutcome::RejectedPreservedLkg(diag) => {
                diagnostics.push(json!({
                    "status": "rejected_preserved_lkg",
                    "script_id": diag.script_id.as_str(),
                    "error_code": diag.error.code().to_string(),
                    "error": diag.error.to_string(),
                }));
            }
        }
    }
    if reloaded && let Ok(new_src) = read_bounded_utf8(&resolved, MAX_SCRIPT_BYTES) {
        lock_unpoisoned(&state.script_lkg).insert(script_id_str.to_owned(), new_src);
    }

    let mut out = Map::new();
    out.insert("script_id".into(), Value::String(script_id_str.to_owned()));
    out.insert("path".into(), Value::String(rel_path.to_owned()));
    out.insert("reloaded".into(), Value::Bool(reloaded));
    out.insert(
        "applied_count".into(),
        Value::from(report.applied.len() as u64),
    );
    out.insert("diagnostics".into(), Value::Array(diagnostics));
    Ok(out)
}

/// Result of recording a deterministic Rhai bot `.tape` (`GAP-02`).
pub(crate) struct RhaiBotTapeResult {
    pub tape: owo_engine_sim::Tape,
    pub state_hash: [u8; 32],
    pub chain_hash: [u8; 32],
    pub total_ops: u64,
    pub total_commands: u64,
}

/// Records a deterministic `.tape` driven by a `no_float` Rhai bot script (`GAP-02`).
pub(crate) fn record_rhai_bot_tape(
    script_source: &str,
    seed: u64,
    map_hash: [u8; 32],
    tick_rate_hz: u16,
    ticks: u64,
    state: &DaemonState,
) -> Result<RhaiBotTapeResult, ErrorObject> {
    let limits = daemon_script_limits(state);
    let sid = ScriptId::try_new("bot_recorder")
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut bot = BotRunner::new(sid, script_source, limits, CommandBufferLimits::default())
        .map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("Rhai bot compile error [{}]: {err}", err.code()),
            )
        })?;

    let mut driver = SimDriver::new(
        DaemonScriptWorld::new(seed, map_hash),
        ScriptedInput::default(),
    )
    .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut core_driver = SimDriver::new(
        CoreParityWorld::new(seed, map_hash),
        CoreParityInput::default(),
    )
    .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut builder = TapeBuilder::new(tick_rate_hz, 8, seed, map_hash)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut total_ops = 0u64;
    let mut total_commands = 0u64;

    for tick in 0..ticks {
        let mut bot_in = OrderedMap::new();
        bot_in.insert(
            "tick".into(),
            Dynamic::from(i64::try_from(tick).unwrap_or(i64::MAX)),
        );
        let receipt = bot
            .step(&mut driver, CoreParityInput::default(), bot_in, |w, q| {
                q.set_int("tick", i64::try_from(w.header().tick_count).unwrap_or(0));
                q.set_int("score", i64::from(w.inner.score));
            })
            .map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("Rhai bot fault at tick {tick}: {err}"),
                )
            })?;
        total_ops = total_ops.saturating_add(receipt.total_ops);
        total_commands = total_commands.saturating_add(receipt.commands_emitted as u64);

        let frame_input = driver.world().last_frame_input();
        core_driver.set_input(frame_input);
        let _ = core_driver
            .try_tick()
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
        builder
            .push_frame(&frame_input.to_le_bytes())
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    }

    let tape = builder.finish(core_driver.chain_hash());
    Ok(RhaiBotTapeResult {
        tape,
        state_hash: core_driver.state_hash(),
        chain_hash: core_driver.chain_hash(),
        total_ops,
        total_commands,
    })
}

// ---------------------------------------------------------------------------
// GAP-03: .lpak Asset Baker & Inspector
// ---------------------------------------------------------------------------

pub(crate) fn op_asset_bake(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let project_name = args
        .get("project_name")
        .and_then(Value::as_str)
        .unwrap_or("default");
    validate_safe_identifier(project_name, "project_name")?;

    let default_out_dir = format!("bakes/{project_name}");
    let output_dir = args
        .get("output_dir")
        .and_then(Value::as_str)
        .unwrap_or(&default_out_dir);

    let scene = if let Some(scene_rel) = args.get("scene_path").and_then(Value::as_str) {
        let resolved = resolve_artifact(&state.dirs, scene_rel)?;
        let raw = read_bounded_utf8(&resolved, MAX_SCENE_FILE_BYTES)?;
        let fmt = infer_scene_format(Some(scene_rel), None)?;
        SceneIr::from_format(&raw, fmt).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("failed to parse scene `{scene_rel}`: {err}"),
            )
        })?
    } else {
        lock_unpoisoned(&state.editor_bus).scene().clone()
    };

    let budgets = BakeBudgets::default();
    let mut colliders = Vec::new();
    if let Some(glb_rel) = args.get("glb_path").and_then(Value::as_str) {
        let resolved = resolve_artifact(&state.dirs, glb_rel)?;
        let glb_bytes = read_bounded_bytes(&resolved, MAX_GLB_BYTES)?;
        let extracted =
            extract_sim_colliders_from_glb(glb_rel, &glb_bytes, SurfaceTag::Ground, &budgets)
                .map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("GLB collider extraction failed: {err}"),
                    )
                })?;
        colliders.extend(extracted);
    }

    let mut scripts = BTreeMap::new();
    for entity in &scene.entities {
        for comp in entity.components.values() {
            if let ComponentIr::ScriptRef { script_path, .. } = comp {
                scripts.insert(script_path.clone(), format!("// ref: {}", entity.id));
            }
        }
    }

    let mut base_palette = [[0u8; 4]; 256];
    for (idx, entry) in base_palette.iter_mut().enumerate() {
        let v = u8::try_from(idx).unwrap_or(255);
        *entry = [v, v, v, 255];
    }

    let world_seed = args
        .get("world_seed")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| scene.world_seed.cast_unsigned());

    let input = BakerInput {
        world_seed,
        colliders,
        triggers: Vec::new(),
        scripts,
        base_palette,
        core_fallback_meshes: Vec::new(),
        chunks: BTreeMap::new(),
    };

    let baked = bake_project(&input, &budgets).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("bake_project failed: {err}"),
        )
    })?;

    let core_rel = format!("{output_dir}/core.lpak");
    let core_dest = resolve_scoped_artifact(&state.dirs, &core_rel, "bakes")?;
    write_artifact_bytes(&core_dest, &baked.core_bytes, 0o600)?;

    let mut chunk_entries = Vec::new();
    for (zone, chunk) in &baked.chunks {
        let chunk_rel = format!("{output_dir}/{}", chunk.filename);
        let chunk_dest = resolve_scoped_artifact(&state.dirs, &chunk_rel, "bakes")?;
        write_artifact_bytes(&chunk_dest, &chunk.bytes, 0o600)?;
        chunk_entries.push(json!({
            "zone": zone,
            "path": chunk_rel,
            "bytes": chunk.bytes.len() as u64,
            "content_hash": hex_encode_32(&chunk.content_hash),
        }));
    }

    let within_budget =
        u64::try_from(baked.core_bytes.len()).unwrap_or(u64::MAX) <= DEFAULT_MAX_CORE_PACK_BYTES;
    let mut out = Map::new();
    out.insert(
        "project_name".into(),
        Value::String(project_name.to_owned()),
    );
    out.insert("output_dir".into(), Value::String(output_dir.to_owned()));
    out.insert("core_lpak_path".into(), Value::String(core_rel));
    out.insert(
        "core_bytes".into(),
        Value::from(baked.core_bytes.len() as u64),
    );
    out.insert(
        "core_sim_hash".into(),
        Value::String(hex_encode_32(&baked.core_sim_hash)),
    );
    out.insert(
        "core_content_hash".into(),
        Value::String(hex_encode_32(&baked.core_content_hash)),
    );
    out.insert(
        "collider_triangles".into(),
        Value::from(input.colliders.len() as u64),
    );
    out.insert(
        "chunk_count".into(),
        Value::from(chunk_entries.len() as u64),
    );
    out.insert("chunks".into(), Value::Array(chunk_entries));
    out.insert("within_budget".into(), Value::Bool(within_budget));
    Ok(out)
}

pub(crate) fn op_asset_inspect(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let rel_path = req_str(args, "path")?;
    let resolved = resolve_artifact(&state.dirs, rel_path)?;
    let bytes = read_bounded_bytes(&resolved, MAX_LPAK_INSPECT_BYTES)?;
    let archive = LpakArchive::parse(&bytes).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("invalid .lpak `{rel_path}`: {err}"),
        )
    })?;

    let header = archive.header();
    let mut sections = Vec::new();
    for entry in archive.sections() {
        let tag = owo_engine_asset::SectionTag::from_u32(entry.tag)
            .map_or_else(|| format!("0x{:08x}", entry.tag), |t| format!("{t:?}"));
        sections.push(json!({
            "tag": tag,
            "offset": entry.offset,
            "stored_size": entry.stored_size,
            "raw_size": entry.raw_size,
        }));
    }

    let mut out = Map::new();
    out.insert("path".into(), Value::String(rel_path.to_owned()));
    out.insert("version".into(), Value::from(header.version));
    out.insert(
        "pack_kind".into(),
        Value::String(format!("{:?}", archive.pack_kind())),
    );
    out.insert("bytes".into(), Value::from(bytes.len() as u64));
    out.insert(
        "within_core_budget".into(),
        Value::Bool(u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= DEFAULT_MAX_CORE_PACK_BYTES),
    );
    out.insert("section_count".into(), Value::from(sections.len() as u64));
    out.insert("sections".into(), Value::Array(sections));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    Ok(out)
}

// ---------------------------------------------------------------------------
// GAP-05: JobPool & Blender Bridge RPCs
// ---------------------------------------------------------------------------

pub(crate) fn op_job_submit(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let kind_str = req_str(args, "kind")?;
    let kind = match kind_str {
        "build" => JobKind::Build,
        "bake" => JobKind::Bake,
        "soak" => JobKind::Soak,
        "subprocess" => JobKind::Subprocess,
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported job kind `{other}`"),
            ));
        }
    };
    let label = args
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or(kind_str);
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000);

    let job_id = if kind == JobKind::Subprocess {
        let bin_name = req_str(args, "binary")?;
        let binary = AllowedBinary::parse(bin_name)
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        let argv: Vec<String> = match args.get("args").and_then(|v| v.get("argv")) {
            Some(Value::Array(items)) => {
                let mut out_args = Vec::with_capacity(items.len());
                for item in items {
                    let Some(s) = item.as_str() else {
                        return Err(ErrorObject::new(
                            ErrorCode::InvalidParams,
                            "args.argv entries must be strings",
                        ));
                    };
                    out_args.push(s.to_owned());
                }
                out_args
            }
            Some(_) => {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "args.argv must be a JSON array of strings",
                ));
            }
            None => vec!["--version".into()],
        };
        validate_safe_job_subprocess_argv(binary, &argv)?;
        let cfg = state.config_snapshot();
        let binary_override = if binary == AllowedBinary::Blender {
            cfg.blender.binary_path.map(PathBuf::from)
        } else {
            None
        };
        let spec = SubprocessSpec {
            binary,
            binary_override,
            args: argv,
            workspace_root: state.dirs.artifacts.clone(),
            working_dir: state.dirs.artifacts.clone(),
            timeout_ms,
        };
        state
            .job_pool
            .submit_subprocess(kind, label, spec)
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?
    } else {
        let ticks = args
            .get("args")
            .and_then(|v| v.get("ticks"))
            .and_then(Value::as_u64)
            .unwrap_or(60)
            .clamp(1, 10_000);
        let seed = args
            .get("args")
            .and_then(|v| v.get("seed"))
            .and_then(Value::as_u64)
            .unwrap_or(CORE_PARITY_SEED);
        let label_owned = label.to_owned();
        state
            .job_pool
            .submit(kind, label, move |ctx| {
                if ctx.is_cancelled() {
                    return Err(crate::error::DaemonError::JobCancelled(ctx.job_id.clone()));
                }
                let tape = owo_engine_sim::record_core_parity_tape(
                    seed,
                    CORE_PARITY_MAP_HASH,
                    CORE_PARITY_TICK_RATE_HZ,
                    ticks,
                )
                .map_err(|err| crate::error::DaemonError::ConfigParse(err.to_string()))?;
                let rep = owo_engine_sim::verify_core_parity_tape(&tape)
                    .map_err(|err| crate::error::DaemonError::ConfigParse(err.to_string()))?;
                Ok(JobOutcome {
                    exit_code: Some(0),
                    summary: format!(
                        "{label_owned}: ticks={} state_hash={}",
                        rep.ticks_verified,
                        hex_encode_32(&rep.final_state_hash)
                    ),
                })
            })
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?
    };

    let record = state.job_pool.get(&job_id).ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("submitted job `{job_id}` missing from pool"),
        )
    })?;
    to_object_map(&record)
}

fn validate_safe_job_subprocess_argv(
    binary: AllowedBinary,
    argv: &[String],
) -> Result<(), ErrorObject> {
    let allowed = match binary {
        AllowedBinary::Cargo => matches!(
            argv.first().map(String::as_str),
            Some("--version" | "metadata")
        ),
        AllowedBinary::WasmOpt => matches!(argv.first().map(String::as_str), Some("--version")),
        AllowedBinary::Blender => matches!(argv.first().map(String::as_str), Some("--version")),
    };
    if !allowed {
        return Err(ErrorObject::new(
            ErrorCode::PolicyDenied,
            format!(
                "job_submit subprocess `{}` only permits read-only inspection flags (use build_publish_wasm or blender_export for builds/exports)",
                binary.as_str()
            ),
        ));
    }
    Ok(())
}

pub(crate) fn op_job_status(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let job_id = req_str(args, "job_id")?;
    validate_safe_identifier(job_id, "job_id")?;
    let record = state.job_pool.get(job_id).ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("unknown job_id `{job_id}`"),
        )
    })?;
    to_object_map(&record)
}

pub(crate) fn op_job_list(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let filter = match args.get("status").and_then(Value::as_str) {
        None => None,
        Some("queued") => Some(JobStatus::Queued),
        Some("running") => Some(JobStatus::Running),
        Some("succeeded") => Some(JobStatus::Succeeded),
        Some("failed") => Some(JobStatus::Failed),
        Some("cancelled") => Some(JobStatus::Cancelled),
        Some(other) => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported job status `{other}`"),
            ));
        }
    };
    let jobs = state.job_pool.list(filter);
    let jobs_val = serde_json::to_value(&jobs)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let stats_val = serde_json::to_value(state.job_pool.stats())
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("count".into(), Value::from(jobs.len() as u64));
    out.insert("jobs".into(), jobs_val);
    out.insert("stats".into(), stats_val);
    Ok(out)
}

pub(crate) fn op_job_cancel(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let job_id = req_str(args, "job_id")?;
    validate_safe_identifier(job_id, "job_id")?;
    let status = state
        .job_pool
        .cancel(job_id)
        .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
    let record = state.job_pool.get(job_id);
    let rec_val = serde_json::to_value(&record)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("job_id".into(), Value::String(job_id.to_owned()));
    out.insert(
        "status".into(),
        serde_json::to_value(status).unwrap_or(Value::Null),
    );
    out.insert("record".into(), rec_val);
    Ok(out)
}

pub(crate) fn op_blender_export(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let blend_rel = req_str(args, "blend_path")?;
    let output_rel = req_str(args, "output_path")?;
    let blend_abs = resolve_artifact(&state.dirs, blend_rel)?;
    let output_abs = resolve_scoped_artifact(&state.dirs, output_rel, "meshes")?;

    let cfg = state.config_snapshot();
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| u64::from(cfg.blender.timeout_secs).saturating_mul(1_000));
    let dry_run = args
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let binary_override = match cfg.blender.binary_path.as_deref() {
        Some(raw) => {
            let p = PathBuf::from(raw);
            let _ = validate_binary_override(AllowedBinary::Blender, &p)
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            Some(p)
        }
        None => None,
    };

    let export_script = state.dirs.jobs.join("blender_export.py");
    let script_body = b"import sys, bpy\nout = sys.argv[-1]\nbpy.ops.export_scene.gltf(filepath=out, export_format='GLB')\n";
    write_artifact_bytes(&export_script, script_body, 0o600)?;

    let argv = vec![
        "--background".to_owned(),
        blend_abs.display().to_string(),
        "--factory-startup".to_owned(),
        "--python".to_owned(),
        export_script.display().to_string(),
        "--".to_owned(),
        output_abs.display().to_string(),
    ];

    let spec = SubprocessSpec {
        binary: AllowedBinary::Blender,
        binary_override,
        args: argv,
        workspace_root: state.dirs.artifacts.clone(),
        working_dir: state.dirs.artifacts.clone(),
        timeout_ms,
    };
    let validated = spec
        .validate()
        .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;

    let mut out = Map::new();
    out.insert("blend_path".into(), Value::String(blend_rel.to_owned()));
    out.insert("output_path".into(), Value::String(output_rel.to_owned()));
    out.insert(
        "executable".into(),
        Value::String(validated.executable.display().to_string()),
    );
    out.insert("dry_run".into(), Value::Bool(dry_run));

    if !dry_run {
        let job_id = state
            .job_pool
            .submit_subprocess(
                JobKind::Subprocess,
                format!("blender_export:{blend_rel}"),
                spec,
            )
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        out.insert("job_id".into(), Value::String(job_id));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// GAP-12: WorkspaceWatcher Status & Atomic Reload
// ---------------------------------------------------------------------------

pub(crate) fn op_watcher_status(state: &DaemonState) -> Result<Map<String, Value>, ErrorObject> {
    let guard = lock_unpoisoned(&state.watcher);
    let mut out = Map::new();
    if let Some(watcher) = guard.as_ref() {
        out.insert("active".into(), Value::Bool(true));
        out.insert(
            "stats".into(),
            serde_json::to_value(watcher.stats())
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
        );
        let events = watcher.recent_events();
        out.insert("event_count".into(), Value::from(events.len() as u64));
        out.insert(
            "recent_events".into(),
            serde_json::to_value(&events)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
        );
    } else {
        out.insert("active".into(), Value::Bool(false));
        out.insert("event_count".into(), Value::from(0u64));
        out.insert("recent_events".into(), Value::Array(Vec::new()));
    }
    Ok(out)
}

pub(crate) fn op_watcher_reload(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let path_opt = args.get("path").and_then(Value::as_str);
    let debounce_ms = args
        .get("debounce_ms")
        .and_then(Value::as_u64)
        .unwrap_or(50);
    let want_start = args.get("start").and_then(Value::as_bool).unwrap_or(false);

    let mut out = Map::new();
    if want_start {
        let cfg = WorkspaceWatcherConfig {
            workspace_root: state.dirs.artifacts.clone(),
            watched_scene_rel: path_opt.map(PathBuf::from),
            debounce_ms,
        };
        let watcher = WorkspaceWatcher::start(cfg, Arc::clone(&state.editor_bus))
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        let prev = lock_unpoisoned(&state.watcher).replace(watcher);
        if let Some(old) = prev {
            old.shutdown();
        }
        out.insert("watcher_started".into(), Value::Bool(true));
    }

    if let Some(rel) = path_opt {
        let canonical_root = fs::canonicalize(&state.dirs.artifacts).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("canonicalize artifacts: {err}"),
            )
        })?;
        let rev = atomic_reload_scene(&canonical_root, Path::new(rel), &state.editor_bus).map_err(
            |err| {
                let code = match err {
                    crate::error::DaemonError::SecretRejected(_) => ErrorCode::SecretRejected,
                    _ => ErrorCode::InvalidParams,
                };
                ErrorObject::new(code, err.to_string())
            },
        )?;
        out.insert("reloaded".into(), Value::Bool(true));
        out.insert("path".into(), Value::String(rel.to_owned()));
        out.insert("revision".into(), Value::from(rev));
    } else {
        out.insert("reloaded".into(), Value::Bool(false));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// GAP-06: Active-Scene PIE Control
// ---------------------------------------------------------------------------

pub(crate) fn op_pie_control(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let action = req_str(args, "action")?;
    let mut pie = lock_unpoisoned(&state.pie_session);
    let mut out = Map::new();
    out.insert("action".into(), Value::String(action.to_owned()));

    match action {
        "play" => {
            let scene = lock_unpoisoned(&state.editor_bus).scene().clone();
            let summary = pie
                .start_play(&scene, &ValidationContext::default())
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert(
                "pre_play_state_hash".into(),
                Value::String(hex_encode_32(&summary.pre_play_state_hash)),
            );
            out.insert(
                "map_hash".into(),
                Value::String(hex_encode_32(&summary.map_hash)),
            );
            out.insert("entity_count".into(), Value::from(summary.entity_count));
        }
        "pause" => {
            pie.pause()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        }
        "resume" => {
            pie.resume()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        }
        "step_forward" => {
            let ticks = args.get("ticks").and_then(Value::as_u64).unwrap_or(1);
            let input = parse_baked_input(args);
            for _ in 0..ticks {
                pie.step_forward(input)
                    .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            }
            out.insert("steps".into(), Value::from(ticks));
        }
        "step_backward" => {
            pie.step_backward()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        }
        "stop" => {
            let report = pie
                .stop_and_restore()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("restored_tick".into(), Value::from(report.restored_tick));
            out.insert(
                "pre_play_state_hash".into(),
                Value::String(hex_encode_32(&report.pre_play_state_hash)),
            );
            out.insert(
                "restored_state_hash".into(),
                Value::String(hex_encode_32(&report.restored_state_hash)),
            );
            out.insert("exact_match".into(), Value::Bool(report.exact_match));
            out.insert(
                "ticks_elapsed_before_stop".into(),
                Value::from(report.ticks_elapsed_before_stop),
            );
        }
        "status" => {}
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported PIE action `{other}`"),
            ));
        }
    }

    out.insert(
        "mode".into(),
        serde_json::to_value(pie.mode()).unwrap_or(Value::Null),
    );
    out.insert("tick".into(), Value::from(pie.tick()));
    if let Some(sh) = pie.state_hash() {
        out.insert("state_hash".into(), Value::String(hex_encode_32(&sh)));
    }
    if let Some(ch) = pie.chain_hash() {
        out.insert("chain_hash".into(), Value::String(hex_encode_32(&ch)));
    }
    Ok(out)
}

fn parse_baked_input(args: &Map<String, Value>) -> BakedInput {
    let move_x = args
        .get("move_x")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    let move_z = args
        .get("move_z")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    let input_ref_yaw = args
        .get("input_ref_yaw")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let buttons = args
        .get("buttons")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    BakedInput {
        move_x,
        move_z,
        input_ref_yaw,
        buttons,
    }
}

// ---------------------------------------------------------------------------
// GAP-07: Replay Scrubber (Load / Seek / Edit-and-Re-simulate)
// ---------------------------------------------------------------------------

pub(crate) fn op_replay_scrub(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let action = req_str(args, "action")?;
    let mut slot = lock_unpoisoned(&state.replay_scrubber);
    let mut out = Map::new();
    out.insert("action".into(), Value::String(action.to_owned()));

    match action {
        "load" => {
            let ticks = usize::try_from(args.get("ticks").and_then(Value::as_u64).unwrap_or(60))
                .unwrap_or(60);
            let tick_rate_hz = args
                .get("tick_rate_hz")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .unwrap_or(CORE_PARITY_TICK_RATE_HZ);
            let scene = lock_unpoisoned(&state.editor_bus).scene().clone();
            let inputs = vec![parse_baked_input(args); ticks];
            let scrubber = ReplayScrubber::from_scene(
                &scene,
                &ValidationContext::default(),
                tick_rate_hz,
                inputs,
                PIE_DEFAULT_SNAPSHOT_CAPACITY,
            )
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("total_ticks".into(), Value::from(scrubber.total_ticks()));
            out.insert("cursor_tick".into(), Value::from(scrubber.cursor_tick()));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&scrubber.state_hash())),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&scrubber.chain_hash())),
            );
            *slot = Some(scrubber);
            Ok(out)
        }
        "seek" => {
            let target_tick = args
                .get("target_tick")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        "replay_scrub seek requires `target_tick`",
                    )
                })?;
            let scrubber = slot.as_mut().ok_or_else(|| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "no active replay scrubber; call action=load first",
                )
            })?;
            let res = scrubber
                .seek(target_tick)
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("tick".into(), Value::from(res.tick));
            out.insert("total_ticks".into(), Value::from(res.total_ticks));
            out.insert("ticks_replayed".into(), Value::from(res.ticks_replayed));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&res.state_hash)),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&res.chain_hash)),
            );
            Ok(out)
        }
        "edit_resim" => {
            let target_tick = args
                .get("target_tick")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        "replay_scrub edit_resim requires `target_tick`",
                    )
                })?;
            let scrubber = slot.as_mut().ok_or_else(|| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "no active replay scrubber; call action=load first",
                )
            })?;
            let new_input = parse_baked_input(args);
            let rep = scrubber
                .edit_input_and_resimulate(target_tick, new_input)
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert(
                "edited_tick_index".into(),
                Value::from(rep.edited_tick_index),
            );
            out.insert("total_ticks".into(), Value::from(rep.total_ticks));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&rep.final_state_hash)),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&rep.final_chain_hash)),
            );
            out.insert(
                "frame_bytes".into(),
                Value::from(baked_input_to_le_bytes(new_input).len() as u64),
            );
            Ok(out)
        }
        "status" => {
            if let Some(scrubber) = slot.as_ref() {
                out.insert("loaded".into(), Value::Bool(true));
                out.insert("total_ticks".into(), Value::from(scrubber.total_ticks()));
                out.insert("cursor_tick".into(), Value::from(scrubber.cursor_tick()));
                out.insert(
                    "state_hash".into(),
                    Value::String(hex_encode_32(&scrubber.state_hash())),
                );
                out.insert(
                    "chain_hash".into(),
                    Value::String(hex_encode_32(&scrubber.chain_hash())),
                );
            } else {
                out.insert("loaded".into(), Value::Bool(false));
            }
            Ok(out)
        }
        other => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("unsupported replay_scrub action `{other}`"),
        )),
    }
}

// ---------------------------------------------------------------------------
// GAP-08: Live Agent Mirror / Takeover
// ---------------------------------------------------------------------------

pub(crate) fn op_mirror_status(state: &DaemonState) -> Result<Map<String, Value>, ErrorObject> {
    let mirror = lock_unpoisoned(&state.mirror);
    let mut out = Map::new();
    out.insert(
        "owner".into(),
        serde_json::to_value(mirror.owner())
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
    );
    out.insert("command_seq".into(), Value::from(mirror.command_seq()));
    out.insert(
        "agent_selected_entity".into(),
        mirror
            .agent_selected_entity()
            .map_or(Value::Null, |s| Value::String(s.to_owned())),
    );
    out.insert(
        "agent_camera".into(),
        serde_json::to_value(mirror.agent_camera())
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
    );
    out.insert("play_tick".into(), Value::from(mirror.play_tick()));
    out.insert(
        "play_state_hash".into(),
        Value::String(hex_encode_32(&mirror.play_state_hash())),
    );
    let inp = mirror.last_input();
    out.insert(
        "last_input".into(),
        json!({
            "buttons": inp.buttons,
            "move_x": inp.move_x,
            "move_z": inp.move_z,
        }),
    );
    let feed: Vec<Value> = mirror
        .activity_feed()
        .iter()
        .rev()
        .take(32)
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();
    out.insert("activity_feed".into(), Value::Array(feed));
    Ok(out)
}

pub(crate) fn op_mirror_control(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let action = req_str(args, "action")?;
    let mut mirror = lock_unpoisoned(&state.mirror);
    let mut out = Map::new();
    out.insert("action".into(), Value::String(action.to_owned()));

    match action {
        "watch_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            let seq = mirror
                .release_to_agent(agent_id)
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("seq".into(), Value::from(seq));
            out.insert(
                "owner".into(),
                serde_json::to_value(mirror.owner()).unwrap_or(Value::Null),
            );
        }
        "take_over" => {
            let has_override = args.contains_key("buttons")
                || args.contains_key("move_x")
                || args.contains_key("move_z");
            let override_input = if has_override {
                let buttons = args
                    .get("buttons")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                let move_x = args
                    .get("move_x")
                    .and_then(Value::as_i64)
                    .and_then(|v| i16::try_from(v).ok())
                    .unwrap_or(0);
                let move_z = args
                    .get("move_z")
                    .and_then(Value::as_i64)
                    .and_then(|v| i16::try_from(v).ok())
                    .unwrap_or(0);
                Some(InputSnapshot::new(buttons, move_x, move_z))
            } else {
                None
            };
            let receipt = mirror.human_takeover(override_input);
            out.insert("seq".into(), Value::from(receipt.seq));
            out.insert(
                "previous_owner".into(),
                serde_json::to_value(&receipt.previous_owner).unwrap_or(Value::Null),
            );
            out.insert(
                "owner".into(),
                serde_json::to_value(mirror.owner()).unwrap_or(Value::Null),
            );
            out.insert("tick".into(), Value::from(receipt.tick));
            out.insert(
                "handed_off_input".into(),
                json!({
                    "buttons": receipt.handed_off_input.buttons,
                    "move_x": receipt.handed_off_input.move_x,
                    "move_z": receipt.handed_off_input.move_z,
                }),
            );
        }
        "set_camera" | "set_selection" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            // Ensure agent owns control temporarily if updating agent camera/selection focus.
            let was_human = matches!(mirror.owner(), owo_engine_editor_ir::ControlOwner::Human);
            if was_human {
                mirror
                    .release_to_agent(agent_id)
                    .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            }
            let prev_cam = mirror.agent_camera().clone();
            let entity_id = args
                .get("entity_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(prev_cam.entity_id);
            let cam = AgentCameraFocus {
                entity_id: entity_id.clone(),
                position_bits: [
                    args.get("position_x_bits")
                        .and_then(Value::as_i64)
                        .unwrap_or(prev_cam.position_bits[0]),
                    args.get("position_y_bits")
                        .and_then(Value::as_i64)
                        .unwrap_or(prev_cam.position_bits[1]),
                    args.get("position_z_bits")
                        .and_then(Value::as_i64)
                        .unwrap_or(prev_cam.position_bits[2]),
                ],
                yaw_bam: args
                    .get("yaw_bam")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(prev_cam.yaw_bam),
            };
            let tick = mirror.play_tick();
            let last_input = mirror.last_input();
            let hash = mirror.play_state_hash();
            let tick_res =
                mirror.apply_agent_play_tick(agent_id, tick, last_input, hash, Some(cam.clone()));
            if was_human {
                let _ = mirror.human_takeover(None);
            }
            let seq = tick_res
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("seq".into(), Value::from(seq));
            out.insert(
                "agent_camera".into(),
                serde_json::to_value(&cam).unwrap_or(Value::Null),
            );
            out.insert(
                "selected_entity".into(),
                entity_id.map_or(Value::Null, Value::String),
            );
        }
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported mirror_control action `{other}`"),
            ));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// GAP-10: Deterministic Integer Raycast Picking
// ---------------------------------------------------------------------------

pub(crate) fn op_viewport_pick(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let origin = IrWorldVec3::from_bits(
        args.get("origin_x_bits")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        args.get("origin_y_bits")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        args.get("origin_z_bits")
            .and_then(Value::as_i64)
            .unwrap_or(-5 * 65_536),
    );
    let direction = IrFixedVec3::from_bits(
        args.get("dir_x_bits")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(0),
        args.get("dir_y_bits")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(0),
        args.get("dir_z_bits")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(65_536),
    );

    let ray = owo_engine_editor_ir::IntRay::new(origin, direction);
    let bus = lock_unpoisoned(&state.editor_bus);
    let hit = raycast_pick_scene(bus.scene(), &ray);

    let mut out = Map::new();
    out.insert("matched".into(), Value::Bool(hit.is_some()));
    out.insert(
        "hit".into(),
        match hit {
            Some(h) => serde_json::to_value(&h)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
            None => Value::Null,
        },
    );
    Ok(out)
}

// ---------------------------------------------------------------------------
// GAP-11: Kit & Artifacts Discovery
// ---------------------------------------------------------------------------

pub(crate) fn op_kit_list() -> Result<Map<String, Value>, ErrorObject> {
    let items = default_modular_kit();
    let items_val = serde_json::to_value(&items)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut out = Map::new();
    out.insert("count".into(), Value::from(items.len() as u64));
    out.insert("items".into(), items_val);
    Ok(out)
}

pub(crate) fn op_artifacts_list(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let subdir = args.get("subdir").and_then(Value::as_str);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(256)
        .clamp(1, 1_024);

    let canonical_artifacts = fs::canonicalize(&state.dirs.artifacts).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("canonicalize artifacts: {err}"),
        )
    })?;
    let root = match subdir {
        Some(rel) => {
            let resolved = resolve_artifact(&state.dirs, rel)?;
            if resolved.exists() {
                fs::canonicalize(&resolved).map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("canonicalize subdir: {err}"),
                    )
                })?
            } else {
                resolved
            }
        }
        None => canonical_artifacts.clone(),
    };

    let mut collected: Vec<(String, u64)> = Vec::new();
    if root.exists() && root.is_dir() {
        walk_artifacts_sorted(&canonical_artifacts, &root, &mut collected, limit + 1)?;
    }
    collected.sort_by(|a, b| a.0.cmp(&b.0));
    let truncated = collected.len() > limit;
    collected.truncate(limit);

    let entries: Vec<Value> = collected
        .into_iter()
        .map(|(path, bytes)| json!({ "path": path, "bytes": bytes }))
        .collect();

    let mut out = Map::new();
    out.insert(
        "root_subdir".into(),
        Value::String(subdir.unwrap_or("").to_owned()),
    );
    out.insert("count".into(), Value::from(entries.len() as u64));
    out.insert("truncated".into(), Value::Bool(truncated));
    out.insert("entries".into(), Value::Array(entries));
    Ok(out)
}

fn walk_artifacts_sorted(
    artifacts_root: &Path,
    dir: &Path,
    out: &mut Vec<(String, u64)>,
    cap: usize,
) -> Result<(), ErrorObject> {
    if out.len() >= cap {
        return Ok(());
    }
    let read_dir = fs::read_dir(dir).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("read_dir `{}`: {err}", dir.display()),
        )
    })?;
    let mut children: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
    children.sort();
    for path in children {
        if out.len() >= cap {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_artifacts_sorted(artifacts_root, &path, out, cap)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(artifacts_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, meta.len()));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GAP-13: Approval List & Deny (Agent/CLI Surface; Confirm stays human-only)
// ---------------------------------------------------------------------------

pub(crate) fn op_approval_list(state: &DaemonState) -> Result<Map<String, Value>, ErrorObject> {
    let cards = state.approvals.list();
    let cards_val = serde_json::to_value(&cards)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut out = Map::new();
    out.insert("count".into(), Value::from(cards.len() as u64));
    out.insert("approvals".into(), cards_val);
    Ok(out)
}

pub(crate) fn op_approval_deny(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let approval_id = req_str(args, "approval_id")?;
    let card = state.approvals.deny(approval_id)?;
    let mut out = to_object_map(&card)?;
    out.insert("denied".into(), Value::Bool(true));
    Ok(out)
}
