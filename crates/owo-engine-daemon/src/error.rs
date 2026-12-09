//! Typed fail-closed error definitions for `owo-engine-daemon`.

use std::fmt;
use std::path::PathBuf;

/// Unified error type for `libexec/owo-engined` configuration, path, limit, and control-plane operations.
#[derive(Debug)]
pub enum DaemonError {
    ConfigParse(String),
    ConfigValidation {
        field: String,
        reason: String,
    },
    ZoneB1Violation(String),
    InvalidPath {
        path: String,
        reason: String,
    },
    SymlinkRefused(PathBuf),
    InsecurePermissions {
        path: PathBuf,
        mode: u32,
        reason: String,
    },
    LimitExceeded {
        limit: &'static str,
        actual: usize,
        max: usize,
    },
    TimeoutBounds {
        timeout_ms: u64,
        min_ms: u64,
        max_ms: u64,
    },
    SecretRejected(String),
    UnlistedBinary(String),
    UnsafeArgument {
        arg: String,
        reason: String,
    },
    SubprocessTimeout {
        binary: String,
        timeout_ms: u64,
    },
    SubprocessFailed {
        binary: String,
        exit_code: i32,
        stderr: String,
    },
    JobQueueFull {
        queued: usize,
        max: usize,
    },
    JobNotFound(String),
    JobCancelled(String),
    WatcherError(String),
    Io {
        context: String,
        source: std::io::Error,
    },
    #[cfg(unix)]
    Ctl(owo_ctl::CtlError),
}

impl DaemonError {
    /// Wraps an `std::io::Error` with explicit operational context.
    #[must_use]
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// Stable machine-readable error code for JSON/CLI diagnostics.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::ConfigParse(_) | Self::ConfigValidation { .. } => "INVALID_CONFIG",
            Self::ZoneB1Violation(_) => "ZONE_B1_VIOLATION",
            Self::InvalidPath { .. } | Self::SymlinkRefused(_) => "INVALID_PATH",
            Self::InsecurePermissions { .. } => "INSECURE_PERMISSIONS",
            Self::LimitExceeded { .. } => "FRAME_TOO_LARGE",
            Self::TimeoutBounds { .. } => "INVALID_PARAMS",
            Self::SecretRejected(_) => "SECRET_REJECTED",
            Self::UnlistedBinary(_) => "UNLISTED_BINARY",
            Self::UnsafeArgument { .. } => "UNSAFE_ARGUMENT",
            Self::SubprocessTimeout { .. } => "TIMEOUT",
            Self::SubprocessFailed { .. } => "SUBPROCESS_FAILED",
            Self::JobQueueFull { .. } => "QUEUE_FULL",
            Self::JobNotFound(_) => "NOT_FOUND",
            Self::JobCancelled(_) => "CANCELLED",
            Self::WatcherError(_) => "WATCHER_ERROR",
            Self::Io { .. } => "IO_ERROR",
            #[cfg(unix)]
            Self::Ctl(err) => err.error_code().as_str(),
        }
    }
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigParse(msg) => write!(f, "config parse error: {msg}"),
            Self::ConfigValidation { field, reason } => {
                write!(f, "config validation error at `{field}`: {reason}")
            }
            Self::ZoneB1Violation(msg) => write!(f, "Zone B1 zero-network violation: {msg}"),
            Self::InvalidPath { path, reason } => write!(f, "invalid path `{path}`: {reason}"),
            Self::SymlinkRefused(path) => {
                write!(f, "refused symlink at sensitive path `{}`", path.display())
            }
            Self::InsecurePermissions { path, mode, reason } => write!(
                f,
                "insecure permissions {mode:#o} on `{}`: {reason}",
                path.display()
            ),
            Self::LimitExceeded { limit, actual, max } => {
                write!(f, "{limit} exceeded: {actual} bytes > {max} bytes")
            }
            Self::TimeoutBounds {
                timeout_ms,
                min_ms,
                max_ms,
            } => write!(
                f,
                "command timeout {timeout_ms} ms out of bounds (must be {min_ms}..={max_ms} ms)"
            ),
            Self::SecretRejected(field) => {
                write!(f, "RULE-036 secret pattern rejected in `{field}`")
            }
            Self::UnlistedBinary(bin) => {
                write!(f, "binary `{bin}` is not on the argv subprocess allowlist")
            }
            Self::UnsafeArgument { arg, reason } => {
                write!(f, "unsafe subprocess argument `{arg}`: {reason}")
            }
            Self::SubprocessTimeout { binary, timeout_ms } => {
                write!(f, "subprocess `{binary}` timed out after {timeout_ms} ms")
            }
            Self::SubprocessFailed {
                binary,
                exit_code,
                stderr,
            } => {
                write!(
                    f,
                    "subprocess `{binary}` exited with status {exit_code}: {stderr}"
                )
            }
            Self::JobQueueFull { queued, max } => {
                write!(f, "job queue full ({queued} queued >= max {max})")
            }
            Self::JobNotFound(id) => write!(f, "job `{id}` not found"),
            Self::JobCancelled(id) => write!(f, "job `{id}` cancelled"),
            Self::WatcherError(msg) => write!(f, "workspace watcher error: {msg}"),
            Self::Io { context, source } => write!(f, "I/O error ({context}): {source}"),
            #[cfg(unix)]
            Self::Ctl(err) => write!(f, "owo-ctl error: {err}"),
        }
    }
}

impl std::error::Error for DaemonError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            #[cfg(unix)]
            Self::Ctl(err) => Some(err),
            _ => None,
        }
    }
}

#[cfg(unix)]
impl From<owo_ctl::CtlError> for DaemonError {
    fn from(err: owo_ctl::CtlError) -> Self {
        Self::Ctl(err)
    }
}
