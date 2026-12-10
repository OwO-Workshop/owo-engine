//! Progressive browser chunk fetcher (`fetch()` + `AbortController` + Cache API/IndexedDB).
//!
//! Implements [`owo_engine_asset::ChunkFetcher`] with strict fail-closed filename
//! validation (`chunk_<64-hex>.lpak`), request cancellation, and graceful fallback
//! when browser cache storage is unavailable or hits quota limits.

use core::fmt;
use std::collections::BTreeMap;

use owo_engine_asset::{ChunkFetcher, ChunkId, ChunkRequestHandle, FetchError, FetchPoll};

/// Canonical prefix for streamed visual chunk archives.
const CHUNK_PREFIX: &str = "chunk_";
/// Canonical suffix for streamed visual chunk archives.
const CHUNK_SUFFIX: &str = ".lpak";
/// Exact expected byte length of `chunk_<64-lowercase-hex>.lpak`.
const EXPECTED_CHUNK_FILENAME_LEN: usize = CHUNK_PREFIX.len() + 64 + CHUNK_SUFFIX.len();

/// Validation error returned by [`validate_chunk_filename`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkFilenameError {
    /// Filename contained NUL or ASCII control bytes.
    ControlChar,
    /// Filename contained path traversal (`..`) or path separator (`/`, `\`).
    PathTraversal,
    /// Filename did not match `chunk_<64-lowercase-hex>.lpak`.
    InvalidFormat,
    /// Filename did not match the requested [`ChunkId`]'s canonical `blake3` hex digest.
    ChunkIdMismatch,
}

impl fmt::Display for ChunkFilenameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControlChar => write!(f, "chunk filename contains control character"),
            Self::PathTraversal => write!(f, "chunk filename contains path separator or traversal"),
            Self::InvalidFormat => {
                write!(f, "chunk filename does not match chunk_<64-hex>.lpak")
            }
            Self::ChunkIdMismatch => write!(f, "chunk filename does not match ChunkId digest"),
        }
    }
}

impl std::error::Error for ChunkFilenameError {}

/// Fail-closed validation of a streamed chunk filename against its content-addressed [`ChunkId`].
///
/// Rejects NUL/control chars, `/`, `\`, `..`, wrong length/format, or any digest mismatch.
pub fn validate_chunk_filename(
    chunk_id: ChunkId,
    filename: &str,
) -> Result<(), ChunkFilenameError> {
    if filename.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err(ChunkFilenameError::ControlChar);
    }
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(ChunkFilenameError::PathTraversal);
    }
    if filename.len() != EXPECTED_CHUNK_FILENAME_LEN {
        return Err(ChunkFilenameError::InvalidFormat);
    }
    let Some(rest) = filename.strip_prefix(CHUNK_PREFIX) else {
        return Err(ChunkFilenameError::InvalidFormat);
    };
    let Some(hex) = rest.strip_suffix(CHUNK_SUFFIX) else {
        return Err(ChunkFilenameError::InvalidFormat);
    };
    if !hex
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ChunkFilenameError::InvalidFormat);
    }
    if filename != chunk_id.filename() {
        return Err(ChunkFilenameError::ChunkIdMismatch);
    }
    Ok(())
}

/// Non-fatal cache storage errors that trigger graceful fallback to direct network `fetch()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheError {
    /// Browser Cache API or IndexedDB storage quota was exceeded.
    QuotaExceeded,
    /// Cache API or IndexedDB is disabled (e.g. private browsing / restricted origin).
    Unavailable,
    /// Underlying storage read/write failed.
    Io,
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for CacheError {}

/// Synchronous cache seam backing [`WebChunkFetcher`] (Cache API / IndexedDB / in-memory).
///
/// All errors are non-fatal: [`WebChunkFetcher`] degrades gracefully to direct fetch.
pub trait ChunkCache {
    /// Look up cached bytes for a validated `chunk_<64-hex>.lpak` filename.
    fn get(&mut self, filename: &str) -> Result<Option<Vec<u8>>, CacheError>;

    /// Persist fetched chunk bytes for a validated `chunk_<64-hex>.lpak` filename.
    fn put(&mut self, filename: &str, bytes: &[u8]) -> Result<(), CacheError>;
}

/// No-op cache implementation (always misses; never errors).
#[derive(Clone, Copy, Debug, Default)]
pub struct NullChunkCache;

impl ChunkCache for NullChunkCache {
    fn get(&mut self, _filename: &str) -> Result<Option<Vec<u8>>, CacheError> {
        Ok(None)
    }

    fn put(&mut self, _filename: &str, _bytes: &[u8]) -> Result<(), CacheError> {
        Ok(())
    }
}

/// Deterministic in-memory cache with optional byte capacity for tests and native harnesses.
#[derive(Clone, Debug)]
pub struct MemoryChunkCache {
    entries: BTreeMap<String, Vec<u8>>,
    max_bytes: usize,
    used_bytes: usize,
}

impl MemoryChunkCache {
    /// Construct an in-memory cache bounded to `max_bytes`.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            max_bytes,
            used_bytes: 0,
        }
    }

    /// Number of cached chunk entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total cached bytes currently stored.
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }
}

impl ChunkCache for MemoryChunkCache {
    fn get(&mut self, filename: &str) -> Result<Option<Vec<u8>>, CacheError> {
        Ok(self.entries.get(filename).cloned())
    }

    fn put(&mut self, filename: &str, bytes: &[u8]) -> Result<(), CacheError> {
        let prev_len = self.entries.get(filename).map_or(0, Vec::len);
        let next_used = self
            .used_bytes
            .saturating_sub(prev_len)
            .saturating_add(bytes.len());
        if next_used > self.max_bytes {
            return Err(CacheError::QuotaExceeded);
        }
        self.used_bytes = next_used;
        self.entries.insert(filename.to_owned(), bytes.to_vec());
        Ok(())
    }
}

/// Non-blocking transport seam (`fetch()` + `AbortController` on `wasm32`, mocks on native).
pub trait ChunkTransport {
    /// Start fetching `url` and return a transport request id.
    fn start(&mut self, url: &str) -> Result<u64, FetchError>;

    /// Poll an in-flight transport request without blocking.
    fn poll(&mut self, transport_id: u64) -> FetchPoll;

    /// Abort an in-flight transport request (`AbortController::abort()` on `wasm32`).
    fn abort(&mut self, transport_id: u64);

    /// Whether transport-managed browser cache storage degraded to network-only fallback.
    fn is_cache_degraded(&self) -> bool {
        false
    }
}

/// Read-only observability counters for [`WebChunkFetcher`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FetcherStats {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_errors: u64,
    pub network_fetches: u64,
    pub aborted_count: u64,
    pub invalid_filename_rejections: u64,
    pub cache_degraded: bool,
}

enum RequestState {
    Immediate(FetchPoll),
    InFlight { transport_id: u64, filename: String },
}

/// Progressive chunk fetcher combining path-guarded URLs, `AbortController` cancellation,
/// and graceful Cache API / IndexedDB fallback.
pub struct WebChunkFetcher<T: ChunkTransport, C: ChunkCache> {
    base_url: String,
    transport: T,
    cache: C,
    next_handle: u64,
    requests: BTreeMap<ChunkRequestHandle, RequestState>,
    stats: FetcherStats,
}

impl<T: ChunkTransport, C: ChunkCache> WebChunkFetcher<T, C> {
    /// Construct a fetcher rooted at `base_url` (control chars rejected fail-closed to `"."`).
    pub fn new(base_url: &str, transport: T, cache: C) -> Self {
        let sanitized = sanitize_base_url(base_url);
        Self {
            base_url: sanitized,
            transport,
            cache,
            next_handle: 1,
            requests: BTreeMap::new(),
            stats: FetcherStats::default(),
        }
    }

    /// Sanitized base URL used to resolve `chunk_<64-hex>.lpak` filenames.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Current observability counters (combining cache and transport degradation state).
    pub fn stats(&self) -> FetcherStats {
        let mut stats = self.stats;
        stats.cache_degraded |= self.transport.is_cache_degraded();
        stats
    }

    /// Borrow the underlying transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Mutably borrow the underlying transport.
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Borrow the underlying cache.
    pub fn cache(&self) -> &C {
        &self.cache
    }

    /// Mutably borrow the underlying cache.
    pub fn cache_mut(&mut self) -> &mut C {
        &mut self.cache
    }

    fn alloc_handle(&mut self) -> ChunkRequestHandle {
        let id = self.next_handle;
        self.next_handle = self.next_handle.saturating_add(1);
        ChunkRequestHandle(id)
    }

    fn resolve_url(&self, filename: &str) -> String {
        format!("{}/{filename}", self.base_url)
    }
}

impl<T: ChunkTransport, C: ChunkCache> ChunkFetcher for WebChunkFetcher<T, C> {
    fn start_fetch(&mut self, chunk_id: ChunkId, filename: &str) -> ChunkRequestHandle {
        let handle = self.alloc_handle();

        if validate_chunk_filename(chunk_id, filename).is_err() {
            self.stats.invalid_filename_rejections =
                self.stats.invalid_filename_rejections.saturating_add(1);
            self.requests.insert(
                handle,
                RequestState::Immediate(FetchPoll::Failed(FetchError::NotFound)),
            );
            return handle;
        }

        match self.cache.get(filename) {
            Ok(Some(bytes)) => {
                self.stats.cache_hits = self.stats.cache_hits.saturating_add(1);
                self.requests
                    .insert(handle, RequestState::Immediate(FetchPoll::Ready(bytes)));
                return handle;
            }
            Ok(None) => {
                self.stats.cache_misses = self.stats.cache_misses.saturating_add(1);
            }
            Err(_) => {
                self.stats.cache_errors = self.stats.cache_errors.saturating_add(1);
                self.stats.cache_degraded = true;
            }
        }

        let url = self.resolve_url(filename);
        self.stats.network_fetches = self.stats.network_fetches.saturating_add(1);
        match self.transport.start(&url) {
            Ok(transport_id) => {
                self.requests.insert(
                    handle,
                    RequestState::InFlight {
                        transport_id,
                        filename: filename.to_owned(),
                    },
                );
            }
            Err(err) => {
                self.requests
                    .insert(handle, RequestState::Immediate(FetchPoll::Failed(err)));
            }
        }
        handle
    }

    fn poll_fetch(&mut self, handle: ChunkRequestHandle) -> FetchPoll {
        let Some(state) = self.requests.remove(&handle) else {
            return FetchPoll::Failed(FetchError::Cancelled);
        };

        match state {
            RequestState::Immediate(poll) => poll,
            RequestState::InFlight {
                transport_id,
                filename,
            } => match self.transport.poll(transport_id) {
                FetchPoll::Pending => {
                    self.requests.insert(
                        handle,
                        RequestState::InFlight {
                            transport_id,
                            filename,
                        },
                    );
                    FetchPoll::Pending
                }
                FetchPoll::Ready(bytes) => {
                    if self.cache.put(&filename, &bytes).is_err() {
                        self.stats.cache_errors = self.stats.cache_errors.saturating_add(1);
                        self.stats.cache_degraded = true;
                    }
                    FetchPoll::Ready(bytes)
                }
                FetchPoll::Failed(err) => FetchPoll::Failed(err),
            },
        }
    }

    fn cancel_fetch(&mut self, handle: ChunkRequestHandle) {
        if let Some(RequestState::InFlight { transport_id, .. }) = self.requests.remove(&handle) {
            self.transport.abort(transport_id);
            self.stats.aborted_count = self.stats.aborted_count.saturating_add(1);
        }
    }
}

fn sanitize_base_url(base_url: &str) -> String {
    if base_url.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return ".".to_owned();
    }
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        ".".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(all(target_arch = "wasm32", feature = "wasm-bindgen-glue"))]
mod browser {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;

    use owo_engine_asset::{FetchError, FetchPoll};
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{AbortController, RequestInit, RequestMode, Response};

    use super::ChunkTransport;

    const CACHE_NAME: &str = "owo-engine-chunks-v1";

    struct BrowserInFlight {
        controller: AbortController,
        state: Rc<RefCell<FetchPoll>>,
    }

    /// `wasm32-unknown-unknown` transport backed by `fetch()`, `AbortController`, and Cache API.
    ///
    /// Cache API errors (e.g. private browsing or quota exceeded) degrade gracefully to direct
    /// network `fetch()` without panicking or failing the chunk request.
    pub struct BrowserFetchTransport {
        next_id: u64,
        in_flight: BTreeMap<u64, BrowserInFlight>,
        cache_degraded: Rc<Cell<bool>>,
    }

    impl Default for BrowserFetchTransport {
        fn default() -> Self {
            Self::new()
        }
    }

    impl BrowserFetchTransport {
        /// Construct a new browser fetch transport.
        pub fn new() -> Self {
            Self {
                next_id: 1,
                in_flight: BTreeMap::new(),
                cache_degraded: Rc::new(Cell::new(false)),
            }
        }

        /// Whether any browser Cache API operation degraded to network-only fallback.
        pub fn is_cache_degraded(&self) -> bool {
            self.cache_degraded.get()
        }
    }

    impl ChunkTransport for BrowserFetchTransport {
        fn start(&mut self, url: &str) -> Result<u64, FetchError> {
            let controller = AbortController::new().map_err(|_| FetchError::Network)?;
            let signal = controller.signal();
            let state = Rc::new(RefCell::new(FetchPoll::Pending));
            let state_clone = Rc::clone(&state);
            let cache_degraded = Rc::clone(&self.cache_degraded);
            let url_owned = url.to_owned();

            wasm_bindgen_futures::spawn_local(async move {
                let outcome = fetch_with_cache_fallback(&url_owned, &signal, &cache_degraded).await;
                let mut slot = state_clone.borrow_mut();
                if matches!(*slot, FetchPoll::Pending) {
                    *slot = outcome;
                }
            });

            let id = self.next_id;
            self.next_id = self.next_id.saturating_add(1);
            self.in_flight
                .insert(id, BrowserInFlight { controller, state });
            Ok(id)
        }

        fn poll(&mut self, transport_id: u64) -> FetchPoll {
            let Some(entry) = self.in_flight.get(&transport_id) else {
                return FetchPoll::Failed(FetchError::Cancelled);
            };
            let current = entry.state.borrow().clone();
            if !matches!(current, FetchPoll::Pending) {
                self.in_flight.remove(&transport_id);
            }
            current
        }

        fn abort(&mut self, transport_id: u64) {
            if let Some(entry) = self.in_flight.remove(&transport_id) {
                entry.controller.abort();
                *entry.state.borrow_mut() = FetchPoll::Failed(FetchError::Cancelled);
            }
        }

        fn is_cache_degraded(&self) -> bool {
            self.cache_degraded.get()
        }
    }

    async fn fetch_with_cache_fallback(
        url: &str,
        signal: &web_sys::AbortSignal,
        cache_degraded: &Cell<bool>,
    ) -> FetchPoll {
        if signal.aborted() {
            return FetchPoll::Failed(FetchError::Cancelled);
        }

        let Some(window) = web_sys::window() else {
            return FetchPoll::Failed(FetchError::Network);
        };

        // Best-effort Cache API lookup; any error degrades silently to network fetch.
        let opened_cache = match window.caches() {
            Ok(storage) => match JsFuture::from(storage.open(CACHE_NAME)).await {
                Ok(val) => val.dyn_into::<web_sys::Cache>().ok(),
                Err(_) => {
                    cache_degraded.set(true);
                    None
                }
            },
            Err(_) => {
                cache_degraded.set(true);
                None
            }
        };

        if let Some(ref cache) = opened_cache {
            match JsFuture::from(cache.match_with_str(url)).await {
                Ok(val) if !val.is_undefined() => {
                    if let Ok(resp) = val.dyn_into::<Response>()
                        && let Ok(bytes) = response_to_bytes(&resp).await
                    {
                        return FetchPoll::Ready(bytes);
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    cache_degraded.set(true);
                }
            }
        }

        if signal.aborted() {
            return FetchPoll::Failed(FetchError::Cancelled);
        }

        let init = RequestInit::new();
        init.set_method("GET");
        init.set_mode(RequestMode::Cors);
        init.set_signal(Some(signal));

        let resp_val = match JsFuture::from(window.fetch_with_str_and_init(url, &init)).await {
            Ok(v) => v,
            Err(_) => {
                return if signal.aborted() {
                    FetchPoll::Failed(FetchError::Cancelled)
                } else {
                    FetchPoll::Failed(FetchError::Network)
                };
            }
        };

        let Ok(resp) = resp_val.dyn_into::<Response>() else {
            return FetchPoll::Failed(FetchError::Network);
        };

        let status = resp.status();
        if status == 404 {
            return FetchPoll::Failed(FetchError::NotFound);
        }
        if !resp.ok() {
            return FetchPoll::Failed(FetchError::Network);
        }

        if let Some(ref cache) = opened_cache
            && let Ok(cloned) = resp.clone()
            && JsFuture::from(cache.put_with_str(url, &cloned))
                .await
                .is_err()
        {
            cache_degraded.set(true);
        }

        match response_to_bytes(&resp).await {
            Ok(bytes) => FetchPoll::Ready(bytes),
            Err(err) => FetchPoll::Failed(err),
        }
    }

    async fn response_to_bytes(resp: &Response) -> Result<Vec<u8>, FetchError> {
        let promise = resp.array_buffer().map_err(|_| FetchError::Network)?;
        let ab = JsFuture::from(promise)
            .await
            .map_err(|_| FetchError::Network)?;
        Ok(js_sys::Uint8Array::new(&ab).to_vec())
    }
}

#[cfg(all(target_arch = "wasm32", feature = "wasm-bindgen-glue"))]
pub use browser::BrowserFetchTransport;
