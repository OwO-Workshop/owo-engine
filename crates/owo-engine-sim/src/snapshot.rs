//! Bounded [`SnapshotRing<W>`] for instant rewind, branching, and Play-In-Editor (PIE).

use std::collections::VecDeque;

use crate::{SimError, World};

/// Atomic simulation snapshot pairing a POD [`World`] copy with its tick stamp and `chain_hash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot<W: World> {
    pub tick: u64,
    pub chain_hash: [u8; 32],
    pub world: W,
}

impl<W: World> Snapshot<W> {
    /// Validate that the snapshot's header is at offset 0 and matches `self.tick`.
    #[inline]
    pub(crate) fn validate(&self) -> Result<(), SimError> {
        if !self.world.header_is_at_offset_zero() {
            return Err(SimError::HeaderNotAtOffsetZero);
        }
        let world_tick = self.world.header().tick_count;
        if self.tick != world_tick {
            return Err(SimError::SnapshotTickMismatch {
                claimed: self.tick,
                world_tick,
            });
        }
        Ok(())
    }
}

/// Bounded circular buffer of monotonically increasing [`Snapshot<W>`] entries.
///
/// Pre-allocates `capacity` slots in a [`VecDeque`] with zero allocations on wrap-around,
/// supporting `O(log N)` rewind lookups and timeline truncation on branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRing<W: World> {
    buf: VecDeque<Snapshot<W>>,
    capacity: usize,
}

impl<W: World> SnapshotRing<W> {
    /// Construct a bounded ring with `capacity >= 1`.
    pub fn try_new(capacity: usize) -> Result<Self, SimError> {
        if capacity == 0 {
            return Err(SimError::ZeroSnapshotCapacity);
        }
        Ok(Self {
            buf: VecDeque::with_capacity(capacity),
            capacity,
        })
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.buf.len() == self.capacity
    }

    /// Drop all retained snapshots without freeing ring capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Push a validated snapshot whose `tick` is strictly greater than [`Self::latest`].
    ///
    /// Overwrites the oldest slot when full. Rejects misaligned headers, mismatched tick stamps,
    /// and non-monotonic ticks without mutating the ring.
    pub fn push(&mut self, snapshot: Snapshot<W>) -> Result<(), SimError> {
        snapshot.validate()?;
        if let Some(last) = self.latest()
            && snapshot.tick <= last.tick
        {
            return Err(SimError::NonMonotonicSnapshot {
                latest_tick: last.tick,
                incoming_tick: snapshot.tick,
            });
        }
        if self.buf.len() == self.capacity {
            let _ = self.buf.pop_front();
        }
        self.buf.push_back(snapshot);
        Ok(())
    }

    /// Oldest retained snapshot in the ring.
    #[inline]
    pub fn oldest(&self) -> Option<&Snapshot<W>> {
        self.buf.front()
    }

    /// Most recently pushed snapshot in the ring.
    #[inline]
    pub fn latest(&self) -> Option<&Snapshot<W>> {
        self.buf.back()
    }

    /// Look up the snapshot with exact `tick` in `O(log N)` time.
    pub fn get_tick(&self, tick: u64) -> Option<&Snapshot<W>> {
        self.buf
            .binary_search_by_key(&tick, |entry| entry.tick)
            .ok()
            .and_then(|idx| self.buf.get(idx))
    }

    /// Find the latest snapshot with `entry.tick <= tick` in `O(log N)` time.
    pub fn nearest_at_or_before(&self, tick: u64) -> Option<&Snapshot<W>> {
        let idx = self.buf.partition_point(|entry| entry.tick <= tick);
        idx.checked_sub(1).and_then(|i| self.buf.get(i))
    }

    /// Drop all snapshots strictly newer than `tick` (used when branching after rewind).
    ///
    /// Returns the number of dropped snapshots.
    pub fn truncate_after(&mut self, tick: u64) -> usize {
        let keep = self.buf.partition_point(|entry| entry.tick <= tick);
        let dropped = self.buf.len().saturating_sub(keep);
        self.buf.truncate(keep);
        dropped
    }

    /// Iterate retained snapshots from oldest to newest.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = &Snapshot<W>> {
        self.buf.iter()
    }
}
