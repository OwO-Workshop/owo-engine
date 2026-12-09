//! Sim-safe progressive asset streamer (`RNDR-05`):
//! - Synchronous `core.lpak` boot (`CoreBootBundle`) extracting immutable `SIM` data.
//! - Asynchronous `chunk_<blake3>.lpak` streaming via poll-based [`ChunkFetcher`] trait.
//! - Visibility-first, distance-ranked priority queue with cancellation.
//! - `<= 2 ms/frame` time-sliced decode & GPU upload via [`GpuUploadSink`] trait.
//! - `64–256 MiB` LRU eviction, saturating exponential backoff, and placeholder fallback.
//! - Strictly isolated from `owo-engine-sim` (`World`/`SimHeader`): zero `SIM` hash impact.

use core::cmp::Reverse;
use core::fmt;
use core::mem::size_of;
use std::collections::{BTreeMap, BTreeSet};

use bytemuck::cast_slice;

use crate::codec::{
    DecodedPaletteSection, DecodedRenderSection, DecodedSimSection, LpakArchive, chunk_filename,
};
use crate::error::LpakError;
use crate::schema::{PackKind, RenderVertex};

/// Minimum permitted VRAM LRU eviction budget (`64 MiB`).
pub const MIN_LRU_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// Maximum permitted VRAM LRU eviction budget (`256 MiB`).
pub const MAX_LRU_BUDGET_BYTES: usize = 256 * 1024 * 1024;
/// Default VRAM LRU eviction budget (`128 MiB`).
pub const DEFAULT_LRU_BUDGET_BYTES: usize = 128 * 1024 * 1024;
/// Default per-frame decode + GPU upload time budget (`2 ms` = `2_000 us`).
pub const DEFAULT_FRAME_UPLOAD_BUDGET_US: u64 = 2_000;
/// Default GPU upload slice size (`64 KiB` per `write_buffer` / `write_texture` call).
pub const DEFAULT_UPLOAD_SLICE_BYTES: usize = 64 * 1024;
/// Default estimated decode cost charged per chunk against the frame budget (`150 us`).
pub const DEFAULT_DECODE_COST_US: u64 = 150;
/// Default initial exponential backoff delay (`100 ms` = `100_000 us`).
pub const DEFAULT_BACKOFF_BASE_US: u64 = 100_000;
/// Default maximum exponential backoff delay (`10 s` = `10_000_000 us`).
pub const DEFAULT_BACKOFF_MAX_US: u64 = 10_000_000;
/// Default maximum consecutive fetch retries before holding placeholder fallback.
pub const DEFAULT_MAX_RETRIES: u32 = 5;
/// Default maximum concurrent in-flight chunk fetches.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 4;

/// Content-addressed chunk identifier (32-byte `blake3` `content_hash` of `chunk_<hex>.lpak`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChunkId(pub [u8; 32]);

impl ChunkId {
    /// Canonical `chunk_<64-hex>.lpak` filename for this chunk.
    pub fn filename(&self) -> String {
        chunk_filename(&self.0)
    }
}

/// Opaque handle identifying an in-flight request inside a [`ChunkFetcher`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChunkRequestHandle(pub u64);

/// Transport-level fetch error returned by [`ChunkFetcher::poll_fetch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchError {
    Network,
    NotFound,
    Timeout,
    Cancelled,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for FetchError {}

/// Non-blocking poll result for an in-flight chunk fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchPoll {
    Pending,
    Ready(Vec<u8>),
    Failed(FetchError),
}

/// Poll-based asynchronous chunk fetcher seam.
///
/// On `wasm32-unknown-unknown`, `owo-engine-web` implements this over `fetch()` +
/// `AbortController`; native/test harnesses implement it over disk or deterministic mocks.
pub trait ChunkFetcher {
    /// Begin fetching `chunk_id` (`chunk_<blake3>.lpak`) and return a cancellation handle.
    fn start_fetch(&mut self, chunk_id: ChunkId, filename: &str) -> ChunkRequestHandle;

    /// Poll an in-flight fetch without blocking.
    fn poll_fetch(&mut self, handle: ChunkRequestHandle) -> FetchPoll;

    /// Cancel an in-flight fetch (maps to `AbortController::abort()` on Web).
    fn cancel_fetch(&mut self, handle: ChunkRequestHandle);
}

/// GPU upload slice dispatched to [`GpuUploadSink::upload_slice`] within the per-frame budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadSlice<'a> {
    Vertices {
        chunk_id: ChunkId,
        offset_bytes: usize,
        data: &'a [u8],
    },
    Indices {
        chunk_id: ChunkId,
        offset_bytes: usize,
        data: &'a [u8],
    },
    TextureBlob {
        chunk_id: ChunkId,
        offset_bytes: usize,
        data: &'a [u8],
    },
    Commit {
        chunk_id: ChunkId,
        vram_bytes: usize,
    },
}

/// Error returned by [`GpuUploadSink::upload_slice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuUploadError {
    DeviceLost,
    OutOfMemory,
    InvalidSlice,
}

impl fmt::Display for GpuUploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for GpuUploadError {}

/// Clean trait seam between `owo-engine-asset` and `owo-engine-render` (`wgpu::Queue`).
pub trait GpuUploadSink {
    /// Upload one bounded byte slice (or commit a completed chunk) and return the elapsed
    /// upload time in microseconds so the streamer can enforce `<= 2 ms/frame`.
    fn upload_slice(&mut self, slice: UploadSlice<'_>) -> Result<u64, GpuUploadError>;

    /// Release GPU buffers/textures for an evicted or cancelled chunk.
    fn evict_chunk(&mut self, chunk_id: ChunkId);
}

/// Errors returned during `core.lpak` boot or [`AssetStreamer`] construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamerError {
    Lpak(LpakError),
    ExpectedCorePack,
    InvalidVramBudget {
        bytes: usize,
        min: usize,
        max: usize,
    },
    ZeroFrameUploadBudget,
    ZeroUploadSliceBytes,
    ZeroMaxInFlight,
    InvalidBackoffConfig,
}

impl fmt::Display for StreamerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for StreamerError {}

impl From<LpakError> for StreamerError {
    fn from(err: LpakError) -> Self {
        Self::Lpak(err)
    }
}

/// Immutable bundle decoded synchronously from `core.lpak` at boot (`< 1 s`).
///
/// `owo-engine-sim` reads exclusively from `sim` / `sim_hash`; visual chunks streamed by
/// [`AssetStreamer`] can never mutate this bundle or perturb simulation hashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreBootBundle {
    pub sim_hash: [u8; 32],
    pub sim: DecodedSimSection,
    pub palette: Option<DecodedPaletteSection>,
    pub fallback_render: Option<DecodedRenderSection>,
}

impl CoreBootBundle {
    /// Parse, verify, and decode `core.lpak` synchronously.
    ///
    /// Rejects `PackKind::Chunk` or any malformed/tampered archive fail-closed.
    pub fn from_core_lpak(bytes: &[u8]) -> Result<Self, StreamerError> {
        let archive = LpakArchive::parse(bytes)?;
        if archive.pack_kind() != PackKind::Core {
            return Err(StreamerError::ExpectedCorePack);
        }
        let sim = archive.decode_sim()?;
        let palette = archive.decode_palette()?;
        let fallback_render = archive.decode_render()?;
        Ok(Self {
            sim_hash: sim.sim_hash,
            sim,
            palette,
            fallback_render,
        })
    }
}

/// Priority hint for a desired chunk on the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkPriority {
    pub id: ChunkId,
    /// Squared distance metric from the visual camera (lower = higher priority).
    pub distance_sq: u64,
    /// Visible chunks always outrank occluded/prefetch chunks.
    pub visible: bool,
}

/// Renderable state returned by [`AssetStreamer::chunk_render_state`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChunkRenderState<'a> {
    /// Chunk is not resident (pending, downloading, uploading, evicted, or failed);
    /// renderer should draw the `core.lpak` low-poly fallback placeholder.
    Placeholder,
    /// Chunk is decoded, verified, uploaded to GPU, and resident within the VRAM budget.
    Resident(&'a DecodedRenderSection),
}

/// Configuration for [`AssetStreamer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamerConfig {
    /// VRAM LRU eviction ceiling in bytes (must be within `64 MiB..=256 MiB`).
    pub vram_budget_bytes: usize,
    /// Per-frame decode + GPU upload time budget in microseconds (default `2_000` = `2 ms`).
    pub frame_upload_budget_us: u64,
    /// Maximum byte size per [`UploadSlice`] call (default `64 KiB`).
    pub upload_slice_bytes: usize,
    /// Microseconds charged against the frame budget when decoding a newly arrived chunk.
    pub decode_cost_us: u64,
    /// Initial exponential backoff delay in microseconds after the first failure.
    pub backoff_base_us: u64,
    /// Maximum exponential backoff delay in microseconds.
    pub backoff_max_us: u64,
    /// Maximum consecutive failures before holding [`ChunkRenderState::Placeholder`].
    pub max_retries: u32,
    /// Maximum concurrent in-flight fetches.
    pub max_in_flight: usize,
}

impl Default for StreamerConfig {
    fn default() -> Self {
        Self {
            vram_budget_bytes: DEFAULT_LRU_BUDGET_BYTES,
            frame_upload_budget_us: DEFAULT_FRAME_UPLOAD_BUDGET_US,
            upload_slice_bytes: DEFAULT_UPLOAD_SLICE_BYTES,
            decode_cost_us: DEFAULT_DECODE_COST_US,
            backoff_base_us: DEFAULT_BACKOFF_BASE_US,
            backoff_max_us: DEFAULT_BACKOFF_MAX_US,
            max_retries: DEFAULT_MAX_RETRIES,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
        }
    }
}

impl StreamerConfig {
    /// Validate all configuration bounds fail-closed.
    pub fn validate(&self) -> Result<(), StreamerError> {
        if self.vram_budget_bytes < MIN_LRU_BUDGET_BYTES
            || self.vram_budget_bytes > MAX_LRU_BUDGET_BYTES
        {
            return Err(StreamerError::InvalidVramBudget {
                bytes: self.vram_budget_bytes,
                min: MIN_LRU_BUDGET_BYTES,
                max: MAX_LRU_BUDGET_BYTES,
            });
        }
        if self.frame_upload_budget_us == 0 {
            return Err(StreamerError::ZeroFrameUploadBudget);
        }
        if self.upload_slice_bytes == 0 {
            return Err(StreamerError::ZeroUploadSliceBytes);
        }
        if self.max_in_flight == 0 {
            return Err(StreamerError::ZeroMaxInFlight);
        }
        if self.backoff_base_us == 0 || self.backoff_max_us < self.backoff_base_us {
            return Err(StreamerError::InvalidBackoffConfig);
        }
        Ok(())
    }
}

/// Per-frame telemetry returned by [`AssetStreamer::step_frame`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameReport {
    pub spent_us: u64,
    pub slices_uploaded: usize,
    pub chunks_committed: usize,
    pub chunks_evicted: usize,
    pub fetches_started: usize,
    pub fetches_cancelled: usize,
    pub fetch_failures: usize,
    pub corrupt_payloads: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadStage {
    Vertices(usize),
    Indices(usize),
    TextureBlob(usize),
    Commit,
}

#[derive(Debug)]
struct PendingUpload {
    render: DecodedRenderSection,
    vram_bytes: usize,
    stage: UploadStage,
    uploaded_any_slice: bool,
}

impl PendingUpload {
    /// Advance past any empty byte ranges so `self.stage` always points to real work or `Commit`.
    fn advance_empty_stages(&mut self) {
        loop {
            match self.stage {
                UploadStage::Vertices(off) => {
                    let len = self.render.vertices.len() * size_of::<RenderVertex>();
                    if off >= len {
                        self.stage = UploadStage::Indices(0);
                    } else {
                        break;
                    }
                }
                UploadStage::Indices(off) => {
                    let len = self.render.indices.len() * size_of::<u16>();
                    if off >= len {
                        self.stage = UploadStage::TextureBlob(0);
                    } else {
                        break;
                    }
                }
                UploadStage::TextureBlob(off) => {
                    if off >= self.render.texture_blob.len() {
                        self.stage = UploadStage::Commit;
                    } else {
                        break;
                    }
                }
                UploadStage::Commit => break,
            }
        }
    }
}

#[derive(Debug)]
struct ResidentChunk {
    render: DecodedRenderSection,
    vram_bytes: usize,
    last_used_frame: u64,
}

#[derive(Debug)]
enum ChunkEntry {
    InFlight {
        handle: ChunkRequestHandle,
        failures: u32,
    },
    ReadyToDecode {
        raw_bytes: Vec<u8>,
        failures: u32,
    },
    Uploading {
        upload: PendingUpload,
        failures: u32,
    },
    Backoff {
        failures: u32,
        next_retry_us: u64,
    },
    FailedFallback,
}

/// Deterministic, sim-isolated progressive chunk streamer.
#[derive(Debug)]
pub struct AssetStreamer {
    config: StreamerConfig,
    frame_index: u64,
    desired: BTreeMap<ChunkId, ChunkPriority>,
    entries: BTreeMap<ChunkId, ChunkEntry>,
    resident: BTreeMap<ChunkId, ResidentChunk>,
    resident_bytes: usize,
    last_slice_us: u64,
    last_commit_us: u64,
}

impl AssetStreamer {
    /// Construct a new [`AssetStreamer`] after validating `config`.
    pub fn new(config: StreamerConfig) -> Result<Self, StreamerError> {
        config.validate()?;
        Ok(Self {
            config,
            frame_index: 0,
            desired: BTreeMap::new(),
            entries: BTreeMap::new(),
            resident: BTreeMap::new(),
            resident_bytes: 0,
            last_slice_us: 0,
            last_commit_us: 0,
        })
    }

    /// Current configuration.
    #[inline]
    pub const fn config(&self) -> &StreamerConfig {
        &self.config
    }

    /// Total GPU VRAM bytes currently accounted to resident chunks.
    #[inline]
    pub const fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }

    /// Number of currently resident chunks.
    #[inline]
    pub fn resident_count(&self) -> usize {
        self.resident.len()
    }

    /// Replace the desired chunk set for the upcoming frame.
    ///
    /// Duplicate [`ChunkId`]s are merged by keeping the highest priority entry.
    /// Undesired in-flight fetches or partial uploads are cancelled on the next
    /// [`Self::step_frame`].
    pub fn set_desired_chunks(&mut self, desired: &[ChunkPriority]) {
        self.desired.clear();
        for &p in desired {
            self.desired
                .entry(p.id)
                .and_modify(|existing| {
                    if priority_key(p) < priority_key(*existing) {
                        *existing = p;
                    }
                })
                .or_insert(p);
        }
    }

    /// Immediately cancel any queued, in-flight, or partially uploaded work for `chunk_id`.
    ///
    /// Does not evict an already-resident chunk; resets failed/backoff state so a future
    /// request starts fresh.
    pub fn cancel_chunk<F: ChunkFetcher, S: GpuUploadSink>(
        &mut self,
        chunk_id: ChunkId,
        fetcher: &mut F,
        sink: &mut S,
    ) {
        self.desired.remove(&chunk_id);
        if let Some(entry) = self.entries.remove(&chunk_id) {
            match entry {
                ChunkEntry::InFlight { handle, .. } => {
                    fetcher.cancel_fetch(handle);
                }
                ChunkEntry::Uploading { upload, .. } => {
                    if upload.uploaded_any_slice {
                        sink.evict_chunk(chunk_id);
                    }
                }
                ChunkEntry::ReadyToDecode { .. }
                | ChunkEntry::Backoff { .. }
                | ChunkEntry::FailedFallback => {}
            }
        }
    }

    /// Query the current renderable state of `chunk_id`.
    ///
    /// Always returns [`ChunkRenderState::Resident`] or [`ChunkRenderState::Placeholder`];
    /// never blocks or panics.
    pub fn chunk_render_state(&self, chunk_id: ChunkId) -> ChunkRenderState<'_> {
        match self.resident.get(&chunk_id) {
            Some(chunk) => ChunkRenderState::Resident(&chunk.render),
            None => ChunkRenderState::Placeholder,
        }
    }

    /// Advance streaming for one frame at monotonic timestamp `now_us` (microseconds).
    ///
    /// Enforces:
    /// 1. Cancellation of undesired in-flight fetches and partial uploads.
    /// 2. Non-blocking polling of in-flight fetches.
    /// 3. Priority-ordered fetch dispatch up to `max_in_flight` (respecting backoff).
    /// 4. Time-sliced decode and GPU upload capped at `frame_upload_budget_us` (`<= 2 ms`).
    /// 5. LRU eviction enforcing `resident_bytes <= vram_budget_bytes` (`64–256 MiB`).
    pub fn step_frame<F: ChunkFetcher, S: GpuUploadSink>(
        &mut self,
        now_us: u64,
        fetcher: &mut F,
        sink: &mut S,
    ) -> FrameReport {
        self.frame_index = self.frame_index.saturating_add(1);
        let current_frame = self.frame_index;
        let mut report = FrameReport::default();

        // Touch LRU timestamps for all desired chunks that are already resident.
        for &id in self.desired.keys() {
            if let Some(res) = self.resident.get_mut(&id) {
                res.last_used_frame = current_frame;
            }
        }

        // 1. Cancel undesired in-flight fetches, queued decodes, and partial uploads.
        let undesired_active: Vec<ChunkId> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| {
                if self.desired.contains_key(&id) {
                    return None;
                }
                match entry {
                    ChunkEntry::InFlight { .. }
                    | ChunkEntry::ReadyToDecode { .. }
                    | ChunkEntry::Uploading { .. } => Some(id),
                    ChunkEntry::Backoff { .. } | ChunkEntry::FailedFallback => None,
                }
            })
            .collect();

        for id in undesired_active {
            if let Some(entry) = self.entries.remove(&id) {
                match entry {
                    ChunkEntry::InFlight { handle, .. } => {
                        fetcher.cancel_fetch(handle);
                        report.fetches_cancelled += 1;
                    }
                    ChunkEntry::Uploading { upload, .. } => {
                        if upload.uploaded_any_slice {
                            sink.evict_chunk(id);
                        }
                        report.fetches_cancelled += 1;
                    }
                    ChunkEntry::ReadyToDecode { .. } => {
                        report.fetches_cancelled += 1;
                    }
                    ChunkEntry::Backoff { .. } | ChunkEntry::FailedFallback => {}
                }
            }
        }

        // 2. Poll all currently in-flight fetches.
        let in_flight_ids: Vec<(ChunkId, ChunkRequestHandle, u32)> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| match *entry {
                ChunkEntry::InFlight { handle, failures } => Some((id, handle, failures)),
                _ => None,
            })
            .collect();

        for (id, handle, failures) in in_flight_ids {
            match fetcher.poll_fetch(handle) {
                FetchPoll::Pending => {}
                FetchPoll::Ready(raw_bytes) => {
                    self.entries.insert(
                        id,
                        ChunkEntry::ReadyToDecode {
                            raw_bytes,
                            failures,
                        },
                    );
                }
                FetchPoll::Failed(_err) => {
                    report.fetch_failures += 1;
                    self.schedule_backoff(id, failures, now_us);
                }
            }
        }

        // 3. Dispatch new fetches in strict priority order up to `max_in_flight`.
        let mut active_in_flight = self
            .entries
            .values()
            .filter(|e| matches!(e, ChunkEntry::InFlight { .. }))
            .count();

        if active_in_flight < self.config.max_in_flight {
            let mut candidates: Vec<ChunkPriority> = self
                .desired
                .values()
                .copied()
                .filter(|p| {
                    if self.resident.contains_key(&p.id) {
                        return false;
                    }
                    match self.entries.get(&p.id) {
                        None => true,
                        Some(ChunkEntry::Backoff { next_retry_us, .. }) => now_us >= *next_retry_us,
                        Some(
                            ChunkEntry::InFlight { .. }
                            | ChunkEntry::ReadyToDecode { .. }
                            | ChunkEntry::Uploading { .. }
                            | ChunkEntry::FailedFallback,
                        ) => false,
                    }
                })
                .collect();

            candidates.sort_by_key(|&p| priority_key(p));

            for p in candidates {
                if active_in_flight >= self.config.max_in_flight {
                    break;
                }
                let prev_failures = match self.entries.get(&p.id) {
                    Some(ChunkEntry::Backoff { failures, .. }) => *failures,
                    _ => 0,
                };
                let filename = p.id.filename();
                let handle = fetcher.start_fetch(p.id, &filename);
                self.entries.insert(
                    p.id,
                    ChunkEntry::InFlight {
                        handle,
                        failures: prev_failures,
                    },
                );
                active_in_flight += 1;
                report.fetches_started += 1;

                // Poll once immediately so instant/cached fetchers can start decoding this frame.
                match fetcher.poll_fetch(handle) {
                    FetchPoll::Pending => {}
                    FetchPoll::Ready(raw_bytes) => {
                        active_in_flight -= 1;
                        self.entries.insert(
                            p.id,
                            ChunkEntry::ReadyToDecode {
                                raw_bytes,
                                failures: prev_failures,
                            },
                        );
                    }
                    FetchPoll::Failed(_err) => {
                        active_in_flight -= 1;
                        report.fetch_failures += 1;
                        self.schedule_backoff(p.id, prev_failures, now_us);
                    }
                }
            }
        }

        // 4. Time-sliced decode of ready payloads within `frame_upload_budget_us`.
        let mut ready_ids: Vec<ChunkId> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| {
                matches!(entry, ChunkEntry::ReadyToDecode { .. }).then_some(id)
            })
            .collect();
        ready_ids.sort_by_key(|&id| self.priority_key_for(id));

        for id in ready_ids {
            let decode_cost = self.config.decode_cost_us;
            if report.spent_us > 0
                && report.spent_us.saturating_add(decode_cost) > self.config.frame_upload_budget_us
            {
                break;
            }
            let Some(ChunkEntry::ReadyToDecode {
                raw_bytes,
                failures,
            }) = self.entries.remove(&id)
            else {
                continue;
            };
            report.spent_us = report.spent_us.saturating_add(decode_cost);

            match decode_and_verify_chunk(id, &raw_bytes, self.config.vram_budget_bytes) {
                Ok((render, vram_bytes)) => {
                    self.entries.insert(
                        id,
                        ChunkEntry::Uploading {
                            upload: PendingUpload {
                                render,
                                vram_bytes,
                                stage: UploadStage::Vertices(0),
                                uploaded_any_slice: false,
                            },
                            failures,
                        },
                    );
                }
                Err(()) => {
                    report.corrupt_payloads += 1;
                    self.schedule_backoff(id, failures, now_us);
                }
            }
        }

        // 5. Time-sliced GPU upload & LRU-bounded commit within `frame_upload_budget_us`.
        let mut uploading_ids: Vec<ChunkId> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| matches!(entry, ChunkEntry::Uploading { .. }).then_some(id))
            .collect();
        uploading_ids.sort_by_key(|&id| self.priority_key_for(id));

        'upload_loop: for id in uploading_ids {
            while let Some(ChunkEntry::Uploading { upload, .. }) = self.entries.get_mut(&id) {
                upload.advance_empty_stages();
                let next_stage = upload.stage;
                let needed_vram = upload.vram_bytes;

                let est_us = match next_stage {
                    UploadStage::Commit => self.last_commit_us,
                    _ => self.last_slice_us,
                };
                if report.spent_us > 0
                    && report.spent_us.saturating_add(est_us) > self.config.frame_upload_budget_us
                {
                    break 'upload_loop;
                }

                // If we are about to commit, evict LRU resident chunks first so VRAM never exceeds budget.
                if matches!(next_stage, UploadStage::Commit) {
                    let evicted = self.evict_lru_for(needed_vram, sink);
                    report.chunks_evicted += evicted;
                }

                match self.upload_next_slice(id, sink) {
                    SliceOutcome::Uploaded {
                        elapsed_us,
                        committed,
                    } => {
                        report.spent_us = report.spent_us.saturating_add(elapsed_us);
                        report.slices_uploaded += 1;
                        if committed {
                            self.last_commit_us = elapsed_us;
                            report.chunks_committed += 1;
                            break;
                        }
                        self.last_slice_us = elapsed_us;
                        if report.spent_us >= self.config.frame_upload_budget_us {
                            break 'upload_loop;
                        }
                    }
                    SliceOutcome::Failed { failures } => {
                        report.fetch_failures += 1;
                        self.schedule_backoff(id, failures, now_us);
                        break;
                    }
                    SliceOutcome::Missing => break,
                }
            }
        }

        report
    }

    fn priority_key_for(&self, id: ChunkId) -> (Reverse<bool>, u64, ChunkId) {
        self.desired
            .get(&id)
            .copied()
            .map(priority_key)
            .unwrap_or((Reverse(false), u64::MAX, id))
    }

    fn schedule_backoff(&mut self, id: ChunkId, prev_failures: u32, now_us: u64) {
        let failures = prev_failures.saturating_add(1);
        if failures >= self.config.max_retries {
            self.entries.insert(id, ChunkEntry::FailedFallback);
            return;
        }
        let shift = failures.saturating_sub(1).min(63);
        let mult = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
        let delay = self
            .config
            .backoff_base_us
            .saturating_mul(mult)
            .min(self.config.backoff_max_us);
        let next_retry_us = now_us.saturating_add(delay);
        self.entries.insert(
            id,
            ChunkEntry::Backoff {
                failures,
                next_retry_us,
            },
        );
    }

    fn evict_lru_for<S: GpuUploadSink>(&mut self, incoming_bytes: usize, sink: &mut S) -> usize {
        let mut evicted = 0usize;
        let visible_set: BTreeSet<ChunkId> = self
            .desired
            .values()
            .filter(|p| p.visible)
            .map(|p| p.id)
            .collect();

        while self.resident_bytes.saturating_add(incoming_bytes) > self.config.vram_budget_bytes {
            // Prefer evicting non-visible LRU chunks first; fall back to oldest visible chunk.
            let victim = self
                .resident
                .iter()
                .min_by_key(|&(&id, chunk)| (visible_set.contains(&id), chunk.last_used_frame, id))
                .map(|(&id, _)| id);

            let Some(victim_id) = victim else {
                break;
            };
            if let Some(removed) = self.resident.remove(&victim_id) {
                self.resident_bytes = self.resident_bytes.saturating_sub(removed.vram_bytes);
                sink.evict_chunk(victim_id);
                evicted += 1;
            }
        }
        evicted
    }

    fn upload_next_slice<S: GpuUploadSink>(&mut self, id: ChunkId, sink: &mut S) -> SliceOutcome {
        let slice_limit = self.config.upload_slice_bytes;
        let Some(ChunkEntry::Uploading { upload, failures }) = self.entries.get_mut(&id) else {
            return SliceOutcome::Missing;
        };
        let failures_copy = *failures;

        // Advance past empty sections deterministically so we never emit 0-byte slices.
        loop {
            match upload.stage {
                UploadStage::Vertices(off) => {
                    let bytes: &[u8] = cast_slice(&upload.render.vertices);
                    if off >= bytes.len() {
                        upload.stage = UploadStage::Indices(0);
                        continue;
                    }
                    let end = off.saturating_add(slice_limit).min(bytes.len());
                    match sink.upload_slice(UploadSlice::Vertices {
                        chunk_id: id,
                        offset_bytes: off,
                        data: &bytes[off..end],
                    }) {
                        Ok(elapsed_us) => {
                            upload.uploaded_any_slice = true;
                            upload.stage = if end >= bytes.len() {
                                UploadStage::Indices(0)
                            } else {
                                UploadStage::Vertices(end)
                            };
                            return SliceOutcome::Uploaded {
                                elapsed_us,
                                committed: false,
                            };
                        }
                        Err(_) => {
                            if upload.uploaded_any_slice {
                                sink.evict_chunk(id);
                            }
                            self.entries.remove(&id);
                            return SliceOutcome::Failed {
                                failures: failures_copy,
                            };
                        }
                    }
                }
                UploadStage::Indices(off) => {
                    let bytes: &[u8] = cast_slice(&upload.render.indices);
                    if off >= bytes.len() {
                        upload.stage = UploadStage::TextureBlob(0);
                        continue;
                    }
                    let end = off.saturating_add(slice_limit).min(bytes.len());
                    match sink.upload_slice(UploadSlice::Indices {
                        chunk_id: id,
                        offset_bytes: off,
                        data: &bytes[off..end],
                    }) {
                        Ok(elapsed_us) => {
                            upload.uploaded_any_slice = true;
                            upload.stage = if end >= bytes.len() {
                                UploadStage::TextureBlob(0)
                            } else {
                                UploadStage::Indices(end)
                            };
                            return SliceOutcome::Uploaded {
                                elapsed_us,
                                committed: false,
                            };
                        }
                        Err(_) => {
                            if upload.uploaded_any_slice {
                                sink.evict_chunk(id);
                            }
                            self.entries.remove(&id);
                            return SliceOutcome::Failed {
                                failures: failures_copy,
                            };
                        }
                    }
                }
                UploadStage::TextureBlob(off) => {
                    let bytes = upload.render.texture_blob.as_slice();
                    if off >= bytes.len() {
                        upload.stage = UploadStage::Commit;
                        continue;
                    }
                    let end = off.saturating_add(slice_limit).min(bytes.len());
                    match sink.upload_slice(UploadSlice::TextureBlob {
                        chunk_id: id,
                        offset_bytes: off,
                        data: &bytes[off..end],
                    }) {
                        Ok(elapsed_us) => {
                            upload.uploaded_any_slice = true;
                            upload.stage = if end >= bytes.len() {
                                UploadStage::Commit
                            } else {
                                UploadStage::TextureBlob(end)
                            };
                            return SliceOutcome::Uploaded {
                                elapsed_us,
                                committed: false,
                            };
                        }
                        Err(_) => {
                            if upload.uploaded_any_slice {
                                sink.evict_chunk(id);
                            }
                            self.entries.remove(&id);
                            return SliceOutcome::Failed {
                                failures: failures_copy,
                            };
                        }
                    }
                }
                UploadStage::Commit => {
                    let vram_bytes = upload.vram_bytes;
                    match sink.upload_slice(UploadSlice::Commit {
                        chunk_id: id,
                        vram_bytes,
                    }) {
                        Ok(elapsed_us) => {
                            let Some(ChunkEntry::Uploading { upload, .. }) =
                                self.entries.remove(&id)
                            else {
                                return SliceOutcome::Missing;
                            };
                            self.resident_bytes =
                                self.resident_bytes.saturating_add(upload.vram_bytes);
                            self.resident.insert(
                                id,
                                ResidentChunk {
                                    render: upload.render,
                                    vram_bytes: upload.vram_bytes,
                                    last_used_frame: self.frame_index,
                                },
                            );
                            return SliceOutcome::Uploaded {
                                elapsed_us,
                                committed: true,
                            };
                        }
                        Err(_) => {
                            if upload.uploaded_any_slice {
                                sink.evict_chunk(id);
                            }
                            self.entries.remove(&id);
                            return SliceOutcome::Failed {
                                failures: failures_copy,
                            };
                        }
                    }
                }
            }
        }
    }
}

enum SliceOutcome {
    Uploaded { elapsed_us: u64, committed: bool },
    Failed { failures: u32 },
    Missing,
}

#[inline]
fn priority_key(p: ChunkPriority) -> (Reverse<bool>, u64, ChunkId) {
    (Reverse(p.visible), p.distance_sq, p.id)
}

/// Fail-closed verification & decode of a `chunk_<blake3>.lpak` payload.
fn decode_and_verify_chunk(
    expected_id: ChunkId,
    raw_bytes: &[u8],
    vram_budget_bytes: usize,
) -> Result<(DecodedRenderSection, usize), ()> {
    let archive = LpakArchive::parse(raw_bytes).map_err(|_| ())?;
    if archive.pack_kind() != PackKind::Chunk {
        return Err(());
    }
    if archive.header().content_hash != expected_id.0 {
        return Err(());
    }
    let Some(render) = archive.decode_render().map_err(|_| ())? else {
        return Err(());
    };

    let vert_bytes = render
        .vertices
        .len()
        .checked_mul(size_of::<RenderVertex>())
        .ok_or(())?;
    let idx_bytes = render
        .indices
        .len()
        .checked_mul(size_of::<u16>())
        .ok_or(())?;
    let actual_bytes = vert_bytes
        .checked_add(idx_bytes)
        .and_then(|b| b.checked_add(render.texture_blob.len()))
        .ok_or(())?;
    let declared_bytes = usize::try_from(render.header.total_vram_bytes).map_err(|_| ())?;
    let vram_bytes = actual_bytes.max(declared_bytes).max(1);
    if vram_bytes > vram_budget_bytes {
        return Err(());
    }

    Ok((render, vram_bytes))
}
