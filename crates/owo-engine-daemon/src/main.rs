//! Binary entrypoint for `libexec/owo-engined` (Zone B1 zero-network host daemon).

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    use std::path::PathBuf;
    use std::process::ExitCode;

    use owo_ctl::{PeerAuthPolicy, resolve_socket_path, validate_socket_path};
    use owo_engine_daemon::config::EngineConfig;
    use owo_engine_daemon::control::{DAEMON_VERSION, DaemonOptions, DaemonServer};
    use owo_engine_daemon::logging::{self, LogLevel};
    use owo_engine_daemon::mcp::McpPolicy;
    use owo_engine_daemon::paths::{
        default_config_path, default_mcp_policy_path, reject_traversal_or_control,
        resolve_direct_socket_path,
    };
    use serde_json::json;

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.first().map(String::as_str) == Some("cli") {
        return owo_engine_daemon::cli::run_cli_main(&raw_args[1..]);
    }

    let mut args = raw_args.into_iter();
    let mut config_path: Option<PathBuf> = None;
    let mut mcp_policy_path: Option<PathBuf> = None;
    let mut socket_override: Option<PathBuf> = None;
    let mut owod_override: Option<PathBuf> = None;
    let mut standalone = false;
    let mut validate_only = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => match args.next() {
                Some(val) => config_path = Some(PathBuf::from(val)),
                None => {
                    eprintln!("error: --config requires a path argument");
                    return ExitCode::from(2);
                }
            },
            "--mcp-policy" => match args.next() {
                Some(val) => mcp_policy_path = Some(PathBuf::from(val)),
                None => {
                    eprintln!("error: --mcp-policy requires a path argument");
                    return ExitCode::from(2);
                }
            },
            "--socket" => match args.next() {
                Some(val) => socket_override = Some(PathBuf::from(val)),
                None => {
                    eprintln!("error: --socket requires a path argument");
                    return ExitCode::from(2);
                }
            },
            "--owod-socket" => match args.next() {
                Some(val) => owod_override = Some(PathBuf::from(val)),
                None => {
                    eprintln!("error: --owod-socket requires a path argument");
                    return ExitCode::from(2);
                }
            },
            "--standalone" => standalone = true,
            "--validate-config" => validate_only = true,
            "--version" => {
                println!(
                    "owo-engined {DAEMON_VERSION} (owo-ctl {})",
                    owo_ctl::PROTOCOL_VERSION_STR
                );
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!(
                    "owo-engined {DAEMON_VERSION} (Zone B1 zero-network host daemon)\n\
                     Usage: owo-engined [--config <path>] [--mcp-policy <path>] [--socket <path>] [--owod-socket <path>] [--standalone] [--validate-config] [--version]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("error: unknown argument `{other}`");
                return ExitCode::from(2);
            }
        }
    }

    let cfg_path = match config_path {
        Some(p) => {
            if let Err(err) = reject_traversal_or_control(&p) {
                eprintln!("error [{}]: {err}", err.code());
                return ExitCode::FAILURE;
            }
            p
        }
        None => match default_config_path(None) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    let config = if validate_only {
        EngineConfig::load_from_file(&cfg_path)
    } else {
        EngineConfig::load_or_default(&cfg_path)
    };

    let config = match config {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error [{}]: {err}", err.code());
            return ExitCode::FAILURE;
        }
    };

    if validate_only {
        match serde_json::to_string_pretty(&config) {
            Ok(json) => {
                println!("{json}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("error: failed to serialize config: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let control_socket_path = match socket_override {
        Some(p) => {
            if let Err(err) = validate_socket_path(&p) {
                eprintln!("error [{}]: {err}", err.error_code().as_str());
                return ExitCode::FAILURE;
            }
            p
        }
        None => match resolve_direct_socket_path(&config, None) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("error [{}]: {err}", err.code());
                return ExitCode::FAILURE;
            }
        },
    };

    let runtime_dir = match control_socket_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => {
            eprintln!("error: control socket path must have a non-empty parent directory");
            return ExitCode::FAILURE;
        }
    };

    let owod_socket_path = if standalone {
        None
    } else if let Some(p) = owod_override {
        if let Err(err) = validate_socket_path(&p) {
            eprintln!("error [{}]: {err}", err.error_code().as_str());
            return ExitCode::FAILURE;
        }
        Some(p)
    } else {
        resolve_socket_path().ok()
    };

    let mcp_policy = match mcp_policy_path {
        Some(p) => {
            // Explicit --mcp-policy <path> fails closed if missing, malformed, or insecure.
            match McpPolicy::load_from_file(&p) {
                Ok(pol) => pol,
                Err(err) => {
                    eprintln!("error [{}]: failed to load mcp-policy.toml", err.code());
                    return ExitCode::FAILURE;
                }
            }
        }
        None => {
            let default_path = match default_mcp_policy_path(None) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!(
                        "error [{}]: failed to resolve mcp-policy.toml path",
                        err.code()
                    );
                    return ExitCode::FAILURE;
                }
            };
            match McpPolicy::load_or_default(&default_path) {
                Ok(pol) => pol,
                Err(err) => {
                    eprintln!("error [{}]: failed to load mcp-policy.toml", err.code());
                    return ExitCode::FAILURE;
                }
            }
        }
    };

    let _ = logging::init_global_engine_logger(None, None);

    let options = DaemonOptions {
        config,
        mcp_policy,
        runtime_dir,
        control_socket_path,
        owod_socket_path,
        peer_policy: PeerAuthPolicy::default(),
    };

    let server = match DaemonServer::bind(options) {
        Ok(s) => s,
        Err(err) => {
            logging::log_event(
                LogLevel::Error,
                "engine::main",
                "daemon.bind_failed",
                logging::fields(&[
                    ("code", json!(err.code())),
                    ("error", json!(err.to_string())),
                ]),
            );
            eprintln!("error [{}]: {err}", err.code());
            return ExitCode::FAILURE;
        }
    };
    server.state().set_config_path(cfg_path);

    if let Err(err) = server.run() {
        logging::log_event(
            LogLevel::Error,
            "engine::main",
            "daemon.run_failed",
            logging::fields(&[
                ("code", json!(err.code())),
                ("error", json!(err.to_string())),
            ]),
        );
        eprintln!("error [{}]: {err}", err.code());
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(not(unix))]
fn main() {}
