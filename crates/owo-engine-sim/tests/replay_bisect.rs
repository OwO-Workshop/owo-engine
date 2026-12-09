//! 4-Tier verification tests for CORE-06: `O(log N)` `replay_bisect` and `CoreParityWorld`.

use owo_engine_sim::{
    BisectOutcome, CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ,
    CoreParityInput, CoreParityWorld, ReferenceInput, ReferenceWorld, bisect_earliest_divergence,
    ceil_log2, record_core_parity_tape, record_reference_tape, replay_bisect,
    verify_core_parity_tape,
};

// ---------------------------------------------------------------------------
// Tier 1 (Unit, < 1 s): binary search probe bounds & structured diff reporting
// ---------------------------------------------------------------------------

#[test]
fn tier1_ceil_log2_boundaries() {
    assert_eq!(ceil_log2(0), 0);
    assert_eq!(ceil_log2(1), 0);
    assert_eq!(ceil_log2(2), 1);
    assert_eq!(ceil_log2(3), 2);
    assert_eq!(ceil_log2(4), 2);
    assert_eq!(ceil_log2(5), 3);
    assert_eq!(ceil_log2(65_536), 16);
    assert_eq!(ceil_log2(65_537), 17);
    assert_eq!(ceil_log2(100_000), 17);
}

#[test]
fn tier1_bisect_probe_count_within_ceil_log2() {
    for &n in &[2u64, 3, 4, 7, 8, 15, 16, 100, 1024, 65_536] {
        let max_probes = ceil_log2(n);
        for fault_tick in [1, n / 3, n / 2, n.saturating_sub(1)].into_iter() {
            if fault_tick == 0 || fault_tick >= n {
                continue;
            }
            let res = bisect_earliest_divergence(n, |tick| {
                if tick >= fault_tick {
                    Ok::<Option<u64>, ()>(Some(tick))
                } else {
                    Ok(None)
                }
            })
            .expect("oracle ok");

            assert_eq!(res.earliest_tick, Some(fault_tick));
            assert!(
                res.probes <= max_probes,
                "n={n}, fault_tick={fault_tick}: probes={} > ceil(log2(n))={max_probes}",
                res.probes
            );
        }
    }
}

#[test]
fn tier1_bisect_boundary_first_last_and_clean() {
    // Clean run: no divergence.
    let clean = bisect_earliest_divergence(64, |_| Ok::<Option<()>, ()>(None)).expect("ok");
    assert_eq!(clean.earliest_tick, None);
    assert!(clean.probes <= ceil_log2(64) + 1);

    // Divergence on the very last tick N.
    let last = bisect_earliest_divergence(64, |t| Ok::<Option<u64>, ()>((t == 64).then_some(t)))
        .expect("ok");
    assert_eq!(last.earliest_tick, Some(64));
    assert!(last.probes <= ceil_log2(64) + 1);

    // Single-tick tape.
    let single = bisect_earliest_divergence(1, |t| Ok::<Option<u64>, ()>(Some(t))).expect("ok");
    assert_eq!(single.earliest_tick, Some(1));
    assert_eq!(single.probes, 1);

    // Zero-tick tape.
    let zero = bisect_earliest_divergence(0, |_| Ok::<Option<()>, ()>(None)).expect("ok");
    assert_eq!(zero.earliest_tick, None);
    assert_eq!(zero.probes, 0);
}

#[test]
fn tier1_replay_bisect_reports_structured_system_and_field_diff() {
    let tape = record_reference_tape(0x1234, [0x5Au8; 32], 60, 256).expect("record tape");

    let report = replay_bisect(
        &tape,
        ReferenceWorld::new,
        ReferenceInput::from_le_bytes,
        |tick, world| {
            if tick == 173 {
                world.score ^= 1;
            }
        },
    )
    .expect("bisect ok");

    assert!(
        report.probes <= ceil_log2(256),
        "probes {} exceeded ceil_log2(256)={}",
        report.probes,
        ceil_log2(256)
    );
    match report.outcome {
        BisectOutcome::Diverged(div) => {
            assert_eq!(div.tick, 173);
            assert_ne!(div.expected_chain_hash, div.actual_chain_hash);
            assert_ne!(div.expected_state_hash, div.actual_state_hash);
            assert_eq!(div.diffs.len(), 1);
            assert_eq!(div.diffs[0].system, "gameplay");
            assert_eq!(div.diffs[0].field, "score");
            assert_ne!(div.diffs[0].expected, div.diffs[0].actual);
        }
        BisectOutcome::NoDivergence => panic!("expected divergence at tick 173"),
    }
}

#[test]
fn tier1_core_parity_tape_records_and_verifies_cleanly() {
    let tape = record_core_parity_tape(
        CORE_PARITY_SEED,
        CORE_PARITY_MAP_HASH,
        CORE_PARITY_TICK_RATE_HZ,
        600,
    )
    .expect("record core parity tape");
    let report = verify_core_parity_tape(&tape).expect("verify core parity tape");
    assert_eq!(report.ticks_verified, 600);
    assert_eq!(report.final_chain_hash, tape.header().expected_chain_hash);
}

// ---------------------------------------------------------------------------
// Tier 3 (Sim, 2–10 s): synthetic single-bit fault at tick 42,137 in <= 17 probes
// ---------------------------------------------------------------------------

#[test]
fn tier3_single_bit_fault_at_tick_42137_localized_in_at_most_17_probes() {
    const TOTAL_TICKS: u64 = 65_536;
    const FAULT_TICK: u64 = 42_137;

    let tape = record_core_parity_tape(
        CORE_PARITY_SEED,
        CORE_PARITY_MAP_HASH,
        CORE_PARITY_TICK_RATE_HZ,
        TOTAL_TICKS,
    )
    .expect("record 65,536-tick core parity tape");

    let report = replay_bisect(
        &tape,
        CoreParityWorld::new,
        CoreParityInput::from_le_bytes,
        |tick, world| {
            if tick == FAULT_TICK {
                // Inject a single-bit perturbation into physics velocity.
                world.vel_y ^= 1;
            }
        },
    )
    .expect("replay_bisect ok");

    assert!(
        report.probes <= 17,
        "expected <= 17 probes for tick {FAULT_TICK}, got {}",
        report.probes
    );
    match report.outcome {
        BisectOutcome::Diverged(div) => {
            assert_eq!(div.tick, FAULT_TICK);
            assert!(
                div.diffs
                    .iter()
                    .any(|d| d.system == "physics" && d.field == "vel_y"),
                "expected physics.vel_y diff, got: {:?}",
                div.diffs
            );
        }
        BisectOutcome::NoDivergence => panic!("expected divergence at tick {FAULT_TICK}"),
    }
}

// ---------------------------------------------------------------------------
// Tier 4 (Agent Fuzzing): random single-bit & multi-system perturbations
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_random_single_bit_and_multi_system_perturbations_converge() {
    const TOTAL_TICKS: u64 = 1_024;
    let tape = record_core_parity_tape(
        CORE_PARITY_SEED ^ 0xBEEF,
        CORE_PARITY_MAP_HASH,
        CORE_PARITY_TICK_RATE_HZ,
        TOTAL_TICKS,
    )
    .expect("record fuzz tape");

    let mut prng: u64 = 0xD1B5_4A32_D192_ED03;
    let next_u64 = |state: &mut u64| -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state
    };

    for case in 0..48u32 {
        // Generate 1..=3 distinct fault ticks in 1..=TOTAL_TICKS; earliest must always be found.
        let num_faults = 1 + usize::try_from(next_u64(&mut prng) % 3).unwrap_or(0);
        let mut fault_ticks = Vec::with_capacity(num_faults);
        for _ in 0..num_faults {
            let t = 1 + (next_u64(&mut prng) % TOTAL_TICKS);
            fault_ticks.push(t);
        }
        let earliest = *fault_ticks.iter().min().expect("non-empty");
        let target_mask = next_u64(&mut prng);
        let bit_shift = u32::try_from(next_u64(&mut prng) % 16).unwrap_or(0);

        let report = replay_bisect(
            &tape,
            CoreParityWorld::new,
            CoreParityInput::from_le_bytes,
            |tick, world| {
                if fault_ticks.contains(&tick) {
                    // Single-bit or multi-system perturbation depending on case parity.
                    if case % 2 == 0 {
                        match target_mask % 5 {
                            0 => world.pos_x ^= 1i64 << bit_shift,
                            1 => world.vel_z ^= 1i32 << bit_shift,
                            2 => world.contact_count ^= 1u32 << bit_shift,
                            3 => world.score ^= 1u32 << bit_shift,
                            _ => world.header.rng_state.stream ^= 1u64 << bit_shift,
                        }
                    } else {
                        // Multi-system simultaneous perturbation.
                        world.pos_y ^= 1i64 << bit_shift;
                        world.energy ^= 1u32 << (bit_shift % 8);
                        world.last_toi_raw ^= 1i32 << bit_shift;
                    }
                }
            },
        )
        .expect("fuzz replay_bisect ok");

        assert!(
            report.probes <= ceil_log2(TOTAL_TICKS) + 1,
            "case {case}: probes {} exceeded bound",
            report.probes
        );
        match report.outcome {
            BisectOutcome::Diverged(div) => {
                assert_eq!(
                    div.tick, earliest,
                    "case {case}: expected earliest divergent tick {earliest}, got {}",
                    div.tick
                );
                assert!(
                    !div.diffs.is_empty(),
                    "case {case}: expected non-empty field diffs at tick {earliest}"
                );
            }
            BisectOutcome::NoDivergence => {
                panic!("case {case}: missed divergence at earliest tick {earliest}");
            }
        }
    }
}
