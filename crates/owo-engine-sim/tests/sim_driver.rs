//! 4-Tier verification suite for `CORE-04` (`RULE-030`):
//! - Tier 1 (Unit, < 1 s): Rewind/replay equivalence (`state_hash` + `chain_hash`), `SnapshotRing<W>`
//!   bounds/lookup/truncate/errors, and always-on release `tick` stamp-assert trigger tests.
//! - Tier 2 (Integration, 1–5 s): Visual camera orbit/pitch/zoom/mode/offset mutations have zero
//!   effect on `World` `state_hash` or `chain_hash`; mechanical `input_ref_yaw` BAM only enters `World`.
//! - Tier 3 (Sim, 2–10 s): `SnapshotRing<W>` handles 10,000-tick rewind/branch/replay cycles with
//!   bit-exact `chain_hash` and `state_hash` equivalence.
//! - Tier 4 (Agent Fuzzing): Interleaved `restore`, `set_input`, `set_input_for_tick`, `tick`,
//!   `try_tick`, and ring wrap-around with adversarial timestamps/inputs confirm stamp-assert
//!   invariants never silently pass bad state.

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Angle, Fixed, FxVec3, cos, sin};
use owo_engine_sim::{
    SimDriver, SimError, SimHeader, Snapshot, SnapshotRing, VisualCamera, VisualCameraMode, World,
};
use rand_chacha::ChaCha8Rng;
use rand_core::{RngCore, SeedableRng};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VehicleInput {
    throttle: i32,
    steer: i32,
    input_ref_yaw: Angle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct VehicleWorld {
    header: SimHeader,
    pos_x: i64,
    pos_z: i64,
    vel_x: i32,
    vel_z: i32,
    last_ref_yaw_bits: u32,
    _pad: u32,
}

impl VehicleWorld {
    fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(world_seed, map_hash),
            pos_x: 0,
            pos_z: 0,
            vel_x: 0,
            vel_z: 0,
            last_ref_yaw_bits: 0,
            _pad: 0,
        }
    }
}

impl World for VehicleWorld {
    type Input = VehicleInput;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        self.last_ref_yaw_bits = input.input_ref_yaw.to_bits();

        let dir_x = cos(input.input_ref_yaw).to_bits() >> 14;
        let dir_z = sin(input.input_ref_yaw).to_bits() >> 14;
        let noise = (self.header.rng_state.next_u32() & 0x3) as i32;

        let ax = (i64::from(input.throttle) * i64::from(dir_x)) >> 16;
        let az = (i64::from(input.throttle) * i64::from(dir_z)) >> 16;

        self.vel_x = self
            .vel_x
            .saturating_add(ax.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
            .saturating_add(input.steer)
            .saturating_add(noise);
        self.vel_z = self
            .vel_z
            .saturating_add(az.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
        self.pos_x = self.pos_x.saturating_add(i64::from(self.vel_x));
        self.pos_z = self.pos_z.saturating_add(i64::from(self.vel_z));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultMode {
    Normal,
    StallTick,
    SkipTick,
    BackwardTick,
    MutateSeed,
    MutateMapHash,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct FaultyWorld {
    header: SimHeader,
    counter: u64,
}

impl FaultyWorld {
    fn new(seed: u64) -> Self {
        Self {
            header: SimHeader::new(seed, [0xAB; 32]),
            counter: 0,
        }
    }
}

impl World for FaultyWorld {
    type Input = FaultMode;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.counter = self.counter.wrapping_add(1);
        match *input {
            FaultMode::Normal => {
                self.header.tick_count = self.header.tick_count.wrapping_add(1);
            }
            FaultMode::StallTick => {}
            FaultMode::SkipTick => {
                self.header.tick_count = self.header.tick_count.wrapping_add(2);
            }
            FaultMode::BackwardTick => {
                self.header.tick_count = self.header.tick_count.saturating_sub(1);
            }
            FaultMode::MutateSeed => {
                self.header.tick_count = self.header.tick_count.wrapping_add(1);
                self.header.world_seed ^= 0xDEAD_BEEF;
            }
            FaultMode::MutateMapHash => {
                self.header.tick_count = self.header.tick_count.wrapping_add(1);
                self.header.map_hash[0] ^= 0xFF;
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct MisalignedHeaderWorld {
    prefix: u64,
    header: SimHeader,
}

impl World for MisalignedHeaderWorld {
    type Input = ();

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, _input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
    }
}

fn synthetic_input(tick: u64, ref_yaw: Angle) -> VehicleInput {
    let throttle = ((tick % 17) as i32) * 128 - 512;
    let steer = ((tick % 7) as i32) - 3;
    VehicleInput {
        throttle,
        steer,
        input_ref_yaw: ref_yaw,
    }
}

// ---------------------------------------------------------------------------
// Tier 1 (Unit, < 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_rewind_replay_equivalence() {
    let map_hash = [0x42; 32];
    let mut driver = SimDriver::new(VehicleWorld::new(7, map_hash), VehicleInput::default())
        .expect("valid world");
    let mut ring = SnapshotRing::try_new(64).expect("non-zero capacity");
    ring.push(driver.snapshot()).expect("push tick 0");

    let mut inputs = Vec::with_capacity(120);
    for t in 1..=120u64 {
        let input = synthetic_input(t, Angle::from_bits((t as u32).wrapping_mul(0x0100_0000)));
        inputs.push(input);
        driver.set_input(input);
        driver.tick();
        if t % 10 == 0 {
            ring.push(driver.snapshot())
                .expect("push periodic snapshot");
        }
    }

    let expected_state = driver.state_hash();
    let expected_chain = driver.chain_hash();

    let rewound_tick = driver
        .rewind_from_ring(&mut ring, 55)
        .expect("rewind to <= 55");
    assert_eq!(rewound_tick, 50);
    assert_eq!(driver.tick_count(), 50);

    for t in 51..=120u64 {
        driver.set_input(inputs[(t - 1) as usize]);
        driver.tick();
    }

    assert_eq!(driver.state_hash(), expected_state);
    assert_eq!(driver.chain_hash(), expected_chain);
}

#[test]
fn tier1_chain_hash_detects_history_divergence_even_if_state_converges() {
    let mut a = SimDriver::new(FaultyWorld::new(9), FaultMode::Normal).expect("valid");
    let mut b = SimDriver::new(FaultyWorld::new(9), FaultMode::Normal).expect("valid");

    a.tick();
    b.tick();
    assert_eq!(a.state_hash(), b.state_hash());
    assert_eq!(a.chain_hash(), b.chain_hash());

    // Tamper only snapshot chain_hash on b while keeping identical world bytes.
    let mut tampered = b.snapshot();
    tampered.chain_hash[0] ^= 0x01;
    b.restore(&tampered).expect("matching tick");

    a.tick();
    b.tick();
    assert_eq!(a.state_hash(), b.state_hash());
    assert_ne!(a.chain_hash(), b.chain_hash());
}

#[test]
#[should_panic(expected = "SimDriver tick stamp-assert failed")]
fn tier1_release_stamp_assert_panics_on_stalled_tick() {
    let mut driver = SimDriver::new(FaultyWorld::new(1), FaultMode::StallTick).expect("valid");
    driver.tick();
}

#[test]
#[should_panic(expected = "SimDriver tick stamp-assert failed")]
fn tier1_release_stamp_assert_panics_on_skipped_tick() {
    let mut driver = SimDriver::new(FaultyWorld::new(2), FaultMode::SkipTick).expect("valid");
    driver.tick();
}

#[test]
#[should_panic(expected = "SimDriver tick stamp-assert failed")]
fn tier1_release_stamp_assert_panics_on_backward_tick() {
    let mut driver = SimDriver::new(FaultyWorld::new(3), FaultMode::Normal).expect("valid");
    driver.tick();
    driver.set_input(FaultMode::BackwardTick);
    driver.tick();
}

#[test]
#[should_panic(expected = "SimDriver tick stamp-assert failed")]
fn tier1_release_stamp_assert_panics_on_mutated_seed() {
    let mut driver = SimDriver::new(FaultyWorld::new(4), FaultMode::MutateSeed).expect("valid");
    driver.tick();
}

#[test]
#[should_panic(expected = "SimDriver tick stamp-assert failed")]
fn tier1_release_stamp_assert_panics_on_mutated_map_hash() {
    let mut driver = SimDriver::new(FaultyWorld::new(5), FaultMode::MutateMapHash).expect("valid");
    driver.tick();
}

#[test]
fn tier1_try_tick_rolls_back_atomically_on_stamp_failure() {
    let mut driver = SimDriver::new(FaultyWorld::new(11), FaultMode::Normal).expect("valid");
    driver.tick();
    let saved_state = driver.state_hash();
    let saved_chain = driver.chain_hash();
    let saved_counter = driver.world().counter;

    driver.set_input(FaultMode::SkipTick);
    let err = driver.try_tick().expect_err("skipped tick must fail");
    assert_eq!(
        err,
        SimError::PostTickMismatch {
            expected: 2,
            actual: 3
        }
    );
    assert_eq!(driver.tick_count(), 1);
    assert_eq!(driver.state_hash(), saved_state);
    assert_eq!(driver.chain_hash(), saved_chain);
    assert_eq!(driver.world().counter, saved_counter);

    // Tick overflow at u64::MAX must also fail cleanly without wrapping.
    let mut max_world = FaultyWorld::new(12);
    max_world.header.tick_count = u64::MAX;
    let mut max_driver = SimDriver::new(max_world, FaultMode::Normal).expect("valid");
    assert_eq!(
        max_driver.try_tick(),
        Err(SimError::TickOverflow { tick: u64::MAX })
    );
}

#[test]
fn tier1_rejects_misaligned_header_and_zero_ring_capacity() {
    let bad = MisalignedHeaderWorld {
        prefix: 0,
        header: SimHeader::new(1, [0; 32]),
    };
    assert_eq!(
        SimDriver::new(bad, ()),
        Err(SimError::HeaderNotAtOffsetZero)
    );
    assert_eq!(
        SnapshotRing::<FaultyWorld>::try_new(0).unwrap_err(),
        SimError::ZeroSnapshotCapacity
    );
}

#[test]
fn tier1_snapshot_ring_wrap_lookup_and_monotonic_guard() {
    let mut driver = SimDriver::new(FaultyWorld::new(77), FaultMode::Normal).expect("valid");
    let mut ring = SnapshotRing::try_new(4).expect("cap 4");

    ring.push(driver.snapshot()).expect("tick 0");
    for _ in 0..6 {
        driver.tick();
        ring.push(driver.snapshot()).expect("monotonic push");
    }

    assert_eq!(ring.len(), 4);
    assert!(ring.is_full());
    assert_eq!(ring.oldest().map(|s| s.tick), Some(3));
    assert_eq!(ring.latest().map(|s| s.tick), Some(6));
    assert!(ring.get_tick(2).is_none());
    assert_eq!(ring.get_tick(4).map(|s| s.tick), Some(4));
    assert_eq!(ring.nearest_at_or_before(5).map(|s| s.tick), Some(5));
    assert!(ring.nearest_at_or_before(2).is_none());

    // Duplicate or out-of-order push must be rejected.
    assert_eq!(
        ring.push(driver.snapshot()),
        Err(SimError::NonMonotonicSnapshot {
            latest_tick: 6,
            incoming_tick: 6
        })
    );

    let dropped = ring.truncate_after(4);
    assert_eq!(dropped, 2);
    assert_eq!(ring.len(), 2);
    assert_eq!(ring.latest().map(|s| s.tick), Some(4));

    // Logical equality holds across wrapped/truncated/cleared rings, and iter() yields oldest->newest.
    let mut fresh = SnapshotRing::try_new(4).expect("cap 4");
    for snap in ring.iter().copied() {
        fresh.push(snap).expect("copy into fresh ring");
    }
    assert_eq!(ring, fresh);
    assert_eq!(ring.iter().map(|s| s.tick).collect::<Vec<_>>(), vec![3, 4]);

    let dropped_all = ring.truncate_after(0);
    assert_eq!(dropped_all, 2);
    assert!(ring.is_empty());
    fresh.clear();
    assert_eq!(ring, fresh);
    assert_eq!(ring.capacity(), 4);
}

#[test]
fn tier1_visual_camera_zoom_clamps_and_saturates() {
    let mut cam = VisualCamera::new(Angle::ZERO, Fixed::from_int(-5));
    assert_eq!(cam.zoom_distance(), Fixed::ZERO);

    cam.zoom(Fixed::MAX);
    assert_eq!(cam.zoom_distance(), Fixed::MAX);
    cam.zoom(Fixed::from_int(1));
    assert_eq!(cam.zoom_distance(), Fixed::MAX);

    cam.zoom(Fixed::MIN);
    assert_eq!(cam.zoom_distance(), Fixed::ZERO);
}

// ---------------------------------------------------------------------------
// Tier 2 (Integration, 1–5 s)
// ---------------------------------------------------------------------------

#[test]
fn tier2_visual_camera_mutations_have_zero_effect_on_world_hashes() {
    let map_hash = [0x99; 32];
    let mut baseline =
        SimDriver::new(VehicleWorld::new(101, map_hash), VehicleInput::default()).expect("valid");
    let mut mutated =
        SimDriver::new(VehicleWorld::new(101, map_hash), VehicleInput::default()).expect("valid");

    // Set identical mechanical input_ref_yaw on both cameras.
    let initial_yaw = Angle::QUARTER_TURN;
    baseline.visual_camera_mut().input_ref_yaw = initial_yaw;
    mutated.visual_camera_mut().input_ref_yaw = initial_yaw;

    for t in 1..=250u64 {
        // Aggressively mutate visual-only camera state on `mutated`.
        {
            let cam: &mut VisualCamera = mutated.visual_camera_mut();
            cam.orbit(
                Angle::from_bits((t as u32).wrapping_mul(0x0333_3333)),
                Angle::from_bits((t as u32).wrapping_mul(0x0111_1111)),
            );
            cam.zoom(if t % 2 == 0 {
                Fixed::from_int(3)
            } else {
                Fixed::from_int(-2)
            });
            cam.mode = match t % 3 {
                0 => VisualCameraMode::Follow,
                1 => VisualCameraMode::Orbit,
                _ => VisualCameraMode::FreeFly,
            };
            cam.follow_offset = FxVec3::new(
                Fixed::from_int((t % 11) as i16),
                Fixed::from_int(4),
                Fixed::from_int(-((t % 7) as i16)),
            );
        }

        let in_a = synthetic_input(t, baseline.visual_camera().input_ref_yaw);
        let in_b = synthetic_input(t, mutated.visual_camera().input_ref_yaw);
        assert_eq!(in_a, in_b);

        baseline.set_input(in_a);
        mutated.set_input(in_b);
        let ra = baseline.tick();
        let rb = mutated.tick();
        assert_eq!(ra.state_hash, rb.state_hash);
        assert_eq!(ra.chain_hash, rb.chain_hash);
    }

    // Mutating mechanical input_ref_yaw MUST deterministically change World hashes.
    mutated.visual_camera_mut().latch_orbit_as_input_ref_yaw();
    assert_ne!(
        baseline.visual_camera().input_ref_yaw,
        mutated.visual_camera().input_ref_yaw
    );
    baseline.set_input(synthetic_input(251, baseline.visual_camera().input_ref_yaw));
    mutated.set_input(synthetic_input(251, mutated.visual_camera().input_ref_yaw));
    let ra = baseline.tick();
    let rb = mutated.tick();
    assert_ne!(ra.state_hash, rb.state_hash);
    assert_ne!(ra.chain_hash, rb.chain_hash);
}

// ---------------------------------------------------------------------------
// Tier 3 (Sim, 2–10 s)
// ---------------------------------------------------------------------------

#[test]
fn tier3_snapshot_ring_10000_tick_rewind_branch_replay_equivalence() {
    let map_hash = [0x5A; 32];
    let total_ticks: u64 = 10_000;
    let snapshot_stride: u64 = 25;

    let mut inputs = Vec::with_capacity(total_ticks as usize);
    for t in 1..=total_ticks {
        let yaw = Angle::from_bits((t as u32).wrapping_mul(0x0040_0001));
        inputs.push(synthetic_input(t, yaw));
    }

    let mut driver =
        SimDriver::new(VehicleWorld::new(2026, map_hash), VehicleInput::default()).expect("valid");
    let mut ring = SnapshotRing::try_new(128).expect("bounded ring");
    ring.push(driver.snapshot()).expect("tick 0");

    let mut checkpoints: Vec<(u64, [u8; 32], [u8; 32])> = Vec::new();
    for t in 1..=total_ticks {
        driver.set_input(inputs[(t - 1) as usize]);
        let receipt = driver.tick();
        if t % snapshot_stride == 0 {
            ring.push(driver.snapshot()).expect("push snapshot");
        }
        if t % 1_000 == 0 {
            checkpoints.push((t, receipt.state_hash, receipt.chain_hash));
        }
    }

    let final_state = driver.state_hash();
    let final_chain = driver.chain_hash();

    // Ring is strictly bounded to 128 snapshots covering the last ~3,175 ticks.
    assert_eq!(ring.len(), 128);
    assert_eq!(ring.latest().map(|s| s.tick), Some(10_000));
    assert_eq!(ring.oldest().map(|s| s.tick), Some(6_825));

    // Rewind to tick 7_510 (snaps to 7_500), branch with alternate inputs for 300 ticks,
    // verify divergence, then rewind back to 7_500 and replay original inputs to 10_000.
    let snapped = driver
        .rewind_from_ring(&mut ring, 7_510)
        .expect("rewind within ring window");
    assert_eq!(snapped, 7_500);

    for t in 7_501..=7_800u64 {
        let alt = VehicleInput {
            throttle: 1024,
            steer: -7,
            input_ref_yaw: Angle::HALF_TURN,
        };
        driver.set_input(alt);
        driver.tick();
        if t % snapshot_stride == 0 {
            ring.push(driver.snapshot()).expect("push branch snapshot");
        }
    }
    let branch_chain_7800 = driver.chain_hash();

    // Rewind back to 7_500 and replay original tape through 10_000.
    let snapped_again = driver
        .rewind_from_ring(&mut ring, 7_500)
        .expect("rewind 7500");
    assert_eq!(snapped_again, 7_500);

    let mut orig_chain_7800 = [0u8; 32];
    for t in 7_501..=total_ticks {
        driver.set_input(inputs[(t - 1) as usize]);
        let receipt = driver.tick();
        if t == 7_800 {
            orig_chain_7800 = receipt.chain_hash;
        }
        if t % snapshot_stride == 0 {
            ring.push(driver.snapshot()).expect("re-push");
        }
    }

    assert_ne!(branch_chain_7800, orig_chain_7800);
    assert_eq!(driver.state_hash(), final_state);
    assert_eq!(driver.chain_hash(), final_chain);

    // Cross-check against a fresh clean reference run from tick 0.
    let mut reference =
        SimDriver::new(VehicleWorld::new(2026, map_hash), VehicleInput::default()).expect("valid");
    for t in 1..=total_ticks {
        reference.set_input(inputs[(t - 1) as usize]);
        let r = reference.tick();
        if t % 1_000 == 0 {
            let idx = (t / 1_000 - 1) as usize;
            assert_eq!(checkpoints[idx], (t, r.state_hash, r.chain_hash));
        }
    }
    assert_eq!(reference.state_hash(), final_state);
    assert_eq!(reference.chain_hash(), final_chain);
}

// ---------------------------------------------------------------------------
// Tier 4 (Agent Fuzzing)
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_interleaved_driver_ring_and_adversarial_timestamps() {
    let mut rng = ChaCha8Rng::from_seed([0xCE; 32]);
    let mut driver = SimDriver::new(FaultyWorld::new(0x5EED), FaultMode::Normal).expect("valid");
    let mut ring = SnapshotRing::try_new(16).expect("cap 16");
    ring.push(driver.snapshot()).expect("tick 0");

    for _ in 0..4_000 {
        let prev_tick = driver.tick_count();
        let prev_state = driver.state_hash();
        let prev_chain = driver.chain_hash();

        match rng.next_u32() % 8 {
            0..=2 => {
                // Normal stamped input + tick.
                let next_tick = prev_tick + 1;
                driver
                    .set_input_for_tick(next_tick, FaultMode::Normal)
                    .expect("valid next tick");
                let r = driver.try_tick().expect("normal step succeeds");
                assert_eq!(r.tick, next_tick);
                if rng.next_u32() % 2 == 0 {
                    ring.push(driver.snapshot()).expect("monotonic push");
                }
            }
            3 => {
                // Adversarial future/stale input timestamp must be rejected.
                let bad_tick = if rng.next_u32() % 2 == 0 {
                    prev_tick
                } else {
                    prev_tick.saturating_add(2 + u64::from(rng.next_u32() % 10))
                };
                let err = driver
                    .set_input_for_tick(bad_tick, FaultMode::Normal)
                    .expect_err("adversarial input timestamp must fail");
                assert_eq!(
                    err,
                    SimError::InputTickMismatch {
                        expected: prev_tick + 1,
                        actual: bad_tick
                    }
                );
                assert_eq!(driver.tick_count(), prev_tick);
            }
            4 => {
                // Adversarial FaultMode step must be caught and rolled back atomically.
                let fault = match rng.next_u32() % 5 {
                    0 => FaultMode::StallTick,
                    1 => FaultMode::SkipTick,
                    2 => FaultMode::BackwardTick,
                    3 => FaultMode::MutateSeed,
                    _ => FaultMode::MutateMapHash,
                };
                driver.set_input(fault);
                let res = driver.try_tick();
                assert!(res.is_err(), "fault {fault:?} must never silently pass");
                assert_eq!(driver.tick_count(), prev_tick);
                assert_eq!(driver.state_hash(), prev_state);
                assert_eq!(driver.chain_hash(), prev_chain);
            }
            5 => {
                // Adversarial tampered Snapshot (mismatched tick) must be rejected by both
                // `SimDriver::restore` and `SnapshotRing::push`.
                let mut bad_snap: Snapshot<FaultyWorld> = driver.snapshot();
                bad_snap.tick = bad_snap
                    .tick
                    .wrapping_add(1 + u64::from(rng.next_u32() % 5));
                assert!(matches!(
                    driver.restore(&bad_snap),
                    Err(SimError::SnapshotTickMismatch { .. })
                ));
                assert!(matches!(
                    ring.push(bad_snap),
                    Err(SimError::SnapshotTickMismatch { .. })
                ));
                assert_eq!(driver.tick_count(), prev_tick);
                assert_eq!(driver.state_hash(), prev_state);
                assert_eq!(driver.chain_hash(), prev_chain);
            }
            6 => {
                // Valid rewind from ring (if non-empty) + truncate branch.
                if let (Some(oldest), Some(latest)) = (ring.oldest(), ring.latest()) {
                    let span = latest.tick.saturating_sub(oldest.tick);
                    let target = oldest.tick + (u64::from(rng.next_u32()) % (span + 1));
                    let restored = driver
                        .rewind_from_ring(&mut ring, target)
                        .expect("target in ring range");
                    assert!(restored <= target);
                    assert_eq!(driver.tick_count(), restored);
                    assert_eq!(ring.latest().map(|s| s.tick), Some(restored));
                }
            }
            _ => {
                // Adversarial non-monotonic push into ring must be rejected.
                if let Some(oldest) = ring.oldest().copied() {
                    let err = ring
                        .push(oldest)
                        .expect_err("re-pushing older snapshot must fail");
                    assert!(matches!(err, SimError::NonMonotonicSnapshot { .. }));
                }
            }
        }
    }
}
