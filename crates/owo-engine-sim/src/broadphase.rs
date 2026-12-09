//! Deterministic dual broadphase (Static Integer BVH + power-of-2 bitmask Integer Spatial Hash)
//! and stateless query seam (`raycast`, `sweep`, `overlap`) with canonical tie-breaking.
//!
//! Zero floats, zero `i128`, zero `HashMap`/`HashSet`; bit-identical across native and `wasm32`.

use core::cmp::Ordering;
use core::fmt;

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Fixed, FxVec3, UnitFixed, UnitVec3, isqrt_u64};

use crate::{
    Aabb, Capsule, ContactFeature, Pool, PoolHandle, Sphere, SurfaceTag, SweepHit, Triangle,
    sweep_sphere_triangle,
};

/// Hard bake-time and load-time local coordinate ceiling (`|coord| <= 16384` in `I16F16`).
pub const MAX_LOCAL_COORD: i32 = 16_384;

/// Hard coordinate ceiling in raw `I16F16` bits (`16384 * 65536 = 1_073_741_824`).
pub const MAX_LOCAL_COORD_BITS: i64 = (MAX_LOCAL_COORD as i64) << Fixed::FRAC_BITS;

/// Default spatial-hash cell shift (`1 << 18` raw `I16F16` bits = `4.0` local units per cell).
pub const DEFAULT_CELL_SHIFT: u8 = 18;

/// Default power-of-2 bucket count for [`SpatialHash`].
pub const DEFAULT_BUCKET_COUNT: usize = 256;

/// Maximum number of triangles stored in a single [`StaticBvh`] leaf node.
const LEAF_MAX_TRIS: usize = 4;

/// Maximum validated BVH tree depth (guarantees fixed-stack iterative traversal never overflows).
const MAX_BVH_DEPTH: usize = 64;

/// Maximum cell footprint for normal spatial-hash insertion before routing to `large_entries`.
const MAX_ENTITY_CELLS: u64 = 64;

/// Returns `true` iff raw `I16F16` `bits` satisfy `|coord| <= MAX_LOCAL_COORD`.
#[inline]
pub const fn is_valid_local_coord_bits(bits: i32) -> bool {
    let v = bits as i64;
    v >= -MAX_LOCAL_COORD_BITS && v <= MAX_LOCAL_COORD_BITS
}

/// Returns `true` iff `v` satisfies `|v| <= MAX_LOCAL_COORD`.
#[inline]
pub const fn is_valid_local_coord(v: Fixed) -> bool {
    is_valid_local_coord_bits(v.to_bits())
}

/// Typed errors returned by [`StaticBvh`] and [`SpatialHash`] construction/validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BroadphaseError {
    /// A static geometry vertex exceeded the hard `|coord| <= 16384` gate.
    CoordOutOfRange {
        triangle_index: usize,
        axis: u8,
        raw_bits: i32,
    },
    /// A pre-baked BVH node violated structural, bounds, or depth invariants.
    InvalidBvhNode {
        node_index: usize,
        reason: &'static str,
    },
    /// Spatial-hash `cell_shift` must be in `0..=30`.
    InvalidCellShift { cell_shift: u8 },
    /// Spatial-hash `bucket_count` must be a non-zero power of two fitting in `u32`.
    InvalidBucketCount { bucket_count: usize },
}

impl fmt::Display for BroadphaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::CoordOutOfRange {
                triangle_index,
                axis,
                raw_bits,
            } => write!(
                f,
                "static collider triangle {triangle_index} axis {axis} raw bits {raw_bits} exceeds |coord| <= {MAX_LOCAL_COORD}"
            ),
            Self::InvalidBvhNode { node_index, reason } => {
                write!(f, "invalid static BVH node {node_index}: {reason}")
            }
            Self::InvalidCellShift { cell_shift } => {
                write!(
                    f,
                    "invalid spatial hash cell_shift {cell_shift} (expected 0..=30)"
                )
            }
            Self::InvalidBucketCount { bucket_count } => {
                write!(
                    f,
                    "invalid spatial hash bucket_count {bucket_count} (must be non-zero power of two)"
                )
            }
        }
    }
}

impl core::error::Error for BroadphaseError {}

/// Fixed 32-byte `#[repr(C)]` Static Integer BVH node (`I16F16` bounds).
///
/// Layout matches `.lpak` `SimBvhNode` 1:1:
/// - When `count > 0`, the node is a leaf referencing `triangles[left_or_first..left_or_first + count]`.
/// - When `count == 0`, the node is internal with children `left_or_first` and `left_or_first + 1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct BvhNode {
    pub min: [i32; 3],
    pub max: [i32; 3],
    pub left_or_first: u32,
    pub count: u32,
}

const _: () = assert!(core::mem::size_of::<BvhNode>() == 32);

impl BvhNode {
    /// Convert this node's integer bounds to an [`Aabb`].
    #[inline]
    pub const fn aabb(&self) -> Aabb {
        Aabb::from_raw(
            FxVec3::new(
                Fixed::from_bits(self.min[0]),
                Fixed::from_bits(self.min[1]),
                Fixed::from_bits(self.min[2]),
            ),
            FxVec3::new(
                Fixed::from_bits(self.max[0]),
                Fixed::from_bits(self.max[1]),
                Fixed::from_bits(self.max[2]),
            ),
        )
    }

    /// Returns `true` iff this node is a leaf (`count > 0`).
    #[inline]
    pub const fn is_leaf(&self) -> bool {
        self.count > 0
    }
}

/// Deterministic Static Integer BVH for baked world collision triangles.
///
/// Enforces the hard `|coord| <= 16384` gate at both [`StaticBvh::build`] and
/// [`StaticBvh::from_baked`] time, and traverses iteratively with a fixed 64-entry stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StaticBvh {
    triangles: Vec<Triangle>,
    nodes: Vec<BvhNode>,
}

impl StaticBvh {
    /// Construct an empty [`StaticBvh`].
    #[inline]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Validate `|coord| <= 16384` on all vertices and build a deterministic Static Integer BVH.
    ///
    /// Reorders triangles into canonical leaf-contiguous order using exact integer 3x centroid
    /// median splits (`X -> Y -> Z` longest-axis tie-break), producing bit-identical nodes
    /// regardless of input triangle permutation.
    pub fn build(triangles: &[Triangle]) -> Result<Self, BroadphaseError> {
        validate_triangles_bounds(triangles)?;
        if triangles.is_empty() {
            return Ok(Self::empty());
        }

        let mut tris = triangles.to_vec();
        let mut nodes = Vec::with_capacity(tris.len().saturating_mul(2));
        nodes.push(BvhNode::zeroed());
        let tri_len = tris.len();
        build_bvh_node(&mut nodes, 0, &mut tris, 0, tri_len);
        Ok(Self {
            triangles: tris,
            nodes,
        })
    }

    /// Load and validate a pre-baked Static Integer BVH (e.g. from an `.lpak` `SIM` section).
    ///
    /// Rejects any triangle violating `|coord| <= 16384`, any out-of-bounds or cyclic node graph,
    /// inverted node bounds, depth exceeding `64`, or leaf bounds that fail to enclose their triangles.
    pub fn from_baked(
        triangles: Vec<Triangle>,
        nodes: Vec<BvhNode>,
    ) -> Result<Self, BroadphaseError> {
        validate_triangles_bounds(&triangles)?;
        if triangles.is_empty() {
            if !nodes.is_empty() {
                return Err(BroadphaseError::InvalidBvhNode {
                    node_index: 0,
                    reason: "non-empty node array for empty triangle list",
                });
            }
            return Ok(Self::empty());
        }
        if nodes.is_empty() {
            return Err(BroadphaseError::InvalidBvhNode {
                node_index: 0,
                reason: "empty node array for non-empty triangle list",
            });
        }

        let mut visited_nodes = vec![false; nodes.len()];
        let mut covered_tris = vec![false; triangles.len()];
        let mut stack = [(0usize, 0usize); MAX_BVH_DEPTH];
        let mut sp = 1usize;
        stack[0] = (0, 0);

        while sp > 0 {
            sp -= 1;
            let (node_idx, depth) = stack[sp];
            if node_idx >= nodes.len() {
                return Err(BroadphaseError::InvalidBvhNode {
                    node_index: node_idx,
                    reason: "node index out of bounds",
                });
            }
            if visited_nodes[node_idx] {
                return Err(BroadphaseError::InvalidBvhNode {
                    node_index: node_idx,
                    reason: "cycle or shared child reference in BVH",
                });
            }
            visited_nodes[node_idx] = true;

            let node = nodes[node_idx];
            for axis in 0..3 {
                if !is_valid_local_coord_bits(node.min[axis])
                    || !is_valid_local_coord_bits(node.max[axis])
                {
                    return Err(BroadphaseError::InvalidBvhNode {
                        node_index: node_idx,
                        reason: "node bounds exceed |coord| <= 16384",
                    });
                }
                if node.min[axis] > node.max[axis] {
                    return Err(BroadphaseError::InvalidBvhNode {
                        node_index: node_idx,
                        reason: "inverted node bounds (min > max)",
                    });
                }
            }

            if node.is_leaf() {
                let start = node.left_or_first as usize;
                let count = node.count as usize;
                let end = start
                    .checked_add(count)
                    .ok_or(BroadphaseError::InvalidBvhNode {
                        node_index: node_idx,
                        reason: "leaf triangle range overflow",
                    })?;
                if end > triangles.len() {
                    return Err(BroadphaseError::InvalidBvhNode {
                        node_index: node_idx,
                        reason: "leaf triangle range out of bounds",
                    });
                }
                for (offset, tri) in triangles[start..end].iter().enumerate() {
                    let tri_idx = start + offset;
                    if !node_encloses_triangle(&node, *tri) {
                        return Err(BroadphaseError::InvalidBvhNode {
                            node_index: node_idx,
                            reason: "leaf bounds do not enclose member triangle",
                        });
                    }
                    covered_tris[tri_idx] = true;
                }
            } else {
                let left = node.left_or_first as usize;
                let right = left.checked_add(1).ok_or(BroadphaseError::InvalidBvhNode {
                    node_index: node_idx,
                    reason: "internal child index overflow",
                })?;
                if right >= nodes.len() {
                    return Err(BroadphaseError::InvalidBvhNode {
                        node_index: node_idx,
                        reason: "internal child index out of bounds",
                    });
                }
                if depth + 1 >= MAX_BVH_DEPTH || sp + 2 > MAX_BVH_DEPTH {
                    return Err(BroadphaseError::InvalidBvhNode {
                        node_index: node_idx,
                        reason: "BVH depth exceeds maximum traversal stack",
                    });
                }
                if !node_encloses_node(&node, &nodes[left])
                    || !node_encloses_node(&node, &nodes[right])
                {
                    return Err(BroadphaseError::InvalidBvhNode {
                        node_index: node_idx,
                        reason: "parent bounds do not enclose child bounds",
                    });
                }
                stack[sp] = (right, depth + 1);
                stack[sp + 1] = (left, depth + 1);
                sp += 2;
            }
        }

        if covered_tris.iter().any(|&c| !c) {
            return Err(BroadphaseError::InvalidBvhNode {
                node_index: 0,
                reason: "BVH leaves do not cover all triangles",
            });
        }

        Ok(Self { triangles, nodes })
    }

    /// Triangles stored in leaf-contiguous baked order.
    #[inline]
    pub fn triangles(&self) -> &[Triangle] {
        &self.triangles
    }

    /// Flat array of [`BvhNode`]s (`nodes[0]` is root when non-empty).
    #[inline]
    pub fn nodes(&self) -> &[BvhNode] {
        &self.nodes
    }

    /// Returns `true` when zero triangles are stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }

    /// Number of static triangles indexed by this BVH.
    #[inline]
    pub fn len(&self) -> usize {
        self.triangles.len()
    }

    /// Root bounding box, or `None` if empty.
    #[inline]
    pub fn bounds(&self) -> Option<Aabb> {
        self.nodes.first().map(BvhNode::aabb)
    }

    /// Visit every leaf triangle whose enclosing node passes `node_predicate`.
    fn traverse<P, V>(&self, mut node_predicate: P, mut visit_tri: V)
    where
        P: FnMut(Aabb) -> bool,
        V: FnMut(u32, Triangle),
    {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = [0usize; MAX_BVH_DEPTH];
        let mut sp = 1usize;
        stack[0] = 0;

        while sp > 0 {
            sp -= 1;
            let node = self.nodes[stack[sp]];
            if !node_predicate(node.aabb()) {
                continue;
            }
            if node.is_leaf() {
                let start = node.left_or_first as usize;
                let end = start + (node.count as usize);
                for (offset, &tri) in self.triangles[start..end].iter().enumerate() {
                    if let Ok(tri_id) = u32::try_from(start + offset) {
                        visit_tri(tri_id, tri);
                    }
                }
            } else {
                let left = node.left_or_first as usize;
                let right = left + 1;
                if sp + 2 <= MAX_BVH_DEPTH {
                    stack[sp] = right;
                    stack[sp + 1] = left;
                    sp += 2;
                }
            }
        }
    }
}

/// Dynamic entity record stored inside [`SpatialHash`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DynamicEntry {
    pub handle: PoolHandle,
    pub aabb: Aabb,
    pub surface: SurfaceTag,
}

/// Power-of-2 bitmask Integer Spatial Hash for dynamic simulation entities.
///
/// Uses pure wrapping `u32` prime-XOR hashing masked by `bucket_count - 1` (zero floats,
/// zero `i128`, zero `HashMap`). Entities spanning more than `MAX_ENTITY_CELLS` (or
/// `bucket_count`) cells route to `large_entries` so cell wrap-around never floods buckets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatialHash {
    cell_shift: u8,
    bucket_mask: usize,
    entries: Vec<DynamicEntry>,
    buckets: Vec<Vec<u32>>,
    large_entries: Vec<u32>,
}

impl Default for SpatialHash {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl SpatialHash {
    /// Construct a [`SpatialHash`] with [`DEFAULT_CELL_SHIFT`] and [`DEFAULT_BUCKET_COUNT`].
    pub fn with_defaults() -> Self {
        Self {
            cell_shift: DEFAULT_CELL_SHIFT,
            bucket_mask: DEFAULT_BUCKET_COUNT - 1,
            entries: Vec::new(),
            buckets: vec![Vec::new(); DEFAULT_BUCKET_COUNT],
            large_entries: Vec::new(),
        }
    }

    /// Construct a [`SpatialHash`] with explicit `cell_shift` (`0..=30`) and power-of-2 `bucket_count`.
    pub fn new(cell_shift: u8, bucket_count: usize) -> Result<Self, BroadphaseError> {
        if cell_shift > 30 {
            return Err(BroadphaseError::InvalidCellShift { cell_shift });
        }
        if bucket_count == 0
            || !bucket_count.is_power_of_two()
            || u32::try_from(bucket_count).is_err()
        {
            return Err(BroadphaseError::InvalidBucketCount { bucket_count });
        }
        Ok(Self {
            cell_shift,
            bucket_mask: bucket_count - 1,
            entries: Vec::new(),
            buckets: vec![Vec::new(); bucket_count],
            large_entries: Vec::new(),
        })
    }

    /// Power-of-2 bucket count.
    #[inline]
    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    /// Bitmask (`bucket_count - 1`) applied to every hashed cell coordinate.
    #[inline]
    pub fn bucket_mask(&self) -> usize {
        self.bucket_mask
    }

    /// Right-shift applied to raw `I16F16` bits to compute integer cell coordinates.
    #[inline]
    pub fn cell_shift(&self) -> u8 {
        self.cell_shift
    }

    /// Number of dynamic entries currently indexed.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when zero dynamic entries are indexed.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Slice of all indexed [`DynamicEntry`] records.
    #[inline]
    pub fn entries(&self) -> &[DynamicEntry] {
        &self.entries
    }

    /// Number of oversized entries routed to the overflow list to avoid bucket flooding.
    #[inline]
    pub fn large_entry_count(&self) -> usize {
        self.large_entries.len()
    }

    /// Deterministic power-of-2 bitmask cell hash (pure `u32` wrapping arithmetic).
    #[inline]
    pub const fn hash_cell(cx: i32, cy: i32, cz: i32, bucket_mask: usize) -> usize {
        let h = cx.cast_unsigned().wrapping_mul(73_856_093)
            ^ cy.cast_unsigned().wrapping_mul(19_349_663)
            ^ cz.cast_unsigned().wrapping_mul(83_492_791);
        (h as usize) & bucket_mask
    }

    /// Convert an `I16F16` coordinate into its integer cell index via arithmetic right shift.
    #[inline]
    pub const fn coord_to_cell(&self, coord: Fixed) -> i32 {
        coord.to_bits() >> self.cell_shift
    }

    /// Clear all entries and buckets while retaining allocated backing capacity.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.large_entries.clear();
        for bucket in &mut self.buckets {
            bucket.clear();
        }
    }

    /// Insert a dynamic entity bounding box into the spatial hash.
    pub fn insert(&mut self, handle: PoolHandle, aabb: Aabb, surface: SurfaceTag) {
        let norm = aabb.normalized();
        let Ok(entry_idx) = u32::try_from(self.entries.len()) else {
            return;
        };
        self.entries.push(DynamicEntry {
            handle,
            aabb: norm,
            surface,
        });

        let (min_c, max_c, total_cells) = self.cell_bounds(norm);
        let max_allowed = MAX_ENTITY_CELLS.min(self.buckets.len() as u64);
        if total_cells > max_allowed {
            self.large_entries.push(entry_idx);
            return;
        }

        let mask = self.bucket_mask;
        for cx in min_c[0]..=max_c[0] {
            for cy in min_c[1]..=max_c[1] {
                for cz in min_c[2]..=max_c[2] {
                    let b = Self::hash_cell(cx, cy, cz, mask);
                    let bucket = &mut self.buckets[b];
                    if bucket.last().copied() != Some(entry_idx) {
                        bucket.push(entry_idx);
                    }
                }
            }
        }
    }

    /// Rebuild the spatial hash directly from a `CORE-03` [`Pool<T, N>`].
    pub fn rebuild_from_pool<T, const N: usize, F>(&mut self, pool: &Pool<T, N>, mut extract: F)
    where
        F: FnMut(&T) -> Option<(Aabb, SurfaceTag)>,
    {
        self.clear();
        for (handle, item) in pool.iter() {
            if let Some((aabb, surface)) = extract(item) {
                self.insert(handle, aabb, surface);
            }
        }
    }

    #[inline]
    fn cell_bounds(&self, aabb: Aabb) -> ([i32; 3], [i32; 3], u64) {
        let min_c = [
            self.coord_to_cell(aabb.min.x),
            self.coord_to_cell(aabb.min.y),
            self.coord_to_cell(aabb.min.z),
        ];
        let max_c = [
            self.coord_to_cell(aabb.max.x),
            self.coord_to_cell(aabb.max.y),
            self.coord_to_cell(aabb.max.z),
        ];
        let dx = (i64::from(max_c[0]) - i64::from(min_c[0]) + 1).cast_unsigned();
        let dy = (i64::from(max_c[1]) - i64::from(min_c[1]) + 1).cast_unsigned();
        let dz = (i64::from(max_c[2]) - i64::from(min_c[2]) + 1).cast_unsigned();
        let total = dx.saturating_mul(dy).saturating_mul(dz);
        (min_c, max_c, total)
    }

    /// Stateless candidate collection for `query_aabb`, guaranteed deduplicated and bounded in time.
    fn collect_candidates_for_aabb(&self, query_aabb: Aabb, out: &mut Vec<u32>) {
        out.clear();
        if self.entries.is_empty() {
            return;
        }
        let norm = query_aabb.normalized();
        let (min_c, max_c, total_cells) = self.cell_bounds(norm);
        let bucket_count = self.buckets.len();

        // If the query spans more cells than buckets exist, scan all entries directly in O(E).
        if total_cells > bucket_count as u64 {
            out.reserve(self.entries.len());
            for idx in 0..self.entries.len() {
                if let Ok(u) = u32::try_from(idx) {
                    out.push(u);
                }
            }
            return;
        }

        out.extend_from_slice(&self.large_entries);

        // Track visited buckets in a bitset so cell wrap-around / hash collisions never scan a bucket twice.
        let words = bucket_count.div_ceil(64);
        let mut stack_bits = [0u64; 16];
        let mut heap_bits = Vec::new();
        let visited: &mut [u64] = if words <= stack_bits.len() {
            &mut stack_bits[..words]
        } else {
            heap_bits.resize(words, 0u64);
            &mut heap_bits
        };
        let mut visited_count = 0usize;
        let mask = self.bucket_mask;

        'cells: for cx in min_c[0]..=max_c[0] {
            for cy in min_c[1]..=max_c[1] {
                for cz in min_c[2]..=max_c[2] {
                    let b = Self::hash_cell(cx, cy, cz, mask);
                    let word = b >> 6;
                    let bit = 1u64 << (b & 63);
                    if (visited[word] & bit) == 0 {
                        visited[word] |= bit;
                        visited_count += 1;
                        out.extend_from_slice(&self.buckets[b]);
                        if visited_count == bucket_count {
                            break 'cells;
                        }
                    }
                }
            }
        }

        out.sort_unstable();
        out.dedup();
    }
}

/// Canonical collider identity used for deterministic tie-breaking across static and dynamic broadphases.
///
/// Ordering: `StaticTri(id)` strictly precedes `Dynamic(handle)` on exact TOI ties;
/// static triangles order by ascending `u32` index; dynamic bodies order by [`PoolHandle`] `(index, generation)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColliderId {
    StaticTri(u32),
    Dynamic(PoolHandle),
}

/// Deterministic contact result returned by [`DualBroadphase::raycast`] and [`DualBroadphase::sweep`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QueryHit {
    pub collider: ColliderId,
    pub toi: UnitFixed,
    pub point: FxVec3,
    pub normal: UnitVec3,
    pub penetration: Fixed,
    pub surface: SurfaceTag,
    pub feature: ContactFeature,
}

impl QueryHit {
    /// Canonical deterministic ordering: earliest `toi` first, then [`ColliderId`].
    #[inline]
    pub fn canonical_cmp(&self, other: &Self) -> Ordering {
        self.toi
            .to_bits()
            .cmp(&other.toi.to_bits())
            .then_with(|| self.collider.cmp(&other.collider))
    }

    #[inline]
    fn from_sweep_hit(collider: ColliderId, hit: SweepHit) -> Self {
        Self {
            collider,
            toi: hit.toi,
            point: hit.point,
            normal: hit.normal,
            penetration: hit.penetration,
            surface: hit.surface,
            feature: hit.feature,
        }
    }
}

/// Deterministic overlap record returned by [`DualBroadphase`] `overlap_*` queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OverlapHit {
    pub collider: ColliderId,
    pub surface: SurfaceTag,
}

/// Stateless deterministic query seam over [`StaticBvh`] + [`SpatialHash`].
///
/// Every query takes `&self` (zero internal mutation) and orders all hits by canonical key
/// `(toi, ColliderId)` for raycasts/sweeps and `ColliderId` for overlaps.
#[derive(Clone, Copy, Debug)]
pub struct DualBroadphase<'a> {
    static_bvh: Option<&'a StaticBvh>,
    dynamic_hash: Option<&'a SpatialHash>,
}

impl<'a> DualBroadphase<'a> {
    /// Query both a [`StaticBvh`] and a [`SpatialHash`].
    #[inline]
    pub const fn new(static_bvh: &'a StaticBvh, dynamic_hash: &'a SpatialHash) -> Self {
        Self {
            static_bvh: Some(static_bvh),
            dynamic_hash: Some(dynamic_hash),
        }
    }

    /// Query only a [`StaticBvh`].
    #[inline]
    pub const fn static_only(static_bvh: &'a StaticBvh) -> Self {
        Self {
            static_bvh: Some(static_bvh),
            dynamic_hash: None,
        }
    }

    /// Query only a [`SpatialHash`].
    #[inline]
    pub const fn dynamic_only(dynamic_hash: &'a SpatialHash) -> Self {
        Self {
            static_bvh: None,
            dynamic_hash: Some(dynamic_hash),
        }
    }

    /// Cast a zero-radius ray segment `origin -> origin + delta` (`t in [0, 1]`), returning
    /// the earliest canonical hit.
    pub fn raycast(&self, origin: FxVec3, delta: FxVec3) -> Option<QueryHit> {
        let mut best: Option<QueryHit> = None;

        if let Some(bvh) = self.static_bvh {
            let ray_sphere = Sphere::new(origin, Fixed::ZERO);
            let slack = sweep_cull_slack(origin, delta);
            bvh.traverse(
                |node_aabb| ray_intersects_aabb(origin, delta, node_aabb.expand_by(slack)),
                |tri_id, tri| {
                    if let Some(hit) = sweep_sphere_triangle(ray_sphere, delta, tri) {
                        consider_best(
                            &mut best,
                            QueryHit::from_sweep_hit(ColliderId::StaticTri(tri_id), hit),
                        );
                    }
                },
            );
        }

        if let Some(hash) = self.dynamic_hash {
            let seg_aabb = Aabb::from_min_max(origin, origin.saturating_add(delta));
            let mut candidates = Vec::new();
            hash.collect_candidates_for_aabb(seg_aabb, &mut candidates);
            for idx in candidates {
                let entry = hash.entries[idx as usize];
                if let Some(hit) = ray_vs_aabb_hit(origin, delta, entry.aabb, entry.surface) {
                    consider_best(
                        &mut best,
                        QueryHit::from_sweep_hit(ColliderId::Dynamic(entry.handle), hit),
                    );
                }
            }
        }

        best
    }

    /// Cast a zero-radius ray segment `origin -> origin + delta` (`t in [0, 1]`), collecting
    /// every hit in canonical `(toi, ColliderId)` order.
    pub fn raycast_all(&self, origin: FxVec3, delta: FxVec3, out: &mut Vec<QueryHit>) {
        out.clear();

        if let Some(bvh) = self.static_bvh {
            let ray_sphere = Sphere::new(origin, Fixed::ZERO);
            let slack = sweep_cull_slack(origin, delta);
            bvh.traverse(
                |node_aabb| ray_intersects_aabb(origin, delta, node_aabb.expand_by(slack)),
                |tri_id, tri| {
                    if let Some(hit) = sweep_sphere_triangle(ray_sphere, delta, tri) {
                        out.push(QueryHit::from_sweep_hit(ColliderId::StaticTri(tri_id), hit));
                    }
                },
            );
        }

        if let Some(hash) = self.dynamic_hash {
            let seg_aabb = Aabb::from_min_max(origin, origin.saturating_add(delta));
            let mut candidates = Vec::new();
            hash.collect_candidates_for_aabb(seg_aabb, &mut candidates);
            for idx in candidates {
                let entry = hash.entries[idx as usize];
                if let Some(hit) = ray_vs_aabb_hit(origin, delta, entry.aabb, entry.surface) {
                    out.push(QueryHit::from_sweep_hit(
                        ColliderId::Dynamic(entry.handle),
                        hit,
                    ));
                }
            }
        }

        out.sort_by(QueryHit::canonical_cmp);
    }

    /// Sweep `sphere` linearly along `delta` (`t in [0, 1]`), returning the earliest canonical hit.
    pub fn sweep(&self, sphere: Sphere, delta: FxVec3) -> Option<QueryHit> {
        let mut best: Option<QueryHit> = None;
        let r = sphere.effective_radius();
        let cull_r = r.saturating_add(sweep_cull_slack(sphere.center, delta));

        if let Some(bvh) = self.static_bvh {
            bvh.traverse(
                |node_aabb| ray_intersects_aabb(sphere.center, delta, node_aabb.expand_by(cull_r)),
                |tri_id, tri| {
                    if let Some(hit) = sweep_sphere_triangle(sphere, delta, tri) {
                        consider_best(
                            &mut best,
                            QueryHit::from_sweep_hit(ColliderId::StaticTri(tri_id), hit),
                        );
                    }
                },
            );
        }

        if let Some(hash) = self.dynamic_hash {
            let swept_aabb = Aabb::from_min_max(sphere.center, sphere.center.saturating_add(delta))
                .expand_by(cull_r);
            let mut candidates = Vec::new();
            hash.collect_candidates_for_aabb(swept_aabb, &mut candidates);
            for idx in candidates {
                let entry = hash.entries[idx as usize];
                if let Some(hit) = sweep_sphere_aabb(sphere, delta, entry.aabb, entry.surface) {
                    consider_best(
                        &mut best,
                        QueryHit::from_sweep_hit(ColliderId::Dynamic(entry.handle), hit),
                    );
                }
            }
        }

        best
    }

    /// Sweep `sphere` linearly along `delta` (`t in [0, 1]`), collecting every hit in canonical
    /// `(toi, ColliderId)` order.
    pub fn sweep_all(&self, sphere: Sphere, delta: FxVec3, out: &mut Vec<QueryHit>) {
        out.clear();
        let r = sphere.effective_radius();
        let cull_r = r.saturating_add(sweep_cull_slack(sphere.center, delta));

        if let Some(bvh) = self.static_bvh {
            bvh.traverse(
                |node_aabb| ray_intersects_aabb(sphere.center, delta, node_aabb.expand_by(cull_r)),
                |tri_id, tri| {
                    if let Some(hit) = sweep_sphere_triangle(sphere, delta, tri) {
                        out.push(QueryHit::from_sweep_hit(ColliderId::StaticTri(tri_id), hit));
                    }
                },
            );
        }

        if let Some(hash) = self.dynamic_hash {
            let swept_aabb = Aabb::from_min_max(sphere.center, sphere.center.saturating_add(delta))
                .expand_by(cull_r);
            let mut candidates = Vec::new();
            hash.collect_candidates_for_aabb(swept_aabb, &mut candidates);
            for idx in candidates {
                let entry = hash.entries[idx as usize];
                if let Some(hit) = sweep_sphere_aabb(sphere, delta, entry.aabb, entry.surface) {
                    out.push(QueryHit::from_sweep_hit(
                        ColliderId::Dynamic(entry.handle),
                        hit,
                    ));
                }
            }
        }

        out.sort_by(QueryHit::canonical_cmp);
    }

    /// Collect all static triangles and dynamic bodies overlapping `aabb` in canonical [`ColliderId`] order.
    pub fn overlap_aabb(&self, aabb: Aabb, out: &mut Vec<OverlapHit>) {
        out.clear();
        let query = aabb.normalized();

        if let Some(bvh) = self.static_bvh {
            bvh.traverse(
                |node_aabb| node_aabb.intersects(query),
                |tri_id, tri| {
                    if tri.intersects_aabb(query) {
                        out.push(OverlapHit {
                            collider: ColliderId::StaticTri(tri_id),
                            surface: tri.surface,
                        });
                    }
                },
            );
        }

        if let Some(hash) = self.dynamic_hash {
            let mut candidates = Vec::new();
            hash.collect_candidates_for_aabb(query, &mut candidates);
            for idx in candidates {
                let entry = hash.entries[idx as usize];
                if entry.aabb.intersects(query) {
                    out.push(OverlapHit {
                        collider: ColliderId::Dynamic(entry.handle),
                        surface: entry.surface,
                    });
                }
            }
        }

        out.sort_by_key(|h| h.collider);
    }

    /// Collect all static triangles and dynamic bodies overlapping `sphere` in canonical [`ColliderId`] order.
    pub fn overlap_sphere(&self, sphere: Sphere, out: &mut Vec<OverlapHit>) {
        out.clear();
        let query = sphere.aabb();

        if let Some(bvh) = self.static_bvh {
            bvh.traverse(
                |node_aabb| node_aabb.intersects(query),
                |tri_id, tri| {
                    if sphere.intersects_triangle(tri) {
                        out.push(OverlapHit {
                            collider: ColliderId::StaticTri(tri_id),
                            surface: tri.surface,
                        });
                    }
                },
            );
        }

        if let Some(hash) = self.dynamic_hash {
            let mut candidates = Vec::new();
            hash.collect_candidates_for_aabb(query, &mut candidates);
            for idx in candidates {
                let entry = hash.entries[idx as usize];
                if sphere.intersects_aabb(entry.aabb) {
                    out.push(OverlapHit {
                        collider: ColliderId::Dynamic(entry.handle),
                        surface: entry.surface,
                    });
                }
            }
        }

        out.sort_by_key(|h| h.collider);
    }

    /// Collect all static triangles and dynamic bodies overlapping `capsule` in canonical [`ColliderId`] order.
    pub fn overlap_capsule(&self, capsule: Capsule, out: &mut Vec<OverlapHit>) {
        out.clear();
        let query = capsule.aabb();

        if let Some(bvh) = self.static_bvh {
            bvh.traverse(
                |node_aabb| node_aabb.intersects(query),
                |tri_id, tri| {
                    if capsule.intersects_triangle(tri) {
                        out.push(OverlapHit {
                            collider: ColliderId::StaticTri(tri_id),
                            surface: tri.surface,
                        });
                    }
                },
            );
        }

        if let Some(hash) = self.dynamic_hash {
            let mut candidates = Vec::new();
            hash.collect_candidates_for_aabb(query, &mut candidates);
            for idx in candidates {
                let entry = hash.entries[idx as usize];
                if capsule.intersects_aabb(entry.aabb) {
                    out.push(OverlapHit {
                        collider: ColliderId::Dynamic(entry.handle),
                        surface: entry.surface,
                    });
                }
            }
        }

        out.sort_by_key(|h| h.collider);
    }
}

// ---------------------------------------------------------------------------
// Analytical integer AABB raycast & swept-sphere-vs-AABB helpers
// ---------------------------------------------------------------------------

/// Exact rational `i64`/`u64` segment-vs-AABB intersection test for `t in [0, 1]`.
///
/// Never overflows `u64` because `|delta[k]| <= 2^31` and clamped numerators `<= den <= 2^31`,
/// so every cross-product `num_a * den_b <= 2^62 < u64::MAX`.
pub const fn ray_intersects_aabb(origin: FxVec3, delta: FxVec3, aabb: Aabb) -> bool {
    ray_slab_aabb(origin, delta, aabb).is_some()
}

/// Exact integer ray-vs-AABB contact query (`t in [0, 1]`, closed-interval slabs).
pub const fn ray_vs_aabb_hit(
    origin: FxVec3,
    delta: FxVec3,
    aabb: Aabb,
    surface: SurfaceTag,
) -> Option<SweepHit> {
    let b = aabb.normalized();
    if b.contains_point(origin) {
        let normal = match normalize_i64_vec3(
            -(delta.x.to_bits() as i64),
            -(delta.y.to_bits() as i64),
            -(delta.z.to_bits() as i64),
        ) {
            Some(n) => n,
            None => UnitVec3::Y,
        };
        return Some(SweepHit {
            toi: UnitFixed::ZERO,
            point: origin,
            normal,
            penetration: Fixed::ZERO,
            surface,
            feature: ContactFeature::Embedded,
        });
    }

    let Some((t_num, t_den, normal)) = ray_slab_aabb(origin, delta, b) else {
        return None;
    };
    let toi = ratio_u64_to_unit_fixed(t_num, t_den);
    let point = eval_point_at_toi(origin, delta, toi);
    Some(SweepHit {
        toi,
        point,
        normal,
        penetration: Fixed::ZERO,
        surface,
        feature: ContactFeature::Face,
    })
}

/// Analytical swept-sphere-vs-AABB query (`t in [0, 1]`), reusing [`sweep_sphere_triangle`] on
/// the 12 face triangles after an exact embedded check and expanded-AABB slab cull.
pub const fn sweep_sphere_aabb(
    sphere: Sphere,
    delta: FxVec3,
    aabb: Aabb,
    surface: SurfaceTag,
) -> Option<SweepHit> {
    let b = aabb.normalized();
    let r = sphere.effective_radius();
    let r_u64 = (r.to_bits() as i64).cast_unsigned();

    // Step 0: Check embedded / already-touching contact at t = 0.
    let closest0 = b.closest_point(sphere.center);
    let dx0 = (sphere.center.x.to_bits() as i64) - (closest0.x.to_bits() as i64);
    let dy0 = (sphere.center.y.to_bits() as i64) - (closest0.y.to_bits() as i64);
    let dz0 = (sphere.center.z.to_bits() as i64) - (closest0.z.to_bits() as i64);
    let dist0_u64 = vec_len_i64(dx0, dy0, dz0);
    if dist0_u64 <= r_u64 {
        let normal = match normalize_i64_vec3(dx0, dy0, dz0) {
            Some(n) => n,
            None => match normalize_i64_vec3(
                -(delta.x.to_bits() as i64),
                -(delta.y.to_bits() as i64),
                -(delta.z.to_bits() as i64),
            ) {
                Some(dn) => dn,
                None => UnitVec3::Y,
            },
        };
        if dist0_u64 < r_u64 {
            let pen = Fixed::from_bits(saturate_u64_to_i32(r_u64 - dist0_u64));
            return Some(SweepHit {
                toi: UnitFixed::ZERO,
                point: closest0,
                normal,
                penetration: pen,
                surface,
                feature: ContactFeature::Embedded,
            });
        }
        // Exactly touching at t = 0: report contact unless moving strictly away.
        let dot = dot_unit_delta_sign(normal, delta);
        if dot <= 0 {
            return Some(SweepHit {
                toi: UnitFixed::ZERO,
                point: closest0,
                normal,
                penetration: Fixed::ZERO,
                surface,
                feature: ContactFeature::Embedded,
            });
        }
        return None;
    }

    if delta.x.to_bits() == 0 && delta.y.to_bits() == 0 && delta.z.to_bits() == 0 {
        return None;
    }
    if !ray_intersects_aabb(
        sphere.center,
        delta,
        b.expand_by(r.saturating_add(sweep_cull_slack(sphere.center, delta))),
    ) {
        return None;
    }
    if r_u64 == 0 {
        return ray_vs_aabb_hit(sphere.center, delta, b, surface);
    }

    let v000 = FxVec3::new(b.min.x, b.min.y, b.min.z);
    let v100 = FxVec3::new(b.max.x, b.min.y, b.min.z);
    let v010 = FxVec3::new(b.min.x, b.max.y, b.min.z);
    let v110 = FxVec3::new(b.max.x, b.max.y, b.min.z);
    let v001 = FxVec3::new(b.min.x, b.min.y, b.max.z);
    let v101 = FxVec3::new(b.max.x, b.min.y, b.max.z);
    let v011 = FxVec3::new(b.min.x, b.max.y, b.max.z);
    let v111 = FxVec3::new(b.max.x, b.max.y, b.max.z);

    let faces = [
        (v000, v010, v110),
        (v000, v110, v100),
        (v001, v101, v111),
        (v001, v111, v011),
        (v000, v100, v101),
        (v000, v101, v001),
        (v010, v011, v111),
        (v010, v111, v110),
        (v000, v001, v011),
        (v000, v011, v010),
        (v100, v110, v111),
        (v100, v111, v101),
    ];

    let mut best: Option<SweepHit> = None;
    let mut i = 0usize;
    while i < faces.len() {
        let (ta, tb, tc) = faces[i];
        let tri = Triangle::new(ta, tb, tc, surface);
        if let Some(hit) = sweep_sphere_triangle(sphere, delta, tri) {
            let is_better = match best {
                Some(prev) => hit.toi.to_bits() < prev.toi.to_bits(),
                None => true,
            };
            if is_better {
                best = Some(hit);
            }
        }
        i += 1;
    }

    best
}

// ---------------------------------------------------------------------------
// Internal helpers (zero floats, zero i128)
// ---------------------------------------------------------------------------

/// Conservative broadphase AABB cull slack for extreme-magnitude sweeps where
/// `sweep_sphere_triangle` down-shifts `i64` intermediates and rounds `|b|` up by 1 LSB.
#[inline]
const fn sweep_cull_slack(origin: FxVec3, delta: FxVec3) -> Fixed {
    let m_o = max_u64(
        (origin.x.to_bits() as i64).unsigned_abs(),
        max_u64(
            (origin.y.to_bits() as i64).unsigned_abs(),
            (origin.z.to_bits() as i64).unsigned_abs(),
        ),
    );
    let m_d = max_u64(
        (delta.x.to_bits() as i64).unsigned_abs(),
        max_u64(
            (delta.y.to_bits() as i64).unsigned_abs(),
            (delta.z.to_bits() as i64).unsigned_abs(),
        ),
    );
    if max_u64(m_o, m_d) > (1u64 << 28) {
        Fixed::from_int(2)
    } else {
        Fixed::ZERO
    }
}

#[inline]
fn consider_best(best: &mut Option<QueryHit>, candidate: QueryHit) {
    let replace = match best {
        Some(prev) => candidate.canonical_cmp(prev) == Ordering::Less,
        None => true,
    };
    if replace {
        *best = Some(candidate);
    }
}

fn validate_triangles_bounds(triangles: &[Triangle]) -> Result<(), BroadphaseError> {
    for (idx, tri) in triangles.iter().enumerate() {
        for v in [tri.a, tri.b, tri.c] {
            let coords = [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
            for (axis, &bits) in coords.iter().enumerate() {
                if !is_valid_local_coord_bits(bits) {
                    return Err(BroadphaseError::CoordOutOfRange {
                        triangle_index: idx,
                        axis: u8::try_from(axis).unwrap_or(2),
                        raw_bits: bits,
                    });
                }
            }
        }
    }
    Ok(())
}

#[inline]
fn tri_vertex_bits(tri: &Triangle) -> [[i32; 3]; 3] {
    [
        [tri.a.x.to_bits(), tri.a.y.to_bits(), tri.a.z.to_bits()],
        [tri.b.x.to_bits(), tri.b.y.to_bits(), tri.b.z.to_bits()],
        [tri.c.x.to_bits(), tri.c.y.to_bits(), tri.c.z.to_bits()],
    ]
}

fn compute_tri_bounds(tris: &[Triangle]) -> ([i32; 3], [i32; 3]) {
    let mut min = [i32::MAX; 3];
    let mut max = [i32::MIN; 3];
    for tri in tris {
        for v in tri_vertex_bits(tri) {
            for axis in 0..3 {
                if v[axis] < min[axis] {
                    min[axis] = v[axis];
                }
                if v[axis] > max[axis] {
                    max[axis] = v[axis];
                }
            }
        }
    }
    (min, max)
}

#[inline]
fn tri_centroid_x3(tri: &Triangle, axis: usize) -> i64 {
    let v = tri_vertex_bits(tri);
    i64::from(v[0][axis]) + i64::from(v[1][axis]) + i64::from(v[2][axis])
}

#[inline]
fn cmp_triangle_canonical(a: &Triangle, b: &Triangle) -> Ordering {
    let va = tri_vertex_bits(a);
    let vb = tri_vertex_bits(b);
    va[0]
        .cmp(&vb[0])
        .then_with(|| va[1].cmp(&vb[1]))
        .then_with(|| va[2].cmp(&vb[2]))
        .then_with(|| a.surface.to_u8().cmp(&b.surface.to_u8()))
}

fn build_bvh_node(
    nodes: &mut Vec<BvhNode>,
    node_idx: usize,
    all_tris: &mut [Triangle],
    start: usize,
    count: usize,
) {
    let slice = &mut all_tris[start..start + count];
    let (min, max) = compute_tri_bounds(slice);

    if count <= LEAF_MAX_TRIS {
        slice.sort_by(cmp_triangle_canonical);
        nodes[node_idx] = BvhNode {
            min,
            max,
            left_or_first: u32::try_from(start).unwrap_or(u32::MAX),
            count: u32::try_from(count).unwrap_or(u32::MAX),
        };
        return;
    }

    // Choose longest axis with deterministic tie-breaking (X -> Y -> Z).
    let ext = [
        i64::from(max[0]) - i64::from(min[0]),
        i64::from(max[1]) - i64::from(min[1]),
        i64::from(max[2]) - i64::from(min[2]),
    ];
    let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
        0
    } else if ext[1] >= ext[2] {
        1
    } else {
        2
    };

    slice.sort_by(|a, b| {
        tri_centroid_x3(a, axis)
            .cmp(&tri_centroid_x3(b, axis))
            .then_with(|| cmp_triangle_canonical(a, b))
    });
    let mid = count / 2;

    let left_idx = nodes.len();
    nodes.push(BvhNode::zeroed());
    nodes.push(BvhNode::zeroed());

    nodes[node_idx] = BvhNode {
        min,
        max,
        left_or_first: u32::try_from(left_idx).unwrap_or(u32::MAX),
        count: 0,
    };

    build_bvh_node(nodes, left_idx, all_tris, start, mid);
    build_bvh_node(nodes, left_idx + 1, all_tris, start + mid, count - mid);
}

#[inline]
fn node_encloses_triangle(node: &BvhNode, tri: Triangle) -> bool {
    for v in tri_vertex_bits(&tri) {
        for (axis, &coord) in v.iter().enumerate() {
            if coord < node.min[axis] || coord > node.max[axis] {
                return false;
            }
        }
    }
    true
}

#[inline]
fn node_encloses_node(parent: &BvhNode, child: &BvhNode) -> bool {
    for axis in 0..3 {
        if child.min[axis] < parent.min[axis] || child.max[axis] > parent.max[axis] {
            return false;
        }
    }
    true
}

const fn ray_slab_aabb(origin: FxVec3, delta: FxVec3, aabb: Aabb) -> Option<(u64, u64, UnitVec3)> {
    let b = aabb.normalized();
    let o = [
        origin.x.to_bits() as i64,
        origin.y.to_bits() as i64,
        origin.z.to_bits() as i64,
    ];
    let d = [
        delta.x.to_bits() as i64,
        delta.y.to_bits() as i64,
        delta.z.to_bits() as i64,
    ];
    let lo = [
        b.min.x.to_bits() as i64,
        b.min.y.to_bits() as i64,
        b.min.z.to_bits() as i64,
    ];
    let hi = [
        b.max.x.to_bits() as i64,
        b.max.y.to_bits() as i64,
        b.max.z.to_bits() as i64,
    ];

    let pos_normals = [UnitVec3::X, UnitVec3::Y, UnitVec3::Z];
    let neg_normals = [UnitVec3::X.neg(), UnitVec3::Y.neg(), UnitVec3::Z.neg()];

    let mut t_min_num: u64 = 0;
    let mut t_min_den: u64 = 1;
    let mut t_max_num: u64 = 1;
    let mut t_max_den: u64 = 1;
    let mut hit_normal = UnitVec3::Y;

    let mut axis = 0usize;
    while axis < 3 {
        let da = d[axis];
        if da == 0 {
            if o[axis] < lo[axis] || o[axis] > hi[axis] {
                return None;
            }
        } else {
            let (num_enter, num_exit, den, axis_normal) = if da > 0 {
                (
                    lo[axis] - o[axis],
                    hi[axis] - o[axis],
                    da,
                    neg_normals[axis],
                )
            } else {
                (
                    o[axis] - hi[axis],
                    o[axis] - lo[axis],
                    -da,
                    pos_normals[axis],
                )
            };

            if num_exit < 0 || num_enter > den {
                return None;
            }

            let den_u = den.cast_unsigned();
            let enter_u = if num_enter <= 0 {
                0u64
            } else {
                num_enter.cast_unsigned()
            };
            let exit_u = if num_exit >= den {
                den_u
            } else {
                num_exit.cast_unsigned()
            };

            // Both enter_u/den_u and t_min_num/t_min_den have values <= 2^31, so products <= 2^62.
            if enter_u * t_min_den > t_min_num * den_u {
                t_min_num = enter_u;
                t_min_den = den_u;
                hit_normal = axis_normal;
            }
            if exit_u * t_max_den < t_max_num * den_u {
                t_max_num = exit_u;
                t_max_den = den_u;
            }
        }
        axis += 1;
    }

    if t_min_num * t_max_den <= t_max_num * t_min_den {
        Some((t_min_num, t_min_den, hit_normal))
    } else {
        None
    }
}

#[inline]
const fn max_u64(a: u64, b: u64) -> u64 {
    if a >= b { a } else { b }
}

#[inline]
const fn shift_for_max(val: u64, target_bits: u32) -> u32 {
    let used = 64 - val.leading_zeros();
    used.saturating_sub(target_bits)
}

#[inline]
const fn truncate_i64_to_i32(v: i64) -> i32 {
    let b = v.to_le_bytes();
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
const fn saturate_i64_to_i32(v: i64) -> i32 {
    let clamped = if v > i32::MAX as i64 {
        i32::MAX as i64
    } else if v < i32::MIN as i64 {
        i32::MIN as i64
    } else {
        v
    };
    truncate_i64_to_i32(clamped)
}

#[inline]
const fn saturate_u64_to_i32(v: u64) -> i32 {
    if v >= i32::MAX as u64 {
        i32::MAX
    } else {
        truncate_i64_to_i32(v.cast_signed())
    }
}

#[inline]
const fn ratio_u64_to_unit_fixed(num: u64, den: u64) -> UnitFixed {
    if den == 0 || num == 0 {
        return UnitFixed::ZERO;
    }
    if num >= den {
        return UnitFixed::ONE;
    }
    let s = shift_for_max(den, 33);
    let ns = num >> s;
    let ds = den >> s;
    if ds == 0 {
        return UnitFixed::ZERO;
    }
    let q = ((ns << UnitFixed::FRAC_BITS) + (ds >> 1)) / ds;
    UnitFixed::from_bits(saturate_u64_to_i32(q)).clamp_unit()
}

#[inline]
const fn eval_point_at_toi(origin: FxVec3, delta: FxVec3, toi: UnitFixed) -> FxVec3 {
    let t = toi.to_bits() as i64;
    let dx = ((delta.x.to_bits() as i64) * t) >> UnitFixed::FRAC_BITS;
    let dy = ((delta.y.to_bits() as i64) * t) >> UnitFixed::FRAC_BITS;
    let dz = ((delta.z.to_bits() as i64) * t) >> UnitFixed::FRAC_BITS;
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32((origin.x.to_bits() as i64) + dx)),
        Fixed::from_bits(saturate_i64_to_i32((origin.y.to_bits() as i64) + dy)),
        Fixed::from_bits(saturate_i64_to_i32((origin.z.to_bits() as i64) + dz)),
    )
}

#[inline]
const fn vec_len_i64(x: i64, y: i64, z: i64) -> u64 {
    let m = max_u64(
        x.unsigned_abs(),
        max_u64(y.unsigned_abs(), z.unsigned_abs()),
    );
    if m == 0 {
        return 0;
    }
    let s = shift_for_max(m, 30);
    let xs = (x >> s).unsigned_abs();
    let ys = (y >> s).unsigned_abs();
    let zs = (z >> s).unsigned_abs();
    (isqrt_u64(xs * xs + ys * ys + zs * zs) as u64) << s
}

#[inline]
const fn normalize_i64_vec3(x: i64, y: i64, z: i64) -> Option<UnitVec3> {
    let m = max_u64(
        x.unsigned_abs(),
        max_u64(y.unsigned_abs(), z.unsigned_abs()),
    );
    if m == 0 {
        return None;
    }
    let s = shift_for_max(m, 30);
    UnitVec3::from_unit_components(
        UnitFixed::from_bits(saturate_i64_to_i32(x >> s)),
        UnitFixed::from_bits(saturate_i64_to_i32(y >> s)),
        UnitFixed::from_bits(saturate_i64_to_i32(z >> s)),
    )
}

#[inline]
const fn dot_unit_delta_sign(u: UnitVec3, delta: FxVec3) -> i64 {
    let dx = delta.x.to_bits() as i64;
    let dy = delta.y.to_bits() as i64;
    let dz = delta.z.to_bits() as i64;
    let m = max_u64(
        dx.unsigned_abs(),
        max_u64(dy.unsigned_abs(), dz.unsigned_abs()),
    );
    let s = shift_for_max(m, 31);
    (u.x().to_bits() as i64) * (dx >> s)
        + (u.y().to_bits() as i64) * (dy >> s)
        + (u.z().to_bits() as i64) * (dz >> s)
}
