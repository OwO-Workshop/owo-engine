//! 1:1 `bin/owo engine <group> <verb>` CLI parser, help generator, and `control.sock` invoker.
//!
//! Derives every command name, flag, type, and schema directly from [`ENGINE_TOOL_SPECS`] so
//! `bin/owo engine <action>` and `owo_engine_*` MCP tools share a single source of truth.

use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::{Map, Value, json};

use crate::abilities::{
    ArgType, EngineToolSpec, engine_tool_specs, find_tool_by_cli, validate_tool_arguments,
};
use crate::config::EngineConfig;
use crate::mcp::{build_invoke_params, call_socket_method};
use crate::paths::resolve_direct_socket_path;

/// Parsed CLI invocation ready to send over `control.sock` as `command.invoke`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCliInvocation {
    pub spec: &'static EngineToolSpec,
    pub arguments: Map<String, Value>,
    pub approval_token: Option<String>,
    pub socket_override: Option<PathBuf>,
}

/// Result of parsing `bin/owo engine ...` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliParseOutcome {
    Help(String),
    Invoke(ParsedCliInvocation),
}

/// Parses `argv` (after `bin/owo` or `owo-engined cli`), expecting `engine <group> [verb] [flags...]`.
pub fn parse_cli_args(args: &[String]) -> Result<CliParseOutcome, String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        return Ok(CliParseOutcome::Help(render_engine_help()));
    }
    if args[0] != "engine" {
        return Err(format!(
            "unsupported service `{}` (expected `engine`)",
            args[0]
        ));
    }

    let rest = &args[1..];
    if rest.is_empty() || matches!(rest[0].as_str(), "-h" | "--help") {
        return Ok(CliParseOutcome::Help(render_engine_help()));
    }

    let group = rest[0].as_str();
    let (spec, flag_tokens) = if let Some(s) = find_tool_by_cli(group, None) {
        (s, &rest[1..])
    } else if rest.len() >= 2 && !rest[1].starts_with('-') {
        let verb = rest[1].as_str();
        let Some(s) = find_tool_by_cli(group, Some(verb)) else {
            return Err(format!("unknown engine action `engine {group} {verb}`"));
        };
        (s, &rest[2..])
    } else if rest.len() == 2 && matches!(rest[1].as_str(), "-h" | "--help") {
        if engine_tool_specs().iter().any(|s| s.cli_group == group) {
            return Ok(CliParseOutcome::Help(render_group_help(group)));
        }
        return Err(format!(
            "unknown engine group `engine {group}` (run `owo engine --help`)"
        ));
    } else {
        return Err(format!(
            "unknown or incomplete engine action `engine {group}` (run `owo engine --help`)"
        ));
    };

    let mut arguments = Map::new();
    let mut approval_token: Option<String> = None;
    let mut socket_override: Option<PathBuf> = None;

    let mut idx = 0usize;
    while idx < flag_tokens.len() {
        let token = flag_tokens[idx].as_str();
        if matches!(token, "-h" | "--help") {
            return Ok(CliParseOutcome::Help(render_tool_help(spec)));
        }
        if !token.starts_with("--") {
            return Err(format!("unexpected positional argument `{token}`"));
        }
        let trimmed = &token[2..];
        let (flag_name, inline_val) = match trimmed.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (trimmed, None),
        };

        let next_val =
            |flag: &str, inline: Option<&str>, i: &mut usize| -> Result<String, String> {
                if let Some(v) = inline {
                    return Ok(v.to_owned());
                }
                *i += 1;
                flag_tokens
                    .get(*i)
                    .cloned()
                    .ok_or_else(|| format!("flag `--{flag}` requires a value"))
            };

        match flag_name {
            "socket" => {
                let val = next_val("socket", inline_val, &mut idx)?;
                socket_override = Some(PathBuf::from(val));
            }
            "approval-token" => {
                let val = next_val("approval-token", inline_val, &mut idx)?;
                approval_token = Some(val);
            }
            "json" => {
                let raw = next_val("json", inline_val, &mut idx)?;
                let parsed: Value = serde_json::from_str(&raw)
                    .map_err(|err| format!("invalid --json payload: {err}"))?;
                let Some(obj) = parsed.as_object() else {
                    return Err("--json payload must be a JSON object".into());
                };
                for (k, v) in obj {
                    arguments.insert(k.clone(), v.clone());
                }
            }
            other => {
                let Some(arg_spec) = spec.args.iter().find(|a| a.cli_flag == other) else {
                    return Err(format!(
                        "unknown flag `--{other}` for `owo engine {} {}`",
                        spec.cli_group, spec.cli_verb
                    ));
                };
                let parsed_val = match arg_spec.arg_type {
                    ArgType::Bool => {
                        if let Some(v) = inline_val {
                            parse_bool(v, other)?
                        } else if let Some(peek) = flag_tokens.get(idx + 1)
                            && matches!(peek.as_str(), "true" | "false")
                        {
                            idx += 1;
                            parse_bool(peek, other)?
                        } else {
                            Value::Bool(true)
                        }
                    }
                    ArgType::String { .. } => {
                        let raw = next_val(other, inline_val, &mut idx)?;
                        Value::String(raw)
                    }
                    ArgType::Uint { .. } => {
                        let raw = next_val(other, inline_val, &mut idx)?;
                        let n = raw.parse::<u64>().map_err(|_| {
                            format!("flag `--{other}` expects unsigned integer, got `{raw}`")
                        })?;
                        Value::from(n)
                    }
                    ArgType::Int { .. } => {
                        let raw = next_val(other, inline_val, &mut idx)?;
                        let n = raw.parse::<i64>().map_err(|_| {
                            format!("flag `--{other}` expects signed integer, got `{raw}`")
                        })?;
                        Value::from(n)
                    }
                    ArgType::JsonObject => {
                        let raw = next_val(other, inline_val, &mut idx)?;
                        let val: Value = serde_json::from_str(&raw)
                            .map_err(|err| format!("flag `--{other}` invalid JSON: {err}"))?;
                        if !val.is_object() {
                            return Err(format!("flag `--{other}` must be a JSON object"));
                        }
                        val
                    }
                };
                arguments.insert(arg_spec.key.to_owned(), parsed_val);
            }
        }
        idx += 1;
    }

    // Validate types/bounds/unknown fields; defer required-field errors on Tier-3 without token
    // so the daemon can stage a Pillar 5 Micro-Approval Card and return ApprovalRequired.
    let check_required = !spec.requires_approval || approval_token.is_some();
    validate_tool_arguments(spec, &arguments, check_required)?;

    Ok(CliParseOutcome::Invoke(ParsedCliInvocation {
        spec,
        arguments,
        approval_token,
        socket_override,
    }))
}

fn parse_bool(raw: &str, flag: &str) -> Result<Value, String> {
    match raw {
        "true" => Ok(Value::Bool(true)),
        "false" => Ok(Value::Bool(false)),
        _ => Err(format!(
            "flag `--{flag}` expects boolean (`true` or `false`), got `{raw}`"
        )),
    }
}

/// Renders top-level `owo engine --help` output from [`ENGINE_TOOL_SPECS`].
#[must_use]
pub fn render_engine_help() -> String {
    let mut lines = vec![
        "Usage: owo engine <action> [OPTIONS]".to_owned(),
        String::new(),
        "Actions (1:1 parity with owo_engine_* MCP tools):".to_owned(),
    ];
    for spec in engine_tool_specs() {
        let action = if spec.cli_verb.is_empty() {
            spec.cli_group.to_owned()
        } else {
            format!("{} {}", spec.cli_group, spec.cli_verb)
        };
        lines.push(format!("  {action:<22} {}", spec.description));
    }
    lines.push(String::new());
    lines.push(
        "Global options: --socket <path>  --approval-token <apr_...>  --json <obj>".to_owned(),
    );
    lines.join("\n")
}

fn render_group_help(group: &str) -> String {
    let mut lines = vec![format!("Usage: owo engine {group} <verb> [OPTIONS]")];
    for spec in engine_tool_specs().iter().filter(|s| s.cli_group == group) {
        lines.push(format!("  {:<16} {}", spec.cli_verb, spec.description));
    }
    lines.join("\n")
}

/// Renders action-level `owo engine <group> <verb> --help` output.
#[must_use]
pub fn render_tool_help(spec: &EngineToolSpec) -> String {
    let action = if spec.cli_verb.is_empty() {
        spec.cli_group.to_owned()
    } else {
        format!("{} {}", spec.cli_group, spec.cli_verb)
    };
    let mut lines = vec![
        format!("Usage: owo engine {action} [OPTIONS]"),
        format!("MCP tool: {} ({})", spec.mcp_name, spec.command),
        spec.description.to_owned(),
    ];
    if !spec.args.is_empty() {
        lines.push(String::new());
        lines.push("Options:".to_owned());
        for arg in spec.args {
            let req = if arg.required { " (required)" } else { "" };
            lines.push(format!(
                "  --{:<20} {}{}",
                arg.cli_flag, arg.description, req
            ));
        }
    }
    lines.join("\n")
}

/// Executes `bin/owo engine ...` against `control.sock`, printing canonical JSON to stdout.
pub fn run_cli_main(args: &[String]) -> ExitCode {
    let parsed = match parse_cli_args(args) {
        Ok(CliParseOutcome::Help(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Ok(CliParseOutcome::Invoke(inv)) => inv,
        Err(msg) => {
            eprintln!("{}", json!({ "code": "INVALID_PARAMS", "message": msg }));
            return ExitCode::from(2);
        }
    };

    let socket_path = match parsed.socket_override {
        Some(p) => p,
        None => match std::env::var_os("OWO_ENGINE_SOCKET") {
            Some(env_sock) if !env_sock.is_empty() => PathBuf::from(env_sock),
            _ => match resolve_direct_socket_path(&EngineConfig::default(), None) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!(
                        "{}",
                        json!({ "code": err.code(), "message": err.to_string() })
                    );
                    return ExitCode::FAILURE;
                }
            },
        },
    };

    let params = build_invoke_params(parsed.spec.command, parsed.arguments, parsed.approval_token);
    match call_socket_method(&socket_path, "command.invoke", params) {
        Ok(result) => match serde_json::to_string_pretty(&result) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!(
                    "{}",
                    json!({ "code": "INTERNAL_ERROR", "message": err.to_string() })
                );
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            let err_json = serde_json::to_string(&err).unwrap_or_else(|_| {
                format!(
                    r#"{{"code":"{}","message":"{}"}}"#,
                    err.code.as_str(),
                    err.message
                )
            });
            eprintln!("{err_json}");
            ExitCode::FAILURE
        }
    }
}
