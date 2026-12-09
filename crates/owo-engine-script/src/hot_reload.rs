//! `blake3`-keyed compiled AST cache, between-tick hot-reload diagnostics,
//! thread-safe reload inbox, native file reloader with path guards, and
//! deterministic runtime fault quarantine types (`SCRP-05`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::command::ScriptId;
use crate::config::ScriptLimits;
use crate::error::{ScriptError, ScriptErrorCode};
use crate::host::{CompiledScript, ScriptHost};
use crate::runtime::{LifecycleHook, ScriptRuntime};

/// Default maximum number of compiled ASTs retained in [`AstCache`].
pub const DEFAULT_AST_CACHE_CAPACITY: usize = 256;

/// Deterministic telemetry counters for [`AstCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AstCacheStats {
    /// Total cache hits served without re-parsing Rhai source.
    pub hits: u64,
    /// Total cache misses that compiled fresh ASTs.
    pub misses: u64,
    /// Total LRU entries evicted due to `max_entries`.
    pub evictions: u64,
    /// Current number of cached compiled ASTs.
    pub entries: usize,
}

/// Result of [`AstCache::compile_or_get`].
#[derive(Clone, Debug)]
pub struct AstCacheLookup {
    /// Compiled script AST (cloned cheaply from cache on hit).
    pub compiled: CompiledScript,
    /// `true` if served from the `blake3`-keyed cache without re-compiling.
    pub cache_hit: bool,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    compiled: CompiledScript,
    limits: ScriptLimits,
    last_used_seq: u64,
}

/// Deterministic `blake3`-keyed LRU cache of compiled Rhai ASTs.
///
/// Backed by [`BTreeMap`] (zero `HashMap`/`RandomState`) with monotonic
/// sequence-numbered LRU eviction so cache state is 100% reproducible across
/// native and `wasm32-unknown-unknown`.
#[derive(Clone, Debug)]
pub struct AstCache {
    max_entries: usize,
    access_seq: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    entries: BTreeMap<[u8; 32], CacheEntry>,
}

impl AstCache {
    /// Creates a bounded [`AstCache`] retaining at most `max_entries` ASTs.
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if `max_entries == 0`.
    pub fn new(max_entries: usize) -> Result<Self, ScriptError> {
        if max_entries == 0 {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                "ast cache max_entries must be > 0",
            ));
        }
        Ok(Self {
            max_entries,
            access_seq: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            entries: BTreeMap::new(),
        })
    }

    /// Creates an [`AstCache`] with [`DEFAULT_AST_CACHE_CAPACITY`].
    #[must_use]
    pub fn with_default_capacity() -> Self {
        Self {
            max_entries: DEFAULT_AST_CACHE_CAPACITY,
            access_seq: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            entries: BTreeMap::new(),
        }
    }

    /// Compiles `source` via `host` or returns the cached AST matching its
    /// `blake3` content digest and active [`ScriptLimits`].
    pub fn compile_or_get(
        &mut self,
        host: &ScriptHost,
        source: &str,
    ) -> Result<AstCacheLookup, ScriptError> {
        let limits = host.limits();
        if source.len() > limits.max_source_bytes {
            return Err(ScriptError::new(
                ScriptErrorCode::SourceTooLarge,
                None,
                None,
                format!(
                    "script source is {} bytes, exceeding cap of {} bytes",
                    source.len(),
                    limits.max_source_bytes
                ),
            ));
        }

        let hash = *blake3::hash(source.as_bytes()).as_bytes();
        self.access_seq = self.access_seq.saturating_add(1);
        let seq = self.access_seq;

        if let Some(entry) = self.entries.get_mut(&hash)
            && entry.limits == limits
        {
            entry.last_used_seq = seq;
            self.hits = self.hits.saturating_add(1);
            return Ok(AstCacheLookup {
                compiled: entry.compiled.clone(),
                cache_hit: true,
            });
        }

        let compiled = host.compile(source)?;
        if !self.entries.contains_key(&hash) && self.entries.len() >= self.max_entries {
            self.evict_lru();
        }
        self.entries.insert(
            hash,
            CacheEntry {
                compiled: compiled.clone(),
                limits,
                last_used_seq: seq,
            },
        );
        self.misses = self.misses.saturating_add(1);
        Ok(AstCacheLookup {
            compiled,
            cache_hit: false,
        })
    }

    /// Returns `true` if an AST for `hash` is currently cached.
    #[must_use]
    pub fn contains_hash(&self, hash: &[u8; 32]) -> bool {
        self.entries.contains_key(hash)
    }

    /// Returns deterministic cache hit/miss/eviction statistics.
    #[must_use]
    pub fn stats(&self) -> AstCacheStats {
        AstCacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            entries: self.entries.len(),
        }
    }

    fn evict_lru(&mut self) {
        if let Some(victim_hash) = self
            .entries
            .iter()
            .min_by_key(|(hash, entry)| (entry.last_used_seq, *hash))
            .map(|(hash, _)| *hash)
        {
            self.entries.remove(&victim_hash);
            self.evictions = self.evictions.saturating_add(1);
        }
    }
}

/// Policy governing how [`ScriptRuntime`] handles runtime faults during hook dispatch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FaultPolicy {
    /// Any script fault rolls back the entire tick and returns `Err(ScriptError)`.
    #[default]
    FailTick,
    /// A runtime-faulting script has its commands and working scope discarded for
    /// the tick and is deterministically quarantined; healthy scripts continue
    /// without crashing the simulation loop.
    Quarantine,
}

/// Structured record of a runtime fault that quarantined a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptFault {
    /// Identifier of the faulting script.
    pub script_id: ScriptId,
    /// Lifecycle hook that faulted.
    pub hook: LifecycleHook,
    /// `blake3` digest of the faulting script AST.
    pub source_hash: [u8; 32],
    /// Deterministic error reported by the Rhai sandbox.
    pub error: ScriptError,
}

/// Deterministic health state of a registered script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptHealth {
    /// Script participates normally in lifecycle hook dispatch.
    Active,
    /// Script faulted at runtime and is deterministically skipped until
    /// unquarantined or hot-reloaded with a new valid source.
    Quarantined(ScriptFault),
}

impl ScriptHealth {
    /// Returns `true` if the script is active.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(self, Self::Active)
    }

    /// Returns `true` if the script is quarantined.
    #[must_use]
    pub const fn is_quarantined(&self) -> bool {
        matches!(self, Self::Quarantined(_))
    }
}

/// Structured diagnostic emitted when a hot-reload candidate is rejected while
/// preserving the script's last-known-good AST and scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadDiagnostic {
    /// Target script whose reload was rejected.
    pub script_id: ScriptId,
    /// `blake3` digest of the rejected candidate payload (or `[0; 32]` if
    /// rejected before reading/hashing).
    pub source_hash: [u8; 32],
    /// Deterministic parse, limit, UTF-8, path, or top-level eval error.
    pub error: ScriptError,
}

/// Outcome of staging a single hot-reload candidate via [`ScriptRuntime::stage_reload`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadStageOutcome {
    /// Candidate compiled and initialized cleanly; queued for between-tick atomic swap.
    Staged {
        script_id: ScriptId,
        source_hash: [u8; 32],
        cache_hit: bool,
    },
    /// Candidate matches the already-active AST digest; no swap needed.
    Unchanged {
        script_id: ScriptId,
        source_hash: [u8; 32],
        still_quarantined: bool,
    },
    /// Candidate failed validation/compilation/init; last-known-good AST preserved.
    RejectedPreservedLkg(ReloadDiagnostic),
}

/// Record of an atomic between-tick script swap applied by
/// [`ScriptRuntime::apply_pending_swaps`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadApplied {
    /// Identifier of the swapped script.
    pub script_id: ScriptId,
    /// `blake3` digest of the replaced AST.
    pub previous_hash: [u8; 32],
    /// `blake3` digest of the newly activated AST.
    pub new_hash: [u8; 32],
    /// `true` if the new AST came from [`AstCache`] without re-compiling.
    pub cache_hit: bool,
    /// `true` if this swap cleared a prior [`ScriptHealth::Quarantined`] state.
    pub unquarantined: bool,
}

/// Shared helper that validates UTF-8, enforces `max_source_bytes`, stages into
/// `runtime`, and clears any pending swap on rejection so LKG is preserved.
fn stage_raw_bytes(
    runtime: &mut ScriptRuntime,
    script_id: ScriptId,
    bytes: Vec<u8>,
    precomputed_hash: Option<[u8; 32]>,
) -> (ReloadStageOutcome, bool) {
    let max_bytes = runtime.host().limits().max_source_bytes;
    if bytes.len() > max_bytes {
        runtime.clear_pending_swap(&script_id);
        return (
            ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                script_id,
                source_hash: [0; 32],
                error: ScriptError::new(
                    ScriptErrorCode::SourceTooLarge,
                    None,
                    None,
                    format!(
                        "script payload is {} bytes, exceeding cap of {max_bytes} bytes",
                        bytes.len()
                    ),
                ),
            }),
            true,
        );
    }

    let source_hash = precomputed_hash.unwrap_or_else(|| *blake3::hash(&bytes).as_bytes());
    let Ok(source) = String::from_utf8(bytes) else {
        runtime.clear_pending_swap(&script_id);
        return (
            ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                script_id,
                source_hash,
                error: ScriptError::new(
                    ScriptErrorCode::ParseError,
                    None,
                    None,
                    "hot-reload payload is not valid UTF-8",
                ),
            }),
            true,
        );
    };

    match runtime.stage_reload(script_id.clone(), &source) {
        Ok(outcome) => (outcome, true),
        Err(error) => {
            runtime.clear_pending_swap(&script_id);
            (
                ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                    script_id,
                    source_hash,
                    error,
                }),
                false,
            )
        }
    }
}

/// Thread-safe (`Send + Sync`) staging inbox allowing concurrent producers
/// (editor, file watcher, fuzzer) to push script edits while the simulation
/// thread ticks, then drain and stage them strictly between ticks.
#[derive(Clone, Debug, Default)]
pub struct ScriptReloadInbox {
    inner: Arc<Mutex<BTreeMap<ScriptId, Vec<u8>>>>,
}

impl ScriptReloadInbox {
    /// Creates an empty [`ScriptReloadInbox`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues raw script bytes for `id` (last-write-wins per `id` before drain).
    pub fn push_bytes(&self, id: ScriptId, bytes: Vec<u8>) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(id, bytes);
    }

    /// Drains all queued edits in canonical [`ScriptId`] order and stages them
    /// into `runtime` without applying swaps until [`ScriptRuntime::apply_pending_swaps`].
    pub fn drain_into(&self, runtime: &mut ScriptRuntime) -> Vec<ReloadStageOutcome> {
        let pending = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };

        pending
            .into_iter()
            .map(|(id, bytes)| stage_raw_bytes(runtime, id, bytes, None).0)
            .collect()
    }
}

/// Summary returned by [`FileHotReloader::poll_and_swap`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileReloadReport {
    /// Staging outcomes for every watched file whose bytes changed since last poll.
    pub staged: Vec<ReloadStageOutcome>,
    /// Atomic between-tick swaps applied to the runtime.
    pub applied: Vec<ReloadApplied>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
struct WatchedFile {
    relative_path: std::path::PathBuf,
    last_seen_hash: Option<[u8; 32]>,
}

/// Native filesystem hot-reloader with strict root containment guards (`..`,
/// NUL byte, absolute path, and symlink-escape rejection), FD-bounded reads,
/// and `blake3` change detection.
///
/// Always invoked strictly between simulation ticks so concurrent writers can
/// never produce mid-tick torn state.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct FileHotReloader {
    root_dir: std::path::PathBuf,
    watches: BTreeMap<ScriptId, WatchedFile>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileHotReloader {
    /// Creates a [`FileHotReloader`] confined to `root_dir`.
    ///
    /// Fails closed with [`ScriptErrorCode::InvalidConfig`] if `root_dir` does
    /// not exist or is not a directory.
    pub fn new(root_dir: impl AsRef<std::path::Path>) -> Result<Self, ScriptError> {
        let canonical = std::fs::canonicalize(root_dir.as_ref()).map_err(|err| {
            ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                format!("invalid hot-reload root directory: {err}"),
            )
        })?;
        if !canonical.is_dir() {
            return Err(ScriptError::new(
                ScriptErrorCode::InvalidConfig,
                None,
                None,
                "hot-reload root path must be a directory",
            ));
        }
        Ok(Self {
            root_dir: canonical,
            watches: BTreeMap::new(),
        })
    }

    /// Registers a relative script file under `root_dir` for `id`.
    ///
    /// Rejects empty paths, NUL bytes, absolute paths, `..` traversal, and
    /// symlinks resolving outside `root_dir`.
    pub fn watch_file(
        &mut self,
        id: ScriptId,
        relative_path: impl AsRef<std::path::Path>,
    ) -> Result<(), ScriptError> {
        let rel = validate_relative_path(relative_path.as_ref())?;
        let candidate = self.root_dir.join(&rel);
        if candidate.symlink_metadata().is_ok() {
            let _ = verify_contained_path(&self.root_dir, &candidate)?;
        }
        self.watches.insert(
            id,
            WatchedFile {
                relative_path: rel,
                last_seen_hash: None,
            },
        );
        Ok(())
    }

    /// Polls all watched files in canonical [`ScriptId`] order, stages changed
    /// files into `runtime` via its `blake3` [`AstCache`], and atomically swaps
    /// all valid staged updates between ticks.
    pub fn poll_and_swap(&mut self, runtime: &mut ScriptRuntime) -> FileReloadReport {
        let max_bytes = runtime.host().limits().max_source_bytes;
        let mut staged = Vec::new();
        for (id, entry) in &mut self.watches {
            let candidate = self.root_dir.join(&entry.relative_path);
            let resolved = match verify_contained_path(&self.root_dir, &candidate) {
                Ok(path) => path,
                Err(error) => {
                    runtime.clear_pending_swap(id);
                    staged.push(ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                        script_id: id.clone(),
                        source_hash: [0; 32],
                        error,
                    }));
                    continue;
                }
            };

            let bytes = match read_bounded_regular_file(&resolved, max_bytes) {
                Ok(b) => b,
                Err(error) => {
                    runtime.clear_pending_swap(id);
                    staged.push(ReloadStageOutcome::RejectedPreservedLkg(ReloadDiagnostic {
                        script_id: id.clone(),
                        source_hash: [0; 32],
                        error,
                    }));
                    continue;
                }
            };

            let hash = *blake3::hash(&bytes).as_bytes();
            if entry.last_seen_hash == Some(hash) {
                continue;
            }

            let (outcome, should_latch) = stage_raw_bytes(runtime, id.clone(), bytes, Some(hash));
            if should_latch {
                entry.last_seen_hash = Some(hash);
            }
            staged.push(outcome);
        }

        let applied = runtime.apply_pending_swaps();
        FileReloadReport { staged, applied }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_relative_path(path: &std::path::Path) -> Result<std::path::PathBuf, ScriptError> {
    use std::path::Component;

    let raw = path.to_string_lossy();
    if raw.is_empty() || raw.bytes().any(|b| b == 0) {
        return Err(ScriptError::new(
            ScriptErrorCode::InvalidConfig,
            None,
            None,
            "watched script path must be non-empty and contain no NUL bytes",
        ));
    }
    if path.is_absolute() {
        return Err(ScriptError::new(
            ScriptErrorCode::InvalidConfig,
            None,
            None,
            "watched script path must be relative to root_dir",
        ));
    }
    let mut clean = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ScriptError::new(
                    ScriptErrorCode::InvalidConfig,
                    None,
                    None,
                    "watched script path must not traverse outside root_dir",
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ScriptError::new(
            ScriptErrorCode::InvalidConfig,
            None,
            None,
            "watched script path must name a file inside root_dir",
        ));
    }
    Ok(clean)
}

#[cfg(not(target_arch = "wasm32"))]
fn verify_contained_path(
    root_dir: &std::path::Path,
    candidate: &std::path::Path,
) -> Result<std::path::PathBuf, ScriptError> {
    let resolved = std::fs::canonicalize(candidate).map_err(|err| {
        ScriptError::new(
            ScriptErrorCode::InvalidConfig,
            None,
            None,
            format!("cannot resolve watched script path: {err}"),
        )
    })?;
    if !resolved.starts_with(root_dir) {
        return Err(ScriptError::new(
            ScriptErrorCode::InvalidConfig,
            None,
            None,
            "watched script path escapes root_dir via symlink",
        ));
    }
    Ok(resolved)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_bounded_regular_file(
    resolved: &std::path::Path,
    max_bytes: usize,
) -> Result<Vec<u8>, ScriptError> {
    use std::io::Read;

    let file = std::fs::File::open(resolved).map_err(|err| {
        ScriptError::new(
            ScriptErrorCode::RuntimeError,
            None,
            None,
            format!("failed to open script file: {err}"),
        )
    })?;
    let meta = file.metadata().map_err(|err| {
        ScriptError::new(
            ScriptErrorCode::RuntimeError,
            None,
            None,
            format!("failed to stat script file: {err}"),
        )
    })?;
    if !meta.is_file() {
        return Err(ScriptError::new(
            ScriptErrorCode::InvalidConfig,
            None,
            None,
            "watched script path must resolve to a regular file",
        ));
    }

    let read_cap = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    file.take(read_cap).read_to_end(&mut buf).map_err(|err| {
        ScriptError::new(
            ScriptErrorCode::RuntimeError,
            None,
            None,
            format!("failed to read script file: {err}"),
        )
    })?;
    if buf.len() > max_bytes {
        return Err(ScriptError::new(
            ScriptErrorCode::SourceTooLarge,
            None,
            None,
            format!("script file exceeded max_source_bytes cap of {max_bytes} bytes"),
        ));
    }
    Ok(buf)
}
