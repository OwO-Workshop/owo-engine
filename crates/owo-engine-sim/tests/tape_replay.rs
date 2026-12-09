//! 4-tier verification suite for CORE-05:
//! - Tier 1 (Unit): RLE `.tape` encode/decode round-trips, header validation, `#tape=` base64url helpers.
//! - Tier 2 (Integration): Headless `replay_verify` CLI end-to-end at >=1,000x realtime and non-zero exit on mismatch.
//! - Tier 3 (Sim): 36,000-tick (10-min 60 Hz) `.tape` within 15-50 KB budget with bit-exact `chain_hash`.
//! - Tier 4 (Agent Fuzzing): Hostile/truncated/corrupt/bit-flipped/oversized/varint/RLE payloads -> zero panics, bounded memory.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::process::Command;

use owo_engine_sim::{
    ReferenceInput, ReferenceWorld, ReplayVerifyError, SimDriver, TAPE_FORMAT_VERSION,
    TAPE_HEADER_BYTES, TAPE_MAGIC, Tape, TapeBuilder, TapeError, TapeLimits, decode_base64url,
    decode_tape_fragment, encode_base64url, encode_tape_fragment, hex_encode_32,
    record_reference_tape, verify_reference_tape,
};

fn test_map_hash(seed: u8) -> [u8; 32] {
    *blake3::hash(&[seed; 16]).as_bytes()
}

#[cfg(not(target_arch = "wasm32"))]
struct ScratchDir(PathBuf);

#[cfg(not(target_arch = "wasm32"))]
impl ScratchDir {
    fn new(label: &str) -> Self {
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(|p| p.parent())
                    .expect("crates/owo-engine-sim lives two levels below workspace root")
                    .join("target")
            });
        let dir = base.join(format!("tape-replay-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test scratch dir");
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ============================================================================
// Tier 1: Unit (< 1 s)
// ============================================================================

#[test]
fn tier1_rle_round_trip_and_coalescing() {
    let map_hash = test_map_hash(0x11);
    let mut builder = TapeBuilder::new(60, 8, 0xCAFE_BABE, map_hash).expect("valid builder");

    let frame_a = ReferenceInput {
        buttons: 0b0001,
        move_x: 1000,
        move_y: -500,
    }
    .to_le_bytes();
    let frame_b = ReferenceInput {
        buttons: 0b0101,
        move_x: 0,
        move_y: 2048,
    }
    .to_le_bytes();

    for _ in 0..150 {
        builder.push_frame(&frame_a).expect("push frame_a");
    }
    for _ in 0..3 {
        builder.push_frame(&frame_b).expect("push frame_b");
    }
    for _ in 0..47 {
        builder.push_frame(&frame_a).expect("push frame_a again");
    }

    let expected_hash = test_map_hash(0x99);
    let tape = builder.finish(expected_hash);
    assert_eq!(tape.total_ticks(), 200);
    assert_eq!(tape.run_count(), 3);

    let encoded = tape.encode().expect("encode tape");
    assert_eq!(&encoded[0..4], &TAPE_MAGIC);
    assert_eq!(
        u16::from_le_bytes([encoded[4], encoded[5]]),
        TAPE_FORMAT_VERSION
    );

    let decoded = Tape::decode(&encoded).expect("decode tape");
    assert_eq!(decoded, tape);
    assert_eq!(decoded.header().tick_rate_hz, 60);
    assert_eq!(decoded.header().input_bytes, 8);
    assert_eq!(decoded.header().world_seed, 0xCAFE_BABE);
    assert_eq!(decoded.header().map_hash, map_hash);
    assert_eq!(decoded.header().expected_chain_hash, expected_hash);

    let frames: Vec<[u8; 8]> = decoded
        .iter_frames()
        .map(|slice| slice.try_into().expect("8-byte frame"))
        .collect();
    assert_eq!(frames.len(), 200);
    assert!(frames[..150].iter().all(|f| f == &frame_a));
    assert!(frames[150..153].iter().all(|f| f == &frame_b));
    assert!(frames[153..200].iter().all(|f| f == &frame_a));
}

#[test]
fn tier1_zero_tick_tape_round_trip_and_verify() {
    let map_hash = test_map_hash(0x22);
    let world = ReferenceWorld::new(7, map_hash);
    let driver = SimDriver::new(world, ReferenceInput::default()).expect("driver");
    let builder = TapeBuilder::new(60, 8, 7, map_hash).expect("builder");
    let tape = builder.finish(driver.chain_hash());

    let encoded = tape.encode().expect("encode empty tape");
    assert_eq!(encoded.len(), TAPE_HEADER_BYTES);
    let decoded = Tape::decode(&encoded).expect("decode empty tape");
    assert_eq!(decoded.total_ticks(), 0);
    assert_eq!(decoded.run_count(), 0);

    let report = verify_reference_tape(&decoded).expect("verify 0-tick tape");
    assert_eq!(report.ticks_verified, 0);
    assert_eq!(report.final_chain_hash, driver.chain_hash());
}

#[test]
fn tier1_version_flags_magic_and_checksum_validation() {
    let tape = record_reference_tape(42, test_map_hash(0x33), 60, 120).expect("record");
    let valid = tape.encode().expect("encode");

    // Bad magic
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        Tape::decode(&bad_magic),
        Err(TapeError::InvalidMagic { .. })
    ));

    // Unsupported version
    let mut bad_ver = valid.clone();
    bad_ver[4..6].copy_from_slice(&2u16.to_le_bytes());
    assert!(matches!(
        Tape::decode(&bad_ver),
        Err(TapeError::UnsupportedVersion {
            found: 2,
            supported: TAPE_FORMAT_VERSION
        })
    ));

    // Non-zero reserved flags
    let mut bad_flags = valid.clone();
    bad_flags[6..8].copy_from_slice(&1u16.to_le_bytes());
    assert!(matches!(
        Tape::decode(&bad_flags),
        Err(TapeError::UnsupportedFlags { found: 1 })
    ));

    // Single bit flip in payload -> checksum mismatch
    let mut flipped = valid.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 0x01;
    assert_eq!(Tape::decode(&flipped), Err(TapeError::ChecksumMismatch));
}

#[test]
fn tier1_base64url_and_hash_tape_fragment_helpers() {
    for len in 0..=64usize {
        let raw: Vec<u8> = (0..len)
            .map(|i| u8::try_from((i * 37 + 13) % 256).expect("byte"))
            .collect();
        let b64 = encode_base64url(&raw);
        assert!(
            !b64.contains('+') && !b64.contains('/') && !b64.contains('='),
            "must be URL-safe without padding: {b64}"
        );
        let round = decode_base64url(&b64).expect("decode base64url");
        assert_eq!(round, raw);
    }

    // Invalid base64url inputs
    assert_eq!(decode_base64url("a"), Err(TapeError::InvalidBase64));
    assert_eq!(decode_base64url("ab+c"), Err(TapeError::InvalidBase64));
    assert_eq!(decode_base64url("ab/c"), Err(TapeError::InvalidBase64));
    assert_eq!(decode_base64url("ab=="), Err(TapeError::InvalidBase64));
    // Non-zero trailing unused bits (0x01 in bottom 4 bits of 2-char group)
    assert_eq!(decode_base64url("AB"), Err(TapeError::InvalidBase64));

    let tape = record_reference_tape(99, test_map_hash(0x44), 60, 240).expect("record");
    let frag = encode_tape_fragment(&tape).expect("encode fragment");
    assert!(frag.starts_with("#tape="));

    assert_eq!(decode_tape_fragment(&frag).expect("direct fragment"), tape);

    let full_url = format!("https://example.invalid/play/index.html?mode=ghost{frag}&cam=chase");
    assert_eq!(decode_tape_fragment(&full_url).expect("full url"), tape);

    let bare = frag.trim_start_matches('#');
    assert_eq!(decode_tape_fragment(bare).expect("bare tape="), tape);

    assert_eq!(
        decode_tape_fragment("https://example.invalid/play/#other=123"),
        Err(TapeError::MissingTapeFragment)
    );
    // Query-string &tape= without a # fragment must be rejected.
    assert_eq!(
        decode_tape_fragment(&format!("https://example.invalid/play?mode=ghost&{bare}")),
        Err(TapeError::MissingTapeFragment)
    );
}

// ============================================================================
// Tier 2: Integration (1-5 s) — Headless replay_verify CLI
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tier2_replay_verify_cli_passes_at_1000x_and_rejects_mismatch() {
    let bin = env!("CARGO_BIN_EXE_replay_verify");
    let scratch = ScratchDir::new("tier2");
    let tape_path = scratch.file("valid_36000.tape");
    let tampered_path = scratch.file("tampered_chain.tape");

    // 1. Record a 36,000-tick (10-min 60 Hz) reference tape via CLI
    let rec = Command::new(bin)
        .args([
            "--record-reference",
            tape_path.to_str().expect("utf8 path"),
            "--ticks",
            "36000",
            "--seed",
            "1337",
        ])
        .output()
        .expect("run replay_verify --record-reference");
    assert!(
        rec.status.success(),
        "record failed: stdout={} stderr={}",
        String::from_utf8_lossy(&rec.stdout),
        String::from_utf8_lossy(&rec.stderr)
    );

    // 2. Verify end-to-end realtime speedup (>= 1,000x in release; >= 100x in unoptimized debug builds)
    let min_realtime_x = if cfg!(debug_assertions) {
        "100"
    } else {
        "1000"
    };
    let ver = Command::new(bin)
        .args([
            tape_path.to_str().expect("utf8 path"),
            "--min-realtime-x",
            min_realtime_x,
        ])
        .output()
        .expect("run replay_verify");
    let stdout = String::from_utf8_lossy(&ver.stdout);
    let stderr = String::from_utf8_lossy(&ver.stderr);
    assert!(
        ver.status.success(),
        "replay_verify failed: stdout={stdout} stderr={stderr}"
    );
    assert!(stdout.contains("\"status\":\"ok\""), "stdout={stdout}");
    assert!(
        stdout.contains("\"ticks_verified\":36000"),
        "stdout={stdout}"
    );

    // 3. Verify via --url <#tape=...> for a short tape
    let short_tape = record_reference_tape(1337, test_map_hash(0x55), 60, 600).expect("record");
    let frag = encode_tape_fragment(&short_tape).expect("fragment");
    let url_ver = Command::new(bin)
        .args(["--url", &frag])
        .output()
        .expect("run replay_verify --url");
    assert!(
        url_ver.status.success(),
        "url verify failed: {}",
        String::from_utf8_lossy(&url_ver.stderr)
    );

    // 4. Construct a syntactically valid tape with a wrong expected_chain_hash -> must exit non-zero
    let mut wrong_hash = short_tape.header().expected_chain_hash;
    wrong_hash[0] ^= 0xFF;
    let mut bad_builder = TapeBuilder::new(
        short_tape.header().tick_rate_hz,
        short_tape.header().input_bytes,
        short_tape.header().world_seed,
        short_tape.header().map_hash,
    )
    .expect("builder");
    for (run_len, frame) in short_tape.runs() {
        bad_builder.push_run(run_len, frame).expect("push run");
    }
    let bad_tape = bad_builder.finish(wrong_hash);
    std::fs::write(&tampered_path, bad_tape.encode().expect("encode bad")).expect("write bad");

    let fail_ver = Command::new(bin)
        .arg(tampered_path.to_str().expect("utf8 path"))
        .output()
        .expect("run replay_verify on mismatched chain_hash");
    assert!(
        !fail_ver.status.success(),
        "expected non-zero exit on chain_hash mismatch"
    );
    let fail_stderr = String::from_utf8_lossy(&fail_ver.stderr);
    assert!(
        fail_stderr.contains("chain_hash mismatch"),
        "expected chain_hash mismatch diagnostic, got: {fail_stderr}"
    );
}

// ============================================================================
// Tier 3: Sim (2-10 s) — 36,000-tick (10-min 60 Hz) size budget & bit-exact hash
// ============================================================================

#[test]
fn tier3_ten_minute_60hz_tape_budget_and_bit_exact_chain_hash() {
    let seed = 0xDEAD_BEEF_1234_5678u64;
    let map_hash = test_map_hash(0x77);
    let tape = record_reference_tape(seed, map_hash, 60, 36_000).expect("record 36k ticks");
    let bytes = tape.encode().expect("encode 36k tape");

    // 15-50 KB budget for a 10-minute 60 Hz run
    assert!(
        (15_000..=50_000).contains(&bytes.len()),
        "36,000-tick .tape size {} bytes outside 15-50 KB budget",
        bytes.len()
    );

    let decoded = Tape::decode(&bytes).expect("decode 36k tape");
    let report = verify_reference_tape(&decoded).expect("verify 36k tape");
    assert_eq!(report.ticks_verified, 36_000);
    assert_eq!(report.final_chain_hash, tape.header().expected_chain_hash);

    // Determinism check: re-recording with identical seed + map_hash matches bit-for-bit
    let tape2 = record_reference_tape(seed, map_hash, 60, 36_000).expect("record 36k #2");
    assert_eq!(tape2.encode().expect("encode #2"), bytes);
    assert_eq!(
        hex_encode_32(&report.final_chain_hash).len(),
        64,
        "chain_hash hex must be 64 chars"
    );

    // Tampered expected_chain_hash returns ReplayVerifyError::ChainHashMismatch
    let mut wrong_hash = tape.header().expected_chain_hash;
    wrong_hash[31] ^= 0x80;
    let mut builder = TapeBuilder::new(60, 8, seed, map_hash).expect("builder");
    for (run_len, frame) in tape.runs() {
        builder.push_run(run_len, frame).expect("push_run");
    }
    let mismatched = builder.finish(wrong_hash);
    assert!(matches!(
        verify_reference_tape(&mismatched),
        Err(ReplayVerifyError::ChainHashMismatch {
            ticks_verified: 36_000,
            ..
        })
    ));
}

// ============================================================================
// Tier 4: Agent Fuzzing — Hostile payloads -> zero panics, bounded memory
// ============================================================================

fn craft_signed_tape_bytes(header_96: &[u8; 96], payload: &[u8]) -> Vec<u8> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"owo-engine-sim/tape-integrity/v1");
    hasher.update(header_96);
    hasher.update(payload);
    let checksum = *hasher.finalize().as_bytes();

    let mut out = Vec::with_capacity(TAPE_HEADER_BYTES + payload.len());
    out.extend_from_slice(header_96);
    out.extend_from_slice(&checksum);
    out.extend_from_slice(payload);
    out
}

fn make_header_96(
    tick_rate_hz: u16,
    input_bytes: u16,
    total_ticks: u64,
    run_count: u32,
) -> [u8; 96] {
    let mut h = [0u8; 96];
    h[0..4].copy_from_slice(&TAPE_MAGIC);
    h[4..6].copy_from_slice(&TAPE_FORMAT_VERSION.to_le_bytes());
    h[6..8].copy_from_slice(&0u16.to_le_bytes());
    h[8..10].copy_from_slice(&tick_rate_hz.to_le_bytes());
    h[10..12].copy_from_slice(&input_bytes.to_le_bytes());
    h[12..20].copy_from_slice(&1u64.to_le_bytes());
    h[52..60].copy_from_slice(&total_ticks.to_le_bytes());
    h[92..96].copy_from_slice(&run_count.to_le_bytes());
    h
}

#[test]
fn tier4_fuzz_hostile_rle_and_corrupt_payloads_zero_panics_bounded_memory() {
    let valid_tape = record_reference_tape(7, test_map_hash(0x88), 60, 180).expect("record");
    let valid_bytes = valid_tape.encode().expect("encode");

    // 1. Every prefix truncation fails cleanly without panic
    for cut in 0..valid_bytes.len() {
        assert!(
            Tape::decode(&valid_bytes[..cut]).is_err(),
            "truncated prefix len={cut} must fail"
        );
    }

    // 2. Trailing byte fails cleanly
    let mut with_trailing = valid_bytes.clone();
    with_trailing.push(0x00);
    assert!(Tape::decode(&with_trailing).is_err());

    // 3. Every single-byte bit-flip fails cleanly
    for idx in 0..valid_bytes.len() {
        let mut mutated = valid_bytes.clone();
        mutated[idx] ^= 0x80;
        assert!(
            Tape::decode(&mutated).is_err(),
            "bit-flip at offset {idx} must fail"
        );
    }

    // 4. Hostile zero-length RLE run (valid checksum, run_len = 0)
    let h_zero = make_header_96(60, 8, 1, 1);
    let p_zero = [0x00u8, 1, 2, 3, 4, 5, 6, 7, 8];
    assert_eq!(
        Tape::decode(&craft_signed_tape_bytes(&h_zero, &p_zero)),
        Err(TapeError::ZeroRunLength)
    );

    // 5. Hostile gigantic run_len (u32::MAX = 4.29B ticks) -> rejected by TickLimitExceeded, O(1) memory
    let h_giant = make_header_96(60, 8, u64::from(u32::MAX), 1);
    let p_giant = [0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 1, 2, 3, 4, 5, 6, 7, 8];
    assert!(matches!(
        Tape::decode(&craft_signed_tape_bytes(&h_giant, &p_giant)),
        Err(TapeError::TickLimitExceeded { .. })
    ));

    // 6. Hostile varint overflow (> 5 bytes / > u32::MAX) and non-canonical overlong varint
    let h_varint = make_header_96(60, 8, 1, 1);
    let p_varint = [0xFF, 0xFF, 0xFF, 0xFF, 0x1F, 1, 2, 3, 4, 5, 6, 7, 8];
    assert_eq!(
        Tape::decode(&craft_signed_tape_bytes(&h_varint, &p_varint)),
        Err(TapeError::InvalidVarint)
    );
    let p_overlong = [0x81, 0x00, 1, 2, 3, 4, 5, 6, 7, 8];
    assert_eq!(
        Tape::decode(&craft_signed_tape_bytes(&h_varint, &p_overlong)),
        Err(TapeError::InvalidVarint)
    );

    // 7. Hostile inflated header run_count (claims 200,000 runs in 137-byte payload -> no OOM, fails cleanly)
    let h_oom = make_header_96(60, 8, 200_000, 200_000);
    let p_oom = [0x01u8, 1, 2, 3, 4, 5, 6, 7, 8];
    assert_eq!(
        Tape::decode(&craft_signed_tape_bytes(&h_oom, &p_oom)),
        Err(TapeError::TruncatedPayload)
    );

    // 8. Oversized raw tape rejected before reading header
    let tight = TapeLimits {
        max_encoded_bytes: 256,
        ..TapeLimits::default()
    };
    let big = vec![0u8; 512];
    assert!(matches!(
        Tape::decode_with_limits(&big, tight),
        Err(TapeError::TooLarge {
            actual: 512,
            max: 256
        })
    ));

    // 9. Deterministic pseudo-random fuzz corpus (512 hostile payloads + 256 hostile URL fragments)
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_u64 = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state
    };

    for i in 0..512u32 {
        let len = usize::try_from(next_u64() % 512).expect("len");
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            *b = u8::try_from(next_u64() & 0xFF).expect("byte");
        }
        // Sometimes forge valid magic + version + checksum to stress RLE parser directly
        if i % 3 == 0 && buf.len() >= TAPE_HEADER_BYTES {
            let mut h96 = [0u8; 96];
            h96.copy_from_slice(&buf[..96]);
            h96[0..4].copy_from_slice(&TAPE_MAGIC);
            h96[4..6].copy_from_slice(&TAPE_FORMAT_VERSION.to_le_bytes());
            h96[6..8].copy_from_slice(&0u16.to_le_bytes());
            let signed = craft_signed_tape_bytes(&h96, &buf[TAPE_HEADER_BYTES..]);
            let _ = Tape::decode(&signed);
        } else {
            let _ = Tape::decode(&buf);
        }
    }

    for _ in 0..256u32 {
        let len = usize::try_from(next_u64() % 192).expect("len");
        let mut s = String::from("#tape=");
        for _ in 0..len {
            let ch = char::from(u8::try_from(32 + (next_u64() % 95)).expect("ascii"));
            s.push(ch);
        }
        let _ = decode_tape_fragment(&s);
    }
}
