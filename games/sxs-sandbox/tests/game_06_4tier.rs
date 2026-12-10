//! 4-Tier Verification (`RULE-030`) for `GAME-06` (`sxs-sandbox`):
//! - Tier 1 (Unit, `< 1 s`): 4-biome golden scenario metadata, unique map hashes, and fail-closed
//!   golden `.tape` error handling (empty, unknown map hash, tampered chain hash, wrong width).
//! - Tier 3 (Sim, `2–10 s`): Frozen additive-only 4-biome golden `.tape` corpus in
//!   `tests/golden/sxs/*.tape` verifies 100% bit-exact with non-zero suspension compression.
//! - Tier 4 (Agent Fuzzing): Deterministic autonomous SxS soak exercises all 4 biomes with
//!   adversarial perturbations and 0 crashes, 0 hash divergences, and 0 fixed-point faults.

use std::collections::BTreeSet;

use owo_engine_sim::{Tape, TapeBuilder};
use sxs_sandbox::{
    BIOME_COUNT, BiomeId, GOLDEN_BIOME_DEFAULT_TICKS, GoldenBiomeScenario, GoldenTapeError,
    SXS_SOAK_SEED, SXS_TAPE_FRAME_BYTES, SXS_TAPE_TICK_RATE_HZ, aggregate_golden_corpus_hash,
    golden_biome_input_for_tick, record_biome_golden_tape, run_sxs_autonomous_soak,
    verify_biome_golden_tape, verify_biome_golden_tape_bytes,
};

const RED_ROCK_TAPE: &[u8] = include_bytes!("../../../tests/golden/sxs/red-rock-canyon-v1.tape");
const DESERT_DUNES_TAPE: &[u8] = include_bytes!("../../../tests/golden/sxs/desert-dunes-v1.tape");
const ALPINE_MUD_TAPE: &[u8] =
    include_bytes!("../../../tests/golden/sxs/alpine-mud-forest-v1.tape");
const GLACIER_RIDGE_TAPE: &[u8] = include_bytes!("../../../tests/golden/sxs/glacier-ridge-v1.tape");

// ---------------------------------------------------------------------------
// Tier 1 (Unit, < 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_four_biome_golden_scenarios_unique_and_bounded() {
    let mut map_hashes = BTreeSet::new();
    let mut seeds = BTreeSet::new();
    let mut filenames = BTreeSet::new();

    for scenario in GoldenBiomeScenario::ALL {
        let mh = scenario.map_hash();
        assert!(
            map_hashes.insert(mh),
            "duplicate map_hash for {:?}",
            scenario.biome
        );
        assert!(
            seeds.insert(scenario.seed),
            "duplicate seed for {:?}",
            scenario.biome
        );
        assert!(
            filenames.insert(scenario.filename),
            "duplicate filename {}",
            scenario.filename
        );
        assert!(scenario.filename.ends_with(".tape"));
        assert_eq!(GoldenBiomeScenario::from_map_hash(&mh), Some(scenario));
    }

    assert_eq!(map_hashes.len(), BIOME_COUNT);
    assert_eq!(seeds.len(), BIOME_COUNT);

    // Input schedule stays strictly within SxsInput bounds across all biomes.
    for biome in BiomeId::ALL {
        for tick in 0..240 {
            let inp = golden_biome_input_for_tick(biome, tick);
            assert!((-1_000..=1_000).contains(&inp.throttle));
            assert!((0..=1_000).contains(&inp.brake));
            assert!((-1_000..=1_000).contains(&inp.steer));
            assert!(inp.handbrake <= 1);
        }
    }
}

#[test]
fn tier1_golden_tape_verifier_fails_closed_on_invalid_inputs() {
    // 1. Zero-tick recording rejected.
    assert!(matches!(
        record_biome_golden_tape(BiomeId::RedRockCanyon, 0),
        Err(GoldenTapeError::EmptyTape)
    ));

    // 2. Unknown map_hash rejected.
    let mut unknown_builder = TapeBuilder::new(
        SXS_TAPE_TICK_RATE_HZ,
        u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12),
        1,
        [0x99; 32],
    )
    .expect("builder init");
    unknown_builder
        .push_frame(&[0u8; SXS_TAPE_FRAME_BYTES])
        .expect("push frame");
    let unknown_tape = unknown_builder.finish([0u8; 32]);
    assert!(matches!(
        verify_biome_golden_tape(&unknown_tape),
        Err(GoldenTapeError::UnknownBiomeMapHash)
    ));

    // 3. Tampered expected_chain_hash fails closed.
    let scenario = GoldenBiomeScenario::for_biome(BiomeId::DesertDunes);
    let mut tampered = TapeBuilder::new(
        SXS_TAPE_TICK_RATE_HZ,
        u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12),
        scenario.seed,
        scenario.map_hash(),
    )
    .expect("builder init");
    tampered
        .push_frame(&golden_biome_input_for_tick(BiomeId::DesertDunes, 0).to_le_bytes())
        .expect("push frame");
    let bad_tape = tampered.finish([0xFF; 32]);
    assert!(matches!(
        verify_biome_golden_tape(&bad_tape),
        Err(GoldenTapeError::ChainHashMismatch {
            biome: BiomeId::DesertDunes,
            ..
        })
    ));

    // 4. Corrupt raw bytes return typed error without panicking.
    assert!(verify_biome_golden_tape_bytes(b"not-a-tape").is_err());

    // 5. Wrong tick rate fails closed.
    let mut wrong_hz = TapeBuilder::new(
        120,
        u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12),
        scenario.seed,
        scenario.map_hash(),
    )
    .expect("builder init");
    wrong_hz
        .push_frame(&[0u8; SXS_TAPE_FRAME_BYTES])
        .expect("push");
    let wrong_hz_tape = wrong_hz.finish([0u8; 32]);
    assert!(matches!(
        verify_biome_golden_tape(&wrong_hz_tape),
        Err(GoldenTapeError::TickRateMismatch {
            found: 120,
            expected: 60
        })
    ));

    // 6. Wrong input frame width fails closed.
    let mut wrong_width =
        TapeBuilder::new(SXS_TAPE_TICK_RATE_HZ, 8, scenario.seed, scenario.map_hash())
            .expect("builder init");
    wrong_width.push_frame(&[0u8; 8]).expect("push");
    let wrong_width_tape = wrong_width.finish([0u8; 32]);
    assert!(matches!(
        verify_biome_golden_tape(&wrong_width_tape),
        Err(GoldenTapeError::InputWidthMismatch {
            found: 8,
            expected: 12
        })
    ));

    // 7. Wrong seed fails closed.
    let mut wrong_seed = TapeBuilder::new(
        SXS_TAPE_TICK_RATE_HZ,
        u16::try_from(SXS_TAPE_FRAME_BYTES).unwrap_or(12),
        scenario.seed ^ 1,
        scenario.map_hash(),
    )
    .expect("builder init");
    wrong_seed
        .push_frame(&[0u8; SXS_TAPE_FRAME_BYTES])
        .expect("push");
    let wrong_seed_tape = wrong_seed.finish([0u8; 32]);
    assert!(matches!(
        verify_biome_golden_tape(&wrong_seed_tape),
        Err(GoldenTapeError::SeedMismatch { .. })
    ));

    // 8. Zero-tick soak fails closed.
    assert!(matches!(
        run_sxs_autonomous_soak(0, SXS_SOAK_SEED),
        Err(GoldenTapeError::EmptyTape)
    ));
}

// ---------------------------------------------------------------------------
// Tier 3 (Sim, 2–10 s): Frozen additive-only 4-biome golden .tape corpus
// ---------------------------------------------------------------------------

#[test]
fn tier3_frozen_four_biome_golden_tape_corpus_bit_exact() {
    let tapes: [(BiomeId, &[u8]); BIOME_COUNT] = [
        (BiomeId::RedRockCanyon, RED_ROCK_TAPE),
        (BiomeId::DesertDunes, DESERT_DUNES_TAPE),
        (BiomeId::AlpineMudForest, ALPINE_MUD_TAPE),
        (BiomeId::GlacierRidge, GLACIER_RIDGE_TAPE),
    ];

    let mut reports = Vec::with_capacity(BIOME_COUNT);
    for (expected_biome, raw) in tapes {
        let tape = Tape::decode(raw).expect("decode frozen golden .tape");
        assert_eq!(tape.total_ticks(), GOLDEN_BIOME_DEFAULT_TICKS);

        let report_a = verify_biome_golden_tape(&tape).expect("verify frozen golden .tape");
        let report_b = verify_biome_golden_tape_bytes(raw).expect("re-verify frozen golden .tape");
        assert_eq!(report_a, report_b, "replay must be bit-exact across runs");
        assert_eq!(report_a.biome, expected_biome);
        assert_eq!(report_a.ticks_verified, GOLDEN_BIOME_DEFAULT_TICKS);
        assert!(
            report_a.max_compression_bits > 0,
            "biome {:?} must exercise suspension compression",
            expected_biome
        );
        reports.push(report_a);
    }

    let arr = [reports[0], reports[1], reports[2], reports[3]];
    let corpus_hash = aggregate_golden_corpus_hash(&arr);
    assert_ne!(corpus_hash, [0u8; 32]);
}

// ---------------------------------------------------------------------------
// Tier 4 (Agent Fuzzing): Deterministic autonomous SxS soak smoke check
// (Full 1,000,000-tick soak runs in release via `sxs_golden --soak` & CI)
// ---------------------------------------------------------------------------

#[test]
fn tier4_autonomous_sxs_soak_deterministic_zero_faults() {
    // 6,000 ticks in debug mode verifies multi-biome autonomous driving, adversarial
    // perturbations, 0 fixed-point faults, 0 invariant violations, and bit-exact re-run parity.
    let rep_a = run_sxs_autonomous_soak(6_000, SXS_SOAK_SEED).expect("soak run A");
    let rep_b = run_sxs_autonomous_soak(6_000, SXS_SOAK_SEED).expect("soak run B");

    assert_eq!(rep_a, rep_b, "autonomous SxS soak must be bit-exact");
    assert_eq!(rep_a.fixed_point_faults, 0);
    assert_eq!(rep_a.invariant_violations, 0);
    assert!(rep_a.adversarial_perturbations > 0);
    assert!(rep_a.max_compression_bits > 0);
    assert!(rep_a.checkpoints_crossed >= 1);
}
