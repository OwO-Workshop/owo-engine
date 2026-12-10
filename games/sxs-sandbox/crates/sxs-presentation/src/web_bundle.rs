//! Static web-only dual-WASM bundle assembler and fail-closed validator (`GAME-05`).
//!
//! Enforces OwO Engine's hard web-shipping constraints:
//! - Dual-WASM artifacts (`game_webgpu.wasm` + `game_webgl.wasm`) with valid `\0asm` magic.
//! - Progressive `.lpak` streaming packs (`core.lpak` + 4 `chunk_<64-hex>.lpak` biome packs).
//! - Thin `loader.js` browser host shim ONLY (`<= 16384` bytes, zero JS game/physics/replay logic).
//! - Zero native executables (rejects Mach-O, ELF, PE, `.dmg`, `.exe`, `.app`, `.dylib`, `.so`).

#![cfg(not(target_arch = "wasm32"))]

use core::fmt;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

use owo_engine_asset::BakeBudgets;
use owo_engine_web::{
    BOOT_JS, BOOT_LOADER_JS, INDEX_HTML, SHELL_CSS, WEBGL_WASM_FILENAME, WEBGPU_WASM_FILENAME,
};
use sxs_sandbox::BIOME_COUNT;

use crate::biome_baker::bake_four_biome_sandbox;

/// WebAssembly binary magic header (`\0asm`).
pub const WASM_MAGIC: [u8; 4] = [0x00, 0x61, 0x73, 0x6D];

/// Hard ceiling on the shipped `loader.js` browser host shim (zero JS game/physics/replay logic).
pub const MAX_LOADER_JS_BYTES: usize = 16_384;

/// Static manifest filename written into `dist/`.
pub const BUNDLE_MANIFEST_FILENAME: &str = "bundle-manifest.json";

/// Static HTML shell filename written into `dist/`.
pub const INDEX_HTML_FILENAME: &str = "index.html";

/// Strict-CSP stylesheet filename written into `dist/`.
pub const SHELL_CSS_FILENAME: &str = "shell.css";

/// Strict-CSP external boot entry filename written into `dist/`.
pub const BOOT_JS_FILENAME: &str = "boot.js";

/// Minimal JS boot shim filename written into `dist/`.
pub const LOADER_JS_FILENAME: &str = "loader.js";

/// Core `.lpak` filename written into `dist/`.
pub const CORE_LPAK_FILENAME: &str = "core.lpak";

/// Errors returned while assembling or validating a static web-only `dist/` bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebBundleError {
    /// I/O error reading or writing `dist/`.
    Io(String),
    /// Biome `.lpak` baking failed.
    Bake(String),
    /// Missing required artifact in `dist/`.
    MissingFile(String),
    /// Artifact failed WebAssembly `\0asm` magic validation.
    InvalidWasmMagic(String),
    /// `loader.js` exceeded [`MAX_LOADER_JS_BYTES`] or drifted from [`BOOT_LOADER_JS`].
    InvalidLoaderShim(String),
    /// Prohibited file found in `dist/` (extra JS file, native binary, or unexpected entry).
    ProhibitedArtifact(String),
    /// Expected exactly 4 progressive `chunk_<64-hex>.lpak` biome chunks.
    InvalidChunkCount { found: usize, expected: usize },
}

impl fmt::Display for WebBundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "web bundle I/O error: {e}"),
            Self::Bake(e) => write!(f, "web bundle bake error: {e}"),
            Self::MissingFile(name) => write!(f, "web bundle missing required file: {name}"),
            Self::InvalidWasmMagic(name) => {
                write!(f, "web bundle artifact {name} lacks valid \\0asm magic")
            }
            Self::InvalidLoaderShim(msg) => write!(f, "web bundle invalid loader.js shim: {msg}"),
            Self::ProhibitedArtifact(name) => {
                write!(f, "web bundle contains prohibited artifact: {name}")
            }
            Self::InvalidChunkCount { found, expected } => {
                write!(
                    f,
                    "web bundle chunk count mismatch: found {found}, expected {expected}"
                )
            }
        }
    }
}

impl core::error::Error for WebBundleError {}

/// One progressive `.lpak` biome chunk entry in [`StaticWebBundleManifest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleChunkEntry {
    pub biome_slug: String,
    pub filename: String,
    pub bytes: usize,
}

/// Deterministic manifest describing a verified static web-only dual-WASM `dist/` bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticWebBundleManifest {
    pub schema_version: u32,
    pub game_id: String,
    pub target: String,
    pub web_only: bool,
    pub index_html_bytes: usize,
    pub loader_js_bytes: usize,
    pub webgpu_wasm_bytes: usize,
    pub webgl_wasm_bytes: usize,
    pub core_pack_bytes: usize,
    pub chunks: Vec<BundleChunkEntry>,
}

impl StaticWebBundleManifest {
    /// Serialize this manifest into deterministic pretty-printed JSON.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n");
        out.push_str(&format!("  \"schema_version\": {},\n", self.schema_version));
        out.push_str(&format!("  \"game_id\": \"{}\",\n", self.game_id));
        out.push_str(&format!("  \"target\": \"{}\",\n", self.target));
        out.push_str(&format!("  \"web_only\": {},\n", self.web_only));
        out.push_str("  \"js_boot_shim_only\": true,\n");
        out.push_str(&format!(
            "  \"index_html\": {{ \"file\": \"{INDEX_HTML_FILENAME}\", \"bytes\": {} }},\n",
            self.index_html_bytes
        ));
        out.push_str(&format!(
            "  \"loader_js\": {{ \"file\": \"{LOADER_JS_FILENAME}\", \"bytes\": {} }},\n",
            self.loader_js_bytes
        ));
        out.push_str(&format!(
            "  \"webgpu_wasm\": {{ \"file\": \"{WEBGPU_WASM_FILENAME}\", \"bytes\": {} }},\n",
            self.webgpu_wasm_bytes
        ));
        out.push_str(&format!(
            "  \"webgl_wasm\": {{ \"file\": \"{WEBGL_WASM_FILENAME}\", \"bytes\": {} }},\n",
            self.webgl_wasm_bytes
        ));
        out.push_str(&format!(
            "  \"core_pack\": {{ \"file\": \"{CORE_LPAK_FILENAME}\", \"bytes\": {} }},\n",
            self.core_pack_bytes
        ));
        out.push_str("  \"progressive_chunks\": [\n");
        for (idx, chunk) in self.chunks.iter().enumerate() {
            let comma = if idx + 1 < self.chunks.len() { "," } else { "" };
            out.push_str(&format!(
                "    {{ \"biome\": \"{}\", \"file\": \"{}\", \"bytes\": {} }}{comma}\n",
                chunk.biome_slug, chunk.filename, chunk.bytes
            ));
        }
        out.push_str("  ]\n");
        out.push_str("}\n");
        out
    }
}

/// Assemble a complete static web-only dual-WASM `dist/` bundle in `out_dir`, bake all 4
/// progressive biome `.lpak` chunks, write `bundle-manifest.json`, and run fail-closed
/// [`validate_static_web_dist`] before returning.
pub fn assemble_static_web_dist(
    out_dir: &Path,
    webgpu_wasm_bytes: &[u8],
    webgl_wasm_bytes: &[u8],
) -> Result<StaticWebBundleManifest, WebBundleError> {
    guard_safe_dist_dir(out_dir)?;
    validate_wasm_bytes(WEBGPU_WASM_FILENAME, webgpu_wasm_bytes)?;
    validate_wasm_bytes(WEBGL_WASM_FILENAME, webgl_wasm_bytes)?;
    validate_loader_shim_str(BOOT_LOADER_JS)?;

    let baked = bake_four_biome_sandbox(&BakeBudgets::default())
        .map_err(|e| WebBundleError::Bake(e.to_string()))?;

    fs::create_dir_all(out_dir).map_err(|e| WebBundleError::Io(e.to_string()))?;
    guard_safe_dist_dir(out_dir)?;

    write_file(out_dir, INDEX_HTML_FILENAME, INDEX_HTML.as_bytes())?;
    write_file(out_dir, SHELL_CSS_FILENAME, SHELL_CSS.as_bytes())?;
    write_file(out_dir, BOOT_JS_FILENAME, BOOT_JS.as_bytes())?;
    write_file(out_dir, LOADER_JS_FILENAME, BOOT_LOADER_JS.as_bytes())?;
    write_file(out_dir, WEBGPU_WASM_FILENAME, webgpu_wasm_bytes)?;
    write_file(out_dir, WEBGL_WASM_FILENAME, webgl_wasm_bytes)?;
    write_file(out_dir, CORE_LPAK_FILENAME, &baked.bake.core_bytes)?;

    let mut chunk_entries = Vec::with_capacity(BIOME_COUNT);
    for (biome, chunk_id) in baked.biome_chunks.entries() {
        let filename = chunk_id.filename();
        if !is_valid_chunk_filename(&filename) {
            return Err(WebBundleError::ProhibitedArtifact(filename));
        }
        let baked_chunk = baked
            .bake
            .chunks
            .get(biome.slug())
            .ok_or_else(|| WebBundleError::MissingFile(filename.clone()))?;
        write_file(out_dir, &filename, &baked_chunk.bytes)?;
        chunk_entries.push(BundleChunkEntry {
            biome_slug: biome.slug().to_owned(),
            filename,
            bytes: baked_chunk.bytes.len(),
        });
    }

    let manifest = StaticWebBundleManifest {
        schema_version: 1,
        game_id: "sxs-sandbox".to_owned(),
        target: "wasm32-unknown-unknown".to_owned(),
        web_only: true,
        index_html_bytes: INDEX_HTML.len(),
        loader_js_bytes: BOOT_LOADER_JS.len(),
        webgpu_wasm_bytes: webgpu_wasm_bytes.len(),
        webgl_wasm_bytes: webgl_wasm_bytes.len(),
        core_pack_bytes: baked.bake.core_bytes.len(),
        chunks: chunk_entries,
    };

    write_file(
        out_dir,
        BUNDLE_MANIFEST_FILENAME,
        manifest.to_json().as_bytes(),
    )?;

    let _ = validate_static_web_dist(out_dir)?;
    Ok(manifest)
}

/// Fail-closed audit of an assembled static web-only `dist/` directory.
///
/// Rejects:
/// - Missing `index.html`, `loader.js`, `game_webgpu.wasm`, `game_webgl.wasm`, `core.lpak`,
///   `bundle-manifest.json`, or any of the 4 `chunk_<64-hex>.lpak` packs.
/// - Any extra `.js` / `.mjs` / `.cjs` file (Hard Web-Ship Constraint: minimal JS shim only).
/// - Any native executable (Mach-O, ELF, PE, `.exe`, `.dmg`, `.app`, `.dylib`, `.so`) or
///   unexpected file/subdirectory.
pub fn validate_static_web_dist(
    dist_dir: &Path,
) -> Result<StaticWebBundleManifest, WebBundleError> {
    guard_safe_dist_dir(dist_dir)?;
    let entries = fs::read_dir(dist_dir).map_err(|e| WebBundleError::Io(e.to_string()))?;

    let mut seen = BTreeSet::new();
    let mut chunk_files = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|e| WebBundleError::Io(e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta =
            fs::symlink_metadata(entry.path()).map_err(|e| WebBundleError::Io(e.to_string()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(WebBundleError::ProhibitedArtifact(format!(
                "non-regular or symlink entry in dist/: {name}"
            )));
        }

        let is_known_root = matches!(
            name.as_str(),
            INDEX_HTML_FILENAME
                | SHELL_CSS_FILENAME
                | BOOT_JS_FILENAME
                | LOADER_JS_FILENAME
                | WEBGPU_WASM_FILENAME
                | WEBGL_WASM_FILENAME
                | CORE_LPAK_FILENAME
                | BUNDLE_MANIFEST_FILENAME
        );

        if is_known_root {
            seen.insert(name);
        } else if is_valid_chunk_filename(&name) {
            let bytes = fs::read(entry.path()).map_err(|e| WebBundleError::Io(e.to_string()))?;
            if bytes.is_empty() || is_native_binary_header(&bytes) {
                return Err(WebBundleError::ProhibitedArtifact(name));
            }
            chunk_files.push((name, bytes.len()));
        } else {
            return Err(WebBundleError::ProhibitedArtifact(name));
        }
    }

    for required in [
        INDEX_HTML_FILENAME,
        SHELL_CSS_FILENAME,
        BOOT_JS_FILENAME,
        LOADER_JS_FILENAME,
        WEBGPU_WASM_FILENAME,
        WEBGL_WASM_FILENAME,
        CORE_LPAK_FILENAME,
        BUNDLE_MANIFEST_FILENAME,
    ] {
        if !seen.contains(required) {
            return Err(WebBundleError::MissingFile(required.to_owned()));
        }
    }

    if chunk_files.len() != BIOME_COUNT {
        return Err(WebBundleError::InvalidChunkCount {
            found: chunk_files.len(),
            expected: BIOME_COUNT,
        });
    }
    chunk_files.sort_by(|a, b| a.0.cmp(&b.0));

    let index_str = fs::read_to_string(dist_dir.join(INDEX_HTML_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    if index_str != INDEX_HTML {
        return Err(WebBundleError::ProhibitedArtifact(
            "index.html must match canonical minimal INDEX_HTML shell".to_owned(),
        ));
    }
    let shell_css_str = fs::read_to_string(dist_dir.join(SHELL_CSS_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    if shell_css_str != SHELL_CSS {
        return Err(WebBundleError::ProhibitedArtifact(
            "shell.css must match canonical minimal SHELL_CSS stylesheet".to_owned(),
        ));
    }
    let boot_js_str = fs::read_to_string(dist_dir.join(BOOT_JS_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    if boot_js_str != BOOT_JS {
        return Err(WebBundleError::InvalidLoaderShim(
            "boot.js must match canonical minimal BOOT_JS entry".to_owned(),
        ));
    }
    let manifest_str = fs::read_to_string(dist_dir.join(BUNDLE_MANIFEST_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    if manifest_str.is_empty()
        || is_native_binary_header(manifest_str.as_bytes())
        || !manifest_str.contains("\"web_only\": true")
    {
        return Err(WebBundleError::ProhibitedArtifact(
            BUNDLE_MANIFEST_FILENAME.to_owned(),
        ));
    }
    let loader_str = fs::read_to_string(dist_dir.join(LOADER_JS_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    validate_loader_shim_str(&loader_str)?;

    let webgpu_bytes = fs::read(dist_dir.join(WEBGPU_WASM_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    validate_wasm_bytes(WEBGPU_WASM_FILENAME, &webgpu_bytes)?;

    let webgl_bytes = fs::read(dist_dir.join(WEBGL_WASM_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    validate_wasm_bytes(WEBGL_WASM_FILENAME, &webgl_bytes)?;

    let core_bytes = fs::read(dist_dir.join(CORE_LPAK_FILENAME))
        .map_err(|e| WebBundleError::Io(e.to_string()))?;
    if core_bytes.is_empty() || is_native_binary_header(&core_bytes) {
        return Err(WebBundleError::ProhibitedArtifact(
            CORE_LPAK_FILENAME.to_owned(),
        ));
    }

    let chunks = chunk_files
        .into_iter()
        .map(|(filename, bytes)| BundleChunkEntry {
            biome_slug: String::new(),
            filename,
            bytes,
        })
        .collect();

    Ok(StaticWebBundleManifest {
        schema_version: 1,
        game_id: "sxs-sandbox".to_owned(),
        target: "wasm32-unknown-unknown".to_owned(),
        web_only: true,
        index_html_bytes: index_str.len(),
        loader_js_bytes: loader_str.len(),
        webgpu_wasm_bytes: webgpu_bytes.len(),
        webgl_wasm_bytes: webgl_bytes.len(),
        core_pack_bytes: core_bytes.len(),
        chunks,
    })
}

fn guard_safe_dist_dir(dir: &Path) -> Result<(), WebBundleError> {
    if dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(WebBundleError::ProhibitedArtifact(format!(
            "dist path contains '..' traversal: {}",
            dir.display()
        )));
    }
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
    {
        return Err(WebBundleError::ProhibitedArtifact(format!(
            "dist path is a symlink: {}",
            dir.display()
        )));
    }
    Ok(())
}

fn validate_wasm_bytes(name: &str, bytes: &[u8]) -> Result<(), WebBundleError> {
    if bytes.len() < 8 || bytes[..4] != WASM_MAGIC {
        return Err(WebBundleError::InvalidWasmMagic(name.to_owned()));
    }
    Ok(())
}

fn validate_loader_shim_str(loader_js: &str) -> Result<(), WebBundleError> {
    if loader_js.len() > MAX_LOADER_JS_BYTES {
        return Err(WebBundleError::InvalidLoaderShim(format!(
            "loader.js is {} bytes (max {MAX_LOADER_JS_BYTES})",
            loader_js.len()
        )));
    }
    if loader_js != BOOT_LOADER_JS {
        return Err(WebBundleError::InvalidLoaderShim(
            "loader.js must match canonical minimal BOOT_LOADER_JS shim".to_owned(),
        ));
    }
    Ok(())
}

fn is_native_binary_header(bytes: &[u8]) -> bool {
    if bytes.len() >= 4 {
        let head = [bytes[0], bytes[1], bytes[2], bytes[3]];
        // ELF, Mach-O 32/64 (LE/BE), Mach-O universal fat binary.
        if matches!(
            head,
            [0x7F, b'E', b'L', b'F']
                | [0xCF, 0xFA, 0xED, 0xFE]
                | [0xFE, 0xED, 0xFA, 0xCF]
                | [0xCE, 0xFA, 0xED, 0xFE]
                | [0xFE, 0xED, 0xFA, 0xCE]
                | [0xCA, 0xFE, 0xBA, 0xBE]
        ) {
            return true;
        }
    }
    // Windows PE/MZ header.
    bytes.len() >= 2 && bytes[0] == b'M' && bytes[1] == b'Z'
}

fn write_file(dir: &Path, filename: &str, bytes: &[u8]) -> Result<(), WebBundleError> {
    let target = dir.join(filename);
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(WebBundleError::ProhibitedArtifact(format!(
            "refusing to write through symlink: {filename}"
        )));
    }
    fs::write(target, bytes).map_err(|e| WebBundleError::Io(e.to_string()))
}

/// Returns `true` iff `name` strictly matches `chunk_<64-lowercase-hex>.lpak`.
fn is_valid_chunk_filename(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("chunk_") else {
        return false;
    };
    let Some(hex) = rest.strip_suffix(".lpak") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
