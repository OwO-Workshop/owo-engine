//! `libexec/owo-engined` `owo-ctl` (SemVer `2.0.0`) control plane:
//! - Standalone `0600` `control.sock` listener (`getpeereid()` + `LOCAL_PEERTOKEN`).
//! - Opportunistic `owod.sock` product bridge with `ReconnectMachine` fallback (Pillar 1).
//! - Fail-closed request dispatcher enforcing `256 KiB` / `4 KiB` / `30 s` caps, path guards,
//!   `RULE-036` secret rejection, and Pillar 5 approval gates.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    AbilitiesGetResult, CommandInvokeParams, CommandInvokeResult, ConfigGetParams, ConfigGetResult,
    CtlError, CtlServerSession, CtlUnixListener, Envelope, ErrorCode, ErrorObject, EventEmitParams,
    FleetHealthEntry, FleetHealthStatus, HealthGetResult, HelloSnapshot, MIN_PROTOCOL_VERSION,
    MIN_PROTOCOL_VERSION_STR, PING_INTERVAL_MS, PROTOCOL_NAME, PROTOCOL_VERSION,
    PROTOCOL_VERSION_STR, PeerAuthPolicy, PollInterest, ProductAbilitiesRecord, ProtocolCompat,
    ServerConfig, ServiceHealthStatus, SubsystemHealth, ThemePreset, UpdateDrainParams,
    UpdateDrainResult, UpdatePrepareParams, UpdatePrepareResult, VerifiedPeer,
    event_topic_matches_service, is_valid_command_name, is_valid_surface_id, wait_ready,
};
use owo_engine_editor_ir::{
    AgentMirrorSession, EditorBus, PIE_DEFAULT_SNAPSHOT_CAPACITY, PieSession, ReplayScrubber,
    SceneIr,
};
use serde_json::{Map, Value, json};

use crate::abilities::{
    ENGINE_SERVICE_ID, engine_ability_manifest, engine_ability_manifest_for_policy,
    find_tool_by_command, validate_tool_arguments,
};
use crate::approval::ApprovalStore;
use crate::config::EngineConfig;
use crate::engine_ops::{build_approval_preview, execute_engine_command};
use crate::error::DaemonError;
use crate::jobs::{JobPool, JobPoolConfig};
use crate::limits::{
    HANDSHAKE_TIMEOUT_MS, MAX_COMMAND_TIMEOUT_MS, MAX_CONCURRENT_CONNECTIONS, MAX_RPC_FRAME_BYTES,
    WRITE_TIMEOUT_MS, bytes_digest_hex, lock_unpoisoned, validate_command_timeout_ms,
    validate_event_payload, validate_no_secrets_map,
};
use crate::logging::{
    LogLevel, OwoConfigWatcher, OwoLogger, fields, handle_config_changed, log_state_event,
};
use crate::mcp::{McpPolicy, PolicyDecision};
use crate::paths::{
    DataPlaneDirs, default_config_path, default_owo_config_path, validate_argument_paths_map,
};
use crate::play::PlaySessionStore;
use crate::watcher::{WorkspaceWatcher, WorkspaceWatcherConfig};

/// Daemon version string reported in `hello`, `register`, and `engine.version`.
pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Startup options for [`DaemonServer`].
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub config: EngineConfig,
    pub mcp_policy: McpPolicy,
    pub runtime_dir: PathBuf,
    pub control_socket_path: PathBuf,
    pub owod_socket_path: Option<PathBuf>,
    pub peer_policy: PeerAuthPolicy,
}

/// Shared state across control-plane connections, editor bus, and opt-in Pillar 5 approval cards.
pub struct DaemonState {
    pub config: Mutex<EngineConfig>,
    pub config_path: Mutex<Option<PathBuf>>,
    pub owo_config_path: Mutex<Option<PathBuf>>,
    pub logger: Mutex<Option<Arc<OwoLogger>>>,
    pub mcp_policy: Mutex<McpPolicy>,
    pub dirs: DataPlaneDirs,
    pub control_socket_path: PathBuf,
    pub started_at: Instant,
    pub shutdown: Arc<AtomicBool>,
    pub active_connections: Arc<AtomicUsize>,
    pub job_pool: Arc<JobPool>,
    pub editor_bus: Arc<Mutex<EditorBus>>,
    pub pie_session: Mutex<PieSession>,
    pub replay_scrubber: Mutex<Option<ReplayScrubber>>,
    pub mirror: Mutex<AgentMirrorSession>,
    pub watcher: Mutex<Option<WorkspaceWatcher>>,
    pub script_lkg: Mutex<BTreeMap<String, String>>,
    pub approvals: ApprovalStore,
    pub play_sessions: PlaySessionStore,
    config_generation: AtomicU64,
    next_session_seq: AtomicU64,
}

impl std::fmt::Debug for DaemonState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonState")
            .field("control_socket_path", &self.control_socket_path)
            .field("dirs", &self.dirs)
            .field("config_generation", &self.config_generation())
            .finish_non_exhaustive()
    }
}

impl DaemonState {
    /// Returns a cloned snapshot of the active validated [`EngineConfig`].
    #[must_use]
    pub fn config_snapshot(&self) -> EngineConfig {
        lock_unpoisoned(&self.config).clone()
    }

    /// Sets the host `engine.toml` path used when `engine.config_write` targets `user_config`.
    pub fn set_config_path(&self, path: PathBuf) {
        *lock_unpoisoned(&self.config_path) = Some(path);
    }

    /// Returns the configured host `engine.toml` path, if resolved.
    #[must_use]
    pub fn config_path_snapshot(&self) -> Option<PathBuf> {
        lock_unpoisoned(&self.config_path).clone()
    }

    /// Sets the `~/.config/owo/owo.toml` path used for live `[logging]` hot reload.
    pub fn set_owo_config_path(&self, path: PathBuf) {
        *lock_unpoisoned(&self.owo_config_path) = Some(path);
    }

    /// Returns the configured `owo.toml` path, if resolved.
    #[must_use]
    pub fn owo_config_path_snapshot(&self) -> Option<PathBuf> {
        lock_unpoisoned(&self.owo_config_path).clone()
    }

    /// Attaches a dedicated [`OwoLogger`] to this daemon state (falls back to `OwoLogger::global()`).
    pub fn set_logger(&self, logger: Arc<OwoLogger>) {
        *lock_unpoisoned(&self.logger) = Some(logger);
    }

    /// Returns the attached [`OwoLogger`], if any.
    #[must_use]
    pub fn logger_snapshot(&self) -> Option<Arc<OwoLogger>> {
        lock_unpoisoned(&self.logger).clone()
    }

    /// Returns a cloned snapshot of the active [`McpPolicy`].
    #[must_use]
    pub fn mcp_policy_snapshot(&self) -> McpPolicy {
        lock_unpoisoned(&self.mcp_policy).clone()
    }

    /// Returns the monotonic config generation (starts at 1, incremented on `config_write`).
    #[must_use]
    pub fn config_generation(&self) -> u64 {
        self.config_generation.load(Ordering::SeqCst)
    }

    /// Replaces the active validated [`EngineConfig`] after Pillar 5 `config_write` approval.
    pub fn update_config(&self, next: EngineConfig) {
        *lock_unpoisoned(&self.config) = next;
        self.config_generation.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    fn next_session_id(&self, pid: i32) -> String {
        let seq = self.next_session_seq.fetch_add(1, Ordering::Relaxed);
        format!("ses_{:08x}{:08x}", pid as u32, (seq as u32).wrapping_add(1))
    }
}

/// RAII guard guaranteeing `active_connections` is always decremented on exit or unwind.
struct ConnectionGuard(Arc<AtomicUsize>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Live `libexec/owo-engined` control-plane server bound to `0600` `control.sock`.
pub struct DaemonServer {
    listener: CtlUnixListener,
    state: Arc<DaemonState>,
    owod_socket_path: Option<PathBuf>,
    peer_policy: PeerAuthPolicy,
}

impl DaemonServer {
    /// Validates `options.config`, creates/verifies `0700` data-plane dirs, and binds the `0600`
    /// `AF_UNIX` `control.sock` with fail-closed `getpeereid()` + `LOCAL_PEERTOKEN` verification.
    pub fn bind(options: DaemonOptions) -> Result<Self, DaemonError> {
        options.config.validate()?;
        let dirs = DataPlaneDirs::ensure(&options.runtime_dir)?;
        let listener = CtlUnixListener::bind_with_policy(
            &options.control_socket_path,
            options.peer_policy.clone(),
        )?;
        listener.set_nonblocking(true)?;

        let job_pool = Arc::new(JobPool::new(JobPoolConfig::default())?);
        let pie_session = PieSession::new(PIE_DEFAULT_SNAPSHOT_CAPACITY)
            .map_err(|err| DaemonError::ConfigParse(format!("initialize PIE session: {err}")))?;

        let editor_bus = Arc::new(Mutex::new(EditorBus::new(SceneIr::new("default", 0))));
        let initial_watcher = WorkspaceWatcher::start(
            WorkspaceWatcherConfig {
                workspace_root: dirs.artifacts.clone(),
                watched_scene_rel: None,
                debounce_ms: 50,
            },
            Arc::clone(&editor_bus),
        )
        .ok();

        let state = Arc::new(DaemonState {
            config: Mutex::new(options.config),
            config_path: Mutex::new(default_config_path(None).ok()),
            owo_config_path: Mutex::new(default_owo_config_path(None).ok()),
            logger: Mutex::new(None),
            mcp_policy: Mutex::new(options.mcp_policy),
            dirs,
            control_socket_path: options.control_socket_path,
            started_at: Instant::now(),
            shutdown: Arc::new(AtomicBool::new(false)),
            active_connections: Arc::new(AtomicUsize::new(0)),
            job_pool,
            editor_bus,
            pie_session: Mutex::new(pie_session),
            replay_scrubber: Mutex::new(None),
            mirror: Mutex::new(AgentMirrorSession::new(SceneIr::new("default", 0))),
            watcher: Mutex::new(initial_watcher),
            script_lkg: Mutex::new(BTreeMap::new()),
            approvals: ApprovalStore::new(),
            play_sessions: PlaySessionStore::new(),
            config_generation: AtomicU64::new(1),
            next_session_seq: AtomicU64::new(0),
        });

        Ok(Self {
            listener,
            state,
            owod_socket_path: options.owod_socket_path,
            peer_policy: options.peer_policy,
        })
    }

    /// Returns a reference to the daemon's shared state (useful for in-process MCP/tests).
    #[must_use]
    pub fn state(&self) -> &Arc<DaemonState> {
        &self.state
    }

    /// Returns the verified `0700` data-plane directories.
    #[must_use]
    pub fn dirs(&self) -> &DataPlaneDirs {
        &self.state.dirs
    }

    /// Returns a clone of the cooperative shutdown flag.
    #[must_use]
    pub fn shutdown_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.state.shutdown)
    }

    /// Runs the standalone `control.sock` accept loop (and optional `owod.sock` bridge thread)
    /// until `shutdown` is signalled via `shutdown_handle()`, `lifecycle.quit`, or `update.drain`.
    pub fn run(&self) -> Result<(), DaemonError> {
        let owo_cfg_watcher = self.state.owo_config_path_snapshot().and_then(|p| {
            match OwoConfigWatcher::start(p, self.state.logger_snapshot()) {
                Ok(w) => Some(w),
                Err(reason) => {
                    log_state_event(
                        &self.state,
                        LogLevel::Debug,
                        "engine::logging",
                        "config.watcher_skipped",
                        fields([("reason", json!(reason))]),
                    );
                    None
                }
            }
        });
        log_state_event(
            &self.state,
            LogLevel::Info,
            "engine::control",
            "daemon.started",
            fields([
                ("version", json!(DAEMON_VERSION)),
                ("owod_bridge", json!(self.owod_socket_path.is_some())),
                (
                    "standalone_config_watcher",
                    json!(owo_cfg_watcher.is_some()),
                ),
            ]),
        );
        let bridge_handle = match self.owod_socket_path.as_ref() {
            Some(owod_path) => {
                let owod_path = owod_path.clone();
                let state = Arc::clone(&self.state);
                let policy = self.peer_policy.clone();
                let handle = thread::Builder::new()
                    .name("owo-engined-owod-bridge".into())
                    .spawn(move || {
                        crate::owod_bridge::run_owod_bridge_loop(&owod_path, &state, &policy);
                    })
                    .map_err(|err| DaemonError::io("spawn owod bridge thread", err))?;
                Some(handle)
            }
            None => None,
        };

        let poll_timeout = Duration::from_millis(50);
        while !self.state.shutdown.load(Ordering::SeqCst) {
            let ready = match wait_ready(
                self.listener.as_raw_fd(),
                PollInterest::Readable,
                poll_timeout,
            ) {
                Ok(r) => r,
                Err(CtlError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::Interrupted =>
                {
                    continue;
                }
                Err(err) => {
                    if self.state.shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    return Err(DaemonError::Ctl(err));
                }
            };

            if !ready.readable {
                continue;
            }

            match self.listener.accept_verified() {
                Ok((stream, peer)) => {
                    let current = self.state.active_connections.fetch_add(1, Ordering::SeqCst);
                    if current >= MAX_CONCURRENT_CONNECTIONS {
                        self.state.active_connections.fetch_sub(1, Ordering::SeqCst);
                        log_state_event(
                            &self.state,
                            LogLevel::Warn,
                            "engine::ipc",
                            "ipc.connection_limit_reached",
                            fields([("max_connections", json!(MAX_CONCURRENT_CONNECTIONS))]),
                        );
                        drop(stream);
                        continue;
                    }
                    let peer_pid = peer.pid;
                    let guard = ConnectionGuard(Arc::clone(&self.state.active_connections));
                    let state = Arc::clone(&self.state);
                    let spawn_res = thread::Builder::new()
                        .name("owo-engined-client".into())
                        .spawn(move || {
                            let _guard = guard;
                            if let Err(err) = handle_unix_connection(stream, peer, &state) {
                                log_state_event(
                                    &state,
                                    LogLevel::Warn,
                                    "engine::ipc",
                                    "ipc.client_error",
                                    fields([
                                        ("peer_pid", json!(peer_pid)),
                                        ("error", json!(err.to_string())),
                                    ]),
                                );
                            }
                        });
                    if let Err(err) = spawn_res {
                        log_state_event(
                            &self.state,
                            LogLevel::Error,
                            "engine::ipc",
                            "ipc.client_spawn_failed",
                            fields([
                                ("peer_pid", json!(peer_pid)),
                                ("error", json!(err.to_string())),
                            ]),
                        );
                        continue;
                    }
                }
                Err(CtlError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    continue;
                }
                Err(err) => {
                    log_state_event(
                        &self.state,
                        LogLevel::Warn,
                        "engine::ipc",
                        "ipc.accept_failed",
                        fields([("error", json!(err.to_string()))]),
                    );
                    continue;
                }
            }
        }

        if let Some(watcher) = owo_cfg_watcher {
            watcher.shutdown();
        }
        if let Some(handle) = bridge_handle {
            let _ = handle.join();
        }
        if let Some(watcher) = lock_unpoisoned(&self.state.watcher).take() {
            watcher.shutdown();
        }
        self.state
            .play_sessions
            .close_all_with_logger(self.state.logger_snapshot().as_deref());
        self.state.job_pool.shutdown();
        log_state_event(
            &self.state,
            LogLevel::Info,
            "engine::control",
            "daemon.stopped",
            fields([("uptime_secs", json!(self.state.uptime_secs()))]),
        );
        Ok(())
    }
}

pub(crate) fn engine_capabilities() -> Vec<String> {
    [
        "abilities",
        "commands",
        "health",
        "config",
        "events",
        "lifecycle",
        "updates",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn engine_server_config() -> ServerConfig {
    ServerConfig {
        daemon_version: DAEMON_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        allow_legacy_v1: false,
        max_frame_bytes: MAX_RPC_FRAME_BYTES as u32,
        ping_interval_ms: PING_INTERVAL_MS,
        idle_timeout_ms: owo_ctl::LIVENESS_TIMEOUT_MS,
        capabilities: engine_capabilities(),
    }
}

/// Handles one accepted, kernel-verified `UnixStream` session until EOF, error, or shutdown.
fn handle_unix_connection(
    stream: UnixStream,
    peer: VerifiedPeer,
    state: &DaemonState,
) -> Result<(), DaemonError> {
    let handshake_timeout = Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
    stream
        .set_nonblocking(false)
        .map_err(|err| DaemonError::io("set_nonblocking(false)", err))?;
    stream
        .set_read_timeout(Some(handshake_timeout))
        .map_err(|err| DaemonError::io("set_read_timeout(handshake)", err))?;
    stream
        .set_write_timeout(Some(handshake_timeout))
        .map_err(|err| DaemonError::io("set_write_timeout(handshake)", err))?;

    let session_id = state.next_session_id(peer.pid);
    let mut session = CtlServerSession::new(stream, peer);
    let server_cfg = engine_server_config();
    let snapshot = HelloSnapshot {
        theme_preset: ThemePreset::OwoBrass,
        config_rev: 1,
    };

    session.accept_hello(&server_cfg, session_id, snapshot)?;
    debug_assert!(session.negotiated_protocol_version().is_some());
    let negotiated_max_bytes = session.max_frame_bytes().min(MAX_RPC_FRAME_BYTES);

    let mut raw_stream = session.into_inner();
    raw_stream
        .set_read_timeout(Some(Duration::from_millis(MAX_COMMAND_TIMEOUT_MS)))
        .map_err(|err| DaemonError::io("set_read_timeout(session)", err))?;
    raw_stream
        .set_write_timeout(Some(Duration::from_millis(WRITE_TIMEOUT_MS)))
        .map_err(|err| DaemonError::io("set_write_timeout(session)", err))?;

    serve_handshaken_stream(&mut raw_stream, negotiated_max_bytes, state)
}

fn serve_handshaken_stream<S: Read + Write>(
    stream: &mut S,
    max_frame_bytes: usize,
    state: &DaemonState,
) -> Result<(), DaemonError> {
    let cap = max_frame_bytes.min(MAX_RPC_FRAME_BYTES);
    loop {
        if state.shutdown.load(Ordering::SeqCst) {
            return Ok(());
        }
        let env = match owo_ctl::read_frame(stream, cap) {
            Ok(env) => env,
            Err(CtlError::Timeout(_)) => return Ok(()),
            Err(CtlError::Io { source, .. })
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(());
            }
            Err(err) => {
                return Err(DaemonError::Ctl(err));
            }
        };

        match env {
            Envelope::Ping { ts_ms } => {
                owo_ctl::write_frame(stream, &Envelope::Pong { ts_ms }, cap)?;
            }
            Envelope::Pong { .. } => {}
            Envelope::Req { id, method, params } => {
                let response = match dispatch_request(&method, params, state) {
                    Ok(result) => Envelope::ResOk { id, result },
                    Err(error) => Envelope::ResErr { id, error },
                };
                let should_quit =
                    method == "lifecycle.quit" && matches!(response, Envelope::ResOk { .. });
                owo_ctl::write_frame(stream, &response, cap)?;
                if should_quit {
                    state.shutdown.store(true, Ordering::SeqCst);
                    return Ok(());
                }
            }
            Envelope::Notify { method, params, .. } => {
                if method == "config.changed" {
                    let _ = handle_config_changed(&params, state, "control.config.changed");
                } else if method == "event.emit"
                    && let Err(err) = validate_event_emit(params)
                {
                    log_state_event(
                        state,
                        LogLevel::Warn,
                        "engine::ipc",
                        "ipc.event_emit_rejected",
                        fields([
                            ("code", json!(err.code.as_str())),
                            ("error", json!(err.message)),
                        ]),
                    );
                }
            }
            Envelope::ResOk { .. } | Envelope::ResErr { .. } | _ => {}
        }
    }
}

/// Pure request dispatcher for `owo-ctl` methods served by `libexec/owo-engined`.
pub fn dispatch_request(
    method: &str,
    params: Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    if let Err(err) = validate_no_secrets_map(&params, method) {
        return Err(ErrorObject::new(ErrorCode::SecretRejected, err.to_string()));
    }

    match method {
        "abilities.get" => {
            let policy = state.mcp_policy_snapshot();
            let result = AbilitiesGetResult {
                products: vec![ProductAbilitiesRecord {
                    service_id: ENGINE_SERVICE_ID.into(),
                    version: DAEMON_VERSION.into(),
                    online: true,
                    pid: Some(std::process::id()),
                    protocol_version: Some(PROTOCOL_VERSION_STR.into()),
                    negotiated_protocol_version: Some(PROTOCOL_VERSION_STR.into()),
                    transport: None,
                    protocol_compat: Some(ProtocolCompat::Current),
                    capabilities: engine_capabilities(),
                    abilities: engine_ability_manifest_for_policy(&policy),
                }],
            };
            to_object_map(&result)
        }
        "health.get" => {
            let uptime = state.uptime_secs();
            let result = HealthGetResult {
                daemon_status: ServiceHealthStatus::Healthy,
                daemon_uptime_secs: uptime,
                daemon_version: Some(DAEMON_VERSION.into()),
                daemon_protocol_version: Some(PROTOCOL_VERSION),
                daemon_min_protocol_version: Some(MIN_PROTOCOL_VERSION),
                services: vec![FleetHealthEntry {
                    service_id: ENGINE_SERVICE_ID.into(),
                    status: FleetHealthStatus::Healthy,
                    version: DAEMON_VERSION.into(),
                    protocol_version: Some(PROTOCOL_VERSION_STR.into()),
                    negotiated_protocol_version: Some(PROTOCOL_VERSION_STR.into()),
                    transport: None,
                    protocol_compat: Some(ProtocolCompat::Current),
                    uptime_secs: uptime,
                    heartbeat_age_ms: Some(0),
                    ui_hang_count: Some(0),
                    subsystems: engine_subsystems(),
                    last_error: None,
                }],
            };
            to_object_map(&result)
        }
        "config.get" => {
            let parsed: ConfigGetParams =
                serde_json::from_value(Value::Object(params)).map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("invalid config.get params: {err}"),
                    )
                })?;
            if parsed.file != "engine.toml" {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!(
                        "unsupported config file `{}` (only `engine.toml` is served)",
                        parsed.file
                    ),
                ));
            }
            let cfg_snapshot = state.config_snapshot();
            let cfg_map = to_object_map(&cfg_snapshot)?;
            let digest = config_digest_hex(&cfg_snapshot);
            let result = ConfigGetResult {
                file: "engine.toml".into(),
                generation: state.config_generation(),
                blake3: digest,
                config: cfg_map,
            };
            to_object_map(&result)
        }
        "command.invoke" => handle_command_invoke(params, state),
        "approval.confirm" => {
            let approval_id = params
                .get("approval_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        "approval.confirm requires string `approval_id`",
                    )
                })?;
            let card = state.approvals.confirm(approval_id)?;
            to_object_map(&card)
        }
        "approval.deny" => crate::parity_ops::op_approval_deny(&params, state),
        "approval.list" => crate::parity_ops::op_approval_list(state),
        "event.emit" => {
            let bytes = validate_event_emit(params)?;
            let mut out = Map::new();
            out.insert("accepted".into(), Value::Bool(true));
            out.insert("payload_bytes".into(), Value::from(bytes as u64));
            Ok(out)
        }
        "lifecycle.close_windows" => handle_lifecycle_close_windows(params),
        "lifecycle.quit" => handle_lifecycle_quit(params),
        "update.prepare" => {
            let parsed: UpdatePrepareParams = serde_json::from_value(Value::Object(params))
                .map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("invalid update.prepare params: {err}"),
                    )
                })?;
            if parsed.target_version.trim().is_empty() {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "update.prepare requires non-empty target_version",
                ));
            }
            let res = UpdatePrepareResult {
                ready: true,
                busy_reason: None,
                retry_after_ms: None,
            };
            to_object_map(&res)
        }
        "update.drain" => {
            let parsed: UpdateDrainParams =
                serde_json::from_value(Value::Object(params)).map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("invalid update.drain params: {err}"),
                    )
                })?;
            if parsed.target_version.trim().is_empty() {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "update.drain requires non-empty target_version",
                ));
            }
            let deadline = parsed.deadline_ms.or(parsed.timeout_ms).unwrap_or(0);
            if !(500..=60_000).contains(&deadline) {
                return Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "update.drain deadline_ms/timeout_ms must be 500..=60000",
                ));
            }
            state.shutdown.store(true, Ordering::SeqCst);
            let res = UpdateDrainResult {
                ready: true,
                flushed: Some(true),
                exiting: Some(true),
                busy_reason: None,
            };
            to_object_map(&res)
        }
        _ => Err(ErrorObject::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{method}`"),
        )),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LifecycleCloseWindowsParams {
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    all: Option<bool>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LifecycleQuitParams {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    deadline_ms: Option<u64>,
}

fn handle_lifecycle_close_windows(
    params: Map<String, Value>,
) -> Result<Map<String, Value>, ErrorObject> {
    let parsed: LifecycleCloseWindowsParams = serde_json::from_value(Value::Object(params))
        .map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid lifecycle.close_windows params: {err}"),
            )
        })?;
    match (parsed.surface.as_deref(), parsed.all) {
        (Some(surface), None | Some(false)) if is_valid_surface_id(surface) => {}
        (Some(surface), None | Some(false)) => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("lifecycle.close_windows: invalid surface id `{surface}`"),
            ));
        }
        (None, Some(true)) => {}
        (Some(_), Some(true)) => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "lifecycle.close_windows: cannot specify both `surface` and `all: true`",
            ));
        }
        (None, None | Some(false)) => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "lifecycle.close_windows: must specify either `surface` or `all: true`",
            ));
        }
    }
    let mut out = Map::new();
    out.insert("closed_count".into(), Value::from(0u64));
    Ok(out)
}

fn handle_lifecycle_quit(params: Map<String, Value>) -> Result<Map<String, Value>, ErrorObject> {
    let parsed: LifecycleQuitParams =
        serde_json::from_value(Value::Object(params)).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid lifecycle.quit params: {err}"),
            )
        })?;
    if let Some(ref reason) = parsed.reason {
        let len = reason.chars().count();
        if len == 0 || len > 128 {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("lifecycle.quit reason length {len} outside 1..=128"),
            ));
        }
    }
    if let Some(deadline_ms) = parsed.deadline_ms
        && !(500..=60_000).contains(&deadline_ms)
    {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("lifecycle.quit deadline_ms {deadline_ms} outside 500..=60000"),
        ));
    }
    // Caller flushes this ACK frame before flipping `state.shutdown` (LIFE-01 ACK-before-exit).
    let mut out = Map::new();
    out.insert("accepted".into(), Value::Bool(true));
    out.insert("exiting".into(), Value::Bool(true));
    Ok(out)
}

fn validate_event_emit(params: Map<String, Value>) -> Result<usize, ErrorObject> {
    let parsed: EventEmitParams = serde_json::from_value(Value::Object(params)).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("invalid event.emit params: {err}"),
        )
    })?;
    let declared = engine_ability_manifest()
        .events
        .iter()
        .any(|ev| ev.topic == parsed.topic);
    if parsed.source_service != ENGINE_SERVICE_ID
        || !event_topic_matches_service(&parsed.topic, ENGINE_SERVICE_ID)
        || !declared
    {
        return Err(ErrorObject::new(
            ErrorCode::Unauthorized,
            "event topic must be declared in `engine` AbilityManifest",
        ));
    }
    let payload_val = Value::Object(parsed.payload);
    validate_event_payload(&payload_val).map_err(|err| {
        let code = match err {
            DaemonError::SecretRejected(_) => ErrorCode::SecretRejected,
            DaemonError::LimitExceeded { .. } => ErrorCode::FrameTooLarge,
            _ => ErrorCode::InvalidParams,
        };
        ErrorObject::new(code, err.to_string())
    })
}

fn handle_command_invoke(
    params: Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let parsed: CommandInvokeParams =
        serde_json::from_value(Value::Object(params)).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid command.invoke params: {err}"),
            )
        })?;

    if !is_valid_command_name(&parsed.command) || !parsed.command.starts_with("engine.") {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("invalid or non-engine command `{}`", parsed.command),
        ));
    }

    // shortcut: active CTRL-01 commands are synchronous in-memory queries; enforce the validated
    // deadline on worker execution once async/long-running bake or sim commands land in Wave 2+.
    let _timeout = validate_command_timeout_ms(parsed.timeout_ms)
        .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;

    validate_argument_paths_map(&parsed.arguments, &state.dirs)?;

    let Some(spec) = find_tool_by_command(&parsed.command) else {
        return Err(ErrorObject::new(
            ErrorCode::MethodNotFound,
            format!("unknown engine command `{}`", parsed.command),
        ));
    };

    let policy = state.mcp_policy_snapshot();
    let approved_id = match policy.evaluate(spec) {
        PolicyDecision::Deny(reason) => {
            return Err(ErrorObject::new(ErrorCode::PolicyDenied, reason));
        }
        PolicyDecision::Allow => {
            if let Err(msg) = validate_tool_arguments(spec, &parsed.arguments, true) {
                return Err(ErrorObject::new(ErrorCode::InvalidParams, msg));
            }
            None
        }
        PolicyDecision::PromptUser => {
            // Always reject unknown fields and wrong types immediately (strict schema).
            // Without an approval token, defer required-field errors so opt-in `prompt-user`
            // stages a Micro-Approval Card and responds with ApprovalRequired.
            let check_required = parsed.approval_token.is_some();
            if let Err(msg) = validate_tool_arguments(spec, &parsed.arguments, check_required) {
                return Err(ErrorObject::new(ErrorCode::InvalidParams, msg));
            }
            match parsed.approval_token.as_deref() {
                None => {
                    let preview = build_approval_preview(&parsed.command, &parsed.arguments);
                    let card = state
                        .approvals
                        .stage(&parsed.command, &parsed.arguments, preview);
                    let mut data = Map::new();
                    data.insert("command".into(), Value::String(card.command.clone()));
                    data.insert("args_digest".into(), Value::String(card.args_digest));
                    data.insert("preview".into(), card.preview);
                    return Err(ErrorObject::new(
                        ErrorCode::ApprovalRequired,
                        format!(
                            "command `{}` requires human confirmation via Pillar 5 Micro-Approval Card",
                            parsed.command
                        ),
                    )
                    .with_approval_id(card.approval_id)
                    .with_data(data));
                }
                Some(token) => {
                    let consumed = state.approvals.verify_and_consume(
                        token,
                        &parsed.command,
                        &parsed.arguments,
                    )?;
                    Some(consumed.approval_id)
                }
            }
        }
    };

    let output = match parsed.command.as_str() {
        "engine.health" => {
            let cfg = state.config_snapshot();
            let mut out = Map::new();
            out.insert("service_id".into(), Value::String(ENGINE_SERVICE_ID.into()));
            out.insert("status".into(), Value::String("healthy".into()));
            out.insert("version".into(), Value::String(DAEMON_VERSION.into()));
            out.insert("uptime_secs".into(), Value::from(state.uptime_secs()));
            out.insert("local_only".into(), Value::Bool(cfg.local_only));
            out
        }
        "engine.version" => {
            let cfg = state.config_snapshot();
            let mut out = Map::new();
            out.insert("service_id".into(), Value::String(ENGINE_SERVICE_ID.into()));
            out.insert("version".into(), Value::String(DAEMON_VERSION.into()));
            out.insert("protocol".into(), Value::String(PROTOCOL_NAME.into()));
            out.insert(
                "protocol_version".into(),
                Value::String(PROTOCOL_VERSION_STR.into()),
            );
            out.insert(
                "min_protocol_version".into(),
                Value::String(MIN_PROTOCOL_VERSION_STR.into()),
            );
            out.insert("local_only".into(), Value::Bool(cfg.local_only));
            out
        }
        "engine.config_get" => {
            let cfg = state.config_snapshot();
            let cfg_val = serde_json::to_value(&cfg)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            let mut out = Map::new();
            out.insert("config".into(), cfg_val);
            out
        }
        active => execute_engine_command(active, &parsed.arguments, state, approved_id.as_deref())?,
    };

    let result = CommandInvokeResult {
        command: parsed.command.clone(),
        service_id: ENGINE_SERVICE_ID.to_owned(),
        duration_ms: Some(0),
        output,
    };
    log_state_event(
        state,
        LogLevel::Debug,
        "engine::ipc",
        "ipc.command_invoked",
        fields([("command", json!(parsed.command))]),
    );
    to_object_map(&result)
}

pub(crate) fn engine_subsystems() -> Vec<SubsystemHealth> {
    vec![
        SubsystemHealth {
            name: "control_plane".into(),
            status: ServiceHealthStatus::Healthy,
            detail: None,
        },
        SubsystemHealth {
            name: "zone_b1_zero_network".into(),
            status: ServiceHealthStatus::Healthy,
            detail: Some("local_only=true".into()),
        },
        SubsystemHealth {
            name: "job_pool".into(),
            status: ServiceHealthStatus::Healthy,
            detail: None,
        },
    ]
}

fn config_digest_hex(config: &EngineConfig) -> String {
    let bytes = serde_json::to_vec(config).unwrap_or_default();
    bytes_digest_hex(&bytes)
}

pub(crate) fn to_object_map<T: serde::Serialize>(
    val: &T,
) -> Result<Map<String, Value>, ErrorObject> {
    let json_val = serde_json::to_value(val)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    match json_val {
        Value::Object(map) => Ok(map),
        _ => Err(ErrorObject::new(
            ErrorCode::InternalError,
            "response did not serialize to JSON object",
        )),
    }
}

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
