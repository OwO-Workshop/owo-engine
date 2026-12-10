//! Tier 2 (Integration, 1-5 s): `WebChunkFetcher` (`fetch`/`AbortController`/Cache API
//! graceful fallback), `WebShell` audio + streamer wiring, and Node verification of the
//! ~10-line dual-WASM `loader.js` fallback (`RNDR-07`, `RULE-030`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use owo_engine_asset::{ChunkFetcher, ChunkId, FetchError, FetchPoll};
use owo_engine_audio::{AudioBackend, AudioCommand, AudioLimits, NullAudioBackend};
use owo_engine_web::{
    CacheError, ChunkCache, ChunkTransport, HUD_FLAG_CACHE_DEGRADED, HUD_FLAG_STREAMER_BUSY,
    MemoryChunkCache, WasmBackendKind, WebChunkFetcher, WebShell,
};

struct MockTransport {
    next_id: u64,
    responses: BTreeMap<String, Vec<u8>>,
    in_flight: BTreeMap<u64, FetchPoll>,
    aborted: Vec<u64>,
    started_urls: Vec<String>,
}

impl MockTransport {
    fn new() -> Self {
        Self {
            next_id: 1,
            responses: BTreeMap::new(),
            in_flight: BTreeMap::new(),
            aborted: Vec::new(),
            started_urls: Vec::new(),
        }
    }

    fn insert_ok(&mut self, url: &str, bytes: Vec<u8>) {
        self.responses.insert(url.to_owned(), bytes);
    }

    fn complete(&mut self, id: u64, poll: FetchPoll) {
        self.in_flight.insert(id, poll);
    }
}

impl ChunkTransport for MockTransport {
    fn start(&mut self, url: &str) -> Result<u64, FetchError> {
        self.started_urls.push(url.to_owned());
        let id = self.next_id;
        self.next_id += 1;
        let initial = if self.responses.contains_key(url) {
            FetchPoll::Pending
        } else {
            FetchPoll::Failed(FetchError::NotFound)
        };
        self.in_flight.insert(id, initial);
        Ok(id)
    }

    fn poll(&mut self, transport_id: u64) -> FetchPoll {
        self.in_flight
            .get(&transport_id)
            .cloned()
            .unwrap_or(FetchPoll::Failed(FetchError::Cancelled))
    }

    fn abort(&mut self, transport_id: u64) {
        self.aborted.push(transport_id);
        self.in_flight
            .insert(transport_id, FetchPoll::Failed(FetchError::Cancelled));
    }
}

struct QuotaFailingCache {
    fail_get: bool,
    fail_put: bool,
}

impl ChunkCache for QuotaFailingCache {
    fn get(&mut self, _filename: &str) -> Result<Option<Vec<u8>>, CacheError> {
        if self.fail_get {
            Err(CacheError::Unavailable)
        } else {
            Ok(None)
        }
    }

    fn put(&mut self, _filename: &str, _bytes: &[u8]) -> Result<(), CacheError> {
        if self.fail_put {
            Err(CacheError::QuotaExceeded)
        } else {
            Ok(())
        }
    }
}

#[test]
fn chunk_fetcher_caches_hits_and_supports_abort_cancellation() {
    let chunk_id = ChunkId([0x11; 32]);
    let filename = chunk_id.filename();
    let expected_url = format!("./assets/{filename}");
    let payload = b"LPAK_CHUNK_PAYLOAD".to_vec();

    let mut transport = MockTransport::new();
    transport.insert_ok(&expected_url, payload.clone());
    let cache = MemoryChunkCache::new(1024);

    let mut fetcher = WebChunkFetcher::new("./assets/", transport, cache);
    assert_eq!(fetcher.base_url(), "./assets");

    // 1. First fetch misses cache and goes to network transport.
    let h1 = fetcher.start_fetch(chunk_id, &filename);
    assert_eq!(fetcher.poll_fetch(h1), FetchPoll::Pending);
    fetcher
        .transport_mut()
        .complete(1, FetchPoll::Ready(payload.clone()));
    assert_eq!(fetcher.poll_fetch(h1), FetchPoll::Ready(payload.clone()));
    assert_eq!(fetcher.stats().cache_misses, 1);
    assert_eq!(fetcher.stats().network_fetches, 1);
    assert_eq!(fetcher.cache().len(), 1);

    // 2. Second fetch hits cache with zero additional network requests.
    let h2 = fetcher.start_fetch(chunk_id, &filename);
    assert_eq!(fetcher.poll_fetch(h2), FetchPoll::Ready(payload));
    assert_eq!(fetcher.stats().cache_hits, 1);
    assert_eq!(fetcher.stats().network_fetches, 1);

    // 3. Cancellation invokes transport.abort() (`AbortController::abort()`).
    let chunk2 = ChunkId([0x22; 32]);
    let fn2 = chunk2.filename();
    let url2 = format!("./assets/{fn2}");
    fetcher.transport_mut().insert_ok(&url2, vec![1, 2, 3]);
    let h3 = fetcher.start_fetch(chunk2, &fn2);
    assert_eq!(fetcher.poll_fetch(h3), FetchPoll::Pending);
    fetcher.cancel_fetch(h3);
    assert_eq!(
        fetcher.poll_fetch(h3),
        FetchPoll::Failed(FetchError::Cancelled)
    );
    assert_eq!(fetcher.stats().aborted_count, 1);
    assert_eq!(fetcher.transport().aborted, vec![2]);
}

#[test]
fn chunk_fetcher_degrades_gracefully_on_cache_quota_and_unavailable_errors() {
    let chunk_id = ChunkId([0x33; 32]);
    let filename = chunk_id.filename();
    let url = format!("./chunks/{filename}");
    let payload = vec![0xDE, 0xAD, 0xBE, 0xEF];

    let mut transport = MockTransport::new();
    transport.insert_ok(&url, payload.clone());
    let cache = QuotaFailingCache {
        fail_get: true,
        fail_put: true,
    };

    let mut fetcher = WebChunkFetcher::new("./chunks", transport, cache);
    let h = fetcher.start_fetch(chunk_id, &filename);
    fetcher
        .transport_mut()
        .complete(1, FetchPoll::Ready(payload.clone()));

    // Despite both get() and put() failing, payload is still delivered cleanly.
    assert_eq!(fetcher.poll_fetch(h), FetchPoll::Ready(payload));
    assert!(fetcher.stats().cache_degraded);
    assert_eq!(fetcher.stats().cache_errors, 2);

    // WebShell reflects degraded cache in HUD flags.
    let mut shell = WebShell::boot(WasmBackendKind::WebGpu, "");
    shell.sync_streamer_stats(1, 0, 4096, fetcher.stats().cache_degraded);
    assert!(shell.hud().has_flag(HUD_FLAG_CACHE_DEGRADED));
    assert!(!shell.hud().has_flag(HUD_FLAG_STREAMER_BUSY));

    // One-way audio sink drains cleanly into NullAudioBackend.
    let mut audio = NullAudioBackend::new(AudioLimits::default());
    shell.push_audio_command(AudioCommand::SetMasterGain(0.5));
    shell.drain_audio_into(&mut audio);
    assert_eq!(audio.stats().events_accepted, 1);
}

#[test]
fn dual_wasm_js_loader_falls_back_cleanly_in_node() {
    let test_script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("web")
        .join("loader.test.mjs");
    let output = Command::new("node").arg(&test_script).output();
    let Ok(out) = output else {
        // Skip only if `node` is absent in a minimal Rust-only container.
        return;
    };
    assert!(
        out.status.success(),
        "node loader.test.mjs failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
