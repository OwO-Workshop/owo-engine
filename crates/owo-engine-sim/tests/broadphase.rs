//! 4-tier verification for PHYS-02 Dual Broadphase (Static Integer BVH + Spatial Hash)
//! and stateless deterministic query seam (`raycast`, `sweep`, `overlap`).

use bytemuck::{Pod, Zeroable};
use owo_engine_asset::{
    Compression, LpakArchive, PackKind, SectionPayload, SectionTag, SimColliderTri,
    build_static_bvh, encode_lpak, encode_sim_section,
};
use owo_engine_math::{Fixed, FxVec3};
use owo_engine_sim::{
    Aabb, BroadphaseError, BvhNode, Capsule, ColliderId, DualBroadphase, MAX_LOCAL_COORD,
    OverlapHit, Pool, PoolHandle, QueryHit, SimHeader, SpatialHash, Sphere, StaticBvh, SurfaceTag,
    Triangle, World, impl_pool_pod, is_valid_local_coord, ray_vs_aabb_hit, sweep_sphere_aabb,
    sweep_sphere_triangle,
};

// ---------------------------------------------------------------------------
// Deterministic PRNG & Brute-Force Oracle
// ---------------------------------------------------------------------------

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn rand_fixed_range(rng: &mut u64, max_int: i32) -> Fixed {
    let raw = splitmix64(rng);
    let span = (i64::from(max_int) << 17).max(1).cast_unsigned();
    let offset = (raw % span).cast_signed() - (i64::from(max_int) << 16);
    let clamped = offset.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    Fixed::from_bits(i32::try_from(clamped).unwrap_or(0))
}

fn rand_vec3(rng: &mut u64, max_int: i32) -> FxVec3 {
    FxVec3::new(
        rand_fixed_range(rng, max_int),
        rand_fixed_range(rng, max_int),
        rand_fixed_range(rng, max_int),
    )
}

fn oracle_raycast_all(
    bvh: &StaticBvh,
    hash: &SpatialHash,
    origin: FxVec3,
    delta: FxVec3,
) -> Vec<QueryHit> {
    let mut hits = Vec::new();
    let ray_sphere = Sphere::new(origin, Fixed::ZERO);
    for (idx, &tri) in bvh.triangles().iter().enumerate() {
        if let Some(hit) = sweep_sphere_triangle(ray_sphere, delta, tri) {
            hits.push(QueryHit {
                collider: ColliderId::StaticTri(u32::try_from(idx).unwrap()),
                toi: hit.toi,
                point: hit.point,
                normal: hit.normal,
                penetration: hit.penetration,
                surface: hit.surface,
                feature: hit.feature,
            });
        }
    }
    for &entry in hash.entries() {
        if let Some(hit) = ray_vs_aabb_hit(origin, delta, entry.aabb, entry.surface) {
            hits.push(QueryHit {
                collider: ColliderId::Dynamic(entry.handle),
                toi: hit.toi,
                point: hit.point,
                normal: hit.normal,
                penetration: hit.penetration,
                surface: hit.surface,
                feature: hit.feature,
            });
        }
    }
    hits.sort_by(QueryHit::canonical_cmp);
    hits
}

fn oracle_sweep_all(
    bvh: &StaticBvh,
    hash: &SpatialHash,
    sphere: Sphere,
    delta: FxVec3,
) -> Vec<QueryHit> {
    let mut hits = Vec::new();
    for (idx, &tri) in bvh.triangles().iter().enumerate() {
        if let Some(hit) = sweep_sphere_triangle(sphere, delta, tri) {
            hits.push(QueryHit {
                collider: ColliderId::StaticTri(u32::try_from(idx).unwrap()),
                toi: hit.toi,
                point: hit.point,
                normal: hit.normal,
                penetration: hit.penetration,
                surface: hit.surface,
                feature: hit.feature,
            });
        }
    }
    for &entry in hash.entries() {
        if let Some(hit) = sweep_sphere_aabb(sphere, delta, entry.aabb, entry.surface) {
            hits.push(QueryHit {
                collider: ColliderId::Dynamic(entry.handle),
                toi: hit.toi,
                point: hit.point,
                normal: hit.normal,
                penetration: hit.penetration,
                surface: hit.surface,
                feature: hit.feature,
            });
        }
    }
    hits.sort_by(QueryHit::canonical_cmp);
    hits
}

fn oracle_overlap_aabb(bvh: &StaticBvh, hash: &SpatialHash, aabb: Aabb) -> Vec<OverlapHit> {
    let q = aabb.normalized();
    let mut hits = Vec::new();
    for (idx, &tri) in bvh.triangles().iter().enumerate() {
        if tri.intersects_aabb(q) {
            hits.push(OverlapHit {
                collider: ColliderId::StaticTri(u32::try_from(idx).unwrap()),
                surface: tri.surface,
            });
        }
    }
    for &entry in hash.entries() {
        if entry.aabb.intersects(q) {
            hits.push(OverlapHit {
                collider: ColliderId::Dynamic(entry.handle),
                surface: entry.surface,
            });
        }
    }
    hits.sort_by_key(|h| h.collider);
    hits
}

fn oracle_overlap_sphere(bvh: &StaticBvh, hash: &SpatialHash, sphere: Sphere) -> Vec<OverlapHit> {
    let mut hits = Vec::new();
    for (idx, &tri) in bvh.triangles().iter().enumerate() {
        if sphere.intersects_triangle(tri) {
            hits.push(OverlapHit {
                collider: ColliderId::StaticTri(u32::try_from(idx).unwrap()),
                surface: tri.surface,
            });
        }
    }
    for &entry in hash.entries() {
        if sphere.intersects_aabb(entry.aabb) {
            hits.push(OverlapHit {
                collider: ColliderId::Dynamic(entry.handle),
                surface: entry.surface,
            });
        }
    }
    hits.sort_by_key(|h| h.collider);
    hits
}

fn oracle_overlap_capsule(
    bvh: &StaticBvh,
    hash: &SpatialHash,
    capsule: Capsule,
) -> Vec<OverlapHit> {
    let mut hits = Vec::new();
    for (idx, &tri) in bvh.triangles().iter().enumerate() {
        if capsule.intersects_triangle(tri) {
            hits.push(OverlapHit {
                collider: ColliderId::StaticTri(u32::try_from(idx).unwrap()),
                surface: tri.surface,
            });
        }
    }
    for &entry in hash.entries() {
        if capsule.intersects_aabb(entry.aabb) {
            hits.push(OverlapHit {
                collider: ColliderId::Dynamic(entry.handle),
                surface: entry.surface,
            });
        }
    }
    hits.sort_by_key(|h| h.collider);
    hits
}

// ---------------------------------------------------------------------------
// Tier 1: Unit Tests (< 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_bake_gate_rejects_out_of_bounds_coords() {
    let max_ok = Fixed::from_int(i16::try_from(MAX_LOCAL_COORD).unwrap());
    let min_ok = Fixed::from_int(i16::try_from(-MAX_LOCAL_COORD).unwrap());
    assert!(is_valid_local_coord(max_ok));
    assert!(is_valid_local_coord(min_ok));

    let over_pos = Fixed::from_bits(max_ok.to_bits() + 1);
    let over_neg = Fixed::from_bits(min_ok.to_bits() - 1);
    assert!(!is_valid_local_coord(over_pos));
    assert!(!is_valid_local_coord(over_neg));

    // Exact boundary +/-16384 is accepted.
    let boundary_tri = Triangle::new(
        FxVec3::new(min_ok, min_ok, min_ok),
        FxVec3::new(max_ok, min_ok, min_ok),
        FxVec3::new(min_ok, max_ok, max_ok),
        SurfaceTag::Rock,
    );
    let bvh = StaticBvh::build(&[boundary_tri]).expect("exact +-16384 must be accepted");
    assert_eq!(bvh.len(), 1);

    // Exceeding +16384 or -16384 by even 1 LSB on any axis must fail closed.
    let bad_cases = [
        (0u8, FxVec3::new(over_pos, Fixed::ZERO, Fixed::ZERO)),
        (1u8, FxVec3::new(Fixed::ZERO, over_neg, Fixed::ZERO)),
        (2u8, FxVec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::MAX)),
        (0u8, FxVec3::new(Fixed::MIN, Fixed::ZERO, Fixed::ZERO)),
    ];
    for (expected_axis, bad_v) in bad_cases {
        let tri = Triangle::new(
            FxVec3::ZERO,
            FxVec3::from_ints(1, 0, 0),
            bad_v,
            SurfaceTag::Ground,
        );
        let err = StaticBvh::build(&[tri]).expect_err("out-of-bounds triangle must be rejected");
        match err {
            BroadphaseError::CoordOutOfRange {
                triangle_index,
                axis,
                ..
            } => {
                assert_eq!(triangle_index, 0);
                assert_eq!(axis, expected_axis);
            }
            other => panic!("expected CoordOutOfRange, got {other:?}"),
        }
    }
}

#[test]
fn tier1_baked_bvh_validation_rejects_malformed_trees() {
    let tri = Triangle::new(
        FxVec3::from_ints(0, 0, 0),
        FxVec3::from_ints(4, 0, 0),
        FxVec3::from_ints(0, 0, 4),
        SurfaceTag::Ground,
    );

    // Non-empty nodes with empty tris.
    let dummy_node = BvhNode {
        min: [0; 3],
        max: [0; 3],
        left_or_first: 0,
        count: 0,
    };
    assert!(matches!(
        StaticBvh::from_baked(Vec::new(), vec![dummy_node]),
        Err(BroadphaseError::InvalidBvhNode { .. })
    ));

    // Empty nodes with non-empty tris.
    assert!(matches!(
        StaticBvh::from_baked(vec![tri], Vec::new()),
        Err(BroadphaseError::InvalidBvhNode { .. })
    ));

    // Inverted node bounds.
    let inverted = BvhNode {
        min: [4 << 16, 0, 0],
        max: [0, 0, 4 << 16],
        left_or_first: 0,
        count: 1,
    };
    assert!(matches!(
        StaticBvh::from_baked(vec![tri], vec![inverted]),
        Err(BroadphaseError::InvalidBvhNode { .. })
    ));

    // Leaf bounds that fail to enclose the triangle.
    let too_small = BvhNode {
        min: [0, 0, 0],
        max: [2 << 16, 0, 2 << 16],
        left_or_first: 0,
        count: 1,
    };
    assert!(matches!(
        StaticBvh::from_baked(vec![tri], vec![too_small]),
        Err(BroadphaseError::InvalidBvhNode { .. })
    ));

    // Cyclic internal node (left_or_first = 0 points back to root).
    let cyclic = vec![
        BvhNode {
            min: [0, 0, 0],
            max: [4 << 16, 0, 4 << 16],
            left_or_first: 0,
            count: 0,
        },
        BvhNode {
            min: [0, 0, 0],
            max: [4 << 16, 0, 4 << 16],
            left_or_first: 0,
            count: 1,
        },
    ];
    assert!(matches!(
        StaticBvh::from_baked(vec![tri], cyclic),
        Err(BroadphaseError::InvalidBvhNode { .. })
    ));

    // Duplicate triangle reference across two sibling leaves must be rejected.
    let dup_leaves = vec![
        BvhNode {
            min: [0, 0, 0],
            max: [4 << 16, 0, 4 << 16],
            left_or_first: 1,
            count: 0,
        },
        BvhNode {
            min: [0, 0, 0],
            max: [4 << 16, 0, 4 << 16],
            left_or_first: 0,
            count: 1,
        },
        BvhNode {
            min: [0, 0, 0],
            max: [4 << 16, 0, 4 << 16],
            left_or_first: 0,
            count: 1,
        },
    ];
    assert!(matches!(
        StaticBvh::from_baked(vec![tri], dup_leaves),
        Err(BroadphaseError::InvalidBvhNode { .. })
    ));
}

#[test]
fn tier1_grazing_ray_and_capsule_match_narrowphase_oracle() {
    let grazing_tri = Triangle::new(
        FxVec3::new(Fixed::from_int(50), Fixed::from_bits(100), Fixed::ZERO),
        FxVec3::from_ints(50, 2, 0),
        FxVec3::from_ints(50, 1, 2),
        SurfaceTag::Rock,
    );
    let bvh = StaticBvh::build(&[grazing_tri]).expect("valid grazing BVH");
    let hash = SpatialHash::with_defaults();
    let bp = DualBroadphase::new(&bvh, &hash);

    let origin = FxVec3::ZERO;
    let delta = FxVec3::from_ints(100, 0, 0);

    // Raycast must match brute-force oracle even when narrowphase accepts 1-LSB grazing contact.
    let exp_ray = oracle_raycast_all(&bvh, &hash, origin, delta);
    let mut got_ray = Vec::new();
    bp.raycast_all(origin, delta, &mut got_ray);
    assert_eq!(got_ray, exp_ray);
    assert_eq!(bp.raycast(origin, delta), exp_ray.first().copied());

    // Zero-radius capsule overlap along the same segment must also match oracle.
    let cap = Capsule::new(origin, origin + delta, Fixed::ZERO);
    let exp_cap = oracle_overlap_capsule(&bvh, &hash, cap);
    let mut got_cap = Vec::new();
    bp.overlap_capsule(cap, &mut got_cap);
    assert_eq!(got_cap, exp_cap);
}

#[test]
fn tier1_spatial_hash_config_and_bitmask() {
    assert!(matches!(
        SpatialHash::new(31, 64),
        Err(BroadphaseError::InvalidCellShift { cell_shift: 31 })
    ));
    assert!(matches!(
        SpatialHash::new(18, 0),
        Err(BroadphaseError::InvalidBucketCount { bucket_count: 0 })
    ));
    assert!(matches!(
        SpatialHash::new(18, 12),
        Err(BroadphaseError::InvalidBucketCount { bucket_count: 12 })
    ));

    let mut hash = SpatialHash::new(18, 64).expect("valid power-of-2 spatial hash");
    assert_eq!(hash.bucket_count(), 64);
    assert_eq!(hash.bucket_mask(), 63);
    assert_eq!(hash.cell_shift(), 18);

    // Oversized AABB routes to large_entries instead of flooding buckets.
    hash.insert(
        PoolHandle {
            index: 0,
            generation: 1,
        },
        Aabb::from_min_max(
            FxVec3::from_ints(-1000, -1000, -1000),
            FxVec3::from_ints(1000, 1000, 1000),
        ),
        SurfaceTag::Ice,
    );
    assert_eq!(hash.large_entry_count(), 1);
}

#[test]
fn tier1_raycast_sweep_overlap_match_brute_force_oracle_100_percent() {
    let mut rng = 0x5048_5953_3032_0001u64;

    // Build 80 diverse static triangles (ground planes, tilted slopes, walls, slivers).
    let mut tris = Vec::new();
    for i in 0..80usize {
        let base = rand_vec3(&mut rng, 40);
        let e1 = rand_vec3(&mut rng, 8);
        let e2 = rand_vec3(&mut rng, 8);
        let surface = SurfaceTag::ALL[i % SurfaceTag::ALL.len()];
        tris.push(Triangle::new(base, base + e1, base + e2, surface));
    }
    let bvh = StaticBvh::build(&tris).expect("valid static BVH");

    // Populate 60 dynamic AABBs in SpatialHash (including a couple of oversized ones).
    let mut hash = SpatialHash::new(18, 64).expect("valid spatial hash");
    for i in 0..60u32 {
        let center = rand_vec3(&mut rng, 40);
        let he = if i % 25 == 0 {
            FxVec3::from_ints(30, 30, 30) // triggers large_entries
        } else {
            FxVec3::new(
                Fixed::from_bits(
                    i32::try_from((splitmix64(&mut rng) % (4 * 65_536)) + 8_192).unwrap(),
                ),
                Fixed::from_bits(
                    i32::try_from((splitmix64(&mut rng) % (4 * 65_536)) + 8_192).unwrap(),
                ),
                Fixed::from_bits(
                    i32::try_from((splitmix64(&mut rng) % (4 * 65_536)) + 8_192).unwrap(),
                ),
            )
        };
        let handle = PoolHandle {
            index: i,
            generation: (i % 5) + 1,
        };
        let surface = SurfaceTag::ALL[(i as usize) % SurfaceTag::ALL.len()];
        hash.insert(handle, Aabb::from_center_half_extents(center, he), surface);
    }

    let query = DualBroadphase::new(&bvh, &hash);
    let mut ray_hits = Vec::new();
    let mut sweep_hits = Vec::new();
    let mut ov_hits = Vec::new();
    let mut total_ray_hits = 0usize;
    let mut total_sweep_hits = 0usize;
    let mut total_overlap_hits = 0usize;

    for _ in 0..150 {
        let origin = rand_vec3(&mut rng, 45);
        let delta = rand_vec3(&mut rng, 35);

        // Raycast
        let expected_ray = oracle_raycast_all(&bvh, &hash, origin, delta);
        query.raycast_all(origin, delta, &mut ray_hits);
        assert_eq!(ray_hits, expected_ray, "raycast_all diverged from oracle");
        assert_eq!(
            query.raycast(origin, delta),
            expected_ray.first().copied(),
            "raycast first-hit diverged from oracle"
        );
        total_ray_hits += ray_hits.len();

        // Sweep
        let radius = Fixed::from_bits(i32::try_from(splitmix64(&mut rng) % (3 * 65_536)).unwrap());
        let sphere = Sphere::new(origin, radius);
        let expected_sweep = oracle_sweep_all(&bvh, &hash, sphere, delta);
        query.sweep_all(sphere, delta, &mut sweep_hits);
        assert_eq!(sweep_hits, expected_sweep, "sweep_all diverged from oracle");
        assert_eq!(
            query.sweep(sphere, delta),
            expected_sweep.first().copied(),
            "sweep first-hit diverged from oracle"
        );
        total_sweep_hits += sweep_hits.len();

        // Overlap AABB
        let he = FxVec3::from_ints(5, 5, 5);
        let qaabb = Aabb::from_center_half_extents(origin, he);
        let expected_aabb = oracle_overlap_aabb(&bvh, &hash, qaabb);
        query.overlap_aabb(qaabb, &mut ov_hits);
        assert_eq!(ov_hits, expected_aabb, "overlap_aabb diverged from oracle");
        total_overlap_hits += ov_hits.len();

        // Overlap Sphere
        let expected_sph = oracle_overlap_sphere(&bvh, &hash, sphere);
        query.overlap_sphere(sphere, &mut ov_hits);
        assert_eq!(ov_hits, expected_sph, "overlap_sphere diverged from oracle");
        total_overlap_hits += ov_hits.len();

        // Overlap Capsule
        let cap = Capsule::new(origin, origin + FxVec3::from_ints(0, 3, 0), radius);
        let expected_cap = oracle_overlap_capsule(&bvh, &hash, cap);
        query.overlap_capsule(cap, &mut ov_hits);
        assert_eq!(
            ov_hits, expected_cap,
            "overlap_capsule diverged from oracle"
        );
        total_overlap_hits += ov_hits.len();
    }

    assert!(total_ray_hits > 20, "expected non-trivial raycast hits");
    assert!(total_sweep_hits > 50, "expected non-trivial sweep hits");
    assert!(
        total_overlap_hits > 100,
        "expected non-trivial overlap hits"
    );
}

// ---------------------------------------------------------------------------
// Tier 2: Integration Tests (RNDR-01 .lpak SIM + CORE-03 World Pool)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
struct TestDynamicBody {
    center_bits: [i32; 3],
    half_extents_bits: [i32; 3],
    surface_tag: u8,
    _pad: [u8; 3],
}

impl_pool_pod!(TestDynamicBody);

impl TestDynamicBody {
    fn new(center: FxVec3, half_extents: FxVec3, surface: SurfaceTag) -> Self {
        Self {
            center_bits: [center.x.to_bits(), center.y.to_bits(), center.z.to_bits()],
            half_extents_bits: [
                half_extents.x.to_bits(),
                half_extents.y.to_bits(),
                half_extents.z.to_bits(),
            ],
            surface_tag: surface.to_u8(),
            _pad: [0; 3],
        }
    }

    fn aabb(&self) -> Aabb {
        let c = FxVec3::new(
            Fixed::from_bits(self.center_bits[0]),
            Fixed::from_bits(self.center_bits[1]),
            Fixed::from_bits(self.center_bits[2]),
        );
        let he = FxVec3::new(
            Fixed::from_bits(self.half_extents_bits[0]),
            Fixed::from_bits(self.half_extents_bits[1]),
            Fixed::from_bits(self.half_extents_bits[2]),
        );
        Aabb::from_center_half_extents(c, he)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct Phys02IntegrationWorld {
    header: SimHeader,
    bodies: Pool<TestDynamicBody, 16>,
}

impl World for Phys02IntegrationWorld {
    type Input = ();

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, _input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.saturating_add(1);
    }
}

#[test]
fn tier2_integrates_with_lpak_sim_geometry_and_core03_world_pools() {
    // 1. Bake a real RNDR-01 .lpak SIM section with ground + ramp triangles.
    let raw_tris = vec![
        Triangle::new(
            FxVec3::from_ints(-20, 0, -20),
            FxVec3::from_ints(20, 0, -20),
            FxVec3::from_ints(-20, 0, 20),
            SurfaceTag::Ground,
        ),
        Triangle::new(
            FxVec3::from_ints(20, 0, -20),
            FxVec3::from_ints(20, 0, 20),
            FxVec3::from_ints(-20, 0, 20),
            SurfaceTag::Ground,
        ),
        Triangle::new(
            FxVec3::from_ints(4, 0, -4),
            FxVec3::from_ints(12, 4, -4),
            FxVec3::from_ints(4, 0, 4),
            SurfaceTag::Rock,
        ),
        Triangle::new(
            FxVec3::from_ints(12, 4, -4),
            FxVec3::from_ints(12, 4, 4),
            FxVec3::from_ints(4, 0, 4),
            SurfaceTag::Rock,
        ),
        Triangle::new(
            FxVec3::from_ints(-12, 0, -2),
            FxVec3::from_ints(-8, 3, -2),
            FxVec3::from_ints(-12, 0, 2),
            SurfaceTag::Wood,
        ),
    ];

    let mut lpak_tris: Vec<SimColliderTri> = raw_tris
        .iter()
        .copied()
        .map(SimColliderTri::from_sim_triangle)
        .collect();
    let lpak_nodes = build_static_bvh(&mut lpak_tris);
    let sim_bytes = encode_sim_section(0xC0DE_1234, &lpak_tris, &lpak_nodes, &[], "")
        .expect("encode SIM section");
    let (archive_bytes, _header) = encode_lpak(
        PackKind::Core,
        &[SectionPayload {
            tag: SectionTag::Sim,
            compression: Compression::Lz4,
            raw_bytes: &sim_bytes,
        }],
    )
    .expect("encode core.lpak");

    // 2. Decode .lpak SIM section and load directly into StaticBvh::from_baked (zero rebuild).
    let archive = LpakArchive::parse(&archive_bytes).expect("parse core.lpak");
    let decoded_sim = archive.decode_sim().expect("decode SIM section");
    let sim_tris: Vec<Triangle> = decoded_sim
        .colliders
        .iter()
        .map(|c| c.to_sim_triangle().expect("valid collider tri"))
        .collect();
    let sim_nodes: Vec<BvhNode> = decoded_sim
        .bvh_nodes
        .iter()
        .map(|n| BvhNode {
            min: n.min,
            max: n.max,
            left_or_first: n.left_or_first,
            count: n.count,
        })
        .collect();
    let baked_bvh = StaticBvh::from_baked(sim_tris, sim_nodes).expect("load baked .lpak BVH");

    // Verify StaticBvh::build produces the exact same nodes & triangles as RNDR-01's baker.
    let rebuilt_bvh = StaticBvh::build(&raw_tris).expect("build StaticBvh");
    assert_eq!(baked_bvh, rebuilt_bvh);

    // 3. Populate a CORE-03 POD World with Pool<TestDynamicBody, 16> (exercising alloc/free/reuse).
    let mut world = Phys02IntegrationWorld::zeroed();
    assert!(world.header_is_at_offset_zero());
    let h_crate = world
        .bodies
        .alloc(TestDynamicBody::new(
            FxVec3::from_ints(0, 2, 0),
            FxVec3::from_ints(1, 1, 1),
            SurfaceTag::Wood,
        ))
        .expect("alloc crate");
    let h_temp = world
        .bodies
        .alloc(TestDynamicBody::new(
            FxVec3::from_ints(10, 1, 0),
            FxVec3::from_ints(1, 1, 1),
            SurfaceTag::Sand,
        ))
        .expect("alloc temp");
    world.bodies.free(h_temp).expect("free temp");
    let h_boulder = world
        .bodies
        .alloc(TestDynamicBody::new(
            FxVec3::from_ints(0, 5, 0),
            FxVec3::from_ints(1, 1, 1),
            SurfaceTag::Rock,
        ))
        .expect("reuse slot");
    assert_eq!(h_boulder.index, h_temp.index);
    assert_eq!(h_boulder.generation, 2);

    // 4. Rebuild SpatialHash from Pool and query via DualBroadphase.
    let mut hash = SpatialHash::with_defaults();
    hash.rebuild_from_pool(&world.bodies, |b| {
        SurfaceTag::from_u8(b.surface_tag).map(|s| (b.aabb(), s))
    });
    assert_eq!(hash.len(), 2);

    let broadphase = DualBroadphase::new(&baked_bvh, &hash);

    // Downward ray from y=10 hits boulder (y=6), then crate (y=3), then static ground (y=0).
    let mut ray_hits = Vec::new();
    broadphase.raycast_all(
        FxVec3::from_ints(0, 10, 0),
        FxVec3::from_ints(0, -12, 0),
        &mut ray_hits,
    );
    assert!(ray_hits.len() >= 3);
    assert_eq!(ray_hits[0].collider, ColliderId::Dynamic(h_boulder));
    assert_eq!(ray_hits[0].surface, SurfaceTag::Rock);
    assert_eq!(ray_hits[1].collider, ColliderId::Dynamic(h_crate));
    assert_eq!(ray_hits[1].surface, SurfaceTag::Wood);
    assert!(matches!(ray_hits[2].collider, ColliderId::StaticTri(_)));
    assert_eq!(ray_hits[2].surface, SurfaceTag::Ground);

    // Swept sphere onto the rock ramp hits the static ramp triangle.
    let ramp_hit = broadphase
        .sweep(
            Sphere::new(FxVec3::from_ints(8, 6, 0), Fixed::HALF),
            FxVec3::from_ints(0, -8, 0),
        )
        .expect("sweep hits static ramp");
    assert!(matches!(ramp_hit.collider, ColliderId::StaticTri(_)));
    assert_eq!(ramp_hit.surface, SurfaceTag::Rock);

    // Snapshot/restore World and confirm identical query results.
    let snap = world.snapshot();
    world.step(&());
    world.restore(&snap);
    hash.rebuild_from_pool(&world.bodies, |b| {
        SurfaceTag::from_u8(b.surface_tag).map(|s| (b.aabb(), s))
    });
    let mut ray_hits_after = Vec::new();
    DualBroadphase::new(&baked_bvh, &hash).raycast_all(
        FxVec3::from_ints(0, 10, 0),
        FxVec3::from_ints(0, -12, 0),
        &mut ray_hits_after,
    );
    assert_eq!(ray_hits, ray_hits_after);
}

// ---------------------------------------------------------------------------
// Tier 3: Shuffled Entity & Triangle Insertion Order Invariance
// ---------------------------------------------------------------------------

#[test]
fn tier3_shuffled_insertion_order_produces_bit_identical_hit_lists() {
    // Coincident static triangles + coincident dynamic AABBs force exact TOI ties.
    let base_tris = vec![
        Triangle::new(
            FxVec3::from_ints(-4, 0, -4),
            FxVec3::from_ints(4, 0, -4),
            FxVec3::from_ints(-4, 0, 4),
            SurfaceTag::Ground,
        ),
        Triangle::new(
            FxVec3::from_ints(-4, 0, -4),
            FxVec3::from_ints(4, 0, -4),
            FxVec3::from_ints(4, 0, 4),
            SurfaceTag::Rock,
        ),
        Triangle::new(
            FxVec3::from_ints(-4, 2, -4),
            FxVec3::from_ints(4, 2, -4),
            FxVec3::from_ints(0, 2, 4),
            SurfaceTag::Sand,
        ),
        Triangle::new(
            FxVec3::from_ints(-4, 2, -4),
            FxVec3::from_ints(4, 2, -4),
            FxVec3::from_ints(0, 2, 4),
            SurfaceTag::Ice,
        ),
    ];

    let base_entities: Vec<(PoolHandle, Aabb, SurfaceTag)> = (0..16u32)
        .map(|i| {
            // Multiple bodies share exact top plane y = 2 to force exact TOI ties with static & dynamic.
            let aabb = Aabb::from_min_max(FxVec3::from_ints(-2, 0, -2), FxVec3::from_ints(2, 2, 2));
            (
                PoolHandle {
                    index: i,
                    generation: (i % 3) + 1,
                },
                aabb,
                SurfaceTag::ALL[(i as usize) % SurfaceTag::ALL.len()],
            )
        })
        .collect();

    let ref_bvh = StaticBvh::build(&base_tris).unwrap();
    let mut ref_hash = SpatialHash::new(18, 32).unwrap();
    for &(h, aabb, surf) in &base_entities {
        ref_hash.insert(h, aabb, surf);
    }
    let ref_bp = DualBroadphase::new(&ref_bvh, &ref_hash);

    let mut ref_ray = Vec::new();
    let mut ref_sweep = Vec::new();
    let mut ref_ov = Vec::new();
    ref_bp.raycast_all(
        FxVec3::from_ints(0, 6, 0),
        FxVec3::from_ints(0, -10, 0),
        &mut ref_ray,
    );
    ref_bp.sweep_all(
        Sphere::new(FxVec3::from_ints(0, 6, 0), Fixed::HALF),
        FxVec3::from_ints(0, -10, 0),
        &mut ref_sweep,
    );
    ref_bp.overlap_aabb(
        Aabb::from_min_max(FxVec3::from_ints(-3, -1, -3), FxVec3::from_ints(3, 3, 3)),
        &mut ref_ov,
    );
    assert!(ref_ray.len() >= 18);
    assert!(ref_sweep.len() >= 18);
    assert!(ref_ov.len() >= 20);

    // Shuffle both static triangles and dynamic entities across 12 permutations.
    let mut rng = 0x5348_5546_464c_4501u64;
    for _ in 0..12 {
        let mut tris = base_tris.clone();
        for i in (1..tris.len()).rev() {
            let j = usize::try_from(splitmix64(&mut rng) % u64::try_from(i + 1).unwrap()).unwrap();
            tris.swap(i, j);
        }
        let mut ents = base_entities.clone();
        for i in (1..ents.len()).rev() {
            let j = usize::try_from(splitmix64(&mut rng) % u64::try_from(i + 1).unwrap()).unwrap();
            ents.swap(i, j);
        }

        let bvh = StaticBvh::build(&tris).unwrap();
        let mut hash = SpatialHash::new(18, 32).unwrap();
        for &(h, aabb, surf) in &ents {
            hash.insert(h, aabb, surf);
        }
        let bp = DualBroadphase::new(&bvh, &hash);

        let mut ray = Vec::new();
        let mut sweep = Vec::new();
        let mut ov = Vec::new();
        bp.raycast_all(
            FxVec3::from_ints(0, 6, 0),
            FxVec3::from_ints(0, -10, 0),
            &mut ray,
        );
        bp.sweep_all(
            Sphere::new(FxVec3::from_ints(0, 6, 0), Fixed::HALF),
            FxVec3::from_ints(0, -10, 0),
            &mut sweep,
        );
        bp.overlap_aabb(
            Aabb::from_min_max(FxVec3::from_ints(-3, -1, -3), FxVec3::from_ints(3, 3, 3)),
            &mut ov,
        );

        assert_eq!(ray, ref_ray);
        assert_eq!(sweep, ref_sweep);
        assert_eq!(ov, ref_ov);
    }
}

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing (Dense Clusters, Boundary Rays, Cell Wrap-Around)
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_dense_clusters_boundary_rays_and_cell_wraparound() {
    let mut rng = 0x4655_5a5a_3032_cafeu64;

    // 1. Dense overlapping cluster: 120 static tris + 120 dynamic bodies packed into [-2, 2]^3.
    let mut dense_tris = Vec::with_capacity(120);
    for i in 0..120usize {
        let a = rand_vec3(&mut rng, 2);
        let b = rand_vec3(&mut rng, 2);
        let c = rand_vec3(&mut rng, 2);
        dense_tris.push(Triangle::new(
            a,
            b,
            c,
            SurfaceTag::ALL[i % SurfaceTag::ALL.len()],
        ));
    }
    let dense_bvh = StaticBvh::build(&dense_tris).unwrap();

    // Small bucket_count (16) and fine cell_shift (14 = 0.25 units) forces aggressive hash collisions
    // and cell wrap-around across all 16 buckets.
    let mut wrap_hash = SpatialHash::new(14, 16).unwrap();
    for i in 0..120u32 {
        let aabb = if i % 20 == 0 {
            // Extreme wrap-around coordinates near Fixed::MIN / Fixed::MAX.
            Aabb::from_min_max(
                FxVec3::from_ints(-30_000, -30_000, -30_000),
                FxVec3::from_ints(30_000, 30_000, 30_000),
            )
        } else if i % 10 == 0 {
            // Large negative/positive coordinates around +-16384.
            let sign = if i % 20 == 10 { 16_000 } else { -16_000 };
            Aabb::from_center_half_extents(
                FxVec3::from_ints(sign, sign, sign),
                FxVec3::from_ints(2, 2, 2),
            )
        } else {
            Aabb::from_center_half_extents(rand_vec3(&mut rng, 2), FxVec3::from_ints(1, 1, 1))
        };
        wrap_hash.insert(
            PoolHandle {
                index: i,
                generation: 1,
            },
            aabb,
            SurfaceTag::ALL[(i as usize) % SurfaceTag::ALL.len()],
        );
    }

    let bp = DualBroadphase::new(&dense_bvh, &wrap_hash);
    let mut ray_hits = Vec::new();
    let mut sweep_hits = Vec::new();
    let mut ov_hits = Vec::new();

    // Axis-aligned boundary rays (exact cell boundaries, zero deltas, extreme deltas).
    let boundary_rays = [
        (FxVec3::from_ints(-4, 0, 0), FxVec3::from_ints(8, 0, 0)),
        (FxVec3::from_ints(0, -4, 0), FxVec3::from_ints(0, 8, 0)),
        (FxVec3::from_ints(0, 0, -4), FxVec3::from_ints(0, 0, 8)),
        (FxVec3::from_ints(0, 0, 0), FxVec3::ZERO),
        (
            FxVec3::from_ints(-16_384, -16_384, -16_384),
            FxVec3::from_ints(32_767, 32_767, 32_767),
        ),
        (
            FxVec3::new(Fixed::MIN, Fixed::ZERO, Fixed::ZERO),
            FxVec3::new(Fixed::MAX, Fixed::ZERO, Fixed::ZERO),
        ),
    ];

    for (origin, delta) in boundary_rays {
        let exp_ray = oracle_raycast_all(&dense_bvh, &wrap_hash, origin, delta);
        bp.raycast_all(origin, delta, &mut ray_hits);
        assert_eq!(ray_hits, exp_ray);
        assert!(
            ray_hits
                .windows(2)
                .all(|w| w[0].canonical_cmp(&w[1]).is_le())
        );

        let sphere = Sphere::new(origin, Fixed::HALF);
        let exp_sweep = oracle_sweep_all(&dense_bvh, &wrap_hash, sphere, delta);
        bp.sweep_all(sphere, delta, &mut sweep_hits);
        assert_eq!(sweep_hits, exp_sweep);
        assert!(
            sweep_hits
                .windows(2)
                .all(|w| w[0].canonical_cmp(&w[1]).is_le())
        );
    }

    // 250 randomized adversarial queries verifying oracle equivalence, zero duplicates, and canonical order.
    for _ in 0..250 {
        let origin = rand_vec3(&mut rng, 4);
        let delta = rand_vec3(&mut rng, 6);

        let exp_ray = oracle_raycast_all(&dense_bvh, &wrap_hash, origin, delta);
        bp.raycast_all(origin, delta, &mut ray_hits);
        assert_eq!(ray_hits, exp_ray);
        // Zero duplicate colliders in raycast_all.
        for i in 1..ray_hits.len() {
            assert_ne!(ray_hits[i - 1].collider, ray_hits[i].collider);
        }

        let qaabb = Aabb::from_center_half_extents(origin, FxVec3::from_ints(2, 2, 2));
        let exp_ov = oracle_overlap_aabb(&dense_bvh, &wrap_hash, qaabb);
        bp.overlap_aabb(qaabb, &mut ov_hits);
        assert_eq!(ov_hits, exp_ov);
        for i in 1..ov_hits.len() {
            assert!(ov_hits[i - 1].collider < ov_hits[i].collider);
        }
    }
}
