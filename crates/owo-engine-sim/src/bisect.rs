//! `O(log N)` deterministic `replay_bisect` localizing the earliest divergent tick,
//! system, and field between a reference replay and a candidate execution.

use core::fmt;

use crate::{
    ReferenceWorld, SimDriver, SimError, SimHeader, Tape, TapeError, World, hex_encode_32,
};

/// Exact integer `ceil(log2(n))` (`0` for `n <= 1`).
#[inline]
pub const fn ceil_log2(n: u64) -> u32 {
    if n <= 1 {
        0
    } else {
        u64::BITS - (n - 1).leading_zeros()
    }
}

/// Single field-level divergence reported by [`WorldDiff::diff_fields`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDiff {
    pub system: &'static str,
    pub field: &'static str,
    pub expected: String,
    pub actual: String,
}

/// Deterministic [`World`] capable of reporting structured `(system, field)` diffs.
pub trait WorldDiff: World {
    /// Compare `self` (expected) against `other` (actual) in canonical deterministic order.
    fn diff_fields(&self, other: &Self) -> Vec<FieldDiff>;
}

/// Helper that appends `"header"` and `"rng"` [`FieldDiff`] entries for [`SimHeader`].
pub fn diff_sim_header(expected: &SimHeader, actual: &SimHeader, out: &mut Vec<FieldDiff>) {
    if expected.tick_count != actual.tick_count {
        out.push(FieldDiff {
            system: "header",
            field: "tick_count",
            expected: expected.tick_count.to_string(),
            actual: actual.tick_count.to_string(),
        });
    }
    if expected.world_seed != actual.world_seed {
        out.push(FieldDiff {
            system: "header",
            field: "world_seed",
            expected: format!("0x{:016x}", expected.world_seed),
            actual: format!("0x{:016x}", actual.world_seed),
        });
    }
    if expected.map_hash != actual.map_hash {
        out.push(FieldDiff {
            system: "header",
            field: "map_hash",
            expected: hex_encode_32(&expected.map_hash),
            actual: hex_encode_32(&actual.map_hash),
        });
    }
    if expected.rng_state.seed != actual.rng_state.seed {
        out.push(FieldDiff {
            system: "rng",
            field: "seed",
            expected: hex_encode_32(&expected.rng_state.seed),
            actual: hex_encode_32(&actual.rng_state.seed),
        });
    }
    if expected.rng_state.stream != actual.rng_state.stream {
        out.push(FieldDiff {
            system: "rng",
            field: "stream",
            expected: expected.rng_state.stream.to_string(),
            actual: actual.rng_state.stream.to_string(),
        });
    }
    if expected.rng_state.word_index != actual.rng_state.word_index {
        out.push(FieldDiff {
            system: "rng",
            field: "word_index",
            expected: expected.rng_state.word_index.to_string(),
            actual: actual.rng_state.word_index.to_string(),
        });
    }
}

impl WorldDiff for ReferenceWorld {
    fn diff_fields(&self, other: &Self) -> Vec<FieldDiff> {
        let mut diffs = Vec::new();
        diff_sim_header(&self.header, &other.header, &mut diffs);
        if self.pos_x != other.pos_x {
            diffs.push(FieldDiff {
                system: "physics",
                field: "pos_x",
                expected: self.pos_x.to_string(),
                actual: other.pos_x.to_string(),
            });
        }
        if self.pos_y != other.pos_y {
            diffs.push(FieldDiff {
                system: "physics",
                field: "pos_y",
                expected: self.pos_y.to_string(),
                actual: other.pos_y.to_string(),
            });
        }
        if self.vel_x != other.vel_x {
            diffs.push(FieldDiff {
                system: "physics",
                field: "vel_x",
                expected: self.vel_x.to_string(),
                actual: other.vel_x.to_string(),
            });
        }
        if self.vel_y != other.vel_y {
            diffs.push(FieldDiff {
                system: "physics",
                field: "vel_y",
                expected: self.vel_y.to_string(),
                actual: other.vel_y.to_string(),
            });
        }
        if self.score != other.score {
            diffs.push(FieldDiff {
                system: "gameplay",
                field: "score",
                expected: self.score.to_string(),
                actual: other.score.to_string(),
            });
        }
        if self.last_buttons != other.last_buttons {
            diffs.push(FieldDiff {
                system: "gameplay",
                field: "last_buttons",
                expected: format!("0x{:08x}", self.last_buttons),
                actual: format!("0x{:08x}", other.last_buttons),
            });
        }
        diffs
    }
}

/// Output of [`bisect_earliest_divergence`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BisectSearch<T> {
    pub earliest_tick: Option<u64>,
    pub payload: Option<T>,
    pub probes: u32,
}

/// Generic `O(log N)` binary search over ticks `1..=total_ticks` for a monotonic divergence predicate.
///
/// `probe(tick)` returns `Ok(Some(payload))` when `tick` diverges and `Ok(None)` when it matches.
/// Uses at most `ceil(log2(total_ticks))` probes for every divergent tick `1 <= t < total_ticks`,
/// and at most `floor(log2(total_ticks)) + 1` probes for `t == total_ticks` or clean runs.
pub fn bisect_earliest_divergence<T, E, F>(
    total_ticks: u64,
    mut probe: F,
) -> Result<BisectSearch<T>, E>
where
    F: FnMut(u64) -> Result<Option<T>, E>,
{
    if total_ticks == 0 {
        return Ok(BisectSearch {
            earliest_tick: None,
            payload: None,
            probes: 0,
        });
    }

    let mut lo = 1u64;
    let mut hi = total_ticks;
    let mut probes = 0u32;
    let mut cached_tick: Option<u64> = None;
    let mut cached_payload: Option<T> = None;

    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        probes = probes.saturating_add(1);
        match probe(mid)? {
            Some(payload) => {
                cached_tick = Some(mid);
                cached_payload = Some(payload);
                hi = mid;
            }
            None => {
                lo = mid + 1;
            }
        }
    }

    if cached_tick == Some(lo) {
        return Ok(BisectSearch {
            earliest_tick: Some(lo),
            payload: cached_payload,
            probes,
        });
    }

    // All binary-search midpoints < total_ticks matched; evaluate the final tick once.
    probes = probes.saturating_add(1);
    match probe(lo)? {
        Some(payload) => Ok(BisectSearch {
            earliest_tick: Some(lo),
            payload: Some(payload),
            probes,
        }),
        None => Ok(BisectSearch {
            earliest_tick: None,
            payload: None,
            probes,
        }),
    }
}

/// Structured divergence details at the exact earliest divergent tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DivergenceDetail {
    pub tick: u64,
    pub expected_state_hash: [u8; 32],
    pub actual_state_hash: [u8; 32],
    pub expected_chain_hash: [u8; 32],
    pub actual_chain_hash: [u8; 32],
    pub diffs: Vec<FieldDiff>,
}

/// Outcome of [`replay_bisect`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BisectOutcome {
    NoDivergence,
    Diverged(DivergenceDetail),
}

/// Complete report emitted by [`replay_bisect`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BisectReport {
    pub total_ticks: u64,
    pub probes: u32,
    pub outcome: BisectOutcome,
}

/// Errors returned by [`replay_bisect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BisectError {
    Tape(TapeError),
    Sim(SimError),
}

impl From<TapeError> for BisectError {
    fn from(value: TapeError) -> Self {
        Self::Tape(value)
    }
}

impl From<SimError> for BisectError {
    fn from(value: SimError) -> Self {
        Self::Sim(value)
    }
}

impl fmt::Display for BisectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Tape(err) => write!(f, "tape error: {err}"),
            Self::Sim(err) => write!(f, "simulation error: {err}"),
        }
    }
}

impl core::error::Error for BisectError {}

/// Precomputed run index enabling `O(log(runs))` seeking into a compressed RLE [`Tape`].
struct IndexedTape<I> {
    cumulative_ticks: Vec<u64>,
    inputs: Vec<I>,
}

impl<I: Copy> IndexedTape<I> {
    fn build<Dec>(tape: &Tape, decode_input: &Dec) -> Result<Self, TapeError>
    where
        Dec: Fn(&[u8]) -> Result<I, TapeError>,
    {
        let mut cumulative_ticks = Vec::with_capacity(tape.run_count());
        let mut inputs = Vec::with_capacity(tape.run_count());
        let mut acc = 0u64;
        for (run_len, frame) in tape.runs() {
            let input = decode_input(frame)?;
            acc = acc
                .checked_add(u64::from(run_len))
                .ok_or(TapeError::TickLimitExceeded {
                    ticks: u64::MAX,
                    max: tape.total_ticks(),
                })?;
            cumulative_ticks.push(acc);
            inputs.push(input);
        }
        if acc != tape.total_ticks() {
            return Err(TapeError::TickCountMismatch {
                declared: tape.total_ticks(),
                decoded: acc,
            });
        }
        Ok(Self {
            cumulative_ticks,
            inputs,
        })
    }

    /// Execute ticks `(from_tick + 1)..=to_tick` on both reference and candidate drivers.
    fn advance_pair<W, F>(
        &self,
        from_tick: u64,
        to_tick: u64,
        ref_driver: &mut SimDriver<W>,
        cand_driver: &mut SimDriver<W>,
        candidate_post_step: &mut F,
    ) -> Result<(), SimError>
    where
        W: World<Input = I>,
        F: FnMut(u64, &mut W),
    {
        if to_tick <= from_tick {
            return Ok(());
        }
        let mut tick = from_tick + 1;
        // Find the first run whose cumulative end tick is >= `tick`.
        let mut run_idx = self.cumulative_ticks.partition_point(|&end| end < tick);
        while tick <= to_tick {
            let run_end = self.cumulative_ticks[run_idx];
            let input = self.inputs[run_idx];
            ref_driver.set_input(input);
            cand_driver.set_input(input);
            let segment_end = run_end.min(to_tick);
            while tick <= segment_end {
                ref_driver.try_tick()?;
                cand_driver.try_tick_with_hook(|t, w| candidate_post_step(t, w))?;
                tick += 1;
            }
            run_idx += 1;
        }
        Ok(())
    }
}

/// Run `O(log N)` checkpointed replay bisection on `tape`, comparing the reference `World::step`
/// against a candidate execution with `candidate_post_step(tick, &mut world)` applied each tick.
///
/// Because `SimDriver::chain_hash` is cryptographically chained across every tick, even transient
/// or self-healing perturbations produce a strictly monotonic divergence predicate, guaranteeing
/// convergence on the earliest divergent tick without looping.
pub fn replay_bisect<W, Init, Dec, Fault>(
    tape: &Tape,
    init_world: Init,
    decode_input: Dec,
    mut candidate_post_step: Fault,
) -> Result<BisectReport, BisectError>
where
    W: WorldDiff,
    W::Input: Copy + Default,
    Init: Fn(u64, [u8; 32]) -> W,
    Dec: Fn(&[u8]) -> Result<W::Input, TapeError>,
    Fault: FnMut(u64, &mut W),
{
    let header = tape.header();
    let total_ticks = header.total_ticks;
    if total_ticks == 0 {
        return Ok(BisectReport {
            total_ticks: 0,
            probes: 0,
            outcome: BisectOutcome::NoDivergence,
        });
    }

    let indexed = IndexedTape::build(tape, &decode_input)?;
    let init_ref = init_world(header.world_seed, header.map_hash);
    let init_cand = init_world(header.world_seed, header.map_hash);
    let mut ref_driver = SimDriver::new(init_ref, W::Input::default())?;
    let mut cand_driver = SimDriver::new(init_cand, W::Input::default())?;

    // Maintain the highest verified-matching checkpoint so total replayed ticks stay O(N).
    let mut good_tick = 0u64;
    let mut good_ref = ref_driver.snapshot();
    let mut good_cand = cand_driver.snapshot();

    let search = bisect_earliest_divergence::<DivergenceDetail, BisectError, _>(
        total_ticks,
        |target_tick| {
            ref_driver.restore(&good_ref)?;
            cand_driver.restore(&good_cand)?;

            indexed.advance_pair(
                good_tick,
                target_tick,
                &mut ref_driver,
                &mut cand_driver,
                &mut candidate_post_step,
            )?;

            let ref_chain = ref_driver.chain_hash();
            let cand_chain = cand_driver.chain_hash();
            let ref_state = ref_driver.state_hash();
            let cand_state = cand_driver.state_hash();

            if ref_chain == cand_chain && ref_state == cand_state {
                good_tick = target_tick;
                good_ref = ref_driver.snapshot();
                good_cand = cand_driver.snapshot();
                Ok(None)
            } else {
                let diffs = ref_driver.world().diff_fields(cand_driver.world());
                Ok(Some(DivergenceDetail {
                    tick: target_tick,
                    expected_state_hash: ref_state,
                    actual_state_hash: cand_state,
                    expected_chain_hash: ref_chain,
                    actual_chain_hash: cand_chain,
                    diffs,
                }))
            }
        },
    )?;

    let outcome = match search.payload {
        Some(detail) => BisectOutcome::Diverged(detail),
        None => BisectOutcome::NoDivergence,
    };

    Ok(BisectReport {
        total_ticks,
        probes: search.probes,
        outcome,
    })
}
