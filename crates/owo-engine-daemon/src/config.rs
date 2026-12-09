//! Fail-closed `~/.config/owo/engine.toml` configuration model and validator
//! matching `.owo-spec/schemas/v1/engine.schema.json`.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::DaemonError;
use crate::limits::{MAX_CONFIG_BYTES, contains_secret_pattern};

/// Canonical default standalone control socket path (`engine.schema.json`).
pub const DEFAULT_CONTROL_SOCKET_PATH: &str =
    "~/Library/Application Support/owo/engine/control.sock";

/// Canonical default local telemetry JSONL path (`engine.schema.json`).
pub const DEFAULT_TELEMETRY_JSONL_PATH: &str =
    "~/Library/Application Support/owo/engine/telemetry.jsonl";

/// Validated `~/.config/owo/engine.toml` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    pub schema_version: u32,
    #[serde(default = "default_true")]
    pub local_only: bool,
    #[serde(default = "default_control_socket_path")]
    pub control_socket_path: String,
    #[serde(default)]
    pub sim: SimConfig,
    #[serde(default)]
    pub render: RenderConfig,
    #[serde(default)]
    pub blender: BlenderConfig,
    #[serde(default)]
    pub telemetry: TelemetryConfig,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            local_only: true,
            control_socket_path: default_control_socket_path(),
            sim: SimConfig::default(),
            render: RenderConfig::default(),
            blender: BlenderConfig::default(),
            telemetry: TelemetryConfig::default(),
        }
    }
}

/// Bounded deterministic fixed-point simulation and Rhai (`no_float`) caps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimConfig {
    #[serde(default = "default_tick_rate_hz")]
    pub tick_rate_hz: u32,
    #[serde(default = "default_max_entities")]
    pub max_entities: u32,
    #[serde(default = "default_snapshot_ring_len")]
    pub snapshot_ring_len: u32,
    #[serde(default = "default_rhai_max_operations")]
    pub rhai_max_operations: u32,
    #[serde(default = "default_rhai_max_call_depth")]
    pub rhai_max_call_depth: u32,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            tick_rate_hz: default_tick_rate_hz(),
            max_entities: default_max_entities(),
            snapshot_ring_len: default_snapshot_ring_len(),
            rhai_max_operations: default_rhai_max_operations(),
            rhai_max_call_depth: default_rhai_max_call_depth(),
        }
    }
}

/// Render-only PS1/N64 low-poly stylization and progressive `.lpak` streaming budgets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderConfig {
    #[serde(default = "default_target_fps")]
    pub target_fps: u32,
    #[serde(default = "default_internal_width")]
    pub internal_width: u32,
    #[serde(default = "default_internal_height")]
    pub internal_height: u32,
    #[serde(default = "default_max_visible_tris")]
    pub max_visible_tris: u32,
    #[serde(default = "default_true")]
    pub vertex_snap: bool,
    #[serde(default = "default_true")]
    pub bayer_dither: bool,
    #[serde(default = "default_stream_cache_mb")]
    pub stream_cache_mb: u32,
    #[serde(default = "default_frame_decode_budget_ms")]
    pub frame_decode_budget_ms: u32,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            target_fps: default_target_fps(),
            internal_width: default_internal_width(),
            internal_height: default_internal_height(),
            max_visible_tris: default_max_visible_tris(),
            vertex_snap: true,
            bayer_dither: true,
            stream_cache_mb: default_stream_cache_mb(),
            frame_decode_budget_ms: default_frame_decode_budget_ms(),
        }
    }
}

/// Optional local headless Blender 5.2.1 LTS Metal bridge configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlenderConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub metal_gpu: bool,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default = "default_blender_timeout_secs")]
    pub timeout_secs: u32,
}

impl Default for BlenderConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            metal_gpu: true,
            binary_path: None,
            timeout_secs: default_blender_timeout_secs(),
        }
    }
}

/// Opt-in local-only JSONL telemetry configuration (disabled by default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub local_only: bool,
    #[serde(default = "default_telemetry_jsonl_path")]
    pub jsonl_path: String,
    #[serde(default = "default_telemetry_max_file_mb")]
    pub max_file_mb: u32,
    #[serde(default = "default_telemetry_flush_interval_ms")]
    pub flush_interval_ms: u32,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            local_only: true,
            jsonl_path: default_telemetry_jsonl_path(),
            max_file_mb: default_telemetry_max_file_mb(),
            flush_interval_ms: default_telemetry_flush_interval_ms(),
        }
    }
}

const fn default_true() -> bool {
    true
}
fn default_control_socket_path() -> String {
    DEFAULT_CONTROL_SOCKET_PATH.to_owned()
}
const fn default_tick_rate_hz() -> u32 {
    60
}
const fn default_max_entities() -> u32 {
    4096
}
const fn default_snapshot_ring_len() -> u32 {
    300
}
const fn default_rhai_max_operations() -> u32 {
    50_000
}
const fn default_rhai_max_call_depth() -> u32 {
    16
}
const fn default_target_fps() -> u32 {
    120
}
const fn default_internal_width() -> u32 {
    640
}
const fn default_internal_height() -> u32 {
    360
}
const fn default_max_visible_tris() -> u32 {
    30_000
}
const fn default_stream_cache_mb() -> u32 {
    128
}
const fn default_frame_decode_budget_ms() -> u32 {
    2
}
const fn default_blender_timeout_secs() -> u32 {
    120
}
fn default_telemetry_jsonl_path() -> String {
    DEFAULT_TELEMETRY_JSONL_PATH.to_owned()
}
const fn default_telemetry_max_file_mb() -> u32 {
    32
}
const fn default_telemetry_flush_interval_ms() -> u32 {
    1000
}

fn check_range(field: &str, val: u32, min: u32, max: u32) -> Result<(), DaemonError> {
    if val < min || val > max {
        return Err(DaemonError::ConfigValidation {
            field: field.to_owned(),
            reason: format!("value {val} out of allowed range {min}..={max}"),
        });
    }
    Ok(())
}

/// Validates a path string against the exact `engine.schema.json` constraints:
/// - `2..=512` chars
/// - starts with `~/` or `/`
/// - zero NUL or ASCII control chars (`0x00..=0x1f`, `0x7f`)
/// - last char is not control, space (`0x20`), or `/`
/// - zero `..` path segments (`(^|/)\\.\\.(/|$)`) and zero `//`
pub fn validate_config_path(raw: &str, field: &str) -> Result<(), DaemonError> {
    let char_len = raw.chars().count();
    if !(2..=512).contains(&char_len) {
        return Err(DaemonError::InvalidPath {
            path: raw.to_owned(),
            reason: format!("{field}: path length {char_len} out of range 2..=512"),
        });
    }
    if !(raw.starts_with("~/") || raw.starts_with('/')) {
        return Err(DaemonError::InvalidPath {
            path: raw.to_owned(),
            reason: format!("{field}: path must be absolute ('/') or home-relative ('~/')"),
        });
    }
    if raw.bytes().any(|b| b <= 0x1f || b == 0x7f) {
        return Err(DaemonError::InvalidPath {
            path: raw.to_owned(),
            reason: format!("{field}: path contains NUL or control characters"),
        });
    }
    if let Some(&last) = raw.as_bytes().last()
        && (last <= 0x20 || last == 0x7f || last == b'/')
    {
        return Err(DaemonError::InvalidPath {
            path: raw.to_owned(),
            reason: format!("{field}: path must not end with whitespace, control char, or '/'"),
        });
    }
    if raw.contains("//") {
        return Err(DaemonError::InvalidPath {
            path: raw.to_owned(),
            reason: format!("{field}: path must not contain '//'"),
        });
    }
    if raw.split('/').any(|seg| seg == "..") {
        return Err(DaemonError::InvalidPath {
            path: raw.to_owned(),
            reason: format!("{field}: path must not contain '..' traversal"),
        });
    }
    Ok(())
}

impl EngineConfig {
    /// Parses and validates `engine.toml` text fail-closed.
    pub fn parse_toml(raw: &str) -> Result<Self, DaemonError> {
        if contains_secret_pattern(raw) {
            return Err(DaemonError::SecretRejected("engine.toml".into()));
        }
        let cfg: Self = toml::from_str(raw)
            .map_err(|err| DaemonError::ConfigParse(format!("invalid engine.toml: {err}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates all schema constraints and Zone B1 invariants fail-closed.
    pub fn validate(&self) -> Result<(), DaemonError> {
        if self.schema_version != 1 {
            return Err(DaemonError::ConfigValidation {
                field: "schema_version".into(),
                reason: format!("must be 1, got {}", self.schema_version),
            });
        }
        if !self.local_only {
            return Err(DaemonError::ZoneB1Violation(
                "local_only must be true (Zone B1 zero-network invariant)".into(),
            ));
        }
        if !self.telemetry.local_only {
            return Err(DaemonError::ZoneB1Violation(
                "telemetry.local_only must be true (Zone B1 zero-network invariant)".into(),
            ));
        }

        validate_config_path(&self.control_socket_path, "control_socket_path")?;
        validate_config_path(&self.telemetry.jsonl_path, "telemetry.jsonl_path")?;
        if let Some(ref binary_path) = self.blender.binary_path {
            validate_config_path(binary_path, "blender.binary_path")?;
        }

        check_range("sim.tick_rate_hz", self.sim.tick_rate_hz, 15, 240)?;
        check_range("sim.max_entities", self.sim.max_entities, 64, 65_536)?;
        check_range(
            "sim.snapshot_ring_len",
            self.sim.snapshot_ring_len,
            1,
            3_600,
        )?;
        check_range(
            "sim.rhai_max_operations",
            self.sim.rhai_max_operations,
            1_000,
            1_000_000,
        )?;
        check_range(
            "sim.rhai_max_call_depth",
            self.sim.rhai_max_call_depth,
            4,
            64,
        )?;

        check_range("render.target_fps", self.render.target_fps, 30, 240)?;
        check_range(
            "render.internal_width",
            self.render.internal_width,
            160,
            1_920,
        )?;
        check_range(
            "render.internal_height",
            self.render.internal_height,
            120,
            1_080,
        )?;
        check_range(
            "render.max_visible_tris",
            self.render.max_visible_tris,
            1_000,
            60_000,
        )?;
        check_range(
            "render.stream_cache_mb",
            self.render.stream_cache_mb,
            16,
            512,
        )?;
        check_range(
            "render.frame_decode_budget_ms",
            self.render.frame_decode_budget_ms,
            1,
            8,
        )?;

        check_range("blender.timeout_secs", self.blender.timeout_secs, 5, 600)?;
        check_range("telemetry.max_file_mb", self.telemetry.max_file_mb, 1, 256)?;
        check_range(
            "telemetry.flush_interval_ms",
            self.telemetry.flush_interval_ms,
            100,
            60_000,
        )?;

        Ok(())
    }

    /// Loads and validates `engine.toml` from disk, rejecting symlinks, non-`0600` files,
    /// TOCTOU inode swaps, and oversized files (`> 256 KiB`).
    pub fn load_from_file(path: &Path) -> Result<Self, DaemonError> {
        let lstat = fs::symlink_metadata(path)
            .map_err(|err| DaemonError::io(format!("lstat {}", path.display()), err))?;
        if lstat.file_type().is_symlink() {
            return Err(DaemonError::SymlinkRefused(path.to_path_buf()));
        }
        if !lstat.is_file() {
            return Err(DaemonError::InvalidPath {
                path: path.display().to_string(),
                reason: "config path is not a regular file".into(),
            });
        }

        let file = File::open(path)
            .map_err(|err| DaemonError::io(format!("open {}", path.display()), err))?;
        let fstat = file
            .metadata()
            .map_err(|err| DaemonError::io(format!("fstat {}", path.display()), err))?;
        if !fstat.is_file() {
            return Err(DaemonError::InvalidPath {
                path: path.display().to_string(),
                reason: "opened config target is not a regular file".into(),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if fstat.dev() != lstat.dev() || fstat.ino() != lstat.ino() {
                return Err(DaemonError::SymlinkRefused(path.to_path_buf()));
            }
            let mode = fstat.mode() & 0o7777;
            if mode & 0o077 != 0 {
                return Err(DaemonError::InsecurePermissions {
                    path: path.to_path_buf(),
                    mode,
                    reason: "engine.toml exposes group or world permission bits (must be 0600)"
                        .into(),
                });
            }
        }

        let mut buf = Vec::new();
        file.take((MAX_CONFIG_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|err| DaemonError::io(format!("read {}", path.display()), err))?;
        if buf.len() > MAX_CONFIG_BYTES {
            return Err(DaemonError::LimitExceeded {
                limit: "engine_toml_bytes",
                actual: buf.len(),
                max: MAX_CONFIG_BYTES,
            });
        }
        let raw = String::from_utf8(buf).map_err(|err| {
            DaemonError::ConfigParse(format!("engine.toml is not valid UTF-8: {err}"))
        })?;
        Self::parse_toml(&raw)
    }

    /// Loads `engine.toml` if present, or returns validated defaults when the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, DaemonError> {
        match fs::symlink_metadata(path) {
            Ok(_) => Self::load_from_file(path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(DaemonError::io(format!("lstat {}", path.display()), err)),
        }
    }
}
