//! 4-Tier verification suite for `CORE-03` (`RULE-030`):
//! - Tier 1 (Unit): `#[repr(C)] SimHeader` layout & zero-padding, `ChaCha8Rng` determinism,
//!   SoA `Pool<T, N>` alloc/free/LIFO reuse, stale-handle rejection, capacity-exhaustion errors.
//! - Tier 2 (Integration): Passive-library `World` trait with zero engine-loop coupling.
//! - Tier 3 (Sim): POD `World` `memcpy` snapshot/restore `<20 us` + bit-identical `blake3` hash.
//! - Tier 4 (Agent Fuzzing): Randomized alloc/delete/reuse/snapshot/restore up to full capacity.

use core::mem::{align_of, offset_of, size_of};

use bytemuck::{Pod, Zeroable};
use owo_engine_sim::{Pool, PoolError, PoolHandle, RngState, SimHeader, World};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct TestEntity {
    x: i64,
    y: i64,
    vx: i32,
    vy: i32,
    hp: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct TestInput {
    accel_x: i32,
    accel_y: i32,
    spawn_requested: u32,
    despawn_slot: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct TestWorld {
    header: SimHeader,
    entities: Pool<TestEntity, 32>,
    score: u64,
}

impl TestWorld {
    fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(world_seed, map_hash),
            entities: Pool::new(),
            score: 0,
        }
    }
}

impl World for TestWorld {
    type Input = TestInput;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        let jitter = (self.header.rng_state.next_u32() & 0x7) as i32;

        for (_, ent) in self.entities.iter_mut() {
            ent.vx = ent.vx.saturating_add(input.accel_x).saturating_add(jitter);
            ent.vy = ent.vy.saturating_add(input.accel_y);
            ent.x = ent.x.saturating_add(i64::from(ent.vx));
            ent.y = ent.y.saturating_add(i64::from(ent.vy));
        }

        if input.spawn_requested != 0 && !self.entities.is_full() {
            let hp = 100u32.wrapping_add(self.header.rng_state.next_u32() % 50);
            let _ = self.entities.alloc(TestEntity {
                x: i64::from((self.header.tick_count & 0xFFFF_FFFF) as u32),
                y: 0,
                vx: input.accel_x,
                vy: input.accel_y,
                hp,
                flags: 1,
            });
        }

        self.score = self.score.wrapping_add(self.entities.len() as u64);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct BenchWorld {
    header: SimHeader,
    entities: Pool<TestEntity, 256>,
    score: u64,
}

impl BenchWorld {
    fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(world_seed, map_hash),
            entities: Pool::new(),
            score: 0,
        }
    }
}

impl World for BenchWorld {
    type Input = TestInput;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        let jitter = (self.header.rng_state.next_u32() & 0x7) as i32;

        for (_, ent) in self.entities.iter_mut() {
            ent.vx = ent.vx.saturating_add(input.accel_x).saturating_add(jitter);
            ent.vy = ent.vy.saturating_add(input.accel_y);
            ent.x = ent.x.saturating_add(i64::from(ent.vx));
            ent.y = ent.y.saturating_add(i64::from(ent.vy));
        }

        if input.spawn_requested != 0 && !self.entities.is_full() {
            let hp = 100u32.wrapping_add(self.header.rng_state.next_u32() % 50);
            let _ = self.entities.alloc(TestEntity {
                x: i64::from((self.header.tick_count & 0xFFFF_FFFF) as u32),
                y: 0,
                vx: input.accel_x,
                vy: input.accel_y,
                hp,
                flags: 1,
            });
        }

        self.score = self.score.wrapping_add(self.entities.len() as u64);
    }
}

// ---------------------------------------------------------------------------
// Tier 1: Unit tests (< 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_sim_header_repr_c_layout_and_zero_padding() {
    assert_eq!(offset_of!(SimHeader, tick_count), 0);
    assert_eq!(offset_of!(SimHeader, world_seed), 8);
    assert_eq!(offset_of!(SimHeader, map_hash), 16);
    assert_eq!(offset_of!(SimHeader, rng_state), 48);
    assert_eq!(size_of::<RngState>(), 48);
    assert_eq!(align_of::<RngState>(), 8);
    assert_eq!(size_of::<SimHeader>(), 96);
    assert_eq!(align_of::<SimHeader>(), 8);

    // Zero padding verified by exact field-size sum matching struct size.
    let field_sum =
        size_of::<u64>() + size_of::<u64>() + size_of::<[u8; 32]>() + size_of::<RngState>();
    assert_eq!(size_of::<SimHeader>(), field_sum);

    // Verify bytemuck::bytes_of works cleanly on initialized header.
    let hdr = SimHeader::new(42, [0xAB; 32]);
    assert_eq!(bytemuck::bytes_of(&hdr).len(), 96);
}

#[test]
fn tier1_chacha8_rng_determinism_and_snapshot_continuity() {
    let map_hash = [0x5A; 32];
    let mut a = SimHeader::new(1337, map_hash);
    let mut b = SimHeader::new(1337, map_hash);
    let mut c = SimHeader::new(1338, map_hash);

    // Draw across multiple 16-word ChaCha8 blocks to exercise stream wrap/increment.
    let mut seq_a = Vec::with_capacity(64);
    let mut seq_b = Vec::with_capacity(64);
    let mut seq_c = Vec::with_capacity(64);
    for _ in 0..64 {
        seq_a.push(a.rng_state.next_u32());
        seq_b.push(b.rng_state.next_u32());
        seq_c.push(c.rng_state.next_u32());
    }
    assert_eq!(seq_a, seq_b);
    assert_ne!(seq_a, seq_c);
    assert_eq!(a.rng_state, b.rng_state);

    // POD memcpy snapshot/restore preserves exact RNG continuation.
    let snap = a;
    let expected_u64 = a.rng_state.next_u64();
    let expected_u32 = a.rng_state.next_u32();

    let mut restored = snap;
    assert_eq!(restored.rng_state.next_u64(), expected_u64);
    assert_eq!(restored.rng_state.next_u32(), expected_u32);
    assert_eq!(a, restored);

    // Substream isolation: different stream IDs produce distinct ChaCha8 sequences.
    use rand_core::RngCore;
    let mut s1 = a.substream(1);
    let mut s2 = a.substream(2);
    let mut s1_again = a.substream(1);
    assert_eq!(s1.next_u64(), s1_again.next_u64());
    assert_ne!(s1.next_u64(), s2.next_u64());
}

#[test]
fn tier1_pool_alloc_free_lifo_reuse_and_typed_errors() {
    let mut pool: Pool<u64, 4> = Pool::new();
    assert_eq!(pool.capacity(), 4);
    assert_eq!(pool.len(), 0);
    assert!(pool.is_empty());
    assert!(!pool.is_full());

    let h0 = pool.alloc(10).expect("alloc 0");
    let h1 = pool.alloc(20).expect("alloc 1");
    let h2 = pool.alloc(30).expect("alloc 2");
    let h3 = pool.alloc(40).expect("alloc 3");
    assert!(pool.is_full());
    assert_eq!(pool.len(), 4);

    // Capacity exhaustion returns typed error, never panics.
    assert_eq!(
        pool.alloc(50),
        Err(PoolError::CapacityExhausted { capacity: 4 })
    );

    // Free h1 then h2 -> LIFO free-list must return h2's slot before h1's slot.
    assert_eq!(pool.free(h1), Ok(20));
    assert_eq!(pool.free(h2), Ok(30));
    assert_eq!(pool.len(), 2);
    assert_eq!(pool.free_list_len(), 2);

    // Stale handles rejected on get, get_mut, and double-free.
    assert_eq!(pool.get(h1), None);
    assert_eq!(pool.get_mut(h2), None);
    assert_eq!(pool.free(h1), Err(PoolError::StaleHandle { handle: h1 }));
    assert!(!pool.is_alive(h1));

    // Mark-dead-in-place: live handles h0 and h3 retain their exact indices and values.
    assert_eq!(pool.get(h0), Some(&10));
    assert_eq!(pool.get(h3), Some(&40));

    // LIFO reuse: first alloc reuses h2.index with bumped generation; second reuses h1.index.
    let r2 = pool.alloc(300).expect("reuse h2 slot");
    assert_eq!(r2.index, h2.index);
    assert_eq!(r2.generation, h2.generation + 1);
    assert_eq!(pool.get(h2), None);
    assert_eq!(pool.get(r2), Some(&300));

    let r1 = pool.alloc(200).expect("reuse h1 slot");
    assert_eq!(r1.index, h1.index);
    assert_eq!(r1.generation, h1.generation + 1);
    assert_eq!(pool.get(h1), None);
    assert_eq!(pool.get(r1), Some(&200));

    // Out-of-bounds handle returns typed error.
    let oob = PoolHandle {
        index: 99,
        generation: 1,
    };
    assert_eq!(pool.get(oob), None);
    assert_eq!(
        pool.free(oob),
        Err(PoolError::IndexOutOfBounds {
            index: 99,
            capacity: 4
        })
    );
}

// ---------------------------------------------------------------------------
// Tier 2: Integration tests (1-5 s)
// ---------------------------------------------------------------------------

#[test]
fn tier2_passive_world_trait_offset_zero_and_deterministic_replay() {
    let map_hash = *blake3::hash(b"core-03-test-map").as_bytes();
    let mut w1 = TestWorld::new(9001, map_hash);
    let mut w2 = TestWorld::new(9001, map_hash);

    assert!(w1.header_is_at_offset_zero());
    assert_eq!(offset_of!(TestWorld, header), 0);
    assert_eq!(w1.state_hash(), w2.state_hash());

    let inputs = [
        TestInput {
            accel_x: 3,
            accel_y: -1,
            spawn_requested: 1,
            despawn_slot: 0,
        },
        TestInput {
            accel_x: -2,
            accel_y: 4,
            spawn_requested: 1,
            despawn_slot: 0,
        },
        TestInput {
            accel_x: 1,
            accel_y: 1,
            spawn_requested: 0,
            despawn_slot: 0,
        },
    ];

    for tick in 0..120 {
        let inp = &inputs[tick % inputs.len()];
        w1.step(inp);
        w2.step(inp);
        assert_eq!(w1.header().tick_count, (tick + 1) as u64);
        assert_eq!(w1.state_hash(), w2.state_hash());
    }
}

// ---------------------------------------------------------------------------
// Tier 3: Sim snapshot/restore benchmark (<20 us) + bit-identical blake3 hash
// ---------------------------------------------------------------------------

#[test]
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn tier3_pod_world_memcpy_snapshot_restore_under_20us_and_bit_identical_hash() {
    // Realistic POD world: SimHeader (96 B) + Pool<TestEntity, 256> (~10.3 KB).
    let map_hash = *blake3::hash(b"bench-map-v1").as_bytes();
    let mut world = BenchWorld::new(0xDEAD_BEEF, map_hash);

    let spawn_inp = TestInput {
        accel_x: 2,
        accel_y: -1,
        spawn_requested: 1,
        despawn_slot: 0,
    };
    for _ in 0..200 {
        world.step(&spawn_inp);
    }

    let hash_before = world.state_hash();
    let snap = world.snapshot();

    // Mutate world forward, then restore and verify bit-identical hash and bytes.
    for _ in 0..50 {
        world.step(&spawn_inp);
    }
    assert_ne!(world.state_hash(), hash_before);

    world.restore(&snap);
    assert_eq!(world.state_hash(), hash_before);
    assert_eq!(world.as_bytes(), snap.as_bytes());

    // Benchmark 1,000 memcpy snapshot+restore round-trips; require < 20 us/round-trip.
    const ITERS: u32 = 1_000;
    let start = std::time::Instant::now();
    for _ in 0..ITERS {
        let s = core::hint::black_box(world.snapshot());
        world.restore(core::hint::black_box(&s));
    }
    let elapsed = start.elapsed();
    let elapsed_ns = elapsed
        .as_secs()
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::from(elapsed.subsec_nanos()));
    let ns_per_roundtrip = elapsed_ns / u64::from(ITERS);

    assert_eq!(world.state_hash(), hash_before);
    assert!(
        ns_per_roundtrip < 20_000,
        "snapshot/restore round-trip took {ns_per_roundtrip} ns (budget < 20,000 ns / 20 us; world_bytes={})",
        size_of::<BenchWorld>()
    );
}

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing — randomized alloc/free/reuse/snapshot/restore
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_pool_alloc_delete_reuse_snapshot_restore_up_to_capacity() {
    const CAP: usize = 64;
    const OPS: usize = 10_000;

    let mut rng = RngState::from_seed(*blake3::hash(b"core-03-tier4-fuzz-seed").as_bytes());
    let mut pool: Pool<TestEntity, CAP> = Pool::new();

    // Oracle tracks currently live handles, their expected values, and retired handles.
    let mut live: Vec<(PoolHandle, TestEntity)> = Vec::new();
    let mut retired: Vec<PoolHandle> = Vec::new();
    type FuzzSnapshot = (
        Pool<TestEntity, CAP>,
        [u8; 32],
        Vec<(PoolHandle, TestEntity)>,
    );
    let mut saved_snapshot: Option<FuzzSnapshot> = None;

    for step in 0..OPS {
        let action = rng.next_u32() % 100;

        if action < 48 {
            // Allocate up to and past full capacity.
            let val = TestEntity {
                x: i64::from(rng.next_u32()),
                y: i64::from(step as u32),
                vx: (rng.next_u32() & 0xFF) as i32,
                vy: -((rng.next_u32() & 0xFF) as i32),
                hp: rng.next_u32(),
                flags: 1,
            };
            match pool.alloc(val) {
                Ok(handle) => {
                    assert!((handle.index as usize) < CAP);
                    assert_ne!(handle.generation, 0);
                    assert_eq!(pool.get(handle), Some(&val));
                    live.push((handle, val));
                }
                Err(PoolError::CapacityExhausted { capacity }) => {
                    assert_eq!(capacity, CAP);
                    assert_eq!(live.len(), CAP);
                    assert!(pool.is_full());
                }
                Err(other) => panic!("unexpected alloc error at step {step}: {other:?}"),
            }
        } else if action < 85 && !live.is_empty() {
            // Free a random live handle.
            let pos = (rng.next_u32() as usize) % live.len();
            let (handle, expected) = live.swap_remove(pos);
            let removed = pool.free(handle).expect("live handle must free cleanly");
            assert_eq!(removed, expected);
            assert_eq!(pool.get(handle), None);
            assert_eq!(pool.free(handle), Err(PoolError::StaleHandle { handle }));
            retired.push(handle);
            if retired.len() > 256 {
                retired.swap_remove(0);
            }
        } else if action < 93 {
            // Capture POD snapshot + blake3 hash.
            let snap = pool;
            let hash = *blake3::hash(bytemuck::bytes_of(&snap)).as_bytes();
            saved_snapshot = Some((snap, hash, live.clone()));
        } else if let Some((snap, expected_hash, expected_live)) = saved_snapshot.clone() {
            // Restore POD snapshot and verify zero hash drift and exact live set.
            pool = snap;
            live = expected_live;
            let restored_hash = *blake3::hash(bytemuck::bytes_of(&pool)).as_bytes();
            assert_eq!(restored_hash, expected_hash);
            for (h, expected_val) in &live {
                assert_eq!(pool.get(*h), Some(expected_val));
            }
        }

        // Invariant checks every step.
        assert_eq!(pool.len(), live.len());
        assert!(pool.len() + pool.free_list_len() <= CAP);

        // Spot-check retired handles cannot alias any live handle with the same generation.
        if !retired.is_empty() {
            let probe = retired[(rng.next_u32() as usize) % retired.len()];
            if !live.iter().any(|(h, _)| *h == probe) {
                assert_eq!(pool.get(probe), None);
            }
        }
    }

    // Final full-pool drain verifies zero free-list corruption.
    let mut drained = 0usize;
    for (handle, expected) in live.drain(..) {
        assert_eq!(pool.free(handle), Ok(expected));
        drained += 1;
    }
    assert_eq!(pool.len(), 0);
    assert!(pool.is_empty());
    assert!(drained <= CAP);
}
