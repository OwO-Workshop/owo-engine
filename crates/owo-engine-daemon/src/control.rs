//! `libexec/owo-engined` `owo-ctl/v1` control plane:
//! - Standalone `0600` `control.sock` listener (`getpeereid()` + `LOCAL_PEERTOKEN`).
//! - Opportunistic `owod.sock` product bridge with `ReconnectMachine` fallback (Pillar 1).
//! - Fail-closed request dispatcher enforcing `256 KiB` / `4 KiB` / `30 s` caps, path guards,
//!   `RULE-036` secret rejection, and Pillar 5 approval gates.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    BackoffConfig, ClientIdentity, CommandInvokeParams, CommandInvokeResult, CtlClient, CtlError,
    CtlServerSession, CtlUnixListener, Envelope, ErrorCode, ErrorObject, EventEmitParams,
    HealthReportParams, HelloParams, HelloSnapshot, PROTOCOL_NAME, PROTOCOL_VERSION,
    PeerAuthPolicy, PeerRole, PollInterest, ReconnectMachine, RegisterParams, ServerConfig,
    ServiceHealthStatus, SubsystemHealth, ThemePreset, UpdateDrainResult, UpdatePrepareResult,
    VerifiedPeer, event_topic_matches_service, is_valid_approval_id, is_valid_command_name,
    wait_ready,
};
use serde_json::{Map, Value, json};

use crate::abilities::{ENGINE_SERVICE_ID, command_requires_approval, engine_ability_manifest};
use crate::config::EngineConfig;
use crate::error::DaemonError;
use crate::limits::{
    HANDSHAKE_TIMEOUT_MS, MAX_COMMAND_TIMEOUT_MS, MAX_CONCURRENT_CONNECTIONS, MAX_RPC_FRAME_BYTES,
    validate_command_timeout_ms, validate_event_payload, validate_no_secrets_json,
};
use crate::paths::{DataPlaneDirs, reject_traversal_or_control};

/// Daemon version string reported in `hello`, `register`, and `engine.version`.
pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Startup options for [`DaemonServer`].
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub config: EngineConfig,
    pub runtime_dir: PathBuf,
    pub control_socket_path: PathBuf,
    pub owod_socket_path: Option<PathBuf>,
    pub peer_policy: PeerAuthPolicy,
}

/// Shared immutable/atomic state across control-plane connections.
#[derive(Debug)]
pub struct DaemonState {
    pub config: EngineConfig,
    pub dirs: DataPlaneDirs,
    pub control_socket_path: PathBuf,
    pub started_at: Instant,
    pub shutdown: Arc<AtomicBool>,
    pub active_connections: Arc<AtomicUsize>,
}

impl DaemonState {
    fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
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
        let listener =
            CtlUnixListener::bind_with_policy(&options.control_socket_path, options.peer_policy.clone())?;
        listener.set_nonblocking(true)?;

        let state = Arc::new(DaemonState {
            config: options.config,
            dirs,
            control_socket_path: options.control_socket_path,
            started_at: Instant::now(),
            shutdown: Arc::new(AtomicBool::new(false)),
            active_connections: Arc::new(AtomicUsize::new(0)),
        });

        Ok(Self {
            listener,
            state,
            owod_socket_path: options.owod_socket_path,
            peer_policy: options.peer_policy,
        })
    }

    /// Returns the bound `control.sock` path.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.listener.path()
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

    /// Signals the daemon server and any `owod` bridge thread to stop cleanly.
    pub fn request_shutdown(&self) {
        self.state.shutdown.store(true, Ordering::SeqCst);
    }

    /// Runs the standalone `control.sock` accept loop (and optional `owod.sock` bridge thread)
    /// until `shutdown` is signalled via `request_shutdown()` or `update.drain`.
    pub fn run(&self) -> Result<(), DaemonError> {
        let bridge_handle = self.owod_socket_path.as_ref().map(|owod_path| {
            let owod_path = owod_path.clone();
            let state = Arc::clone(&self.state);
            let policy = self.peer_policy.clone();
            thread::spawn(move || {
                run_owod_bridge_loop(&owod_path, &state, &policy);
            })
        });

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
                    let state = Arc::clone(&self.state);
                    thread::spawn(move || {
                        let _ = handle_unix_connection(stream, peer, &state);
                        state.active_connections.fetch_sub(1, Ordering::SeqCst);
                    });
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
        Ok(())
    }
}

/// Builds the canonical `ServerConfig` for `libexec/owo-engined` (`256 KiB` cap).
#[must_use]
pub fn engine_server_config() -> ServerConfig {
    ServerConfig {
        daemon_version: DAEMON_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_version: PROTOCOL_VERSION,
        max_frame_bytes: MAX_RPC_FRAME_BYTES as u32,
        ping_interval_ms: owo_ctl::PING_INTERVAL_MS,
        idle_timeout_ms: owo_ctl::LIVENESS_TIMEOUT_MS,
        capabilities: vec![
            "abilities".into(),
            "commands".into(),
            "health".into(),
            "config".into(),
            "events".into(),
            "updates".into(),
        ],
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

    let session_id = format!("ses_{:08x}{:08x}", peer.pid as u32, peer.pidversion as u32);
    let mut session = CtlServerSession::new(stream, peer);
    let server_cfg = engine_server_config();
    let snapshot = HelloSnapshot {
        theme_preset: ThemePreset::OwoBrass,
        config_rev: 1,
    };

    session.accept_hello(&server_cfg, session_id, snapshot)?;

    // Post-handshake: enforce 30 s max request I/O deadline.
    let io_timeout = Duration::from_millis(MAX_COMMAND_TIMEOUT_MS);
    let raw_stream = session.into_inner();
    raw_stream
        .set_read_timeout(Some(io_timeout))
        .map_err(|err| DaemonError::io("set_read_timeout(session)", err))?;
    raw_stream
        .set_write_timeout(Some(io_timeout))
        .map_err(|err| DaemonError::io("set_write_timeout(session)", err))?;

    // Re-wrap handshaken session over the same verified stream using a small loop.
    let mut stream = raw_stream;
    let max_frame_bytes = MAX_RPC_FRAME_BYTES;
    serve_handshaken_stream(&mut stream, max_frame_bytes, state)
}

/// Serves `owo-ctl/v1` envelopes on an already-handshaken bidirectional stream.
/// Exposed for deterministic in-memory Tier 3/4 simulation and fuzz tests.
pub fn serve_handshaken_stream<S: Read + Write>(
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

/// Pure request dispatcher for `owo-ctl/v1` methods served by `libexec/owo-engined`.
pub fn dispatch_request(
    method: &str,
    params: Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    if let Err(err) = validate_no_secrets_json(&Value::Object(params.clone()), method) {
        return Err(ErrorObject::new(ErrorCode::SecretRejected, err.to_string()));
    }

    match method {
        "abilities.get" => {
            let manifest = engine_ability_manifest();
            let val = serde_json::to_value(&manifest)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            let mut out = Map::new();
            out.insert("service_id".into(), Value::String(ENGINE_SERVICE_ID.into()));
            out.insert("abilities".into(), val);
            Ok(out)
        }
        "health.get" => Ok(build_health_map(state)),
        "config.get" => {
            let cfg_val = serde_json::to_value(&state.config)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            let mut out = Map::new();
            out.insert("file".into(), Value::String("engine.toml".into()));
            out.insert("local_only".into(), Value::Bool(state.config.local_only));
            out.insert("config".into(), cfg_val);
            Ok(out)
        }
        "command.invoke" => handle_command_invoke(params, state),
        "event.emit" => {
            let bytes = validate_event_emit(params)?;
            let mut out = Map::new();
            out.insert("accepted".into(), Value::Bool(true));
            out.insert("payload_bytes".into(), Value::from(bytes as u64));
            Ok(out)
        }
        "update.prepare" => {
            let res = UpdatePrepareResult {
                ready: true,
                busy_reason: None,
                retry_after_ms: None,
            };
            to_object_map(&res)
        }
        "update.drain" => {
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
    if parsed.source_service != ENGINE_SERVICE_ID
        || !event_topic_matches_service(&parsed.topic, ENGINE_SERVICE_ID)
    {
        return Err(ErrorObject::new(
            ErrorCode::Unauthorized,
            "event topic must belong to the `engine.*` namespace",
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

    let _timeout = validate_command_timeout_ms(parsed.timeout_ms)
        .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;

    // Validate any path-like arguments against traversal, NUL, and control chars.
    validate_argument_paths(&parsed.arguments, &state.dirs)?;

    // Enforce Pillar 5 Micro-Approval gate on privileged commands.
    if command_requires_approval(&parsed.command) {
        let has_valid_token = parsed
            .approval_token
            .as_deref()
            .is_some_and(is_valid_approval_id);
        if !has_valid_token {
            return Err(ErrorObject::new(
                ErrorCode::ApprovalRequired,
                format!(
                    "command `{}` requires human confirmation via Pillar 5 Micro-Approval Card",
                    parsed.command
                ),
            ));
        }
    }

    let output = match parsed.command.as_str() {
        "engine.health" => build_health_map(state),
        "engine.version" => {
            let mut out = Map::new();
            out.insert("service_id".into(), Value::String(ENGINE_SERVICE_ID.into()));
            out.insert("version".into(), Value::String(DAEMON_VERSION.into()));
            out.insert("protocol".into(), Value::String(PROTOCOL_NAME.into()));
            out.insert("protocol_version".into(), Value::from(PROTOCOL_VERSION));
            out.insert("local_only".into(), Value::Bool(state.config.local_only));
            out
        }
        "engine.config_get" => {
            let cfg_val = serde_json::to_value(&state.config)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
            let mut out = Map::new();
            out.insert("config".into(), cfg_val);
            out
        }
        known
            if engine_ability_manifest()
                .commands
                .iter()
                .any(|spec| spec.name == known) =>
        {
            return Err(ErrorObject::new(
                ErrorCode::Unavailable,
                format!("command `{known}` is registered but not yet active in this daemon build"),
            ));
        }
        unknown => {
            return Err(ErrorObject::new(
                ErrorCode::MethodNotFound,
                format!("unknown engine command `{unknown}`"),
            ));
        }
    };

    let result = CommandInvokeResult {
        command: parsed.command,
        service_id: ENGINE_SERVICE_ID.to_owned(),
        duration_ms: Some(0),
        output,
    };
    to_object_map(&result)
}

fn validate_argument_paths(
    args: &Map<String, Value>,
    dirs: &DataPlaneDirs,
) -> Result<(), ErrorObject> {
    for (key, value) in args {
        if let Value::String(s) = value
            && (key == "path" || key.ends_with("_path"))
        {
            let p = Path::new(s);
            if let Err(err) = reject_traversal_or_control(p) {
                return Err(ErrorObject::new(ErrorCode::InvalidParams, err.to_string()));
            }
            if !p.is_absolute()
                && let Err(err) = dirs.resolve_artifact_path(p)
            {
                return Err(ErrorObject::new(ErrorCode::InvalidParams, err.to_string()));
            }
        }
    }
    Ok(())
}

fn build_health_map(state: &DaemonState) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("service_id".into(), Value::String(ENGINE_SERVICE_ID.into()));
    out.insert("status".into(), Value::String("healthy".into()));
    out.insert("version".into(), Value::String(DAEMON_VERSION.into()));
    out.insert("uptime_secs".into(), Value::from(state.uptime_secs()));
    out.insert("local_only".into(), Value::Bool(state.config.local_only));
    out.insert(
        "subsystems".into(),
        json!([
            { "name": "control_plane", "status": "healthy" },
            { "name": "zone_b1_zero_network", "status": "healthy" }
        ]),
    );
    out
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

/// Connects once to `owod.sock`, executes `hello` + `register` + `health.report`, and returns the
/// authenticated bidirectional [`CtlClient`] ready to serve hub-routed commands.
pub fn connect_and_register_owod(
    owod_socket_path: &Path,
    direct_socket_path: &Path,
    policy: &PeerAuthPolicy,
) -> Result<CtlClient<UnixStream>, DaemonError> {
    let timeout = Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
    let mut client = CtlClient::connect_with_policy(owod_socket_path, timeout, policy)?;
    let pid = std::process::id();

    let hello = HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_version: PROTOCOL_VERSION,
        max_frame_bytes: MAX_RPC_FRAME_BYTES as u32,
        role: PeerRole::Product,
        client: ClientIdentity {
            service_id: Some(ENGINE_SERVICE_ID.to_owned()),
            version: DAEMON_VERSION.to_owned(),
            pid,
            instance_id: format!("owo-engined-{pid}"),
        },
        capabilities: vec![
            "abilities".into(),
            "commands".into(),
            "health".into(),
            "events".into(),
            "updates".into(),
        ],
    };
    client.handshake(&hello)?;

    let register = RegisterParams {
        service_id: ENGINE_SERVICE_ID.to_owned(),
        version: DAEMON_VERSION.to_owned(),
        pid,
        direct_socket_path: Some(direct_socket_path.display().to_string()),
        capabilities: vec!["commands".into(), "health".into(), "events".into()],
        abilities: engine_ability_manifest(),
    };
    let reg_map = to_object_map(&register).map_err(|err| {
        DaemonError::ConfigParse(format!("serialize register params: {}", err.message))
    })?;
    let _ = client.call("register", reg_map)?;

    let health = HealthReportParams {
        service_id: ENGINE_SERVICE_ID.to_owned(),
        status: ServiceHealthStatus::Healthy,
        version: DAEMON_VERSION.to_owned(),
        uptime_secs: 0,
        heartbeat_age_ms: None,
        ui_hang_count: None,
        subsystems: vec![SubsystemHealth {
            name: "control_plane".into(),
            status: ServiceHealthStatus::Healthy,
            detail: Some("zone_b1_zero_network".into()),
        }],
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
        match connect_and_register_owod(owod_socket_path, &state.control_socket_path, policy) {
            Ok(client) => {
                reconnect.on_handshake_complete();
                let max_bytes = client.max_frame_bytes();
                let mut stream = client.into_inner();
                let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(HANDSHAKE_TIMEOUT_MS)));
                serve_owod_client_loop(&mut stream, max_bytes, state);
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
    while !state.shutdown.load(Ordering::SeqCst) {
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
            Err(CtlError::Io { source, .. })
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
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
