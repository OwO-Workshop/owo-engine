//! Bounded [`SnapshotRing<W>`] for instant rewind, branching, and Play-In-Editor (PIE).

use crate::{SimError, World};

/// Atomic simulation snapshot pairing a POD [`World`] copy with its tick stamp and `chain_hash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot<W: World> {
    pub tick: u64,
    pub chain_hash: [u8; 32],
    pub world: W,
}

impl<W: World> Snapshot<W> {
    /// Compute the deterministic `blake3` state hash of the captured world.
    #[inline]
    pub fn state_hash(&self) -> [u8; 32] {
        self.world.state_hash()
    }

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
/// Pre-allocates up to `capacity` slots with zero allocations on wrap-around, supporting
/// `O(log N)` rewind lookups and timeline truncation on branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRing<W: World> {
    buf: Vec<Snapshot<W>>,
    capacity: usize,
    start: usize,
    len: usize,
}

impl<W: World> SnapshotRing<W> {
    /// Construct a bounded ring with `capacity >= 1`.
    pub fn try_new(capacity: usize) -> Result<Self, SimError> {
        if capacity == 0 {
            return Err(SimError::ZeroSnapshotCapacity);
        }
        Ok(Self {
            buf: Vec::with_capacity(capacity),
            capacity,
            start: 0,
            len: 0,
        })
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn is_full(&self) -> bool {
        self.len == self.capacity
    }

    /// Drop all retained snapshots without freeing ring capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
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

        if self.len < self.capacity {
            let write_idx = self.slot_index(self.len);
            if write_idx == self.buf.len() {
                self.buf.push(snapshot);
            } else {
                self.buf[write_idx] = snapshot;
            }
            self.len += 1;
        } else {
            self.buf[self.start] = snapshot;
            self.start = (self.start + 1) % self.capacity;
        }
        Ok(())
    }

    /// Oldest retained snapshot in the ring.
    #[inline]
    pub fn oldest(&self) -> Option<&Snapshot<W>> {
        if self.len == 0 {
            None
        } else {
            Some(&self.buf[self.start])
        }
    }

    /// Most recently pushed snapshot in the ring.
    #[inline]
    pub fn latest(&self) -> Option<&Snapshot<W>> {
        if self.len == 0 {
            None
        } else {
            Some(&self.buf[self.slot_index(self.len - 1)])
        }
    }

    /// Look up the snapshot with exact `tick` in `O(log N)` time.
    pub fn get_tick(&self, tick: u64) -> Option<&Snapshot<W>> {
        let mut lo = 0usize;
        let mut hi = self.len;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = &self.buf[self.slot_index(mid)];
            match entry.tick.cmp(&tick) {
                core::cmp::Ordering::Equal => return Some(entry),
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    /// Find the latest snapshot with `entry.tick <= tick` in `O(log N)` time.
    pub fn nearest_at_or_before(&self, tick: u64) -> Option<&Snapshot<W>> {
        if self.len == 0 || self.buf[self.start].tick > tick {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.len;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if self.buf[self.slot_index(mid)].tick <= tick {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Some(&self.buf[self.slot_index(lo)])
    }

    /// Drop all snapshots strictly newer than `tick` (used when branching after rewind).
    ///
    /// Returns the number of dropped snapshots.
    pub fn truncate_after(&mut self, tick: u64) -> usize {
        let mut dropped = 0usize;
        while self.len > 0 {
            let last_idx = self.slot_index(self.len - 1);
            if self.buf[last_idx].tick > tick {
                self.len -= 1;
                dropped += 1;
            } else {
                break;
            }
        }
        if self.len == 0 {
            self.start = 0;
        }
        dropped
    }

    /// Iterate retained snapshots from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &Snapshot<W>> {
        (0..self.len).map(|offset| &self.buf[self.slot_index(offset)])
    }

    #[inline]
    fn slot_index(&self, logical_offset: usize) -> usize {
        (self.start + logical_offset) % self.capacity
    }
}
