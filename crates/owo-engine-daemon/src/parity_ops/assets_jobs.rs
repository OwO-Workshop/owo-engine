//! `.lpak` asset baker/inspector (GAP-03), `JobPool`/Blender bridge (GAP-05), and `WorkspaceWatcher` (GAP-12).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_asset::{
    BakeBudgets, BakerInput, DEFAULT_MAX_CORE_PACK_BYTES, LpakArchive, bake_project,
    extract_sim_colliders_from_glb,
};
use owo_engine_editor_ir::{ComponentIr, SceneIr};
use owo_engine_sim::{
    CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ, SurfaceTag, hex_encode_32,
};
use serde_json::{Map, Value, json};

use crate::control::{DaemonState, to_object_map};
use crate::engine_ops::{
    read_bounded_bytes, read_bounded_utf8, req_str, resolve_artifact, resolve_scoped_artifact,
    validate_safe_identifier, write_artifact_bytes,
};
use crate::jobs::{JobKind, JobOutcome, JobStatus};
use crate::limits::{bytes_digest_hex, lock_unpoisoned};
use crate::subprocess::{AllowedBinary, SubprocessSpec, validate_binary_override};
use crate::watcher::{
    MAX_SCENE_FILE_BYTES, WorkspaceWatcher, WorkspaceWatcherConfig, atomic_reload_scene,
};

use super::scene_script::infer_scene_format;

const MAX_GLB_BYTES: usize = 16 * 1024 * 1024;
const MAX_LPAK_INSPECT_BYTES: usize = 32 * 1024 * 1024;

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
