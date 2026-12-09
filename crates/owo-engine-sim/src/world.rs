//! Passive-library [`World`] trait for deterministic POD simulation states.

use bytemuck::{Pod, Zeroable};

use crate::SimHeader;

/// Passive-library simulation world contract.
///
/// Concrete worlds are fixed-size `#[repr(C)]` plain-old-data (`Copy + Pod + Zeroable`) structs
/// placing [`SimHeader`] at byte offset `0`. `owo-engine-sim` owns zero loops, clocks, or I/O:
/// hosts (`SimDriver`, headless tests, or WASM) drive ticks explicitly via [`World::step`].
pub trait World: Copy + Pod + Zeroable {
    /// Canonical deterministic input applied during each tick.
    type Input;

    /// Immutable reference to the [`SimHeader`] at byte offset `0`.
    fn header(&self) -> &SimHeader;

    /// Mutable reference to the [`SimHeader`] at byte offset `0`.
    fn header_mut(&mut self) -> &mut SimHeader;

    /// Advance the simulation by exactly one deterministic tick.
    fn step(&mut self, input: &Self::Input);

    /// View the full POD world as a contiguous byte slice.
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        bytemuck::bytes_of(self)
    }

    /// Compute the deterministic 32-byte `blake3` hash over the full POD world bytes.
    #[inline]
    fn state_hash(&self) -> [u8; 32] {
        *blake3::hash(self.as_bytes()).as_bytes()
    }

    /// Capture an atomic `memcpy` snapshot of the entire POD world state.
    #[inline]
    fn snapshot(&self) -> Self {
        *self
    }

    /// Restore the entire POD world state atomically via `memcpy`.
    #[inline]
    fn restore(&mut self, snapshot: &Self) {
        *self = *snapshot;
    }

    /// Check that `self.header()` resides at byte offset `0` of `self`.
    #[inline]
    fn header_is_at_offset_zero(&self) -> bool {
        core::mem::size_of::<Self>() >= core::mem::size_of::<SimHeader>()
            && core::ptr::eq(
                core::ptr::from_ref(self.header()).cast::<u8>(),
                core::ptr::from_ref(self).cast::<u8>(),
            )
    }
}
