//! Opportunistic `owod.sock` product bridge with `ReconnectMachine` fallback (Pillar 1)
//! and live `config.changed` `[logging]` hot reload.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    BackoffConfig, ClientIdentity, CtlClient, CtlError, Envelope, HealthReportParams, HelloParams,
    MIN_PROTOCOL_VERSION, PING_INTERVAL_MS, PROTOCOL_NAME, PROTOCOL_VERSION, PeerAuthPolicy,
    PeerRole, PollInterest, ReconnectMachine, RegisterParams, ServiceHealthStatus, wait_ready,
};
use serde_json::{Map, json};

use crate::abilities::{ENGINE_SERVICE_ID, engine_ability_manifest_for_policy};
use crate::control::{
    DAEMON_VERSION, DaemonState, dispatch_request, engine_capabilities, engine_subsystems,
    to_object_map,
};
use crate::error::DaemonError;
use crate::limits::{
    HANDSHAKE_TIMEOUT_MS, MAX_COMMAND_TIMEOUT_MS, MAX_RPC_FRAME_BYTES, WRITE_TIMEOUT_MS,
};
use crate::logging::{LogLevel, fields, handle_config_changed, log_state_event};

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

pub(crate) fn run_owod_bridge_loop(
    owod_socket_path: &Path,
    state: &DaemonState,
    policy: &PeerAuthPolicy,
) {
    let mut reconnect = ReconnectMachine::new(BackoffConfig::default(), 0x0E16_1E01);
    while !state.shutdown.load(Ordering::SeqCst) {
        reconnect.on_connect_start();
        match connect_and_register_owod(owod_socket_path, state, policy) {
            Ok(client) => {
                reconnect.on_handshake_complete();
                log_state_event(
                    state,
                    LogLevel::Info,
                    "engine::owod",
                    "owod.connected",
                    Map::new(),
                );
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
                    log_state_event(
                        state,
                        LogLevel::Warn,
                        "engine::owod",
                        "owod.disconnected",
                        fields([("retry_delay_ms", json!(delay.as_millis() as u64))]),
                    );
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
                let should_quit =
                    method == "lifecycle.quit" && matches!(response, Envelope::ResOk { .. });
                let write_res = owo_ctl::write_frame(stream, &response, cap);
                if should_quit {
                    state.shutdown.store(true, Ordering::SeqCst);
                    return;
                }
                if write_res.is_err() {
                    return;
                }
            }
            Ok(Envelope::Notify { method, params, .. }) if method == "config.changed" => {
                let _ = handle_config_changed(&params, state, "owod.config.changed");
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
