//! Tier 1 (Unit, < 1 s): Read-only `Int32Array` HUD layout, `#tape=` deep-link parser,
//! chunk filename path-guard, and dual-WASM loader constraints (`RNDR-07`, `RULE-030`).

use owo_engine_asset::ChunkId;
use owo_engine_sim::{TapeLimits, encode_tape_fragment, record_reference_tape};
use owo_engine_web::{
    BOOT_JS, BOOT_LOADER_JS, ChunkFilenameError, DeepLinkError, DeepLinkOutcome,
    HUD_FLAG_AUDIO_UNLOCKED, HUD_FLAG_DEEP_LINK_ERROR, HUD_FLAG_PAUSED, HUD_FLAG_STREAMER_BUSY,
    HUD_FLAG_WEBGPU_ACTIVE, HUD_SCHEMA_VERSION, HUD_SLOT_COUNT, HUD_USER_SLOT_COUNT, HudBridge,
    HudError, HudSlot, INDEX_HTML, MAX_WEBGPU_BROTLI_BYTES, SHELL_CSS, WEBGL_WASM_FILENAME,
    WEBGPU_WASM_FILENAME, WasmBackendKind, parse_tape_deep_link, parse_tape_deep_link_with_limits,
    select_backend, validate_chunk_filename,
};

#[test]
fn hud_layout_slots_flags_and_bounds() {
    let mut hud = HudBridge::new(WasmBackendKind::WebGpu);
    assert_eq!(hud.as_slice().len(), HUD_SLOT_COUNT);
    assert_eq!(hud.get(HudSlot::SchemaVersion), HUD_SCHEMA_VERSION);
    assert!(hud.has_flag(HUD_FLAG_WEBGPU_ACTIVE));

    // SchemaVersion is immutable through `set`.
    hud.set(HudSlot::SchemaVersion, 999);
    assert_eq!(hud.get(HudSlot::SchemaVersion), HUD_SCHEMA_VERSION);

    // 64-bit tick round-trip above u32::MAX.
    let big_tick: u64 = (1_u64 << 35) | 0xCAFE_BABE;
    hud.set_tick(big_tick);
    assert_eq!(hud.tick(), big_tick);

    // Replay progress round-trip.
    hud.set_replay_progress(42, 10_000_000_000);
    assert_eq!(hud.replay_progress(), (42, 10_000_000_000));

    // 32-byte chain_hash round-trip across 8 little-endian i32 words.
    let mut expected_hash = [0_u8; 32];
    for (i, byte) in expected_hash.iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(7).wrapping_add(3);
    }
    hud.set_chain_hash(expected_hash);
    assert_eq!(hud.chain_hash(), expected_hash);

    // Gameplay scalar slots and flags.
    hud.set(HudSlot::Score, 12_345);
    hud.set(HudSlot::HealthMillis, 95_000);
    assert_eq!(hud.get(HudSlot::Score), 12_345);
    assert_eq!(hud.get(HudSlot::HealthMillis), 95_000);

    hud.set_flag(HUD_FLAG_PAUSED | HUD_FLAG_AUDIO_UNLOCKED, true);
    assert!(hud.has_flag(HUD_FLAG_PAUSED));
    assert!(hud.has_flag(HUD_FLAG_AUDIO_UNLOCKED));
    hud.set_flag(HUD_FLAG_PAUSED, false);
    assert!(!hud.has_flag(HUD_FLAG_PAUSED));
    assert!(hud.has_flag(HUD_FLAG_AUDIO_UNLOCKED));

    // Streamer telemetry & busy bit.
    hud.set_streamer_stats(4, 2, 16 * 1024);
    assert_eq!(hud.get(HudSlot::ChunksLoaded), 4);
    assert_eq!(hud.get(HudSlot::ChunksPending), 2);
    assert_eq!(hud.get(HudSlot::VramKiB), 16);
    assert!(hud.has_flag(HUD_FLAG_STREAMER_BUSY));

    hud.set_streamer_stats(6, 0, 32 * 1024);
    assert!(!hud.has_flag(HUD_FLAG_STREAMER_BUSY));

    // User slots in-bounds and fail-closed out-of-bounds.
    for idx in 0..HUD_USER_SLOT_COUNT {
        hud.set_user_slot(idx, (idx as i32) * 10 - 50)
            .expect("valid user slot");
        assert_eq!(hud.user_slot(idx), Ok((idx as i32) * 10 - 50));
    }
    assert_eq!(
        hud.set_user_slot(HUD_USER_SLOT_COUNT, 1),
        Err(HudError::UserSlotOutOfBounds {
            index: HUD_USER_SLOT_COUNT,
            max: HUD_USER_SLOT_COUNT,
        })
    );
    assert_eq!(
        hud.user_slot(HUD_USER_SLOT_COUNT + 5),
        Err(HudError::UserSlotOutOfBounds {
            index: HUD_USER_SLOT_COUNT + 5,
            max: HUD_USER_SLOT_COUNT,
        })
    );

    // WebGL2 backend clears HUD_FLAG_WEBGPU_ACTIVE.
    let webgl_hud = HudBridge::new(WasmBackendKind::WebGl2);
    assert!(!webgl_hud.has_flag(HUD_FLAG_WEBGPU_ACTIVE));
    assert!(!webgl_hud.has_flag(HUD_FLAG_DEEP_LINK_ERROR));
}

#[test]
fn deep_link_parser_accepts_valid_and_rejects_malformed() {
    assert_eq!(parse_tape_deep_link(""), DeepLinkOutcome::None);
    assert_eq!(parse_tape_deep_link("#"), DeepLinkOutcome::None);
    assert_eq!(
        parse_tape_deep_link("#section=lobby"),
        DeepLinkOutcome::None
    );

    let tape = record_reference_tape(77, [0x42; 32], 60, 16).expect("record tape");
    let frag = encode_tape_fragment(&tape).expect("encode fragment");

    assert_eq!(
        parse_tape_deep_link(&frag),
        DeepLinkOutcome::Loaded(tape.clone())
    );

    let full_url = format!(
        "https://example.invalid/game/?mode=1#view=hud&{}&cam=2",
        &frag[1..]
    );
    assert_eq!(
        parse_tape_deep_link(&full_url),
        DeepLinkOutcome::Loaded(tape)
    );

    // Reject control characters (NUL, LF, DEL), including leading/trailing CR/LF.
    assert_eq!(
        parse_tape_deep_link("#tape=abc\0def"),
        DeepLinkOutcome::Invalid(DeepLinkError::ControlChar)
    );
    assert_eq!(
        parse_tape_deep_link("#tape=abc\ndef"),
        DeepLinkOutcome::Invalid(DeepLinkError::ControlChar)
    );
    assert_eq!(
        parse_tape_deep_link("\n#tape=abc\r\n"),
        DeepLinkOutcome::Invalid(DeepLinkError::ControlChar)
    );
    assert_eq!(
        parse_tape_deep_link("#tape=abc\x7Fdef"),
        DeepLinkOutcome::Invalid(DeepLinkError::ControlChar)
    );

    // Query-only `?tape=` without `#` fragment is treated as no deep-link (None).
    assert_eq!(
        parse_tape_deep_link("https://example.invalid/game?tape=abc"),
        DeepLinkOutcome::None
    );

    // Reject oversized fragment.
    let tiny_limits = TapeLimits {
        max_encoded_bytes: 16,
        ..TapeLimits::default()
    };
    let huge = format!("#tape={}", "A".repeat(2048));
    assert!(matches!(
        parse_tape_deep_link_with_limits(&huge, tiny_limits),
        DeepLinkOutcome::Invalid(DeepLinkError::Oversized { .. })
    ));

    // Reject invalid base64 / garbage tape payload.
    assert!(matches!(
        parse_tape_deep_link("#tape=!!!not-base64!!!"),
        DeepLinkOutcome::Invalid(DeepLinkError::TapeDecode(_))
    ));
}

#[test]
fn chunk_filename_path_guard_fails_closed() {
    let chunk_id = ChunkId([0xAB; 32]);
    let valid = chunk_id.filename();
    assert_eq!(validate_chunk_filename(chunk_id, &valid), Ok(()));

    assert_eq!(
        validate_chunk_filename(chunk_id, &format!("../{valid}")),
        Err(ChunkFilenameError::PathTraversal)
    );
    assert_eq!(
        validate_chunk_filename(chunk_id, &format!("dir/{valid}")),
        Err(ChunkFilenameError::PathTraversal)
    );
    assert_eq!(
        validate_chunk_filename(chunk_id, &format!("dir\\{valid}")),
        Err(ChunkFilenameError::PathTraversal)
    );
    assert_eq!(
        validate_chunk_filename(chunk_id, &format!("{valid}\0")),
        Err(ChunkFilenameError::ControlChar)
    );
    assert_eq!(
        validate_chunk_filename(chunk_id, &valid.to_uppercase()),
        Err(ChunkFilenameError::InvalidFormat)
    );
    assert_eq!(
        validate_chunk_filename(chunk_id, "core.lpak"),
        Err(ChunkFilenameError::InvalidFormat)
    );

    let other_id = ChunkId([0xCD; 32]);
    assert_eq!(
        validate_chunk_filename(other_id, &valid),
        Err(ChunkFilenameError::ChunkIdMismatch)
    );
}

#[test]
fn dual_wasm_loader_constants_and_hard_web_ship_constraints() {
    assert_eq!(select_backend(true), WasmBackendKind::WebGpu);
    assert_eq!(select_backend(false), WasmBackendKind::WebGl2);
    assert_eq!(
        WasmBackendKind::from_label("webgpu"),
        WasmBackendKind::WebGpu
    );
    assert_eq!(
        WasmBackendKind::from_label("webgl"),
        WasmBackendKind::WebGl2
    );
    assert_eq!(
        WasmBackendKind::from_label("unknown"),
        WasmBackendKind::WebGl2
    );
    assert_eq!(
        WasmBackendKind::WebGpu.wasm_filename(),
        WEBGPU_WASM_FILENAME
    );
    assert_eq!(WasmBackendKind::WebGl2.wasm_filename(), WEBGL_WASM_FILENAME);
    assert_eq!(MAX_WEBGPU_BROTLI_BYTES, 350_000);

    // Hard Web-Ship Constraint: bounded thin JS host shim, zero eval/innerHTML/external network URLs.
    assert!(
        BOOT_LOADER_JS.len() <= 16_384,
        "loader.js must stay a thin browser host shim (<= 16384 bytes), got {} bytes",
        BOOT_LOADER_JS.len()
    );
    assert!(BOOT_LOADER_JS.contains("navigator.gpu"));
    assert!(BOOT_LOADER_JS.contains("game_webgpu.wasm"));
    assert!(BOOT_LOADER_JS.contains("game_webgl.wasm"));
    assert!(BOOT_LOADER_JS.contains("WebAssembly.instantiate"));
    assert!(BOOT_LOADER_JS.contains("sxs_init"));
    for forbidden in [
        "eval(",
        "Function(",
        "innerHTML",
        "document.write",
        "http://",
        "https://",
    ] {
        assert!(
            !BOOT_LOADER_JS.contains(forbidden),
            "loader.js must not contain {forbidden}"
        );
    }
    assert!(INDEX_HTML.contains("./shell.css"));
    assert!(INDEX_HTML.contains("./boot.js"));
    assert!(INDEX_HTML.contains("color-scheme"));
    assert!(INDEX_HTML.contains("owo-canvas"));
    assert!(INDEX_HTML.contains("owo-rhai-src"));
    assert!(INDEX_HTML.contains("class=\"owo-topbar\""));
    assert!(INDEX_HTML.contains("class=\"owo-subnav\""));
    for tab in ["3D Viewport", "Scripts", "Shaders", "WASM"] {
        assert!(
            INDEX_HTML.contains(tab),
            "index.html must contain 4-tab bar entry {tab}"
        );
    }
    assert!(!INDEX_HTML.contains("<script type=\"module\">"));
    assert!(!INDEX_HTML.contains("<style"));
    assert!(BOOT_JS.contains("./loader.js"));
    assert!(SHELL_CSS.contains("#101113"));
    assert!(SHELL_CSS.contains("html[data-owo-embedded=\"true\"] .owo-topbar"));
    assert!(SHELL_CSS.contains("height: 32px"));
    for forbidden in ["http://", "https://", "eval(", "innerHTML"] {
        assert!(
            !INDEX_HTML.contains(forbidden),
            "index.html must not contain {forbidden}"
        );
    }
}
