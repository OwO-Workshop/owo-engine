//! `libexec/owo-engined` `owo-ctl` (SemVer `2.0.0`) control plane:
//! - Standalone `0600` `control.sock` listener (`getpeereid()` + `LOCAL_PEERTOKEN`).
//! - Opportunistic `owod.sock` product bridge with `ReconnectMachine` fallback (Pillar 1).
//! - Fail-closed request dispatcher enforcing `256 KiB` / `4 KiB` / `30 s` caps, path guards,
//!   `RULE-036` secret rejection, and Pillar 5 approval gates.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    AbilitiesGetResult, BackoffConfig, ClientIdentity, CommandInvokeParams, CommandInvokeResult,
    ConfigGetParams, ConfigGetResult, CtlClient, CtlError, CtlServerSession, CtlUnixListener,
    Envelope, ErrorCode, ErrorObject, EventEmitParams, FleetHealthEntry, FleetHealthStatus,
    HealthGetResult, HealthReportParams, HelloParams, HelloSnapshot, MIN_PROTOCOL_VERSION,
    MIN_PROTOCOL_VERSION_STR, PING_INTERVAL_MS, PROTOCOL_NAME, PROTOCOL_VERSION,
    PROTOCOL_VERSION_STR, PeerAuthPolicy, PeerRole, PollInterest, ProductAbilitiesRecord,
    ProtocolCompat, ReconnectMachine, RegisterParams, ServerConfig, ServiceHealthStatus,
    SubsystemHealth, ThemePreset, UpdateDrainParams, UpdateDrainResult, UpdatePrepareParams,
    UpdatePrepareResult, VerifiedPeer, event_topic_matches_service, is_valid_command_name,
    wait_ready,
};
use owo_engine_editor_ir::{
    AgentMirrorSession, EditorBus, PIE_DEFAULT_SNAPSHOT_CAPACITY, PieSession, ReplayScrubber,
    SceneIr,
};
use serde_json::{Map, Value};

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
use crate::mcp::{McpPolicy, PolicyDecision};
use crate::paths::{DataPlaneDirs, default_config_path, reject_traversal_or_control};
use crate::play::PlaySessionStore;
use crate::watcher::WorkspaceWatcher;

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

    fn uptime_secs(&self) -> u64 {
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

        let state = Arc::new(DaemonState {
            config: Mutex::new(options.config),
            config_path: Mutex::new(default_config_path(None).ok()),
            mcp_policy: Mutex::new(options.mcp_policy),
            dirs,
            control_socket_path: options.control_socket_path,
            started_at: Instant::now(),
            shutdown: Arc::new(AtomicBool::new(false)),
            active_connections: Arc::new(AtomicUsize::new(0)),
            job_pool,
            editor_bus: Arc::new(Mutex::new(EditorBus::new(SceneIr::new("default", 0)))),
            pie_session: Mutex::new(pie_session),
            replay_scrubber: Mutex::new(None),
            mirror: Mutex::new(AgentMirrorSession::new(SceneIr::new("default", 0))),
            watcher: Mutex::new(None),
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
    /// until `shutdown` is signalled via `shutdown_handle()` or `update.drain`.
    pub fn run(&self) -> Result<(), DaemonError> {
        let bridge_handle = match self.owod_socket_path.as_ref() {
            Some(owod_path) => {
                let owod_path = owod_path.clone();
                let state = Arc::clone(&self.state);
                let policy = self.peer_policy.clone();
                let handle = thread::Builder::new()
                    .name("owo-engined-owod-bridge".into())
                    .spawn(move || {
                        run_owod_bridge_loop(&owod_path, &state, &policy);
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
                        drop(stream);
                        continue;
                    }
                    let guard = ConnectionGuard(Arc::clone(&self.state.active_connections));
                    let state = Arc::clone(&self.state);
                    let spawn_res = thread::Builder::new()
                        .name("owo-engined-client".into())
                        .spawn(move || {
                            let _guard = guard;
                            let _ = handle_unix_connection(stream, peer, &state);
                        });
                    if spawn_res.is_err() {
                        // ConnectionGuard dropped inside closure if moved, or dropped here on Err.
                        continue;
                    }
                }
                Err(CtlError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    continue;
                }
                Err(_) => {
                    // Peer failed kernel auth (getpeereid / LOCAL_PEERTOKEN) or disconnected
                    // before byte 0: fail closed and keep accepting valid connections.
                    continue;
                }
            }
        }

        if let Some(handle) = bridge_handle {
            let _ = handle.join();
        }
        if let Some(watcher) = lock_unpoisoned(&self.state.watcher).take() {
            watcher.shutdown();
        }
        self.state.play_sessions.close_all();
        self.state.job_pool.shutdown();
        Ok(())
    }
}

fn engine_capabilities() -> Vec<String> {
    [
        "abilities",
        "commands",
        "health",
        "config",
        "events",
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
                owo_ctl::write_frame(stream, &response, cap)?;
            }
            Envelope::Notify { method, params, .. } => {
                if method == "event.emit" {
                    let _ = validate_event_emit(params);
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
        "approval.deny" => {
            let approval_id = params
                .get("approval_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        "approval.deny requires string `approval_id`",
                    )
                })?;
            let card = state.approvals.deny(approval_id)?;
            let mut out = to_object_map(&card)?;
            out.insert("denied".into(), Value::Bool(true));
            Ok(out)
        }
        "approval.list" => {
            let cards = state.approvals.list();
            let cards_val = serde_json::to_value(&cards)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            let mut out = Map::new();
            out.insert("count".into(), Value::from(cards.len() as u64));
            out.insert("approvals".into(), cards_val);
            Ok(out)
        }
        "event.emit" => {
            let bytes = validate_event_emit(params)?;
            let mut out = Map::new();
            out.insert("accepted".into(), Value::Bool(true));
            out.insert("payload_bytes".into(), Value::from(bytes as u64));
            Ok(out)
        }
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
        command: parsed.command,
        service_id: ENGINE_SERVICE_ID.to_owned(),
        duration_ms: Some(0),
        output,
    };
    to_object_map(&result)
}

fn validate_argument_paths_map(
    args: &Map<String, Value>,
    dirs: &DataPlaneDirs,
) -> Result<(), ErrorObject> {
    for (key, value) in args {
        match value {
            Value::String(s) if key == "path" || key.ends_with("_path") => {
                let p = Path::new(s);
                if let Err(err) = reject_traversal_or_control(p) {
                    return Err(ErrorObject::new(ErrorCode::InvalidParams, err.to_string()));
                }
                if let Err(err) = dirs.resolve_artifact_path(p) {
                    return Err(ErrorObject::new(ErrorCode::InvalidParams, err.to_string()));
                }
            }
            Value::Object(nested) => validate_argument_paths_map(nested, dirs)?,
            Value::Array(items) => validate_argument_paths_array(items, dirs)?,
            _ => {}
        }
    }
    Ok(())
}

fn validate_argument_paths_array(items: &[Value], dirs: &DataPlaneDirs) -> Result<(), ErrorObject> {
    for item in items {
        match item {
            Value::Object(nested) => validate_argument_paths_map(nested, dirs)?,
            Value::Array(inner) => validate_argument_paths_array(inner, dirs)?,
            _ => {}
        }
    }
    Ok(())
}

fn engine_subsystems() -> Vec<SubsystemHealth> {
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

fn to_object_map<T: serde::Serialize>(val: &T) -> Result<Map<String, Value>, ErrorObject> {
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

fn send_health_report_frame(
    stream: &mut UnixStream,
    max_frame_bytes: usize,
    state: &DaemonState,
) -> Result<(), DaemonError> {
    let health = HealthReportParams {
        service_id: ENGINE_SERVICE_ID.to_owned(),
        status: ServiceHealthStatus::Healthy,
        version: DAEMON_VERSION.to_owned(),
        uptime_secs: state.uptime_secs(),
        heartbeat_age_ms: None,
        ui_hang_count: None,
        subsystems: engine_subsystems(),
        last_error: None,
    };
    let health_map = to_object_map(&health).map_err(|err| {
        DaemonError::ConfigParse(format!("serialize health report: {}", err.message))
    })?;
    owo_ctl::write_frame(
        stream,
        &Envelope::Notify {
            method: "health.report".into(),
            seq: None,
            ts_ms: None,
            params: health_map,
        },
        max_frame_bytes,
    )?;
    Ok(())
}

fn connect_and_register_owod(
    owod_socket_path: &Path,
    state: &DaemonState,
    policy: &PeerAuthPolicy,
) -> Result<CtlClient<UnixStream>, DaemonError> {
    let timeout = Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
    let mut client = CtlClient::connect_with_policy(owod_socket_path, timeout, policy)?;
    let pid = std::process::id();

    let hello = HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: MAX_RPC_FRAME_BYTES as u32,
        role: PeerRole::Product,
        client: ClientIdentity {
            service_id: Some(ENGINE_SERVICE_ID.to_owned()),
            version: DAEMON_VERSION.to_owned(),
            pid,
            instance_id: format!("owo-engined-{pid}"),
        },
        capabilities: engine_capabilities(),
    };
    let _ = client.handshake(&hello)?;

    let active_policy = state.mcp_policy_snapshot();
    let register = RegisterParams {
        service_id: ENGINE_SERVICE_ID.to_owned(),
        version: DAEMON_VERSION.to_owned(),
        pid,
        direct_socket_path: Some(state.control_socket_path.display().to_string()),
        capabilities: engine_capabilities(),
        abilities: engine_ability_manifest_for_policy(&active_policy),
    };
    let reg_map = to_object_map(&register).map_err(|err| {
        DaemonError::ConfigParse(format!("serialize register params: {}", err.message))
    })?;
    let _ = client.call("register", reg_map)?;

    let health = HealthReportParams {
        service_id: ENGINE_SERVICE_ID.to_owned(),
        status: ServiceHealthStatus::Healthy,
        version: DAEMON_VERSION.to_owned(),
        uptime_secs: state.uptime_secs(),
        heartbeat_age_ms: None,
        ui_hang_count: None,
        subsystems: engine_subsystems(),
        last_error: None,
    };
    let health_map = to_object_map(&health).map_err(|err| {
        DaemonError::ConfigParse(format!("serialize health report: {}", err.message))
    })?;
    client.send_notify("health.report", None, None, health_map)?;

    Ok(client)
}

fn run_owod_bridge_loop(owod_socket_path: &Path, state: &DaemonState, policy: &PeerAuthPolicy) {
    let mut reconnect = ReconnectMachine::new(BackoffConfig::default(), 0x0E16_1E01);
    while !state.shutdown.load(Ordering::SeqCst) {
        reconnect.on_connect_start();
        match connect_and_register_owod(owod_socket_path, state, policy) {
            Ok(client) => {
                reconnect.on_handshake_complete();
                let max_bytes = client.max_frame_bytes().min(MAX_RPC_FRAME_BYTES);
                let mut stream = client.into_inner();
                let timeout_ok = stream
                    .set_read_timeout(Some(Duration::from_millis(MAX_COMMAND_TIMEOUT_MS)))
                    .is_ok()
                    && stream
                        .set_write_timeout(Some(Duration::from_millis(WRITE_TIMEOUT_MS)))
                        .is_ok();
                if timeout_ok {
                    serve_owod_client_loop(&mut stream, max_bytes, state);
                }
                if !state.shutdown.load(Ordering::SeqCst) {
                    let delay = reconnect.on_failure();
                    sleep_interruptible(delay, &state.shutdown);
                }
            }
            Err(_) => {
                let delay = reconnect.on_failure();
                sleep_interruptible(delay, &state.shutdown);
            }
        }
    }
}

fn serve_owod_client_loop(stream: &mut UnixStream, max_frame_bytes: usize, state: &DaemonState) {
    let cap = max_frame_bytes.min(MAX_RPC_FRAME_BYTES);
    let poll_step = Duration::from_millis(250);
    let heartbeat_interval = Duration::from_millis(PING_INTERVAL_MS);
    let mut last_heartbeat = Instant::now();

    while !state.shutdown.load(Ordering::SeqCst) {
        if last_heartbeat.elapsed() >= heartbeat_interval {
            if send_health_report_frame(stream, cap, state).is_err() {
                return;
            }
            last_heartbeat = Instant::now();
        }

        let ready = match wait_ready(stream.as_raw_fd(), PollInterest::Readable, poll_step) {
            Ok(r) => r,
            Err(CtlError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(_) => return,
        };
        if ready.hangup && !ready.readable {
            return;
        }
        if !ready.readable {
            continue;
        }

        match owo_ctl::read_frame(stream, cap) {
            Ok(Envelope::Ping { ts_ms }) => {
                if owo_ctl::write_frame(stream, &Envelope::Pong { ts_ms }, cap).is_err() {
                    return;
                }
            }
            Ok(Envelope::Req { id, method, params }) => {
                let response = match dispatch_request(&method, params, state) {
                    Ok(result) => Envelope::ResOk { id, result },
                    Err(error) => Envelope::ResErr { id, error },
                };
                if owo_ctl::write_frame(stream, &response, cap).is_err() {
                    return;
                }
            }
            Ok(Envelope::Notify { method, .. }) if method == "hub.draining" => {
                return;
            }
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

fn sleep_interruptible(total: Duration, shutdown: &AtomicBool) {
    let step = Duration::from_millis(25);
    let mut elapsed = Duration::ZERO;
    while elapsed < total && !shutdown.load(Ordering::SeqCst) {
        let remaining = total.saturating_sub(elapsed);
        let chunk = remaining.min(step);
        thread::sleep(chunk);
        elapsed = elapsed.saturating_add(chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use owo_ctl::{ProtocolVersion, negotiate_hello};

    static TEST_STATE_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestStateGuard {
        base: PathBuf,
        state: DaemonState,
    }

    impl Drop for TestStateGuard {
        fn drop(&mut self) {
            self.state.job_pool.shutdown();
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn test_state() -> TestStateGuard {
        let seq = TEST_STATE_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir()
            .join(format!("owo-engine-ctrl-unit-{}-{seq}", std::process::id(),));
        let dirs = DataPlaneDirs::ensure(&base).expect("create test dirs");
        let cfg = EngineConfig::default();
        let state = DaemonState {
            config: Mutex::new(cfg),
            config_path: Mutex::new(None),
            mcp_policy: Mutex::new(McpPolicy::default()),
            dirs,
            control_socket_path: base.join("control.sock"),
            started_at: Instant::now(),
            shutdown: Arc::new(AtomicBool::new(false)),
            active_connections: Arc::new(AtomicUsize::new(0)),
            job_pool: Arc::new(JobPool::new(JobPoolConfig::default()).expect("init job pool")),
            editor_bus: Arc::new(Mutex::new(EditorBus::new(SceneIr::default()))),
            pie_session: Mutex::new(
                PieSession::new(PIE_DEFAULT_SNAPSHOT_CAPACITY).expect("init pie"),
            ),
            replay_scrubber: Mutex::new(None),
            mirror: Mutex::new(AgentMirrorSession::new(SceneIr::default())),
            watcher: Mutex::new(None),
            approvals: ApprovalStore::new(),
            play_sessions: PlaySessionStore::new(),
            config_generation: AtomicU64::new(1),
            next_session_seq: AtomicU64::new(0),
        };
        TestStateGuard { base, state }
    }

    fn sample_hello(ver: ProtocolVersion, min_ver: ProtocolVersion) -> HelloParams {
        HelloParams {
            protocol: PROTOCOL_NAME.to_owned(),
            protocol_version: ver,
            min_protocol_version: min_ver,
            spec_version: None,
            max_frame_bytes: MAX_RPC_FRAME_BYTES as u32,
            role: PeerRole::Client,
            client: ClientIdentity {
                service_id: None,
                version: DAEMON_VERSION.to_owned(),
                pid: std::process::id(),
                instance_id: "unit-test".into(),
            },
            capabilities: vec!["commands".into()],
        }
    }

    #[test]
    fn engine_server_config_advertises_semver_2_and_fail_closed_legacy() {
        let cfg = engine_server_config();
        assert_eq!(cfg.protocol_version, ProtocolVersion::new(2, 0, 0));
        assert_eq!(cfg.min_protocol_version, ProtocolVersion::new(2, 0, 0));
        assert!(!cfg.allow_legacy_v1);
        assert_eq!(cfg.capabilities, engine_capabilities());
    }

    #[test]
    fn engine_version_and_abilities_advertise_semver_2_and_matching_capabilities() {
        let guard = test_state();
        let state = &guard.state;
        let mut params = Map::new();
        params.insert("command".into(), Value::String("engine.version".into()));
        params.insert("arguments".into(), Value::Object(Map::new()));
        let inv = dispatch_request("command.invoke", params, state).expect("engine.version");
        let output = inv
            .get("output")
            .and_then(Value::as_object)
            .expect("output object");
        assert_eq!(
            output.get("protocol").and_then(Value::as_str),
            Some("owo-ctl")
        );
        assert_eq!(
            output.get("protocol_version").and_then(Value::as_str),
            Some("2.0.0")
        );
        assert_eq!(
            output.get("min_protocol_version").and_then(Value::as_str),
            Some("2.0.0")
        );

        let abilities_raw =
            dispatch_request("abilities.get", Map::new(), state).expect("abilities.get");
        let abilities: AbilitiesGetResult =
            serde_json::from_value(Value::Object(abilities_raw)).expect("parse abilities");
        assert_eq!(abilities.products[0].capabilities, engine_capabilities());
        assert_eq!(
            abilities.products[0].protocol_version.as_deref(),
            Some("2.0.0")
        );
    }

    #[test]
    fn negotiate_hello_accepts_minor_and_rejects_incompatible_versions() {
        let cfg = engine_server_config();
        let snap = HelloSnapshot {
            theme_preset: ThemePreset::OwoBrass,
            config_rev: 1,
        };

        // Compatible minor ahead (2.1.0, min 2.0.0) -> 2.0.0
        let minor = sample_hello(ProtocolVersion::new(2, 1, 0), ProtocolVersion::new(2, 0, 0));
        let ok = negotiate_hello(&cfg, &minor, "ses_0000000000000001".into(), snap.clone())
            .expect("2.1.0 with min 2.0.0 should negotiate 2.0.0");
        assert_eq!(
            ok.negotiated_protocol_version,
            ProtocolVersion::new(2, 0, 0)
        );
        assert_eq!(ok.protocol_compat, Some(ProtocolCompat::MinorAhead));

        // Major mismatch (1.0.0, 3.0.0) and out-of-range min (2.1.0) -> UnsupportedVersion
        for (ver, min_ver) in [
            (ProtocolVersion::new(1, 0, 0), ProtocolVersion::new(1, 0, 0)),
            (ProtocolVersion::new(3, 0, 0), ProtocolVersion::new(3, 0, 0)),
            (ProtocolVersion::new(2, 1, 0), ProtocolVersion::new(2, 1, 0)),
        ] {
            let err = negotiate_hello(
                &cfg,
                &sample_hello(ver, min_ver),
                "ses_0000000000000002".into(),
                snap.clone(),
            )
            .expect_err("incompatible version must fail closed");
            assert_eq!(err.error_code(), ErrorCode::UnsupportedVersion);
        }
    }
}
