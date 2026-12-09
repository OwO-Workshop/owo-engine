//! Unified deterministic [`SimDriver<W>`] with always-on release tick stamp-asserts,
//! running `chain_hash`, and visual-vs-mechanical camera isolation.

use core::fmt;

use crate::{SimHeader, Snapshot, SnapshotRing, VisualCamera, World};

const CHAIN_INIT_DOMAIN: &[u8] = b"owo-engine-sim/chain-init/v1";
const CHAIN_STEP_DOMAIN: &[u8] = b"owo-engine-sim/chain-step/v1";

/// Deterministic simulation driver and snapshot ring error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimError {
    /// `World::header()` was not positioned at byte offset `0`.
    HeaderNotAtOffsetZero,
    /// `SnapshotRing::try_new` was called with `capacity == 0`.
    ZeroSnapshotCapacity,
    /// Advancing `tick_count` would overflow `u64::MAX`.
    TickOverflow { tick: u64 },
    /// `World::step` failed to advance `tick_count` by exactly `+1`.
    PostTickMismatch { expected: u64, actual: u64 },
    /// `World::step` mutated immutable `world_seed` or `map_hash` in `SimHeader`.
    HeaderIdentityMutated { tick: u64 },
    /// `Snapshot::tick` disagreed with `Snapshot::world.header().tick_count`.
    SnapshotTickMismatch { claimed: u64, world_tick: u64 },
    /// `SnapshotRing::push` received a tick `<=` the ring's latest retained tick.
    NonMonotonicSnapshot {
        latest_tick: u64,
        incoming_tick: u64,
    },
    /// `SimDriver::set_input_for_tick` received a target tick != `tick_count + 1`.
    InputTickMismatch { expected: u64, actual: u64 },
    /// No snapshot at or before `requested_tick` exists in the ring.
    SnapshotNotFound { requested_tick: u64 },
}

impl fmt::Display for SimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::HeaderNotAtOffsetZero => {
                write!(f, "World SimHeader is not located at byte offset 0")
            }
            Self::ZeroSnapshotCapacity => {
                write!(f, "SnapshotRing capacity must be at least 1")
            }
            Self::TickOverflow { tick } => {
                write!(f, "tick counter overflow at tick {tick}")
            }
            Self::PostTickMismatch { expected, actual } => {
                write!(
                    f,
                    "post-tick stamp mismatch: expected tick {expected}, found {actual}"
                )
            }
            Self::HeaderIdentityMutated { tick } => {
                write!(
                    f,
                    "SimHeader world_seed or map_hash mutated during step at tick {tick}"
                )
            }
            Self::SnapshotTickMismatch {
                claimed,
                world_tick,
            } => {
                write!(
                    f,
                    "snapshot tick stamp {claimed} disagrees with world header tick {world_tick}"
                )
            }
            Self::NonMonotonicSnapshot {
                latest_tick,
                incoming_tick,
            } => {
                write!(
                    f,
                    "snapshot tick {incoming_tick} is not strictly greater than latest tick {latest_tick}"
                )
            }
            Self::InputTickMismatch { expected, actual } => {
                write!(
                    f,
                    "input target tick {actual} does not match expected next tick {expected}"
                )
            }
            Self::SnapshotNotFound { requested_tick } => {
                write!(
                    f,
                    "no snapshot available at or before requested tick {requested_tick}"
                )
            }
        }
    }
}

impl core::error::Error for SimError {}

/// Immutable cryptographic receipt emitted after each validated simulation tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickReceipt {
    pub tick: u64,
    pub state_hash: [u8; 32],
    pub chain_hash: [u8; 32],
}

/// Unified deterministic simulation driver shared across native and `wasm32` targets.
///
/// Enforces always-on release tick stamp assertions, tracks running `chain_hash` over every
/// committed tick, and isolates host [`VisualCamera`] state strictly outside [`World`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimDriver<W: World> {
    world: W,
    pending_input: W::Input,
    last_tick: u64,
    state_hash: [u8; 32],
    chain_hash: [u8; 32],
    visual_camera: VisualCamera,
}

impl<W: World> SimDriver<W> {
    /// Construct a `SimDriver` from an initialized [`World`] and initial input.
    ///
    /// Always verifies `world.header_is_at_offset_zero()` (in both debug and release builds).
    pub fn new(world: W, initial_input: W::Input) -> Result<Self, SimError> {
        if !world.header_is_at_offset_zero() {
            return Err(SimError::HeaderNotAtOffsetZero);
        }
        let header = *world.header();
        let state_hash = world.state_hash();
        let chain_hash = compute_initial_chain_hash(&header, state_hash);

        Ok(Self {
            world,
            pending_input: initial_input,
            last_tick: header.tick_count,
            state_hash,
            chain_hash,
            visual_camera: VisualCamera::default(),
        })
    }

    /// Atomically restore `world`, `tick_count`, `state_hash`, and `chain_hash` from `snapshot`.
    ///
    /// Rejects misaligned headers or mismatched `snapshot.tick` without mutating driver state.
    /// Leaves [`VisualCamera`] untouched.
    pub fn restore(&mut self, snapshot: &Snapshot<W>) -> Result<(), SimError> {
        snapshot.validate()?;
        self.world.restore(&snapshot.world);
        self.last_tick = snapshot.tick;
        self.state_hash = self.world.state_hash();
        self.chain_hash = snapshot.chain_hash;
        Ok(())
    }

    /// Set the pending deterministic input applied on the next [`Self::tick`] / [`Self::try_tick`].
    #[inline]
    pub fn set_input(&mut self, input: W::Input) {
        self.pending_input = input;
    }

    /// Set the pending input after verifying `target_tick == self.tick_count() + 1`.
    pub fn set_input_for_tick(
        &mut self,
        target_tick: u64,
        input: W::Input,
    ) -> Result<(), SimError> {
        let expected = self
            .last_tick
            .checked_add(1)
            .ok_or(SimError::TickOverflow {
                tick: self.last_tick,
            })?;
        if target_tick != expected {
            return Err(SimError::InputTickMismatch {
                expected,
                actual: target_tick,
            });
        }
        self.pending_input = input;
        Ok(())
    }

    /// Advance the simulation by one tick with always-on release stamp validation.
    ///
    /// If `World::step` violates any stamp invariant (wrong `tick_count`, overflow, or mutated
    /// `world_seed`/`map_hash`), `self.world` is atomically rolled back to its pre-tick snapshot
    /// and `Err(SimError)` is returned so bad state is never silently committed.
    pub fn try_tick(&mut self) -> Result<TickReceipt, SimError> {
        self.try_tick_with_hook(|_, _| {})
    }

    /// Advance one tick and invoke `post_step(tick, &mut world)` after stamp validation and before
    /// hashing `state_hash`/`chain_hash`. Used by [`crate::replay_bisect`] for candidate fault runs.
    pub(crate) fn try_tick_with_hook<F>(&mut self, post_step: F) -> Result<TickReceipt, SimError>
    where
        F: FnOnce(u64, &mut W),
    {
        let rollback = self.world.snapshot();
        match self.step_and_validate_with_hook(post_step) {
            Ok(receipt) => Ok(receipt),
            Err(err) => {
                self.world.restore(&rollback);
                Err(err)
            }
        }
    }

    /// Advance the simulation by one tick, panicking unconditionally (in both debug and release
    /// builds) if any tick stamp-assert invariant fails.
    ///
    /// Avoids taking a rollback copy of `World` on the hot path because violations abort.
    pub fn tick(&mut self) -> TickReceipt {
        match self.step_and_validate_with_hook(|_, _| {}) {
            Ok(receipt) => receipt,
            Err(err) => panic!("SimDriver tick stamp-assert failed: {err}"),
        }
    }

    fn step_and_validate_with_hook<F>(&mut self, post_step: F) -> Result<TickReceipt, SimError>
    where
        F: FnOnce(u64, &mut W),
    {
        if !self.world.header_is_at_offset_zero() {
            return Err(SimError::HeaderNotAtOffsetZero);
        }
        let before_header = *self.world.header();
        let expected_tick =
            before_header
                .tick_count
                .checked_add(1)
                .ok_or(SimError::TickOverflow {
                    tick: before_header.tick_count,
                })?;

        self.world.step(&self.pending_input);

        let after_header = *self.world.header();
        if after_header.tick_count != expected_tick {
            return Err(SimError::PostTickMismatch {
                expected: expected_tick,
                actual: after_header.tick_count,
            });
        }
        if after_header.world_seed != before_header.world_seed
            || after_header.map_hash != before_header.map_hash
        {
            return Err(SimError::HeaderIdentityMutated {
                tick: expected_tick,
            });
        }

        post_step(expected_tick, &mut self.world);

        let state_hash = self.world.state_hash();
        let chain_hash = compute_step_chain_hash(self.chain_hash, expected_tick, state_hash);

        self.last_tick = expected_tick;
        self.state_hash = state_hash;
        self.chain_hash = chain_hash;

        Ok(TickReceipt {
            tick: expected_tick,
            state_hash,
            chain_hash,
        })
    }

    /// Latest committed `blake3` hash of the full POD [`World`].
    #[inline]
    pub const fn state_hash(&self) -> [u8; 32] {
        self.state_hash
    }

    /// Latest running `blake3` chain hash over `(world_seed, map_hash, state_hash_0..=state_hash_t)`.
    #[inline]
    pub const fn chain_hash(&self) -> [u8; 32] {
        self.chain_hash
    }

    /// Latest committed simulation tick count.
    #[inline]
    pub const fn tick_count(&self) -> u64 {
        self.last_tick
    }

    /// Read-only view of the underlying POD [`World`].
    #[inline]
    pub const fn world(&self) -> &W {
        &self.world
    }

    /// Capture an atomic [`Snapshot<W>`] of the current committed state and `chain_hash`.
    #[inline]
    pub fn snapshot(&self) -> Snapshot<W> {
        Snapshot {
            tick: self.last_tick,
            chain_hash: self.chain_hash,
            world: self.world.snapshot(),
        }
    }

    /// Read-only access to the host-side [`VisualCamera`] (never hashed into simulation state).
    #[inline]
    pub const fn visual_camera(&self) -> &VisualCamera {
        &self.visual_camera
    }

    /// Mutable access to the host-side [`VisualCamera`] (never hashed into simulation state).
    #[inline]
    pub fn visual_camera_mut(&mut self) -> &mut VisualCamera {
        &mut self.visual_camera
    }

    /// Rewind `self` to the latest snapshot in `ring` with `tick <= target_tick` and truncate any
    /// newer snapshots so the timeline can branch cleanly.
    pub fn rewind_from_ring(
        &mut self,
        ring: &mut SnapshotRing<W>,
        target_tick: u64,
    ) -> Result<u64, SimError> {
        let snapshot =
            ring.nearest_at_or_before(target_tick)
                .ok_or(SimError::SnapshotNotFound {
                    requested_tick: target_tick,
                })?;
        let restored_tick = snapshot.tick;
        self.restore(snapshot)?;
        ring.truncate_after(restored_tick);
        Ok(restored_tick)
    }
}

fn compute_initial_chain_hash(header: &SimHeader, state_hash: [u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CHAIN_INIT_DOMAIN);
    hasher.update(&header.world_seed.to_le_bytes());
    hasher.update(&header.map_hash);
    hasher.update(&header.tick_count.to_le_bytes());
    hasher.update(&state_hash);
    *hasher.finalize().as_bytes()
}

fn compute_step_chain_hash(prev_chain_hash: [u8; 32], tick: u64, state_hash: [u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CHAIN_STEP_DOMAIN);
    hasher.update(&prev_chain_hash);
    hasher.update(&tick.to_le_bytes());
    hasher.update(&state_hash);
    *hasher.finalize().as_bytes()
}
