//! Dual-WASM boot loader constants and backend selection (`RNDR-07`).
//!
//! Shipped web builds contain only the thin JS browser host shim (`loader.js`)
//! to feature-detect `navigator.gpu`, load `game_webgpu.wasm` (primary, `<= 350 KB`
//! Brotli) or `game_webgl.wasm` (fallback), and instantiate WASM directly (zero game/physics logic).

/// Thin ES module browser host shim for dual-WASM WebGPU/WebGL2 dispatch.
pub const BOOT_LOADER_JS: &str = include_str!("../web/loader.js");

/// Minimal strict-CSP external module entry (`boot.js`) that invokes `loader.js`.
pub const BOOT_JS: &str = include_str!("../web/boot.js");

/// Minimal strict-CSP dark full-viewport stylesheet (`shell.css`).
pub const SHELL_CSS: &str = include_str!("../web/shell.css");

/// Minimal static HTML shell for shipped `dist/index.html`.
pub const INDEX_HTML: &str = include_str!("../web/index.html");

/// Primary WebGPU-only shipped WASM artifact filename.
pub const WEBGPU_WASM_FILENAME: &str = "game_webgpu.wasm";

/// Fallback WebGL2 shipped WASM artifact filename.
pub const WEBGL_WASM_FILENAME: &str = "game_webgl.wasm";

/// Maximum permitted Brotli-compressed size of `game_webgpu.wasm` (`350 KB` ceiling).
pub const MAX_WEBGPU_BROTLI_BYTES: usize = 350_000;

/// Selected rendering backend for a dual-WASM web build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WasmBackendKind {
    /// Primary WebGPU backend (`game_webgpu.wasm`).
    WebGpu,
    /// Fallback WebGL2 backend (`game_webgl.wasm`).
    WebGl2,
}

impl WasmBackendKind {
    /// Canonical lowercase backend identifier passed from `loader.js`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebGpu => "webgpu",
            Self::WebGl2 => "webgl",
        }
    }

    /// Parse backend identifier passed by `loader.js`, defaulting fail-closed to WebGL2.
    pub fn from_label(label: &str) -> Self {
        match label {
            "webgpu" => Self::WebGpu,
            _ => Self::WebGl2,
        }
    }

    /// Artifact filename paired with this backend.
    pub const fn wasm_filename(self) -> &'static str {
        match self {
            Self::WebGpu => WEBGPU_WASM_FILENAME,
            Self::WebGl2 => WEBGL_WASM_FILENAME,
        }
    }
}

/// Select the dual-WASM target backend from `navigator.gpu` adapter availability.
pub const fn select_backend(has_webgpu_adapter: bool) -> WasmBackendKind {
    if has_webgpu_adapter {
        WasmBackendKind::WebGpu
    } else {
        WasmBackendKind::WebGl2
    }
}

/// Backend compiled into the current crate build (`WebGl2` when `--features webgl`).
pub const fn current_build_backend() -> WasmBackendKind {
    if cfg!(feature = "webgl") {
        WasmBackendKind::WebGl2
    } else {
        WasmBackendKind::WebGpu
    }
}
