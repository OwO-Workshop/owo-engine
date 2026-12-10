//! Structured JSONL logging (`owo_ctl::logging`) and live `[logging]` hot reload
//! for `libexec/owo-engined` (`policies/logging.md`, `ADR-0002`).

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
pub use owo_ctl::logging::{
    DEFAULT_MAX_FILE_MB, DEFAULT_MAX_ROTATED_FILES, LogContext, LogLevel, LoggerConfig,
    MAX_MAX_FILE_MB, MAX_MAX_ROTATED_FILES, MIN_MAX_FILE_MB, MIN_MAX_ROTATED_FILES, OwoLogger,
};
use serde_json::{Map, Value, json};

use crate::abilities::ENGINE_SERVICE_ID;
use crate::control::DaemonState;
use crate::error::DaemonError;
use crate::paths::{default_owo_config_path, read_secure_toml_file, reject_traversal_or_control};

/// Canonical OwO service ID for `~/Library/Logs/OwO/engine.jsonl`.
pub const LOG_SERVICE_ID: &str = ENGINE_SERVICE_ID;

static CONFIG_WARNED: AtomicBool = AtomicBool::new(false);
static SINK_WARNED: AtomicBool = AtomicBool::new(false);

fn warn_config_once(msg: &str) {
    if !CONFIG_WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("owo-engined: logging config warning: {msg}");
    }
}

/// Emits at most one process-wide stderr warning when the log sink fails
/// (`policies/logging.md` §3.1, §5.1, `RULE-025`).
fn warn_sink_once(msg: &str) {
    if !SINK_WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("owo-engined: logging sink warning: {msg}");
    }
}

/// Parsed `[logging]` settings from `~/.config/owo/owo.toml` resolved for a single service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwoLoggingSettings {
    pub level: LogLevel,
    pub max_file_mb: u64,
    pub max_rotated_files: usize,
}

impl Default for OwoLoggingSettings {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            max_file_mb: DEFAULT_MAX_FILE_MB,
            max_rotated_files: DEFAULT_MAX_ROTATED_FILES,
        }
    }
}

/// Parses `[logging]` from `owo.toml` text and resolves `logging.services.<service_id>`
/// over `logging.level` over built-in default `info`.
pub fn parse_owo_toml_logging(raw: &str, service_id: &str) -> Result<OwoLoggingSettings, String> {
    let doc: toml::Value =
        toml::from_str(raw).map_err(|err| format!("parse owo.toml [logging]: {err}"))?;
    let Some(logging) = doc.get("logging") else {
        return Ok(OwoLoggingSettings::default());
    };
    let Some(table) = logging.as_table() else {
        return Err("owo.toml [logging] must be a TOML table".into());
    };

    let mut settings = OwoLoggingSettings::default();

    if let Some(level_val) = table.get("level") {
        let level_str = level_val
            .as_str()
            .ok_or_else(|| "owo.toml logging.level must be a string".to_owned())?;
        settings.level = LogLevel::from_str(level_str)?;
    }

    if let Some(services_val) = table.get("services") {
        let services = services_val
            .as_table()
            .ok_or_else(|| "owo.toml logging.services must be a table".to_owned())?;
        if let Some(svc_val) = services.get(service_id) {
            let svc_str = svc_val.as_str().ok_or_else(|| {
                format!("owo.toml logging.services.{service_id} must be a string")
            })?;
            settings.level = LogLevel::from_str(svc_str)?;
        }
    }

    if let Some(mb_val) = table.get("max_file_mb") {
        let raw_mb = mb_val
            .as_integer()
            .ok_or_else(|| "owo.toml logging.max_file_mb must be an integer".to_owned())?;
        if raw_mb < 1 {
            return Err("owo.toml logging.max_file_mb must be >= 1".into());
        }
        settings.max_file_mb = (raw_mb as u64).clamp(MIN_MAX_FILE_MB, MAX_MAX_FILE_MB);
    }

    if let Some(rot_val) = table.get("max_rotated_files") {
        let raw_rot = rot_val
            .as_integer()
            .ok_or_else(|| "owo.toml logging.max_rotated_files must be an integer".to_owned())?;
        if raw_rot < 1 {
            return Err("owo.toml logging.max_rotated_files must be >= 1".into());
        }
        let rot_usize = usize::try_from(raw_rot).unwrap_or(MAX_MAX_ROTATED_FILES);
        settings.max_rotated_files = rot_usize.clamp(MIN_MAX_ROTATED_FILES, MAX_MAX_ROTATED_FILES);
    }

    Ok(settings)
}

/// Loads `[logging]` settings from `path` (default `~/.config/owo/owo.toml`) fail-closed:
/// validates traversal/control bytes first, returns defaults when absent, and rejects symlinks,
/// group/world perms, TOCTOU swaps, or malformed TOML.
pub fn load_owo_toml_logging(path: &Path, service_id: &str) -> Result<OwoLoggingSettings, String> {
    reject_traversal_or_control(path).map_err(|err| err.to_string())?;
    match read_secure_toml_file(path, "owo.toml", "owo_toml_bytes") {
        Ok(raw) => parse_owo_toml_logging(&raw, service_id),
        Err(DaemonError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            Ok(OwoLoggingSettings::default())
        }
        Err(err) => Err(err.to_string()),
    }
}

/// Builds a [`LoggerConfig`] for `"engine"` from `owo.toml` and `OWO_LOG`.
#[must_use]
pub fn build_engine_logger_config(
    owo_toml_path: Option<&Path>,
    log_dir: Option<PathBuf>,
) -> LoggerConfig {
    let resolved_path = owo_toml_path
        .map(Path::to_path_buf)
        .or_else(|| default_owo_config_path(None).ok());
    let settings = resolved_path
        .and_then(|p| {
            load_owo_toml_logging(&p, LOG_SERVICE_ID)
                .map_err(|err| warn_config_once(&err))
                .ok()
        })
        .unwrap_or_default();

    let mut cfg = LoggerConfig::for_service(LOG_SERVICE_ID)
        .with_max_file_mb(settings.max_file_mb)
        .with_max_rotated_files(settings.max_rotated_files);
    cfg.level = settings.level;
    cfg.log_dir = log_dir;
    cfg
}

/// Initializes the process-wide `OwoLogger` singleton for service `"engine"`.
/// Never panics; emits at most one stderr warning if initialization fails.
pub fn init_global_engine_logger(
    owo_toml_path: Option<&Path>,
    log_dir: Option<PathBuf>,
) -> Option<&'static OwoLogger> {
    let cfg = build_engine_logger_config(owo_toml_path, log_dir);
    match OwoLogger::init_global(cfg) {
        Ok(logger) => Some(logger),
        Err(err) => {
            warn_sink_once(&err.to_string());
            None
        }
    }
}

/// Builds a JSON field map from key/value pairs without cloning values.
#[must_use]
pub fn fields<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    let mut map = Map::with_capacity(N);
    for (k, v) in pairs {
        map.insert(k.to_owned(), v);
    }
    map
}

fn resolve_active_logger(logger: Option<&OwoLogger>) -> Option<&OwoLogger> {
    match logger {
        Some(l) => Some(l),
        None => OwoLogger::global(),
    }
}

/// Emits a structured JSONL event using `logger` if provided, falling back to `OwoLogger::global()`.
pub fn emit_with_logger(
    logger: Option<&OwoLogger>,
    level: LogLevel,
    target: &str,
    event: &str,
    ctx: LogContext<'_>,
    event_fields: Map<String, Value>,
) {
    let Some(active) = resolve_active_logger(logger) else {
        return;
    };
    if let Err(err) = active.emit(level, target, event, ctx, event_fields) {
        warn_sink_once(&err.to_string());
    }
}

/// Emits a structured JSONL event to the process-wide logger (if initialized).
pub fn log_event(level: LogLevel, target: &str, event: &str, event_fields: Map<String, Value>) {
    emit_with_logger(
        None,
        level,
        target,
        event,
        LogContext::default(),
        event_fields,
    );
}

/// Emits a structured JSONL event using `state`'s attached logger (or `OwoLogger::global()`).
pub fn log_state_event(
    state: &DaemonState,
    level: LogLevel,
    target: &str,
    event: &str,
    event_fields: Map<String, Value>,
) {
    let logger = state.logger_snapshot();
    emit_with_logger(
        logger.as_deref(),
        level,
        target,
        event,
        LogContext::default(),
        event_fields,
    );
}

/// Emits a structured JSONL event for a deterministic play session lifecycle milestone.
pub fn log_play_event(
    logger: Option<&OwoLogger>,
    session_id: &str,
    kind: &str,
    tick: u64,
    state_hash: &str,
    chain_hash: &str,
) {
    let level = if kind == "tick_advanced" {
        LogLevel::Debug
    } else {
        LogLevel::Info
    };
    emit_with_logger(
        logger,
        level,
        "engine::play",
        &format!("play.{kind}"),
        LogContext {
            session_id: Some(session_id),
            request_id: None,
        },
        fields([
            ("tick", json!(tick)),
            ("state_hash", json!(state_hash)),
            ("chain_hash", json!(chain_hash)),
        ]),
    );
}

/// Reloads `logger`'s active level from `owo_toml_path` via [`OwoLogger::set_level`].
/// Returns `(previous_level, next_level)`.
pub fn reload_logger_from_owo_toml(
    logger: &OwoLogger,
    owo_toml_path: &Path,
) -> Result<(LogLevel, LogLevel), String> {
    let settings = load_owo_toml_logging(owo_toml_path, logger.service())?;
    let previous = logger.level();
    logger.set_level(settings.level);
    Ok((previous, settings.level))
}

fn reload_and_log(active: &OwoLogger, path: &Path, source: &str, log_unchanged: bool) -> bool {
    match reload_logger_from_owo_toml(active, path) {
        Ok((prev, next)) => {
            if prev != next || log_unchanged {
                let lvl = if prev != next {
                    LogLevel::Info
                } else {
                    LogLevel::Debug
                };
                emit_with_logger(
                    Some(active),
                    lvl,
                    "engine::logging",
                    "config.logging_reloaded",
                    LogContext::default(),
                    fields([
                        ("source", json!(source)),
                        ("previous_level", json!(prev.as_str())),
                        ("level", json!(next.as_str())),
                        ("effective_level", json!(active.effective_level().as_str())),
                    ]),
                );
            }
            true
        }
        Err(err) => {
            emit_with_logger(
                Some(active),
                LogLevel::Warn,
                "engine::logging",
                "config.logging_reload_failed",
                LogContext::default(),
                fields([("source", json!(source)), ("reason", json!(err))]),
            );
            false
        }
    }
}

/// Handles a `config.changed` notification, reloading `[logging]` live when `owo.toml`
/// changes without restarting `owo-engined`.
pub fn handle_config_changed(
    params: &Map<String, Value>,
    state: &DaemonState,
    source: &str,
) -> bool {
    let Some(file) = params.get("file").and_then(Value::as_str) else {
        return false;
    };
    if file != "owo.toml" {
        return false;
    }
    if let Some(arr) = params.get("changed_keys").and_then(Value::as_array)
        && !arr.is_empty()
        && !arr
            .iter()
            .filter_map(Value::as_str)
            .any(|k| k == "logging" || k.starts_with("logging."))
    {
        return false;
    }

    let Some(owo_path) = state
        .owo_config_path_snapshot()
        .or_else(|| default_owo_config_path(None).ok())
    else {
        return false;
    };

    let state_logger = state.logger_snapshot();
    let Some(active) = resolve_active_logger(state_logger.as_deref()) else {
        return false;
    };

    reload_and_log(active, &owo_path, source, true)
}

/// Standalone `owo.toml` file watcher for live `[logging]` hot reload when `owod` is absent.
pub struct OwoConfigWatcher {
    _watcher: RecommendedWatcher,
}

impl OwoConfigWatcher {
    /// Starts watching `owo_toml_path`'s non-symlink parent directory for changes to `owo.toml`
    /// and applies `[logging]` level updates live via `set_level()`.
    pub fn start(owo_toml_path: PathBuf, logger: Option<Arc<OwoLogger>>) -> Result<Self, String> {
        reject_traversal_or_control(&owo_toml_path).map_err(|err| err.to_string())?;
        let parent = owo_toml_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| "owo.toml path has no parent directory".to_owned())?
            .to_path_buf();
        let meta = fs::symlink_metadata(&parent)
            .map_err(|err| format!("lstat {}: {err}", parent.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing symlink owo.toml parent directory: {}",
                parent.display()
            ));
        }
        if !meta.is_dir() {
            return Err(format!(
                "owo.toml parent path is not a directory: {}",
                parent.display()
            ));
        }
        let canonical_parent = fs::canonicalize(&parent)
            .map_err(|err| format!("canonicalize {}: {err}", parent.display()))?;
        let target_name = owo_toml_path
            .file_name()
            .ok_or_else(|| "owo.toml path has no filename".to_owned())?
            .to_os_string();

        let watch_path = owo_toml_path;
        let filter_parent = canonical_parent.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let touches_target = event.paths.iter().any(|p| {
                p.file_name() == Some(target_name.as_os_str())
                    && p.parent()
                        .is_some_and(|dir| dir == filter_parent || dir == parent)
            });
            if !touches_target {
                return;
            }
            if let Some(active) = resolve_active_logger(logger.as_deref()) {
                let _ = reload_and_log(active, &watch_path, "standalone.owo_toml", false);
            }
        })
        .map_err(|err| format!("create owo.toml watcher: {err}"))?;

        watcher
            .watch(&canonical_parent, RecursiveMode::NonRecursive)
            .map_err(|err| format!("watch {}: {err}", canonical_parent.display()))?;

        Ok(Self { _watcher: watcher })
    }

    /// Stops the standalone `owo.toml` watcher cleanly.
    pub fn shutdown(self) {}
}
