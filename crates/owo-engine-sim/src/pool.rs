//! Fixed-capacity SoA [`Pool<T, N>`] with mark-dead-in-place and an in-`World` LIFO free-list.

use core::fmt;

use bytemuck::{Pod, Zeroable};

use crate::{RngState, SimHeader};

const ALIVE_BIT: u32 = 0x8000_0000;
const GEN_MASK: u32 = 0x7FFF_FFFF;

/// Marker trait for [`Pod`] item types with `align_of::<Self>() <= 8`, guaranteeing zero padding
/// inside [`Pool<T, N>`] for every capacity `N`.
///
/// Implement via [`crate::impl_pool_pod!`] rather than hand-writing `unsafe impl`.
///
/// ```compile_fail
/// use bytemuck::{Pod, Zeroable};
/// use owo_engine_sim::impl_pool_pod;
///
/// #[repr(C, align(16))]
/// #[derive(Clone, Copy, Pod, Zeroable)]
/// struct OverAligned([u64; 2]);
///
/// impl_pool_pod!(OverAligned);
/// ```
///
/// # Safety
/// Implementors must satisfy `core::mem::align_of::<Self>() <= 8`.
#[allow(unsafe_code)]
pub unsafe trait PoolPod: Pod {}

/// Safely implement [`PoolPod`] for one or more [`Pod`] types with a compile-time `align_of <= 8` check.
#[macro_export]
macro_rules! impl_pool_pod {
    ($($ty:ty),+ $(,)?) => {
        $(
            const _: () = {
                assert!(
                    ::core::mem::align_of::<$ty>() <= 8,
                    "PoolPod requires align_of::<T>() <= 8 so Pool<T, N> has zero padding"
                );
            };
            #[allow(unsafe_code)]
            unsafe impl $crate::PoolPod for $ty {}
        )+
    };
}

impl_pool_pod!(
    u8, u16, u32, u64, i8, i16, i32, i64, PoolHandle, RngState, SimHeader
);

#[allow(unsafe_code)]
unsafe impl<T: PoolPod, const M: usize> PoolPod for [T; M] {}

/// Generational handle addressing a slot in [`Pool<T, N>`].
///
/// Valid handles always have `generation >= 1`, so a zero-initialized `PoolHandle` is always stale.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Pod, Zeroable)]
pub struct PoolHandle {
    pub index: u32,
    pub generation: u32,
}

/// Typed errors returned by [`Pool<T, N>`] operations (zero panics on invalid handles or exhaustion).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolError {
    /// All `N` slots are currently live.
    CapacityExhausted { capacity: usize },
    /// Handle refers to a dead slot or a slot reused by a newer generation.
    StaleHandle { handle: PoolHandle },
    /// Handle index is `>= N`.
    IndexOutOfBounds { index: u32, capacity: usize },
}

impl fmt::Display for PoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::CapacityExhausted { capacity } => {
                write!(f, "pool capacity exhausted ({capacity} slots live)")
            }
            Self::StaleHandle { handle } => {
                write!(
                    f,
                    "stale pool handle (index={}, generation={})",
                    handle.index, handle.generation
                )
            }
            Self::IndexOutOfBounds { index, capacity } => {
                write!(
                    f,
                    "pool index {index} out of bounds for capacity {capacity}"
                )
            }
        }
    }
}

impl core::error::Error for PoolError {}

/// Fixed-capacity Structure-of-Arrays (SoA) pool with mark-dead-in-place and an in-`World` LIFO free-list.
///
/// Metadata fields are stored as little-endian `[u8; 4]` words (`8 * N + 16` bytes total), ensuring
/// zero interior or trailing padding for any `T: PoolPod` (`align_of::<T>() <= 8`) across all `N`
/// so `Pool<T, N>` embeds directly inside `#[repr(C)]` POD worlds for `<20 us` `memcpy` snapshots.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pool<T, const N: usize> {
    items: [T; N],
    generations: [[u8; 4]; N],
    free_stack: [[u8; 4]; N],
    free_len: [u8; 4],
    len: [u8; 4],
    next_unallocated: [u8; 4],
    _reserved: [u8; 4],
}

// SAFETY: All fields are `[T; N]` (where `T: Zeroable`) or byte arrays (`[u8; 4]`).
#[allow(unsafe_code)]
unsafe impl<T: Zeroable, const N: usize> Zeroable for Pool<T, N> {}

// SAFETY: `Pool<T, N>` is `#[repr(C)]` with `[T; N]` followed by `8 * N + 16` bytes of align-1
// byte arrays (always a multiple of 8). `T: PoolPod` guarantees `T: Pod` and `align_of::<T>() <= 8`,
// so there are zero interior or trailing padding bytes for any `N`.
#[allow(unsafe_code)]
unsafe impl<T: PoolPod, const N: usize> Pod for Pool<T, N> {}

impl<T: Zeroable, const N: usize> Default for Pool<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn decode_live_handle(idx: usize, raw_bytes: [u8; 4]) -> Option<PoolHandle> {
    let raw = u32::from_le_bytes(raw_bytes);
    let generation = raw & GEN_MASK;
    if (raw & ALIVE_BIT) != 0 && generation != 0 {
        let index = u32::try_from(idx).ok()?;
        Some(PoolHandle { index, generation })
    } else {
        None
    }
}

impl<T, const N: usize> Pool<T, N> {
    const LAYOUT_OK: () = {
        assert!(
            N <= u32::MAX as usize,
            "Pool capacity N must fit in u32 index space"
        );
        assert!(
            core::mem::size_of::<Self>() == core::mem::size_of::<[T; N]>() + (8 * N) + 16,
            "Pool<T, N> must have zero padding bytes (requires align_of::<T>() <= 8)"
        );
    };

    /// Maximum number of live items this pool can hold.
    #[inline]
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Current number of live items in the pool.
    #[inline]
    pub const fn len(&self) -> usize {
        u32::from_le_bytes(self.len) as usize
    }

    /// Returns `true` when zero items are live.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` when all `N` slots are live.
    #[inline]
    pub const fn is_full(&self) -> bool {
        self.len() == N
    }

    /// Number of dead slots currently queued in the in-`World` LIFO free-list.
    #[inline]
    pub const fn free_list_len(&self) -> usize {
        u32::from_le_bytes(self.free_len) as usize
    }

    /// Returns `true` if `handle` currently points to a live slot of matching generation.
    #[inline]
    pub fn is_alive(&self, handle: PoolHandle) -> bool {
        let idx = handle.index as usize;
        if idx >= N || handle.generation == 0 {
            return false;
        }
        let raw = u32::from_le_bytes(self.generations[idx]);
        (raw & ALIVE_BIT) != 0 && (raw & GEN_MASK) == handle.generation
    }

    /// Borrow a live item by handle, returning `None` if out of bounds or stale.
    #[inline]
    pub fn get(&self, handle: PoolHandle) -> Option<&T> {
        if self.is_alive(handle) {
            Some(&self.items[handle.index as usize])
        } else {
            None
        }
    }

    /// Mutably borrow a live item by handle, returning `None` if out of bounds or stale.
    #[inline]
    pub fn get_mut(&mut self, handle: PoolHandle) -> Option<&mut T> {
        if self.is_alive(handle) {
            Some(&mut self.items[handle.index as usize])
        } else {
            None
        }
    }

    /// Iterate over all live `(PoolHandle, &T)` pairs in deterministic slot-index order.
    pub fn iter(&self) -> impl Iterator<Item = (PoolHandle, &T)> {
        let limit = (u32::from_le_bytes(self.next_unallocated) as usize).min(N);
        self.generations[..limit]
            .iter()
            .zip(self.items[..limit].iter())
            .enumerate()
            .filter_map(|(idx, (raw_bytes, item))| {
                decode_live_handle(idx, *raw_bytes).map(|handle| (handle, item))
            })
    }

    /// Mutably iterate over all live `(PoolHandle, &mut T)` pairs in deterministic slot-index order.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (PoolHandle, &mut T)> {
        let limit = (u32::from_le_bytes(self.next_unallocated) as usize).min(N);
        self.generations[..limit]
            .iter()
            .zip(self.items[..limit].iter_mut())
            .enumerate()
            .filter_map(|(idx, (raw_bytes, item))| {
                decode_live_handle(idx, *raw_bytes).map(|handle| (handle, item))
            })
    }
}

impl<T: Zeroable, const N: usize> Pool<T, N> {
    /// Construct an empty, zero-initialized pool.
    #[inline]
    pub fn new() -> Self {
        let () = Self::LAYOUT_OK;
        Self::zeroed()
    }

    /// Allocate a slot (popping from the LIFO free-list first, then taking the next unused slot).
    pub fn alloc(&mut self, value: T) -> Result<PoolHandle, PoolError> {
        let () = Self::LAYOUT_OK;
        let free_len = u32::from_le_bytes(self.free_len);
        let next_unallocated = u32::from_le_bytes(self.next_unallocated);
        let idx_u32 = if free_len > 0 {
            let new_free_len = free_len - 1;
            let stack_pos = new_free_len as usize;
            if stack_pos >= N {
                return Err(PoolError::IndexOutOfBounds {
                    index: new_free_len,
                    capacity: N,
                });
            }
            let reused = u32::from_le_bytes(self.free_stack[stack_pos]);
            if (reused as usize) >= N || reused >= next_unallocated {
                return Err(PoolError::IndexOutOfBounds {
                    index: reused,
                    capacity: N,
                });
            }
            let raw = u32::from_le_bytes(self.generations[reused as usize]);
            if (raw & ALIVE_BIT) != 0 {
                return Err(PoolError::StaleHandle {
                    handle: PoolHandle {
                        index: reused,
                        generation: raw & GEN_MASK,
                    },
                });
            }
            self.free_stack[stack_pos] = 0u32.to_le_bytes();
            self.free_len = new_free_len.to_le_bytes();
            reused
        } else {
            if (next_unallocated as usize) >= N {
                return Err(PoolError::CapacityExhausted { capacity: N });
            }
            self.next_unallocated = (next_unallocated + 1).to_le_bytes();
            next_unallocated
        };

        let idx = idx_u32 as usize;
        let prev_gen = u32::from_le_bytes(self.generations[idx]) & GEN_MASK;
        let next_gen = if prev_gen == GEN_MASK {
            1
        } else {
            prev_gen + 1
        };

        self.generations[idx] = (next_gen | ALIVE_BIT).to_le_bytes();
        self.items[idx] = value;

        let cur_len = u32::from_le_bytes(self.len);
        self.len = cur_len.saturating_add(1).to_le_bytes();

        Ok(PoolHandle {
            index: idx_u32,
            generation: next_gen,
        })
    }

    /// Mark `handle`'s slot dead in place, zero its payload, and push its index onto the LIFO free-list.
    pub fn free(&mut self, handle: PoolHandle) -> Result<T, PoolError> {
        let () = Self::LAYOUT_OK;
        let idx = handle.index as usize;
        if idx >= N {
            return Err(PoolError::IndexOutOfBounds {
                index: handle.index,
                capacity: N,
            });
        }
        if handle.generation == 0 {
            return Err(PoolError::StaleHandle { handle });
        }

        let raw = u32::from_le_bytes(self.generations[idx]);
        if (raw & ALIVE_BIT) == 0 || (raw & GEN_MASK) != handle.generation {
            return Err(PoolError::StaleHandle { handle });
        }

        let free_len = u32::from_le_bytes(self.free_len);
        if (free_len as usize) >= N {
            return Err(PoolError::CapacityExhausted { capacity: N });
        }

        // Mark dead in place (clear ALIVE_BIT, keep generation so next alloc increments it).
        self.generations[idx] = (raw & GEN_MASK).to_le_bytes();
        let removed = core::mem::replace(&mut self.items[idx], T::zeroed());

        self.free_stack[free_len as usize] = handle.index.to_le_bytes();
        self.free_len = (free_len + 1).to_le_bytes();

        let cur_len = u32::from_le_bytes(self.len);
        self.len = cur_len.saturating_sub(1).to_le_bytes();

        Ok(removed)
    }
}
