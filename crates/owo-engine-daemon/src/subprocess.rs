//! Argv-only subprocess bridge (`blender`, `cargo`, `wasm-opt`; strictly zero `sh -c` / `eval`).
//!
//! Enforces:
//! - Strict binary allowlist (`AllowedBinary::{Blender, Cargo, WasmOpt}`)
//! - Rejection of shell metacharacters, NUL/control bytes, `..` traversal, and `RULE-036` secrets
//! - Workspace-contained working directory with symlink-escape rejection
//! - Minimal allowlisted environment (secret-filtered)
//! - Bounded execution timeout, cooperative cancellation, bounded stdout/stderr capture,
//!   and RAII `kill()` + `wait()` reaping for zero orphaned subprocesses.

use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::DaemonError;
use crate::limits::contains_secret_pattern;
use crate::paths::{reject_traversal_or_control, validate_contained_path};

/// Minimum subprocess execution timeout (`100 ms`).
pub const MIN_SUBPROCESS_TIMEOUT_MS: u64 = 100;

/// Default subprocess execution timeout (`30 s`).
pub const DEFAULT_SUBPROCESS_TIMEOUT_MS: u64 = 30_000;

/// Maximum subprocess execution timeout (`600 s`, aligned with `blender.timeout_secs`).
pub const MAX_SUBPROCESS_TIMEOUT_MS: u64 = 600_000;

/// Maximum number of argv elements accepted per subprocess invocation.
pub const MAX_SUBPROCESS_ARGS: usize = 64;

/// Maximum byte length of a single argv element.
pub const MAX_SUBPROCESS_ARG_BYTES: usize = 4_096;

/// Maximum bytes captured per stream (`stdout` / `stderr`: `64 KiB`).
pub const MAX_SUBPROCESS_OUTPUT_BYTES: usize = 65_536;

/// Shell metacharacters rejected in every subprocess argument.
const SHELL_METACHARS: &[char] = &[
    ';', '|', '&', '$', '`', '<', '>', '(', ')', '{', '}', '\\', '*', '?', '!', '\'', '"',
];

/// Allowlisted environment variables forwarded to subprocesses (if non-secret).
const ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "CARGO_TARGET_DIR",
    "TMPDIR",
    "TERM",
    "LANG",
    "LC_ALL",
];

/// Strictly allowlisted external binaries invocable by `libexec/owo-engined`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AllowedBinary {
    Blender,
    Cargo,
    WasmOpt,
}

impl AllowedBinary {
    /// Parses a binary name strictly against the allowlist (rejects shells and unlisted tools).
    pub fn parse(name: &str) -> Result<Self, DaemonError> {
        match name {
            "blender" => Ok(Self::Blender),
            "cargo" => Ok(Self::Cargo),
            "wasm-opt" => Ok(Self::WasmOpt),
            other => Err(DaemonError::UnlistedBinary(other.to_owned())),
        }
    }

    /// Canonical executable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Blender => "blender",
            Self::Cargo => "cargo",
            Self::WasmOpt => "wasm-opt",
        }
    }
}

/// Validated specification for an argv-only subprocess invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubprocessSpec {
    pub binary: AllowedBinary,
    pub binary_override: Option<PathBuf>,
    pub args: Vec<String>,
    pub workspace_root: PathBuf,
    pub working_dir: PathBuf,
    pub timeout_ms: u64,
}

/// Resolved, validated execution parameters ready for `Command::new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSubprocess {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub timeout: Duration,
}

/// Bounded result of a completed argv-only subprocess invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubprocessOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub elapsed_ms: u64,
}

/// Validates a subprocess argv slice fail-closed.
///
/// Rejects:
/// - more than [`MAX_SUBPROCESS_ARGS`] arguments
/// - empty or oversized (`> MAX_SUBPROCESS_ARG_BYTES`) arguments
/// - NUL or ASCII control bytes (`0x00..=0x1f`, `0x7f`)
/// - shell metacharacters (`; | & $ \` < > ( ) { } \ * ? ! ' "`)
/// - `..` path traversal segments (including inside `--flag=path` values)
/// - `RULE-036` secret patterns
pub fn validate_argv(args: &[String]) -> Result<(), DaemonError> {
    if args.len() > MAX_SUBPROCESS_ARGS {
        return Err(DaemonError::LimitExceeded {
            limit: "subprocess_args",
            actual: args.len(),
            max: MAX_SUBPROCESS_ARGS,
        });
    }

    for arg in args {
        if arg.is_empty() {
            return Err(DaemonError::UnsafeArgument {
                arg: String::new(),
                reason: "empty argument is not allowed".into(),
            });
        }
        if arg.len() > MAX_SUBPROCESS_ARG_BYTES {
            return Err(DaemonError::LimitExceeded {
                limit: "subprocess_arg_bytes",
                actual: arg.len(),
                max: MAX_SUBPROCESS_ARG_BYTES,
            });
        }
        if arg.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
            return Err(DaemonError::UnsafeArgument {
                arg: arg.clone(),
                reason: "argument contains NUL or control characters".into(),
            });
        }
        if let Some(ch) = arg.chars().find(|c| SHELL_METACHARS.contains(c)) {
            return Err(DaemonError::UnsafeArgument {
                arg: arg.clone(),
                reason: format!("argument contains disallowed shell metacharacter `{ch}`"),
            });
        }
        if contains_parent_traversal(arg) {
            return Err(DaemonError::UnsafeArgument {
                arg: arg.clone(),
                reason: "argument contains disallowed '..' path traversal".into(),
            });
        }
        if contains_secret_pattern(arg) {
            return Err(DaemonError::SecretRejected("subprocess.args".into()));
        }
    }

    Ok(())
}

fn contains_parent_traversal(arg: &str) -> bool {
    arg.split('=')
        .any(|part| part.split('/').any(|seg| seg == ".."))
}

/// Validates an optional explicit binary path override (e.g. `blender.binary_path`).
///
/// Requires an absolute, non-symlink regular executable whose basename matches `binary`
/// case-insensitively (e.g. `Blender` or `blender`).
pub fn validate_binary_override(
    binary: AllowedBinary,
    override_path: &Path,
) -> Result<PathBuf, DaemonError> {
    reject_traversal_or_control(override_path)?;
    if !override_path.is_absolute() {
        return Err(DaemonError::InvalidPath {
            path: override_path.display().to_string(),
            reason: "binary override path must be absolute".into(),
        });
    }

    let file_name = override_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DaemonError::InvalidPath {
            path: override_path.display().to_string(),
            reason: "binary override path must have a valid UTF-8 filename".into(),
        })?;
    if !file_name.eq_ignore_ascii_case(binary.as_str()) {
        return Err(DaemonError::UnlistedBinary(file_name.to_owned()));
    }

    let meta = fs::symlink_metadata(override_path)
        .map_err(|err| DaemonError::io(format!("lstat binary {}", override_path.display()), err))?;
    if meta.file_type().is_symlink() {
        return Err(DaemonError::SymlinkRefused(override_path.to_path_buf()));
    }
    if !meta.is_file() {
        return Err(DaemonError::InvalidPath {
            path: override_path.display().to_string(),
            reason: "binary override path is not a regular file".into(),
        });
    }
    let mode = meta.permissions().mode();
    if mode & 0o111 == 0 {
        return Err(DaemonError::InsecurePermissions {
            path: override_path.to_path_buf(),
            mode: mode & 0o7777,
            reason: "binary override path is not executable".into(),
        });
    }

    Ok(override_path.to_path_buf())
}

/// Validates that `working_dir` is a non-symlink directory strictly contained inside `workspace_root`.
pub fn validate_working_dir(
    workspace_root: &Path,
    working_dir: &Path,
) -> Result<PathBuf, DaemonError> {
    reject_traversal_or_control(workspace_root)?;
    reject_traversal_or_control(working_dir)?;

    let root_meta = fs::symlink_metadata(workspace_root).map_err(|err| {
        DaemonError::io(
            format!("lstat workspace_root {}", workspace_root.display()),
            err,
        )
    })?;
    if root_meta.file_type().is_symlink() {
        return Err(DaemonError::SymlinkRefused(workspace_root.to_path_buf()));
    }
    if !root_meta.is_dir() {
        return Err(DaemonError::InvalidPath {
            path: workspace_root.display().to_string(),
            reason: "workspace_root is not a directory".into(),
        });
    }

    let canonical_root = fs::canonicalize(workspace_root).map_err(|err| {
        DaemonError::io(
            format!("canonicalize workspace_root {}", workspace_root.display()),
            err,
        )
    })?;

    let resolved = if !working_dir.is_absolute() {
        validate_contained_path(&canonical_root, working_dir)?
    } else if working_dir == workspace_root || working_dir == canonical_root {
        canonical_root.clone()
    } else if let Ok(rel) = working_dir.strip_prefix(workspace_root) {
        validate_contained_path(&canonical_root, rel)?
    } else if let Ok(rel) = working_dir.strip_prefix(&canonical_root) {
        validate_contained_path(&canonical_root, rel)?
    } else {
        let wd_meta = fs::symlink_metadata(working_dir).map_err(|err| {
            DaemonError::io(format!("lstat working_dir {}", working_dir.display()), err)
        })?;
        if wd_meta.file_type().is_symlink() {
            return Err(DaemonError::SymlinkRefused(working_dir.to_path_buf()));
        }
        let canonical_wd = fs::canonicalize(working_dir).map_err(|err| {
            DaemonError::io(
                format!("canonicalize working_dir {}", working_dir.display()),
                err,
            )
        })?;
        if !canonical_wd.starts_with(&canonical_root) {
            return Err(DaemonError::InvalidPath {
                path: working_dir.display().to_string(),
                reason: "working_dir escapes workspace_root".into(),
            });
        }
        canonical_wd
    };

    let final_meta = fs::symlink_metadata(&resolved)
        .map_err(|err| DaemonError::io(format!("lstat working_dir {}", resolved.display()), err))?;
    if final_meta.file_type().is_symlink() {
        return Err(DaemonError::SymlinkRefused(resolved));
    }
    if !final_meta.is_dir() {
        return Err(DaemonError::InvalidPath {
            path: resolved.display().to_string(),
            reason: "working_dir is not a directory".into(),
        });
    }

    Ok(resolved)
}

impl SubprocessSpec {
    /// Validates every field of this subprocess specification fail-closed.
    pub fn validate(&self) -> Result<ValidatedSubprocess, DaemonError> {
        validate_argv(&self.args)?;

        if !(MIN_SUBPROCESS_TIMEOUT_MS..=MAX_SUBPROCESS_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(DaemonError::TimeoutBounds {
                timeout_ms: self.timeout_ms,
                min_ms: MIN_SUBPROCESS_TIMEOUT_MS,
                max_ms: MAX_SUBPROCESS_TIMEOUT_MS,
            });
        }

        let working_dir = validate_working_dir(&self.workspace_root, &self.working_dir)?;
        let executable = match self.binary_override.as_deref() {
            Some(override_path) => validate_binary_override(self.binary, override_path)?,
            None => PathBuf::from(self.binary.as_str()),
        };

        Ok(ValidatedSubprocess {
            executable,
            args: self.args.clone(),
            working_dir,
            timeout: Duration::from_millis(self.timeout_ms),
        })
    }
}

/// RAII guard guaranteeing a spawned child process is always killed and reaped on drop.
struct ChildReaperGuard {
    child: Option<Child>,
}

impl ChildReaperGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn as_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    fn mark_reaped(&mut self) {
        self.child = None;
    }

    fn kill_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildReaperGuard {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> thread::JoinHandle<(String, bool)> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut reader)
            .take((MAX_SUBPROCESS_OUTPUT_BYTES + 1) as u64)
            .read_to_end(&mut buf);
        let truncated = buf.len() > MAX_SUBPROCESS_OUTPUT_BYTES;
        if truncated {
            buf.truncate(MAX_SUBPROCESS_OUTPUT_BYTES);
        }
        (String::from_utf8_lossy(&buf).into_owned(), truncated)
    })
}

/// Executes an allowlisted binary directly via argv (strictly zero `sh -c` / `eval`),
/// enforcing timeout, cancellation, bounded output, secret scanning, and guaranteed reaping.
pub fn run_subprocess(
    spec: &SubprocessSpec,
    cancel: Option<&AtomicBool>,
) -> Result<SubprocessOutput, DaemonError> {
    let validated = spec.validate()?;

    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(DaemonError::JobCancelled(spec.binary.as_str().to_owned()));
    }

    let mut cmd = Command::new(&validated.executable);
    cmd.args(&validated.args)
        .current_dir(&validated.working_dir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for &var in ALLOWED_ENV_VARS {
        if let Ok(val) = std::env::var(var)
            && !contains_secret_pattern(&val)
        {
            cmd.env(var, val);
        }
    }

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|err| {
        DaemonError::io(
            format!("spawn subprocess `{}`", validated.executable.display()),
            err,
        )
    })?;

    let stdout_handle = child.stdout.take().map(spawn_bounded_reader);
    let stderr_handle = child.stderr.take().map(spawn_bounded_reader);
    let mut reaper = ChildReaperGuard::new(child);

    let poll_step = Duration::from_millis(5);
    let status = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            reaper.kill_and_reap();
            join_reader(stdout_handle);
            join_reader(stderr_handle);
            return Err(DaemonError::JobCancelled(spec.binary.as_str().to_owned()));
        }

        let try_res = match reaper.as_mut() {
            Some(c) => c.try_wait(),
            None => break None,
        };

        match try_res {
            Ok(Some(exit_status)) => {
                reaper.mark_reaped();
                break Some(exit_status);
            }
            Ok(None) => {
                if started.elapsed() >= validated.timeout {
                    reaper.kill_and_reap();
                    join_reader(stdout_handle);
                    join_reader(stderr_handle);
                    return Err(DaemonError::SubprocessTimeout {
                        binary: spec.binary.as_str().to_owned(),
                        timeout_ms: spec.timeout_ms,
                    });
                }
                thread::sleep(poll_step);
            }
            Err(err) => {
                reaper.kill_and_reap();
                join_reader(stdout_handle);
                join_reader(stderr_handle);
                return Err(DaemonError::io(
                    format!("wait subprocess `{}`", spec.binary.as_str()),
                    err,
                ));
            }
        }
    };

    let (stdout, stdout_truncated) = join_reader(stdout_handle);
    let (stderr, stderr_truncated) = join_reader(stderr_handle);

    if contains_secret_pattern(&stdout) || contains_secret_pattern(&stderr) {
        return Err(DaemonError::SecretRejected("subprocess.output".into()));
    }

    let exit_code = status.and_then(|s| s.code()).unwrap_or(-1);
    let elapsed = started.elapsed();
    let elapsed_ms = elapsed
        .as_secs()
        .saturating_mul(1_000)
        .saturating_add(u64::from(elapsed.subsec_millis()));

    Ok(SubprocessOutput {
        exit_code,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        elapsed_ms,
    })
}

fn join_reader(handle: Option<thread::JoinHandle<(String, bool)>>) -> (String, bool) {
    match handle {
        Some(h) => h.join().unwrap_or_else(|_| (String::new(), false)),
        None => (String::new(), false),
    }
}
