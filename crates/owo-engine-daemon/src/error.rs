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
        max_ms: u64,
    },
    SecretRejected(String),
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
            Self::Io { .. } => "IO_ERROR",
            #[cfg(unix)]
            Self::Ctl(err) => match err.error_code() {
                owo_ctl::ErrorCode::InvalidFrame => "INVALID_FRAME",
                owo_ctl::ErrorCode::FrameTooLarge => "FRAME_TOO_LARGE",
                owo_ctl::ErrorCode::JsonDepthExceeded => "JSON_DEPTH_EXCEEDED",
                owo_ctl::ErrorCode::InvalidUtf8 => "INVALID_UTF8",
                owo_ctl::ErrorCode::HandshakeRequired => "HANDSHAKE_REQUIRED",
                owo_ctl::ErrorCode::UnsupportedVersion => "UNSUPPORTED_VERSION",
                owo_ctl::ErrorCode::MethodNotFound => "METHOD_NOT_FOUND",
                owo_ctl::ErrorCode::InvalidParams => "INVALID_PARAMS",
                owo_ctl::ErrorCode::Unauthorized => "UNAUTHORIZED",
                owo_ctl::ErrorCode::PtyAncestryDenied => "PTY_ANCESTRY_DENIED",
                owo_ctl::ErrorCode::PolicyDenied => "POLICY_DENIED",
                owo_ctl::ErrorCode::ApprovalRequired => "APPROVAL_REQUIRED",
                owo_ctl::ErrorCode::SecretRejected => "SECRET_REJECTED",
                owo_ctl::ErrorCode::RateLimited => "RATE_LIMITED",
                owo_ctl::ErrorCode::TooManyInflight => "TOO_MANY_INFLIGHT",
                owo_ctl::ErrorCode::SlowConsumer => "SLOW_CONSUMER",
                owo_ctl::ErrorCode::Timeout => "TIMEOUT",
                owo_ctl::ErrorCode::Unavailable => "UNAVAILABLE",
                owo_ctl::ErrorCode::Conflict => "CONFLICT",
                owo_ctl::ErrorCode::InternalError => "INTERNAL_ERROR",
                _ => "CTL_ERROR",
            },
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
            Self::TimeoutBounds { timeout_ms, max_ms } => {
                write!(
                    f,
                    "command timeout {timeout_ms} ms out of bounds (must be 1..={max_ms} ms)"
                )
            }
            Self::SecretRejected(field) => {
                write!(f, "RULE-036 secret pattern rejected in `{field}`")
            }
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
