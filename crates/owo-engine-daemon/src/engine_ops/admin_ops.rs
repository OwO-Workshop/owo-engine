//! Tier 3 (Privileged / `prompt-user`) `engine.*` handlers: baseline update, WASM build/publish, config write.

use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_asset::{BakeBudgets, BakerInput, bake_project};
use serde_json::{Map, Value, json};

use crate::config::EngineConfig;
use crate::control::DaemonState;
use crate::limits::{bytes_digest_hex, lock_unpoisoned};
use crate::paths::{validate_contained_path, validate_workspace_root};
use crate::subprocess::{AllowedBinary, SubprocessSpec, run_subprocess};

use super::io_helpers::{
    read_bounded_bytes, req_str, resolve_artifact, resolve_scoped_artifact,
    validate_safe_identifier, write_artifact_bytes,
};

const MAX_ASSET_FILE_BYTES: usize = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Tier 3: prompt-user Micro-Approval Card
// ---------------------------------------------------------------------------

pub(super) fn op_baseline_update(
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

pub(super) fn op_build_publish_wasm(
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

    // Always bake core.lpak deterministically into the publish bundle.
    let scene_seed = lock_unpoisoned(&state.editor_bus)
        .scene()
        .world_seed
        .cast_unsigned();
    let mut base_palette = [[0u8; 4]; 256];
    for (idx, entry) in base_palette.iter_mut().enumerate() {
        let v = u8::try_from(idx).unwrap_or(255);
        *entry = [v, v, v, 255];
    }
    let baked = bake_project(
        &BakerInput {
            world_seed: scene_seed,
            colliders: Vec::new(),
            triggers: Vec::new(),
            scripts: std::collections::BTreeMap::new(),
            base_palette,
            core_fallback_meshes: Vec::new(),
            chunks: std::collections::BTreeMap::new(),
        },
        &BakeBudgets::default(),
    )
    .map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("publish bake_project failed: {err}"),
        )
    })?;
    let core_lpak_rel = format!("{rel_dir}/assets/core.lpak");
    let core_lpak_path = resolve_artifact(&state.dirs, &core_lpak_rel)?;
    write_artifact_bytes(&core_lpak_path, &baked.core_bytes, 0o600)?;

    let mut wasm_opt_applied = false;
    let mut packaged_files: Vec<String> = vec![core_lpak_rel.clone()];

    if !dry_run {
        let raw_ws = match args.get("workspace_root").and_then(Value::as_str) {
            Some(raw) => PathBuf::from(raw),
            None => std::env::current_dir().map_err(|err| {
                ErrorObject::new(ErrorCode::InternalError, format!("current_dir: {err}"))
            })?,
        };
        let ws_root = validate_workspace_root(&raw_ws)
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        let game_dir = ws_root.join("games").join(game);
        let build_dir = if game_dir.join("Cargo.toml").is_file() {
            game_dir
        } else {
            ws_root.clone()
        };

        let cargo_spec = SubprocessSpec {
            binary: AllowedBinary::Cargo,
            binary_override: None,
            args: vec![
                "build".into(),
                "--offline".into(),
                "--target".into(),
                "wasm32-unknown-unknown".into(),
                "--release".into(),
            ],
            workspace_root: ws_root.clone(),
            working_dir: build_dir.clone(),
            timeout_ms: 300_000,
        };
        let cargo_out = run_subprocess(&cargo_spec, None).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("cargo wasm32 build failed: {err}"),
            )
        })?;
        if cargo_out.exit_code != 0 {
            return Err(ErrorObject::new(
                ErrorCode::InternalError,
                format!(
                    "cargo wasm32 build exited {}: {}",
                    cargo_out.exit_code, cargo_out.stderr
                ),
            ));
        }

        // Locate built .wasm artifact (respecting CARGO_TARGET_DIR or workspace target/).
        let target_base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| build_dir.join("target"));
        let wasm_dir = target_base.join("wasm32-unknown-unknown").join("release");
        let built_wasm = find_first_wasm_file(&wasm_dir).ok_or_else(|| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("no .wasm binary found in {}", wasm_dir.display()),
            )
        })?;

        let webgpu_rel = format!("{rel_dir}/game_webgpu.wasm");
        let webgl_rel = format!("{rel_dir}/game_webgl.wasm");
        let webgpu_dest = resolve_artifact(&state.dirs, &webgpu_rel)?;
        let webgl_dest = resolve_artifact(&state.dirs, &webgl_rel)?;
        let wasm_bytes = read_bounded_bytes(&built_wasm, 32 * 1024 * 1024)?;
        write_artifact_bytes(&webgpu_dest, &wasm_bytes, 0o600)?;

        // Run wasm-opt optionally when installed (zero sh -c); copy optimized bytes to both outputs.
        let opt_spec = SubprocessSpec {
            binary: AllowedBinary::WasmOpt,
            binary_override: None,
            args: vec![
                "-Oz".into(),
                webgpu_dest.display().to_string(),
                "-o".into(),
                webgpu_dest.display().to_string(),
            ],
            workspace_root: state.dirs.artifacts.clone(),
            working_dir: state.dirs.artifacts.clone(),
            timeout_ms: 120_000,
        };
        if let Ok(opt_out) = run_subprocess(&opt_spec, None)
            && opt_out.exit_code == 0
        {
            wasm_opt_applied = true;
        }
        let final_wasm = read_bounded_bytes(&webgpu_dest, 32 * 1024 * 1024)?;
        write_artifact_bytes(&webgl_dest, &final_wasm, 0o600)?;

        packaged_files.push(webgpu_rel);
        packaged_files.push(webgl_rel);

        // Package crates/owo-engine-web/web assets (loader.js, index.html) with symlink containment.
        for asset in ["loader.js", "index.html"] {
            let rel_asset = Path::new("crates/owo-engine-web/web").join(asset);
            if let Ok(src) = validate_contained_path(&ws_root, &rel_asset)
                && src.is_file()
            {
                let data = read_bounded_bytes(&src, 1024 * 1024)?;
                let dst_rel = format!("{rel_dir}/{asset}");
                let dst = resolve_artifact(&state.dirs, &dst_rel)?;
                write_artifact_bytes(&dst, &data, 0o600)?;
                packaged_files.push(dst_rel);
            }
        }
    }

    let manifest_rel = format!("{rel_dir}/publish-manifest.json");
    let manifest_path = resolve_artifact(&state.dirs, &manifest_rel)?;

    let manifest = json!({
        "schema_version": 1,
        "target": "wasm32-unknown-unknown",
        "game": game,
        "dry_run": dry_run,
        "dual_wasm_fallback": true,
        "wasm_opt_applied": wasm_opt_applied,
        "core_lpak_path": core_lpak_rel,
        "core_lpak_bytes": baked.core_bytes.len() as u64,
        "packaged_files": packaged_files,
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
    out.insert("core_lpak_path".into(), Value::String(core_lpak_rel));
    out.insert("dry_run".into(), Value::Bool(dry_run));
    out.insert("wasm_opt_applied".into(), Value::Bool(wasm_opt_applied));
    out.insert(
        "packaged_files".into(),
        Value::Array(packaged_files.into_iter().map(Value::String).collect()),
    );
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    if let Some(aid) = approved_id {
        out.insert("approval_id".into(), Value::String(aid.to_owned()));
    }
    Ok(out)
}

fn find_first_wasm_file(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("wasm"))
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

pub(super) fn op_config_write(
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

    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("artifact");
    let output_display = if target == "user_config" {
        if args.contains_key("output_path") {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "target=user_config writes only to the daemon's configured engine.toml path; omit `output_path`",
            ));
        }
        let dest = state.config_path_snapshot().ok_or_else(|| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                "no configured engine.toml path available for target=user_config",
            )
        })?;
        write_file_atomic_0600(&dest, raw_toml.as_bytes())?;
        dest.display().to_string()
    } else {
        let rel_out = args
            .get("output_path")
            .and_then(Value::as_str)
            .unwrap_or("config/engine.toml");
        let dest = resolve_scoped_artifact(&state.dirs, rel_out, "config")?;
        write_artifact_bytes(&dest, raw_toml.as_bytes(), 0o600)?;
        rel_out.to_owned()
    };

    state.update_config(parsed.clone());

    let cfg_val = serde_json::to_value(&parsed)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("written".into(), Value::Bool(true));
    out.insert("target".into(), Value::String(target.to_owned()));
    out.insert("output_path".into(), Value::String(output_display));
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

/// Atomically writes `bytes` to `dest` with `0600` permissions via a sibling temp file + `rename`,
/// rejecting symlinks on `dest` or its parent directory.
fn write_file_atomic_0600(dest: &Path, bytes: &[u8]) -> Result<(), ErrorObject> {
    let parent = dest.parent().ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            "config path must have a parent directory",
        )
    })?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let parent_meta = fs::symlink_metadata(parent)
        .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "config parent directory must be a non-symlink directory",
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(dest)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "config target must be a regular non-symlink file",
        ));
    }
    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("engine.toml");
    let tmp_path = parent.join(format!(".{fname}.tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    if let Err(err) = file
        .set_permissions(Permissions::from_mode(0o600))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(ErrorObject::new(ErrorCode::InternalError, err.to_string()));
    }
    drop(file);
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ErrorObject::new(ErrorCode::InternalError, err.to_string()));
    }
    Ok(())
}
