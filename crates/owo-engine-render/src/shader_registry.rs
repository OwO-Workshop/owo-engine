//! Modular `wesl` WGSL shader registry and compiler (`RNDR-03`).
//!
//! Composes embedded `.wesl` shader modules (`common`, `lighting`, `clut`, `main`, `retro_post`)
//! via `wesl::compile` + `VirtualResolver` on native Metal, Linux Vulkan/Lavapipe, and `wasm32`.
//! Supports atomic hot-reload by test-compiling candidate module overrides before mutating active state.

use std::collections::BTreeMap;

use wesl::CompileOptions;
use wesl::resolver::VirtualResolver;
use wesl::syntax::ModulePath;

use crate::error::RenderError;

/// Built-in `package::common` WESL module (uniforms, vertex unpack, PS1 snap).
pub const BUILTIN_COMMON_WESL: &str = include_str!("shaders/common.wesl");
/// Built-in `package::lighting` WESL module (shadow PCF, Smooth/Flat/Gouraud shading).
pub const BUILTIN_LIGHTING_WESL: &str = include_str!("shaders/lighting.wesl");
/// Built-in `package::clut` WESL module (indexed 4-bit/8-bit nearest CLUT lookup).
pub const BUILTIN_CLUT_WESL: &str = include_str!("shaders/clut.wesl");
/// Built-in `package::main` WESL entry module (shadow + main geometry passes).
pub const BUILTIN_MAIN_WESL: &str = include_str!("shaders/main.wesl");
/// Built-in `package::retro_post` WESL entry module (low-res Nearest upscale, outlines, 4x4 Bayer dither).
pub const BUILTIN_RETRO_POST_WESL: &str = include_str!("shaders/retro_post.wesl");

/// Compiled pair of standalone WGSL entry modules produced from a [`ShaderRegistry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledShaderBundle {
    pub main_wgsl: String,
    pub retro_post_wgsl: String,
    pub bundle_hash: [u8; 32],
}

/// Telemetry returned when an atomic shader hot-reload succeeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderReloadReport {
    /// Monotonically incremented shader generation counter.
    pub generation: u64,
    /// Deterministic `blake3` hash of the compiled WGSL bundle.
    pub wgsl_hash: [u8; 32],
}

/// Deterministic in-memory registry of modular `.wesl` shader sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderRegistry {
    modules: BTreeMap<String, String>,
}

impl Default for ShaderRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ShaderRegistry {
    /// Construct a registry preloaded with the built-in modular OwO Engine `.wesl` shaders.
    pub fn builtin() -> Self {
        let mut modules = BTreeMap::new();
        modules.insert("common".to_string(), BUILTIN_COMMON_WESL.to_string());
        modules.insert("lighting".to_string(), BUILTIN_LIGHTING_WESL.to_string());
        modules.insert("clut".to_string(), BUILTIN_CLUT_WESL.to_string());
        modules.insert("main".to_string(), BUILTIN_MAIN_WESL.to_string());
        modules.insert(
            "retro_post".to_string(),
            BUILTIN_RETRO_POST_WESL.to_string(),
        );
        Self { modules }
    }

    /// Return the source of a registered module (accepting `"main"` or `"package::main"`).
    pub fn get_module(&self, name: &str) -> Option<&str> {
        let key = normalize_module_name(name).ok()?;
        self.modules.get(key).map(String::as_str)
    }

    /// List all registered module names in deterministic sorted order.
    pub fn module_names(&self) -> Vec<&str> {
        self.modules.keys().map(String::as_str).collect()
    }

    /// Clone this registry with a single module added or replaced (pure functional helper for atomic hot-reload).
    pub fn with_module(&self, name: &str, source: impl Into<String>) -> Result<Self, RenderError> {
        let key = normalize_module_name(name)?;
        let mut next = self.clone();
        next.modules.insert(key.to_string(), source.into());
        Ok(next)
    }

    /// Compile a single WESL entry module (e.g. `"main"` or `"retro_post"`) into standalone WGSL.
    pub fn compile_entry(&self, entry: &str) -> Result<String, RenderError> {
        let entry_key = normalize_module_name(entry)?;
        if !self.modules.contains_key(entry_key) {
            return Err(RenderError::ShaderCompile(format!(
                "unknown WESL entry module '{entry_key}'"
            )));
        }

        let mut resolver = VirtualResolver::new();
        for (name, src) in &self.modules {
            let path = parse_package_path(name)?;
            resolver.add_module(path, src.clone().into());
        }

        let entry_path = parse_package_path(entry_key)?;
        let options = CompileOptions {
            imports: true,
            condcomp: true,
            visibility: true,
            strip: true,
            validate: false,
            sourcemap: true,
            ..CompileOptions::default()
        };

        let compiled = wesl::compile(&entry_path, &options, &resolver)
            .map_err(|e| RenderError::ShaderCompile(e.to_string()))?;
        Ok(compiled.to_string())
    }

    /// Deterministic `blake3` hash of all registered WESL module names and sources (sorted order).
    ///
    /// Note: `wesl::compile` may emit declarations in non-deterministic order internally, so
    /// hashing the canonical sorted WESL sources guarantees identical digests across runs.
    pub fn source_hash(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(&(self.modules.len() as u64).to_le_bytes());
        for (name, src) in &self.modules {
            h.update(&(name.len() as u64).to_le_bytes());
            h.update(name.as_bytes());
            h.update(&(src.len() as u64).to_le_bytes());
            h.update(src.as_bytes());
        }
        *h.finalize().as_bytes()
    }

    /// Compile both built-in entry shaders (`main` and `retro_post`) into a deterministic [`CompiledShaderBundle`].
    pub fn compile_bundle(&self) -> Result<CompiledShaderBundle, RenderError> {
        let main_wgsl = self.compile_entry("main")?;
        let retro_post_wgsl = self.compile_entry("retro_post")?;
        let bundle_hash = self.source_hash();
        Ok(CompiledShaderBundle {
            main_wgsl,
            retro_post_wgsl,
            bundle_hash,
        })
    }
}

/// Hash a `(main_wgsl, retro_post_wgsl)` pair deterministically with `blake3`.
pub fn hash_wgsl_pair(main_wgsl: &str, retro_post_wgsl: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&(main_wgsl.len() as u64).to_le_bytes());
    h.update(main_wgsl.as_bytes());
    h.update(&(retro_post_wgsl.len() as u64).to_le_bytes());
    h.update(retro_post_wgsl.as_bytes());
    *h.finalize().as_bytes()
}

fn normalize_module_name(name: &str) -> Result<&str, RenderError> {
    let trimmed = name.trim().strip_prefix("package::").unwrap_or(name.trim());
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\0')
        || !trimmed.split("::").all(|seg| {
            !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    {
        return Err(RenderError::ShaderCompile(format!(
            "invalid WESL module name '{name}'"
        )));
    }
    Ok(trimmed)
}

fn parse_package_path(normalized_name: &str) -> Result<ModulePath, RenderError> {
    let full = format!("package::{normalized_name}");
    full.parse::<ModulePath>()
        .map_err(|e| RenderError::ShaderCompile(format!("invalid WESL module path '{full}': {e}")))
}
