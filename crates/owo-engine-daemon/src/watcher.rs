//! `notify` workspace file watcher with deterministic debounced coalescing,
//! symlink-escape rejection, atomic `EditorBus` reload, and `<= 4 KiB` `EditorEvent` broadcasts.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use owo_engine_editor_ir::{EditorBus, EditorEvent, SceneFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::DaemonError;
use crate::limits::{
    MAX_EVENT_PAYLOAD_BYTES, contains_secret_pattern, duration_to_ms, lock_unpoisoned,
    sanitize_text, validate_event_payload,
};
use crate::logging::{LogLevel, fields, log_event};
use crate::paths::{validate_contained_path, validate_workspace_root};

/// Canonical `owo-ctl/v1` event topic for debounced workspace/editor broadcasts.
pub const EDITOR_EVENT_TOPIC: &str = "engine.editor.event";

/// Minimum debounce window (`10 ms`).
pub const MIN_DEBOUNCE_MS: u64 = 10;

/// Maximum debounce window (`5_000 ms`).
pub const MAX_DEBOUNCE_MS: u64 = 5_000;

/// Maximum scene file size read during atomic reload (`2 MiB`).
pub const MAX_SCENE_FILE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum retained broadcast events in the watcher's in-memory ring buffer.
pub const MAX_RETAINED_EDITOR_EVENTS: usize = 256;

/// Maximum distinct paths buffered in a single coalescing window before capping memory.
pub const MAX_PENDING_COALESCED_PATHS: usize = 8_192;

/// Maximum byte length of a single reload error message inside a broadcast event.
const MAX_RELOAD_ERROR_BYTES: usize = 512;

/// Normalized filesystem change kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchEventKind {
    Created,
    Modified,
    Removed,
}

/// Deterministic raw filesystem event input for [`DebounceCoalescer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawWatchEvent {
    pub timestamp_ms: u64,
    pub rel_path: String,
    pub kind: WatchEventKind,
}

/// Coalesced output batch emitted once the debounce window settles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedBatch {
    pub flush_at_ms: u64,
    pub events: BTreeMap<String, WatchEventKind>,
    pub coalesced_raw_count: u64,
    pub overflow_omitted: u64,
}

/// Pure, wall-clock-free deterministic event coalescer for workspace file bursts.
///
/// Coalesces rapid bursts per relative path without dropping final file state and
/// preserves deterministic `BTreeMap` ordering across replays.
#[derive(Debug, Clone)]
pub struct DebounceCoalescer {
    debounce_ms: u64,
    pending: BTreeMap<String, WatchEventKind>,
    last_event_ms: Option<u64>,
    raw_count: u64,
    overflow_omitted: u64,
}

impl DebounceCoalescer {
    /// Creates a coalescer with a validated debounce window (`10..=5_000 ms`).
    pub fn new(debounce_ms: u64) -> Result<Self, DaemonError> {
        if !(MIN_DEBOUNCE_MS..=MAX_DEBOUNCE_MS).contains(&debounce_ms) {
            return Err(DaemonError::ConfigValidation {
                field: "watcher.debounce_ms".into(),
                reason: format!(
                    "value {debounce_ms} out of allowed range {MIN_DEBOUNCE_MS}..={MAX_DEBOUNCE_MS}"
                ),
            });
        }
        Ok(Self {
            debounce_ms,
            pending: BTreeMap::new(),
            last_event_ms: None,
            raw_count: 0,
            overflow_omitted: 0,
        })
    }

    /// Number of distinct paths waiting in the current debounce window.
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Records a raw event into the pending window, coalescing per path with latest-wins
    /// semantics (strictly associative across window boundaries).
    pub fn push(&mut self, event: RawWatchEvent) {
        self.raw_count = self.raw_count.saturating_add(1);
        self.last_event_ms = Some(match self.last_event_ms {
            Some(prev) => prev.max(event.timestamp_ms),
            None => event.timestamp_ms,
        });

        if let Some(existing) = self.pending.get_mut(&event.rel_path) {
            *existing = event.kind;
        } else if self.pending.len() < MAX_PENDING_COALESCED_PATHS {
            self.pending.insert(event.rel_path, event.kind);
        } else {
            self.overflow_omitted = self.overflow_omitted.saturating_add(1);
        }
    }

    /// Emits a [`CoalescedBatch`] if at least `debounce_ms` have elapsed since the last event.
    pub fn poll_ready(&mut self, now_ms: u64) -> Option<CoalescedBatch> {
        let last = self.last_event_ms?;
        if self.pending.is_empty() || now_ms.saturating_sub(last) < self.debounce_ms {
            return None;
        }
        self.flush_now(now_ms)
    }

    /// Forces an immediate flush of any pending coalesced events.
    pub fn flush_now(&mut self, now_ms: u64) -> Option<CoalescedBatch> {
        if self.pending.is_empty() {
            return None;
        }
        let events = std::mem::take(&mut self.pending);
        let coalesced_raw_count = self.raw_count;
        let overflow_omitted = self.overflow_omitted;
        self.raw_count = 0;
        self.overflow_omitted = 0;
        self.last_event_ms = None;
        Some(CoalescedBatch {
            flush_at_ms: now_ms,
            events,
            coalesced_raw_count,
            overflow_omitted,
        })
    }
}

/// Bounded `<= 4 KiB` workspace reload and [`EditorEvent`] broadcast payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorBroadcastEvent {
    pub topic: String,
    pub revision: u64,
    pub coalesced_count: u64,
    pub changed_paths: Vec<String>,
    pub omitted_paths: u64,
    pub editor_events: Vec<EditorEvent>,
    pub reload_error: Option<String>,
}

impl EditorBroadcastEvent {
    /// Serializes this broadcast to JSON and validates `<= 4 KiB` and `RULE-036` secret caps.
    pub fn to_validated_json(&self) -> Result<Value, DaemonError> {
        let val = serde_json::to_value(self).map_err(|err| {
            DaemonError::ConfigParse(format!("serialize EditorBroadcastEvent: {err}"))
        })?;
        let _ = validate_event_payload(&val)?;
        Ok(val)
    }

    /// Exact serialized JSON byte length.
    pub fn serialized_len(&self) -> Result<usize, DaemonError> {
        serde_json::to_vec(self).map(|b| b.len()).map_err(|err| {
            DaemonError::ConfigParse(format!("serialize EditorBroadcastEvent: {err}"))
        })
    }
}

/// Builds a deterministic [`EditorBroadcastEvent`] guaranteed to serialize to
/// `<= MAX_EVENT_PAYLOAD_BYTES` (`4_096` bytes) with zero `RULE-036` secrets.
pub fn build_bounded_broadcast(
    revision: u64,
    coalesced_count: u64,
    changed: &BTreeMap<String, WatchEventKind>,
    mut editor_events: Vec<EditorEvent>,
    reload_error: Option<String>,
) -> Result<EditorBroadcastEvent, DaemonError> {
    let safe_error = reload_error.map(|msg| sanitize_text(&msg, MAX_RELOAD_ERROR_BYTES));

    // Drop any editor_events containing secret patterns before packing.
    editor_events
        .retain(|ev| serde_json::to_string(ev).is_ok_and(|s| !contains_secret_pattern(&s)));

    let mut broadcast = EditorBroadcastEvent {
        topic: EDITOR_EVENT_TOPIC.into(),
        revision,
        coalesced_count,
        changed_paths: Vec::new(),
        omitted_paths: changed.len() as u64,
        editor_events,
        reload_error: safe_error,
    };

    // First ensure the base envelope + editor_events fits within 4 KiB.
    while broadcast.serialized_len()? > MAX_EVENT_PAYLOAD_BYTES
        && !broadcast.editor_events.is_empty()
    {
        let _ = broadcast.editor_events.pop();
    }
    if broadcast.serialized_len()? > MAX_EVENT_PAYLOAD_BYTES {
        broadcast.reload_error = Some("reload error truncated to fit 4 KiB cap".into());
    }

    // Greedily pack deterministic sorted paths while strictly respecting the 4 KiB ceiling.
    for path in changed.keys() {
        if contains_secret_pattern(path) {
            continue;
        }
        broadcast.changed_paths.push(path.clone());
        broadcast.omitted_paths = broadcast.omitted_paths.saturating_sub(1);
        if broadcast.serialized_len()? > MAX_EVENT_PAYLOAD_BYTES {
            let _ = broadcast.changed_paths.pop();
            broadcast.omitted_paths = broadcast.omitted_paths.saturating_add(1);
            break;
        }
    }

    let _ = broadcast.to_validated_json()?;
    Ok(broadcast)
}

/// Configuration for [`WorkspaceWatcher`].
#[derive(Debug, Clone)]
pub struct WorkspaceWatcherConfig {
    pub workspace_root: PathBuf,
    pub watched_scene_rel: Option<PathBuf>,
    pub debounce_ms: u64,
}

/// Live counters for [`WorkspaceWatcher`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceWatcherStats {
    pub raw_events_seen: u64,
    pub dropped_overflow_events: u64,
    pub batches_emitted: u64,
    pub reloads_succeeded: u64,
    pub reloads_failed: u64,
    pub rejected_symlink_escapes: u64,
    pub rejected_invalid_paths: u64,
}

struct WatcherShared {
    stats: WorkspaceWatcherStats,
    recent_events: VecDeque<EditorBroadcastEvent>,
    subscribers: Vec<mpsc::SyncSender<EditorBroadcastEvent>>,
}

/// Live `notify`-backed workspace watcher with debounced atomic [`EditorBus`] reload
/// and `<= 4 KiB` [`EditorBroadcastEvent`] distribution.
pub struct WorkspaceWatcher {
    shutdown: Arc<AtomicBool>,
    shared: Arc<Mutex<WatcherShared>>,
    _watcher: Mutex<Option<RecommendedWatcher>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl WorkspaceWatcher {
    /// Starts watching `config.workspace_root` recursively using the host OS backend
    /// (`FSEvents` on macOS, `inotify` on Linux).
    pub fn start(
        config: WorkspaceWatcherConfig,
        editor_bus: Arc<Mutex<EditorBus>>,
    ) -> Result<Self, DaemonError> {
        let canonical_root = validate_workspace_root(&config.workspace_root)?;

        // Derive normalized relative path from the validated canonical path so inputs like
        // `./scene.ron` or `scenes//level.ron` match OS event paths cleanly.
        let watched_scene_rel = match config.watched_scene_rel {
            Some(rel) => {
                let resolved = validate_contained_path(&canonical_root, &rel)?;
                let norm = resolved.strip_prefix(&canonical_root).map_err(|_| {
                    DaemonError::InvalidPath {
                        path: rel.display().to_string(),
                        reason: "watched scene path escapes workspace_root".into(),
                    }
                })?;
                Some(normalize_rel_string(norm)?)
            }
            None => None,
        };

        let coalescer = DebounceCoalescer::new(config.debounce_ms)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let raw_overflow = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(WatcherShared {
            stats: WorkspaceWatcherStats::default(),
            recent_events: VecDeque::new(),
            subscribers: Vec::new(),
        }));

        let (raw_tx, raw_rx) = mpsc::sync_channel::<notify::Result<Event>>(1_024);
        let cb_overflow = Arc::clone(&raw_overflow);
        let cb_shared = Arc::clone(&shared);
        let mut watcher = notify::recommended_watcher(move |res| {
            if raw_tx.try_send(res).is_err() {
                cb_overflow.store(true, Ordering::SeqCst);
                let mut s = lock_unpoisoned(&cb_shared);
                s.stats.dropped_overflow_events = s.stats.dropped_overflow_events.saturating_add(1);
            }
        })
        .map_err(|err| DaemonError::WatcherError(format!("create notify watcher: {err}")))?;

        watcher
            .watch(&canonical_root, RecursiveMode::Recursive)
            .map_err(|err| {
                DaemonError::WatcherError(format!("watch `{}`: {err}", canonical_root.display()))
            })?;

        let watched_scene_present = watched_scene_rel.is_some();
        let worker_root = canonical_root;
        let worker_raw_root = config.workspace_root;
        let worker_shutdown = Arc::clone(&shutdown);
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("owo-engined-watcher".into())
            .spawn(move || {
                watcher_loop(
                    &worker_root,
                    &worker_raw_root,
                    watched_scene_rel.as_deref(),
                    coalescer,
                    &raw_rx,
                    &editor_bus,
                    &worker_shared,
                    &raw_overflow,
                    &worker_shutdown,
                );
            })
            .map_err(|err| DaemonError::io("spawn workspace watcher thread", err))?;

        log_event(
            LogLevel::Info,
            "engine::watcher",
            "watcher.started",
            fields([
                ("debounce_ms", json!(config.debounce_ms)),
                ("has_watched_scene", json!(watched_scene_present)),
            ]),
        );

        Ok(Self {
            shutdown,
            shared,
            _watcher: Mutex::new(Some(watcher)),
            worker: Mutex::new(Some(worker)),
        })
    }

    /// Subscribes to `<= 4 KiB` [`EditorBroadcastEvent`] notifications on a bounded channel.
    #[must_use]
    pub fn subscribe(&self, capacity: usize) -> mpsc::Receiver<EditorBroadcastEvent> {
        let cap = capacity.clamp(1, MAX_RETAINED_EDITOR_EVENTS);
        let (tx, rx) = mpsc::sync_channel(cap);
        lock_unpoisoned(&self.shared).subscribers.push(tx);
        rx
    }

    /// Returns a snapshot of watcher statistics.
    #[must_use]
    pub fn stats(&self) -> WorkspaceWatcherStats {
        lock_unpoisoned(&self.shared).stats
    }

    /// Returns recent retained [`EditorBroadcastEvent`] broadcasts.
    #[must_use]
    pub fn recent_events(&self) -> Vec<EditorBroadcastEvent> {
        lock_unpoisoned(&self.shared)
            .recent_events
            .iter()
            .cloned()
            .collect()
    }

    /// Stops the OS watcher and joins the debounce worker thread cleanly.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = lock_unpoisoned(&self._watcher).take();
        if let Some(handle) = lock_unpoisoned(&self.worker).take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WorkspaceWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn watcher_loop(
    canonical_root: &Path,
    raw_root: &Path,
    watched_scene_rel: Option<&str>,
    mut coalescer: DebounceCoalescer,
    raw_rx: &mpsc::Receiver<notify::Result<Event>>,
    editor_bus: &Arc<Mutex<EditorBus>>,
    shared: &Arc<Mutex<WatcherShared>>,
    raw_overflow: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) {
    let origin = Instant::now();
    let poll_interval = Duration::from_millis(10);

    while !shutdown.load(Ordering::SeqCst) {
        match raw_rx.recv_timeout(poll_interval) {
            Ok(Ok(event)) => {
                if let Some(kind) = map_notify_kind(&event.kind) {
                    let now_ms = duration_to_ms(origin.elapsed());
                    for path in event.paths {
                        ingest_os_path(
                            canonical_root,
                            raw_root,
                            &path,
                            kind,
                            now_ms,
                            &mut coalescer,
                            shared,
                        );
                    }
                }
            }
            Ok(Err(_)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        // If the raw notify channel overflowed under extreme churn, mark the watched scene dirty
        // so its final state is never missed.
        if raw_overflow.swap(false, Ordering::SeqCst) {
            log_event(
                LogLevel::Warn,
                "engine::watcher",
                "watcher.overflow",
                fields([("has_watched_scene", json!(watched_scene_rel.is_some()))]),
            );
            if let Some(scene_rel) = watched_scene_rel {
                coalescer.push(RawWatchEvent {
                    timestamp_ms: duration_to_ms(origin.elapsed()),
                    rel_path: scene_rel.to_owned(),
                    kind: WatchEventKind::Modified,
                });
            }
        }

        let now_ms = duration_to_ms(origin.elapsed());
        if let Some(batch) = coalescer.poll_ready(now_ms) {
            process_coalesced_batch(canonical_root, watched_scene_rel, batch, editor_bus, shared);
        }
    }
}

fn ingest_os_path(
    canonical_root: &Path,
    raw_root: &Path,
    path: &Path,
    kind: WatchEventKind,
    now_ms: u64,
    coalescer: &mut DebounceCoalescer,
    shared: &Arc<Mutex<WatcherShared>>,
) {
    let rel = path
        .strip_prefix(canonical_root)
        .or_else(|_| path.strip_prefix(raw_root));
    let Ok(rel_path) = rel else {
        let mut s = lock_unpoisoned(shared);
        s.stats.rejected_invalid_paths = s.stats.rejected_invalid_paths.saturating_add(1);
        return;
    };

    if rel_path.as_os_str().is_empty() {
        return;
    }

    match validate_contained_path(canonical_root, rel_path) {
        Ok(_) => {
            if let Ok(rel_str) = normalize_rel_string(rel_path) {
                {
                    let mut s = lock_unpoisoned(shared);
                    s.stats.raw_events_seen = s.stats.raw_events_seen.saturating_add(1);
                }
                coalescer.push(RawWatchEvent {
                    timestamp_ms: now_ms,
                    rel_path: rel_str,
                    kind,
                });
            }
        }
        Err(DaemonError::SymlinkRefused(_)) => {
            let count = {
                let mut s = lock_unpoisoned(shared);
                s.stats.rejected_symlink_escapes =
                    s.stats.rejected_symlink_escapes.saturating_add(1);
                s.stats.rejected_symlink_escapes
            };
            log_event(
                LogLevel::Warn,
                "engine::watcher",
                "watcher.symlink_rejected",
                fields([("rejected_count", json!(count))]),
            );
        }
        Err(_) => {
            let count = {
                let mut s = lock_unpoisoned(shared);
                s.stats.rejected_invalid_paths = s.stats.rejected_invalid_paths.saturating_add(1);
                s.stats.rejected_invalid_paths
            };
            log_event(
                LogLevel::Warn,
                "engine::watcher",
                "watcher.invalid_path_rejected",
                fields([("rejected_count", json!(count))]),
            );
        }
    }
}

fn process_coalesced_batch(
    canonical_root: &Path,
    watched_scene_rel: Option<&str>,
    batch: CoalescedBatch,
    editor_bus: &Arc<Mutex<EditorBus>>,
    shared: &Arc<Mutex<WatcherShared>>,
) {
    let mut editor_events = Vec::new();
    let mut reload_error = None;
    let mut reload_succeeded = false;
    let mut reload_failed = false;

    if let Some(scene_rel) = watched_scene_rel
        && let Some(&kind) = batch.events.get(scene_rel)
    {
        if kind == WatchEventKind::Removed {
            reload_failed = true;
            reload_error = Some(format!("watched scene `{scene_rel}` was removed"));
        } else {
            match atomic_reload_scene(canonical_root, Path::new(scene_rel), editor_bus) {
                Ok(new_rev) => {
                    reload_succeeded = true;
                    log_event(
                        LogLevel::Info,
                        "engine::watcher",
                        "watcher.scene_reloaded",
                        fields([("scene", json!(scene_rel)), ("revision", json!(new_rev))]),
                    );
                    editor_events.push(EditorEvent::TransactionApplied {
                        label: format!("workspace.reload:{scene_rel}"),
                        revision: new_rev,
                        events: vec![EditorEvent::SceneMetaUpdated],
                    });
                }
                Err(err) => {
                    reload_failed = true;
                    log_event(
                        LogLevel::Warn,
                        "engine::watcher",
                        "watcher.scene_reload_failed",
                        fields([
                            ("scene", json!(scene_rel)),
                            ("error", json!(err.to_string())),
                        ]),
                    );
                    reload_error = Some(err.to_string());
                }
            }
        }
    }

    let revision = lock_unpoisoned(editor_bus).revision();
    if let Ok(mut broadcast) = build_bounded_broadcast(
        revision,
        batch.coalesced_raw_count,
        &batch.events,
        editor_events,
        reload_error,
    ) {
        broadcast.omitted_paths = broadcast
            .omitted_paths
            .saturating_add(batch.overflow_omitted);
        log_event(
            LogLevel::Debug,
            "engine::watcher",
            "watcher.batch_processed",
            fields([
                ("revision", json!(broadcast.revision)),
                ("coalesced_count", json!(broadcast.coalesced_count)),
                ("changed_paths_count", json!(broadcast.changed_paths.len())),
                ("omitted_paths", json!(broadcast.omitted_paths)),
            ]),
        );
        let mut s = lock_unpoisoned(shared);
        s.stats.batches_emitted = s.stats.batches_emitted.saturating_add(1);
        if reload_succeeded {
            s.stats.reloads_succeeded = s.stats.reloads_succeeded.saturating_add(1);
        }
        if reload_failed {
            s.stats.reloads_failed = s.stats.reloads_failed.saturating_add(1);
        }
        if s.recent_events.len() >= MAX_RETAINED_EDITOR_EVENTS {
            let _ = s.recent_events.pop_front();
        }
        s.recent_events.push_back(broadcast.clone());
        s.subscribers
            .retain(|tx| match tx.try_send(broadcast.clone()) {
                Ok(()) | Err(mpsc::TrySendError::Full(_)) => true,
                Err(mpsc::TrySendError::Disconnected(_)) => false,
            });
    }
}

/// Atomically reads a contained `.ron`/`.toml` scene file (rejecting symlinks, TOCTOU swaps,
/// and oversized files) and reloads it into `editor_bus`.
pub fn atomic_reload_scene(
    canonical_root: &Path,
    scene_rel: &Path,
    editor_bus: &Arc<Mutex<EditorBus>>,
) -> Result<u64, DaemonError> {
    let resolved = validate_contained_path(canonical_root, scene_rel)?;
    let format = detect_scene_format(&resolved)?;

    let lstat = fs::symlink_metadata(&resolved)
        .map_err(|err| DaemonError::io(format!("lstat scene {}", resolved.display()), err))?;
    if lstat.file_type().is_symlink() {
        return Err(DaemonError::SymlinkRefused(resolved));
    }
    if !lstat.is_file() {
        return Err(DaemonError::InvalidPath {
            path: resolved.display().to_string(),
            reason: "scene path is not a regular file".into(),
        });
    }

    let file = File::open(&resolved)
        .map_err(|err| DaemonError::io(format!("open scene {}", resolved.display()), err))?;
    let fstat = file
        .metadata()
        .map_err(|err| DaemonError::io(format!("fstat scene {}", resolved.display()), err))?;
    if !fstat.is_file() || fstat.dev() != lstat.dev() || fstat.ino() != lstat.ino() {
        return Err(DaemonError::SymlinkRefused(resolved));
    }

    let mut buf = Vec::new();
    file.take((MAX_SCENE_FILE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| DaemonError::io(format!("read scene {}", resolved.display()), err))?;
    if buf.len() > MAX_SCENE_FILE_BYTES {
        return Err(DaemonError::LimitExceeded {
            limit: "scene_file_bytes",
            actual: buf.len(),
            max: MAX_SCENE_FILE_BYTES,
        });
    }

    let src = String::from_utf8(buf)
        .map_err(|err| DaemonError::WatcherError(format!("scene is not valid UTF-8: {err}")))?;
    if contains_secret_pattern(&src) {
        return Err(DaemonError::SecretRejected("scene.reload".into()));
    }

    let mut bus = lock_unpoisoned(editor_bus);
    bus.load_from_str(&src, format)
        .map_err(|err| DaemonError::WatcherError(format!("atomic scene reload rejected: {err}")))?;
    Ok(bus.revision())
}

fn detect_scene_format(path: &Path) -> Result<SceneFormat, DaemonError> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("ron") => Ok(SceneFormat::Ron),
        Some("toml") => Ok(SceneFormat::Toml),
        _ => Err(DaemonError::InvalidPath {
            path: path.display().to_string(),
            reason: "unsupported scene extension (expected .ron or .toml)".into(),
        }),
    }
}

fn map_notify_kind(kind: &EventKind) -> Option<WatchEventKind> {
    match kind {
        EventKind::Create(_) => Some(WatchEventKind::Created),
        EventKind::Remove(_) => Some(WatchEventKind::Removed),
        EventKind::Modify(_) | EventKind::Any | EventKind::Other => Some(WatchEventKind::Modified),
        EventKind::Access(_) => None,
    }
}

fn normalize_rel_string(rel: &Path) -> Result<String, DaemonError> {
    rel.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| DaemonError::InvalidPath {
            path: rel.display().to_string(),
            reason: "relative path is not valid UTF-8".into(),
        })
}
