//! WebGPU/WASM shell, dual-WASM loader, progressive `fetch()`/`AbortController`
//! and Cache API/IndexedDB chunk streamer, read-only `Int32Array` HUD bridge, and
//! `#tape=` URL deep-link replay loader (`RNDR-07`).

#![forbid(unsafe_code)]

pub mod deep_link;
pub mod hud;
pub mod loader;
pub mod shell;
pub mod web_fetcher;

pub use deep_link::{
    DeepLinkError, DeepLinkOutcome, parse_tape_deep_link, parse_tape_deep_link_with_limits,
    verify_core_parity_tape_deep_link, verify_reference_tape_deep_link,
};
pub use hud::{
    HUD_CHAIN_HASH_OFFSET, HUD_FLAG_AUDIO_UNLOCKED, HUD_FLAG_CACHE_DEGRADED,
    HUD_FLAG_DEEP_LINK_ERROR, HUD_FLAG_PAUSED, HUD_FLAG_REPLAY_ACTIVE, HUD_FLAG_STREAMER_BUSY,
    HUD_FLAG_WEBGPU_ACTIVE, HUD_SCHEMA_VERSION, HUD_SLOT_COUNT, HUD_USER_SLOT_COUNT,
    HUD_USER_SLOT_OFFSET, HudBridge, HudError, HudSlot,
};
pub use loader::{
    BOOT_JS, BOOT_LOADER_JS, INDEX_HTML, MAX_WEBGPU_BROTLI_BYTES, SHELL_CSS, WEBGL_WASM_FILENAME,
    WEBGPU_WASM_FILENAME, WasmBackendKind, current_build_backend, select_backend,
};
pub use shell::{ShellReplayState, WebShell};
#[cfg(all(target_arch = "wasm32", feature = "wasm-bindgen-glue"))]
pub use shell::{WebShellHandle, boot_web_shell};
#[cfg(all(target_arch = "wasm32", feature = "wasm-bindgen-glue"))]
pub use web_fetcher::BrowserFetchTransport;
pub use web_fetcher::{
    CacheError, ChunkCache, ChunkFilenameError, ChunkTransport, FetcherStats, MemoryChunkCache,
    NullChunkCache, WebChunkFetcher, validate_chunk_filename,
};
