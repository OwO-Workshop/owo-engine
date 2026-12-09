// Shared deterministic corpus for Tier 3 native vs wasm32 parity of PHYS-02 Dual Broadphase.
// Included by both `tests/broadphase_parity.rs` (native) and the standalone `wasm32-unknown-unknown`
// cdylib probe. Verifies shuffled entity insertion order invariance and hashes all query outputs.

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn fnv1a_mix_u64(hash: &mut u64, val: u64) {
    for b in val.to_le_bytes() {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn fnv1a_mix_i32(hash: &mut u64, val: i32) {
    fnv1a_mix_u64(hash, u64::from(val.cast_unsigned()));
}

fn rand_fixed_range(state: &mut u64, max_int: i32) -> Fixed {
    let raw = splitmix64(state);
    let span = (i64::from(max_int) << 17).max(1).cast_unsigned();
    let offset = (raw % span).cast_signed() - (i64::from(max_int) << 16);
    let clamped = offset.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    Fixed::from_bits(i32::try_from(clamped).unwrap_or(0))
}

fn rand_vec3(state: &mut u64, max_int: i32) -> FxVec3 {
    FxVec3::new(
        rand_fixed_range(state, max_int),
        rand_fixed_range(state, max_int),
        rand_fixed_range(state, max_int),
    )
}

fn mix_collider(hash: &mut u64, id: ColliderId) {
    match id {
        ColliderId::StaticTri(tri) => {
            fnv1a_mix_u64(hash, 1);
            fnv1a_mix_u64(hash, u64::from(tri));
        }
        ColliderId::Dynamic(handle) => {
            fnv1a_mix_u64(hash, 2);
            fnv1a_mix_u64(hash, u64::from(handle.index));
            fnv1a_mix_u64(hash, u64::from(handle.generation));
        }
    }
}

fn mix_query_hit(hash: &mut u64, hit: &QueryHit) {
    mix_collider(hash, hit.collider);
    fnv1a_mix_i32(hash, hit.toi.to_bits());
    fnv1a_mix_i32(hash, hit.point.x.to_bits());
    fnv1a_mix_i32(hash, hit.point.y.to_bits());
    fnv1a_mix_i32(hash, hit.point.z.to_bits());
    fnv1a_mix_i32(hash, hit.normal.x().to_bits());
    fnv1a_mix_i32(hash, hit.normal.y().to_bits());
    fnv1a_mix_i32(hash, hit.normal.z().to_bits());
    fnv1a_mix_i32(hash, hit.penetration.to_bits());
    fnv1a_mix_u64(hash, u64::from(hit.surface.to_u8()));
    fnv1a_mix_u64(hash, hit.feature as u64);
}

fn hash_scene_queries(bvh: &StaticBvh, sp_hash: &SpatialHash) -> u64 {
    let bp = DualBroadphase::new(bvh, sp_hash);
    let mut rng = 0x5048_5953_3032_9999u64;
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut ray_hits = Vec::new();
    let mut sweep_hits = Vec::new();
    let mut ov_hits = Vec::new();

    for _ in 0..200 {
        let origin = rand_vec3(&mut rng, 36);
        let delta = rand_vec3(&mut rng, 28);

        bp.raycast_all(origin, delta, &mut ray_hits);
        fnv1a_mix_u64(&mut h, ray_hits.len() as u64);
        for hit in &ray_hits {
            mix_query_hit(&mut h, hit);
        }

        let radius = Fixed::from_bits(
            i32::try_from((splitmix64(&mut rng) % (2 * 65_536)) + 4_096).unwrap_or(4_096),
        );
        let sphere = Sphere::new(origin, radius);
        bp.sweep_all(sphere, delta, &mut sweep_hits);
        fnv1a_mix_u64(&mut h, sweep_hits.len() as u64);
        for hit in &sweep_hits {
            mix_query_hit(&mut h, hit);
        }

        let qaabb = Aabb::from_center_half_extents(origin, FxVec3::from_ints(4, 4, 4));
        bp.overlap_aabb(qaabb, &mut ov_hits);
        fnv1a_mix_u64(&mut h, ov_hits.len() as u64);
        for ov in &ov_hits {
            mix_collider(&mut h, ov.collider);
            fnv1a_mix_u64(&mut h, u64::from(ov.surface.to_u8()));
        }

        bp.overlap_sphere(sphere, &mut ov_hits);
        fnv1a_mix_u64(&mut h, ov_hits.len() as u64);
        for ov in &ov_hits {
            mix_collider(&mut h, ov.collider);
        }

        let cap = Capsule::new(origin, origin + FxVec3::from_ints(0, 2, 0), radius);
        bp.overlap_capsule(cap, &mut ov_hits);
        fnv1a_mix_u64(&mut h, ov_hits.len() as u64);
        for ov in &ov_hits {
            mix_collider(&mut h, ov.collider);
        }
    }

    h
}

pub fn run_phys02_parity_corpus() -> u64 {
    let mut rng = 0x5048_5953_3032_5f32u64; // "PHYS02_2"

    let mut tris = Vec::new();
    for i in 0..64usize {
        let base = rand_vec3(&mut rng, 32);
        let e1 = rand_vec3(&mut rng, 8);
        let e2 = rand_vec3(&mut rng, 8);
        tris.push(Triangle::new(
            base,
            base + e1,
            base + e2,
            SurfaceTag::ALL[i % SurfaceTag::ALL.len()],
        ));
    }

    let mut entities = Vec::new();
    for i in 0..48u32 {
        let center = rand_vec3(&mut rng, 32);
        let he = FxVec3::from_ints(2, 2, 2);
        entities.push((
            PoolHandle {
                index: i,
                generation: (i % 4) + 1,
            },
            Aabb::from_center_half_extents(center, he),
            SurfaceTag::ALL[(i as usize) % SurfaceTag::ALL.len()],
        ));
    }

    // Order A: forward insertion.
    let bvh_a = StaticBvh::build(&tris).unwrap();
    let mut hash_a = SpatialHash::new(18, 64).unwrap();
    for &(handle, aabb, surf) in &entities {
        hash_a.insert(handle, aabb, surf);
    }
    let digest_a = hash_scene_queries(&bvh_a, &hash_a);

    // Order B: shuffled triangles + shuffled entity insertion.
    for i in (1..tris.len()).rev() {
        let j = usize::try_from(splitmix64(&mut rng) % ((i as u64) + 1)).unwrap_or(0);
        tris.swap(i, j);
    }
    for i in (1..entities.len()).rev() {
        let j = usize::try_from(splitmix64(&mut rng) % ((i as u64) + 1)).unwrap_or(0);
        entities.swap(i, j);
    }
    let bvh_b = StaticBvh::build(&tris).unwrap();
    let mut hash_b = SpatialHash::new(18, 64).unwrap();
    for &(handle, aabb, surf) in &entities {
        hash_b.insert(handle, aabb, surf);
    }
    let digest_b = hash_scene_queries(&bvh_b, &hash_b);

    // Return 0 sentinel if shuffled insertion order ever diverges.
    if digest_a != digest_b {
        return 0;
    }
    digest_a
}
