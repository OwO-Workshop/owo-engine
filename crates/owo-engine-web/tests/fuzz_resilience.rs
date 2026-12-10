//! Tier 4 (Agent Fuzzing): Fuzz malformed `#tape=` hash fragments, aborted chunk
//! `fetch()` calls, and IndexedDB/Cache API quota failures to verify graceful fallback
//! with zero uncaught panics (`RNDR-07`, `RULE-030`).

use std::collections::BTreeMap;

use owo_engine_asset::{ChunkFetcher, ChunkId, FetchError, FetchPoll};
use owo_engine_sim::{encode_tape_fragment, record_reference_tape};
use owo_engine_web::{
    CacheError, ChunkCache, ChunkTransport, DeepLinkOutcome, HUD_FLAG_DEEP_LINK_ERROR,
    HUD_FLAG_REPLAY_ACTIVE, ShellReplayState, WasmBackendKind, WebChunkFetcher, WebShell,
    parse_tape_deep_link,
};

struct Xorshift64(u64);

impl Xorshift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound.max(1)
    }
}

struct FuzzTransport {
    next_id: u64,
    in_flight: BTreeMap<u64, FetchPoll>,
    abort_count: usize,
}

impl FuzzTransport {
    fn new() -> Self {
        Self {
            next_id: 1,
            in_flight: BTreeMap::new(),
            abort_count: 0,
        }
    }
}

impl ChunkTransport for FuzzTransport {
    fn start(&mut self, _url: &str) -> Result<u64, FetchError> {
        let id = self.next_id;
        self.next_id += 1;
        self.in_flight.insert(id, FetchPoll::Pending);
        Ok(id)
    }

    fn poll(&mut self, transport_id: u64) -> FetchPoll {
        self.in_flight
            .get(&transport_id)
            .cloned()
            .unwrap_or(FetchPoll::Failed(FetchError::Cancelled))
    }

    fn abort(&mut self, transport_id: u64) {
        self.abort_count += 1;
        self.in_flight
            .insert(transport_id, FetchPoll::Failed(FetchError::Cancelled));
    }
}

struct FlakyQuotaCache {
    rng: Xorshift64,
    store: BTreeMap<String, Vec<u8>>,
}

impl ChunkCache for FlakyQuotaCache {
    fn get(&mut self, filename: &str) -> Result<Option<Vec<u8>>, CacheError> {
        match self.rng.next_usize(4) {
            0 => Err(CacheError::Unavailable),
            1 => Err(CacheError::Io),
            _ => Ok(self.store.get(filename).cloned()),
        }
    }

    fn put(&mut self, filename: &str, bytes: &[u8]) -> Result<(), CacheError> {
        match self.rng.next_usize(3) {
            0 => Err(CacheError::QuotaExceeded),
            1 => Err(CacheError::Io),
            _ => {
                self.store.insert(filename.to_owned(), bytes.to_vec());
                Ok(())
            }
        }
    }
}

#[test]
fn fuzz_malformed_tape_fragments_never_panic_and_fall_back_gracefully() {
    let mut rng = Xorshift64(0x5EED_CAFE_BABE_1234);
    let alphabet =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_=#&?./\\ \t\r\n\0";

    // Build one valid fragment to mutate with bit flips / truncation.
    let valid_tape = record_reference_tape(9, [0x55; 32], 60, 12).expect("record valid tape");
    let valid_frag = encode_tape_fragment(&valid_tape).expect("encode valid frag");

    for case in 0..512 {
        let candidate = match case % 4 {
            0 => {
                // Random garbage `#tape=...`
                let len = rng.next_usize(256);
                let mut s = String::from("#tape=");
                for _ in 0..len {
                    let ch = alphabet[rng.next_usize(alphabet.len())] as char;
                    s.push(ch);
                }
                s
            }
            1 => {
                // Truncated valid fragment
                let cut = rng.next_usize(valid_frag.len());
                valid_frag[..cut].to_owned()
            }
            2 => {
                // Mutated valid fragment byte
                let mut bytes = valid_frag.as_bytes().to_vec();
                let pos = 6 + rng.next_usize(bytes.len().saturating_sub(6).max(1));
                if pos < bytes.len() {
                    bytes[pos] ^= 0x1F;
                }
                String::from_utf8_lossy(&bytes).into_owned()
            }
            _ => {
                // Oversized payload or weird prefix
                if case % 8 == 3 {
                    format!("https://example.invalid/#tape={}", "A".repeat(40_000))
                } else {
                    format!("?a=1#b=2&tape={}&c=3", "!".repeat(rng.next_usize(64)))
                }
            }
        };

        let outcome = parse_tape_deep_link(&candidate);
        let shell = WebShell::boot(WasmBackendKind::WebGpu, &candidate);

        match outcome {
            DeepLinkOutcome::Invalid(_) => {
                assert!(shell.hud().has_flag(HUD_FLAG_DEEP_LINK_ERROR));
                assert!(!shell.hud().has_flag(HUD_FLAG_REPLAY_ACTIVE));
                assert!(matches!(
                    shell.replay_state(),
                    ShellReplayState::FallbackError(_)
                ));
            }
            DeepLinkOutcome::None => {
                assert!(!shell.hud().has_flag(HUD_FLAG_DEEP_LINK_ERROR));
                assert!(!shell.hud().has_flag(HUD_FLAG_REPLAY_ACTIVE));
                assert!(matches!(
                    shell.replay_state(),
                    ShellReplayState::Interactive
                ));
            }
            DeepLinkOutcome::Loaded(_) => {
                assert!(shell.hud().has_flag(HUD_FLAG_REPLAY_ACTIVE));
            }
        }
    }
}

#[test]
fn fuzz_aborted_fetches_and_quota_failures_degrade_gracefully() {
    let mut rng = Xorshift64(0xDEAD_BEEF_4242_9999);
    let transport = FuzzTransport::new();
    let cache = FlakyQuotaCache {
        rng: Xorshift64(0x1234_5678_9ABC_DEF0),
        store: BTreeMap::new(),
    };
    let mut fetcher = WebChunkFetcher::new("./assets", transport, cache);

    for i in 0..256_u32 {
        let mut digest = [0_u8; 32];
        digest[0..4].copy_from_slice(&i.to_le_bytes());
        let chunk_id = ChunkId(digest);
        let valid_name = chunk_id.filename();

        match rng.next_usize(4) {
            0 => {
                // Path-traversal / malformed filename must fail closed without touching network.
                let bad = match i % 3 {
                    0 => format!("../{valid_name}"),
                    1 => format!("{valid_name}\0"),
                    _ => "chunk_short.lpak".to_owned(),
                };
                let h = fetcher.start_fetch(chunk_id, &bad);
                assert_eq!(
                    fetcher.poll_fetch(h),
                    FetchPoll::Failed(FetchError::NotFound)
                );
            }
            1 => {
                // Start and immediately abort before completing.
                let h = fetcher.start_fetch(chunk_id, &valid_name);
                fetcher.cancel_fetch(h);
                // Double cancel must be a safe no-op.
                fetcher.cancel_fetch(h);
                assert_eq!(
                    fetcher.poll_fetch(h),
                    FetchPoll::Failed(FetchError::Cancelled)
                );
            }
            _ => {
                // Start, complete network payload despite flaky IndexedDB/Cache quota failures.
                let h = fetcher.start_fetch(chunk_id, &valid_name);
                let payload = vec![(i & 0xFF) as u8; 16];
                if fetcher.poll_fetch(h) == FetchPoll::Pending {
                    let tid = fetcher.transport().next_id - 1;
                    fetcher
                        .transport_mut()
                        .in_flight
                        .insert(tid, FetchPoll::Ready(payload.clone()));
                    assert_eq!(fetcher.poll_fetch(h), FetchPoll::Ready(payload));
                }
            }
        }
    }

    assert!(fetcher.stats().cache_degraded);
    assert!(fetcher.stats().cache_errors > 0);
    assert!(fetcher.stats().invalid_filename_rejections > 0);
    assert!(fetcher.stats().aborted_count > 0);
}
