//! Shared bounded artifact I/O, path containment, and argument validation helpers.

use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use owo_ctl::{ErrorCode, ErrorObject};
use serde_json::{Map, Value};

use crate::paths::DataPlaneDirs;

// ---------------------------------------------------------------------------
// Shared fail-closed helpers
// ---------------------------------------------------------------------------

pub(crate) fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, ErrorObject> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("missing required string argument `{key}`"),
        )
    })
}

pub(crate) fn validate_safe_identifier(value: &str, field: &str) -> Result<(), ErrorObject> {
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

pub(crate) fn resolve_artifact(dirs: &DataPlaneDirs, rel: &str) -> Result<PathBuf, ErrorObject> {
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

pub(crate) fn read_bounded_bytes(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ErrorObject> {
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

pub(crate) fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, ErrorObject> {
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

/// Maximum base64url inline `.tape` string length returned in `play_observe` responses.
const MAX_INLINE_TAPE_B64_BYTES: usize = 196_608;

/// Encodes a deterministic ghost `.tape`, optionally writes it to a scoped artifact path
/// (`0600`, non-symlink), and/or embeds a bounded base64url fragment.
pub(crate) fn export_tape_payload(
    tape: &owo_engine_sim::Tape,
    dest_pair: Option<(&str, &Path)>,
    include_tape_b64: bool,
    state_hash: [u8; 32],
    chain_hash: [u8; 32],
) -> Result<Value, ErrorObject> {
    let encoded = tape.encode().map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("ghost .tape encode failed: {err}"),
        )
    })?;
    let digest = crate::limits::bytes_digest_hex(&encoded);

    let mut info = Map::from_iter([
        ("ticks".into(), Value::from(tape.header().total_ticks)),
        ("tape_bytes".into(), Value::from(encoded.len() as u64)),
        ("digest".into(), Value::String(digest)),
        (
            "state_hash".into(),
            owo_engine_sim::hex_encode_32(&state_hash).into(),
        ),
        (
            "chain_hash".into(),
            owo_engine_sim::hex_encode_32(&chain_hash).into(),
        ),
    ]);

    if let Some((rel, dest)) = dest_pair {
        write_artifact_bytes(dest, &encoded, 0o600)?;
        info.insert("output_path".into(), Value::String(rel.to_owned()));
    }
    if include_tape_b64 {
        let frag = owo_engine_sim::encode_tape_fragment(tape).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InternalError,
                format!("ghost .tape base64url encode failed: {err}"),
            )
        })?;
        if frag.len() > MAX_INLINE_TAPE_B64_BYTES {
            return Err(ErrorObject::new(
                ErrorCode::FrameTooLarge,
                format!(
                    "inline tape_b64 length {} exceeds limit {MAX_INLINE_TAPE_B64_BYTES}; use export_tape_path instead",
                    frag.len()
                ),
            ));
        }
        info.insert("tape_b64".into(), Value::String(frag));
    }

    Ok(Value::Object(info))
}
