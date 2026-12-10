//! Scene IR load/save (GAP-01) and sandboxed `no_float` Rhai scripting (GAP-02).

use std::fs;
use std::path::Path;

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_editor_ir::SceneFormat;
use owo_engine_script::{
    BotRunner, CommandBufferLimits, Dynamic, FileHotReloader, HookInvocation, OrderedMap,
    ProcgenRunner, ReloadStageOutcome, Scope, ScriptHost, ScriptId, ScriptLimits, ScriptRuntime,
    ScriptedInput,
};
use owo_engine_sim::{
    CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CoreParityInput, CoreParityWorld, SimDriver, SimHeader,
    TapeBuilder, World, hex_encode_32,
};
use serde_json::{Map, Value, json};

use crate::control::DaemonState;
use crate::engine_ops::{
    read_bounded_utf8, req_str, resolve_artifact, resolve_scoped_artifact,
    validate_safe_identifier, write_artifact_bytes,
};
use crate::limits::{bytes_digest_hex, contains_secret_pattern, lock_unpoisoned};
use crate::watcher::{MAX_SCENE_FILE_BYTES, atomic_reload_scene};

const MAX_SCRIPT_BYTES: usize = 64 * 1024;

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

pub(super) fn infer_scene_format(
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
