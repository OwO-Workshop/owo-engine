//! Hardened `0700` data-plane directory management and path-traversal / symlink-escape guards.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use owo_ctl::{
    MAX_SUN_PATH_BYTES, darwin_user_temp_dir, ensure_socket_dir, validate_socket_path,
    verify_socket_dir,
};

use crate::config::{EngineConfig, validate_config_path};
use crate::error::DaemonError;

/// Canonical `0700` data-plane directory layout for `libexec/owo-engined`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPlaneDirs {
    pub runtime: PathBuf,
    pub cache: PathBuf,
    pub artifacts: PathBuf,
    pub jobs: PathBuf,
}

impl DataPlaneDirs {
    /// Creates (if absent) and verifies `0700` non-symlink data-plane directories under `runtime_root`.
    pub fn ensure(runtime_root: &Path) -> Result<Self, DaemonError> {
        reject_traversal_or_control(runtime_root)?;
        ensure_socket_dir(runtime_root)?;
        verify_socket_dir(runtime_root)?;

        let cache = runtime_root.join("cache");
        let artifacts = runtime_root.join("artifacts");
        let jobs = runtime_root.join("jobs");

        for dir in [&cache, &artifacts, &jobs] {
            ensure_socket_dir(dir)?;
            verify_socket_dir(dir)?;
        }

        Ok(Self {
            runtime: runtime_root.to_path_buf(),
            cache,
            artifacts,
            jobs,
        })
    }

    /// Resolves and verifies a relative path strictly inside `self.artifacts`, rejecting `..`,
    /// NUL/control bytes, absolute paths, and symlink escapes.
    pub fn resolve_artifact_path(&self, rel: &Path) -> Result<PathBuf, DaemonError> {
        validate_contained_path(&self.artifacts, rel)
    }
}

/// Rejects empty paths, NUL/control bytes, and `..` traversal components.
pub fn reject_traversal_or_control(path: &Path) -> Result<(), DaemonError> {
    let raw = path.as_os_str().as_bytes();
    if raw.is_empty() {
        return Err(DaemonError::InvalidPath {
            path: String::new(),
            reason: "path is empty".into(),
        });
    }
    if raw.iter().any(|&b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err(DaemonError::InvalidPath {
            path: path.display().to_string(),
            reason: "path contains NUL or control bytes".into(),
        });
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(DaemonError::InvalidPath {
                path: path.display().to_string(),
                reason: "path contains disallowed '..' traversal".into(),
            });
        }
    }
    Ok(())
}

/// Validates that `untrusted_rel` is a safe relative path strictly contained within `root`,
/// rejecting `..`, absolute paths, NUL/control bytes, and any symlink component escaping `root`.
pub fn validate_contained_path(root: &Path, untrusted_rel: &Path) -> Result<PathBuf, DaemonError> {
    reject_traversal_or_control(root)?;
    reject_traversal_or_control(untrusted_rel)?;

    if untrusted_rel.is_absolute() {
        return Err(DaemonError::InvalidPath {
            path: untrusted_rel.display().to_string(),
            reason: "expected relative path inside root, got absolute path".into(),
        });
    }

    let canonical_root = fs::canonicalize(root)
        .map_err(|err| DaemonError::io(format!("canonicalize root {}", root.display()), err))?;

    let mut current = canonical_root.clone();
    for comp in untrusted_rel.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) => {
                current.push(seg);
                match fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(DaemonError::SymlinkRefused(current));
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(DaemonError::io(format!("lstat {}", current.display()), err));
                    }
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DaemonError::InvalidPath {
                    path: untrusted_rel.display().to_string(),
                    reason: "disallowed path component".into(),
                });
            }
        }
    }

    if !current.starts_with(&canonical_root) {
        return Err(DaemonError::InvalidPath {
            path: untrusted_rel.display().to_string(),
            reason: "resolved path escapes root directory".into(),
        });
    }

    Ok(current)
}

/// Expands a validated `~/` or `/` config path using `home` (or `$HOME`).
pub fn resolve_tilde_path(raw: &str, home: Option<&Path>) -> Result<PathBuf, DaemonError> {
    validate_config_path(raw, "path")?;
    if let Some(rest) = raw.strip_prefix("~/") {
        let base = match home {
            Some(h) => h.to_path_buf(),
            None => std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
                DaemonError::InvalidPath {
                    path: raw.to_owned(),
                    reason: "HOME is not set for '~/' expansion".into(),
                }
            })?,
        };
        reject_traversal_or_control(&base)?;
        if !base.is_absolute() {
            return Err(DaemonError::InvalidPath {
                path: base.display().to_string(),
                reason: "HOME directory for '~/' expansion must be absolute".into(),
            });
        }
        let joined = base.join(rest);
        reject_traversal_or_control(&joined)?;
        Ok(joined)
    } else {
        let path = PathBuf::from(raw);
        reject_traversal_or_control(&path)?;
        Ok(path)
    }
}

/// Resolves the standalone `control.sock` path from `EngineConfig`, falling back to
/// `<_CS_DARWIN_USER_TEMP_DIR>/owo/engine/control.sock` when the primary path exceeds
/// macOS's `103`-byte `sockaddr_un.sun_path` limit.
pub fn resolve_direct_socket_path(
    config: &EngineConfig,
    home: Option<&Path>,
) -> Result<PathBuf, DaemonError> {
    let primary = resolve_tilde_path(&config.control_socket_path, home)?;
    if primary.as_os_str().as_bytes().len() <= MAX_SUN_PATH_BYTES {
        validate_socket_path(&primary)?;
        return Ok(primary);
    }

    if let Some(tmp_dir) = darwin_user_temp_dir() {
        let fallback = tmp_dir.join("owo").join("engine").join("control.sock");
        validate_socket_path(&fallback)?;
        return Ok(fallback);
    }

    Err(DaemonError::InvalidPath {
        path: primary.display().to_string(),
        reason: format!(
            "socket path exceeds {MAX_SUN_PATH_BYTES}-byte sun_path limit with no Darwin temp fallback"
        ),
    })
}

/// Resolves the default `~/.config/owo/engine.toml` path.
pub fn default_config_path(home: Option<&Path>) -> Result<PathBuf, DaemonError> {
    resolve_tilde_path("~/.config/owo/engine.toml", home)
}

/// Resolves the default `~/.config/owo/mcp-policy.toml` path.
pub fn default_mcp_policy_path(home: Option<&Path>) -> Result<PathBuf, DaemonError> {
    resolve_tilde_path("~/.config/owo/mcp-policy.toml", home)
}

/// Validates and canonicalizes a non-symlink workspace root directory.
pub(crate) fn validate_workspace_root(workspace_root: &Path) -> Result<PathBuf, DaemonError> {
    reject_traversal_or_control(workspace_root)?;
    let meta = fs::symlink_metadata(workspace_root).map_err(|err| {
        DaemonError::io(
            format!("lstat workspace_root {}", workspace_root.display()),
            err,
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(DaemonError::SymlinkRefused(workspace_root.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(DaemonError::InvalidPath {
            path: workspace_root.display().to_string(),
            reason: "workspace_root is not a directory".into(),
        });
    }
    fs::canonicalize(workspace_root).map_err(|err| {
        DaemonError::io(
            format!("canonicalize workspace_root {}", workspace_root.display()),
            err,
        )
    })
}
