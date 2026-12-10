//! Structured JSONL logging (`owo_ctl::logging`) and live `[logging]` hot reload
//! for `libexec/owo-engined` (`policies/logging.md`, `ADR-0002`).

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use owo_ctl::ConfigChangedParams;
pub use owo_ctl::logging::{
    DEFAULT_MAX_FILE_MB, DEFAULT_MAX_ROTATED_FILES, LogContext, LogLevel, LoggerConfig,
    MAX_MAX_FILE_MB, MAX_MAX_ROTATED_FILES, MIN_MAX_FILE_MB, MIN_MAX_ROTATED_FILES, OwoLogger,
};
use serde_json::{Map, Value, json};

use crate::abilities::ENGINE_SERVICE_ID;
use crate::control::DaemonState;
use crate::limits::lock_unpoisoned;
use crate::paths::{default_owo_config_path, read_secure_toml_file};

/// Canonical OwO service ID for `~/Library/Logs/OwO/engine.jsonl`.
pub const LOG_SERVICE_ID: &str = ENGINE_SERVICE_ID;

static SINK_WARNED: AtomicBool = AtomicBool::new(false);

/// Emits at most one process-wide stderr warning when the log sink or config fails
/// (`policies/logging.md` §3.1, §5.1, `RULE-025`).
fn warn_sink_once(msg: &str) {
    if !SINK_WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("owo-engined: logging warning: {msg}");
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
/// missing file yields defaults; symlinks, group/world perms, traversal, or malformed TOML fail.
pub fn load_owo_toml_logging(path: &Path, service_id: &str) -> Result<OwoLoggingSettings, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let raw = read_secure_toml_file(path, "owo.toml", "owo_toml_bytes")
                .map_err(|err| err.to_string())?;
            parse_owo_toml_logging(&raw, service_id)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(OwoLoggingSettings::default()),
        Err(err) => Err(format!("lstat {}: {err}", path.display())),
    }
}

/// Builds a [`LoggerConfig`] for `"engine"` from `owo.toml` and `OWO_LOG`.
#[must_use]
pub fn build_engine_logger_config(
    owo_toml_path: Option<&Path>,
    log_dir: Option<PathBuf>,
) -> LoggerConfig {
    let settings = match owo_toml_path {
        Some(path) => match load_owo_toml_logging(path, LOG_SERVICE_ID) {
            Ok(s) => s,
            Err(err) => {
                warn_sink_once(&err);
                OwoLoggingSettings::default()
            }
        },
        None => match default_owo_config_path(None) {
            Ok(path) => match load_owo_toml_logging(&path, LOG_SERVICE_ID) {
                Ok(s) => s,
                Err(err) => {
                    warn_sink_once(&err);
                    OwoLoggingSettings::default()
                }
            },
            Err(_) => OwoLoggingSettings::default(),
        },
    };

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

/// Builds a JSON field map from static key/value pairs.
#[must_use]
pub fn fields(pairs: &[(&str, Value)]) -> Map<String, Value> {
    let mut map = Map::with_capacity(pairs.len());
    for (k, v) in pairs {
        map.insert((*k).to_owned(), v.clone());
    }
    map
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
    let active: &OwoLogger = match logger {
        Some(l) => l,
        None => match OwoLogger::global() {
            Some(g) => g,
            None => return,
        },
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

/// Emits a structured JSONL event with correlation IDs using `state`'s logger (or global).
pub fn log_state_event_ctx(
    state: &DaemonState,
    level: LogLevel,
    target: &str,
    event: &str,
    ctx: LogContext<'_>,
    event_fields: Map<String, Value>,
) {
    let logger = state.logger_snapshot();
    emit_with_logger(logger.as_deref(), level, target, event, ctx, event_fields);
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
        fields(&[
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

/// Handles an `owod` `config.changed` notification, reloading `[logging]` live when `owo.toml`
/// changes without restarting `owo-engined`.
pub fn handle_config_changed(params: &Map<String, Value>, state: &DaemonState) -> bool {
    let parsed = serde_json::from_value::<ConfigChangedParams>(Value::Object(params.clone()));
    let (file, changed_keys) = match parsed {
        Ok(p) => (p.file, p.changed_keys),
        Err(_) => {
            let Some(file) = params.get("file").and_then(Value::as_str) else {
                return false;
            };
            let keys = params
                .get("changed_keys")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (file.to_owned(), keys)
        }
    };

    if file != "owo.toml" {
        return false;
    }
    if !changed_keys.is_empty()
        && !changed_keys
            .iter()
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
    let active: &OwoLogger = match state_logger.as_deref() {
        Some(l) => l,
        None => match OwoLogger::global() {
            Some(g) => g,
            None => return false,
        },
    };

    match reload_logger_from_owo_toml(active, &owo_path) {
        Ok((prev, next)) => {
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
                fields(&[
                    ("source", json!("owod.config.changed")),
                    ("previous_level", json!(prev.as_str())),
                    ("level", json!(next.as_str())),
                    ("effective_level", json!(active.effective_level().as_str())),
                ]),
            );
            true
        }
        Err(err) => {
            emit_with_logger(
                Some(active),
                LogLevel::Warn,
                "engine::logging",
                "config.logging_reload_failed",
                LogContext::default(),
                fields(&[
                    ("source", json!("owod.config.changed")),
                    ("reason", json!(err)),
                ]),
            );
            false
        }
    }
}

/// Standalone `owo.toml` file watcher for live `[logging]` hot reload when `owod` is absent.
pub struct OwoConfigWatcher {
    _watcher: Mutex<Option<RecommendedWatcher>>,
}

impl OwoConfigWatcher {
    /// Starts watching `owo_toml_path`'s parent directory for changes to `owo.toml` and applies
    /// `[logging]` level updates live via `set_level()`.
    pub fn start(owo_toml_path: PathBuf, logger: Option<Arc<OwoLogger>>) -> Result<Self, String> {
        let parent = owo_toml_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| "owo.toml path has no parent directory".to_owned())?
            .to_path_buf();
        if !parent.is_dir() {
            return Err(format!(
                "owo.toml parent directory does not exist: {}",
                parent.display()
            ));
        }
        let target_name = owo_toml_path
            .file_name()
            .ok_or_else(|| "owo.toml path has no filename".to_owned())?
            .to_os_string();

        let watch_path = owo_toml_path;
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let touches_target = event
                .paths
                .iter()
                .any(|p| p.file_name() == Some(target_name.as_os_str()));
            if !touches_target {
                return;
            }
            let active: &OwoLogger = match logger.as_deref() {
                Some(l) => l,
                None => match OwoLogger::global() {
                    Some(g) => g,
                    None => return,
                },
            };
            match reload_logger_from_owo_toml(active, &watch_path) {
                Ok((prev, next)) if prev != next => {
                    emit_with_logger(
                        Some(active),
                        LogLevel::Info,
                        "engine::logging",
                        "config.logging_reloaded",
                        LogContext::default(),
                        fields(&[
                            ("source", json!("standalone.owo_toml")),
                            ("previous_level", json!(prev.as_str())),
                            ("level", json!(next.as_str())),
                            ("effective_level", json!(active.effective_level().as_str())),
                        ]),
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    emit_with_logger(
                        Some(active),
                        LogLevel::Warn,
                        "engine::logging",
                        "config.logging_reload_failed",
                        LogContext::default(),
                        fields(&[
                            ("source", json!("standalone.owo_toml")),
                            ("reason", json!(err)),
                        ]),
                    );
                }
            }
        })
        .map_err(|err| format!("create owo.toml watcher: {err}"))?;

        watcher
            .watch(&parent, RecursiveMode::NonRecursive)
            .map_err(|err| format!("watch {}: {err}", parent.display()))?;

        Ok(Self {
            _watcher: Mutex::new(Some(watcher)),
        })
    }

    /// Stops the standalone `owo.toml` watcher cleanly.
    pub fn shutdown(&self) {
        let _ = lock_unpoisoned(&self._watcher).take();
    }
}

impl Drop for OwoConfigWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}
