// Shared deterministic 10,000-trajectory swept-sphere corpus for Tier 3 native vs wasm32 parity.
// Included by both `tests/collision_parity.rs` (native) and the standalone `wasm32-unknown-unknown`
// cdylib probe. Uses only `owo_engine_math` and `owo_engine_sim` types (zero `std`).

const PARITY_TRAJECTORY_COUNT: u32 = 10_000;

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
    let span = (i64::from(max_int) << 17).max(1) as u64;
    let offset = (raw % span) as i64 - (i64::from(max_int) << 16);
    Fixed::from_bits(offset.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
}

fn rand_vec3(state: &mut u64, max_int: i32) -> FxVec3 {
    FxVec3::new(
        rand_fixed_range(state, max_int),
        rand_fixed_range(state, max_int),
        rand_fixed_range(state, max_int),
    )
}

pub fn run_phys01_parity_corpus() -> u64 {
    let mut rng: u64 = 0x5048_5953_3031_5f31; // "PHYS01_1"
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut hit_count: u64 = 0;

    for i in 0..PARITY_TRAJECTORY_COUNT {
        let surface = SurfaceTag::ALL[(i as usize) % SurfaceTag::ALL.len()];

        // Mix normal-scale trajectories, large-coordinate trajectories, zero-radius sweeps,
        // and degenerate/sliver triangles across the 10k corpus.
        let (tri, sphere, delta) = match i % 10 {
            0 => {
                // Guaranteed face hit on a tilted triangle
                let base = rand_vec3(&mut rng, 128);
                let a = base;
                let b = base + FxVec3::from_ints(4, 0, 0);
                let c = base + FxVec3::from_ints(0, 0, 4);
                let center = base + FxVec3::new(Fixed::ONE, Fixed::from_int(3), Fixed::ONE);
                let radius = Fixed::from_ratio(1, 2).unwrap_or(Fixed::HALF);
                let delta = FxVec3::from_ints(0, -6, 0);
                (Triangle::new(a, b, c, surface), Sphere::new(center, radius), delta)
            }
            1 => {
                // Edge / vertex approach
                let a = rand_vec3(&mut rng, 64);
                let b = a + rand_vec3(&mut rng, 8);
                let c = a + rand_vec3(&mut rng, 8);
                let center = a + FxVec3::new(Fixed::from_int(2), Fixed::from_int(2), Fixed::ZERO);
                let radius = Fixed::from_bits(((splitmix64(&mut rng) % 65_536) + 1) as i32);
                let delta = (b - center) + FxVec3::new(Fixed::ZERO, Fixed::NEG_ONE, Fixed::ZERO);
                (Triangle::new(a, b, c, surface), Sphere::new(center, radius), delta)
            }
            2 => {
                // Zero-radius ray/segment sweep
                let a = rand_vec3(&mut rng, 64);
                let b = a + FxVec3::from_ints(5, 1, 0);
                let c = a + FxVec3::from_ints(0, 1, 5);
                let center = a + FxVec3::from_ints(1, 4, 1);
                let delta = FxVec3::from_ints(0, -8, 0);
                (Triangle::new(a, b, c, surface), Sphere::new(center, Fixed::ZERO), delta)
            }
            3 => {
                // Large coordinates near bake-time gate (|coord| <= 16384)
                let base = rand_vec3(&mut rng, 15_000);
                let a = base;
                let b = base + FxVec3::from_ints(20, 0, 0);
                let c = base + FxVec3::from_ints(0, 2, 20);
                let center = base + FxVec3::from_ints(5, 10, 5);
                let radius = Fixed::from_int(2);
                let delta = FxVec3::from_ints(0, -20, 0);
                (Triangle::new(a, b, c, surface), Sphere::new(center, radius), delta)
            }
            _ => {
                // General random trajectories
                let a = rand_vec3(&mut rng, 32);
                let b = a + rand_vec3(&mut rng, 16);
                let c = a + rand_vec3(&mut rng, 16);
                let center = a + rand_vec3(&mut rng, 16);
                let radius = Fixed::from_bits((splitmix64(&mut rng) % (4 * 65_536)) as i32);
                let delta = rand_vec3(&mut rng, 24);
                (Triangle::new(a, b, c, surface), Sphere::new(center, radius), delta)
            }
        };

        if let Some(hit) = sweep_sphere_triangle(sphere, delta, tri) {
            hit_count += 1;
            fnv1a_mix_u64(&mut hash, 1);
            fnv1a_mix_i32(&mut hash, hit.toi.to_bits());
            fnv1a_mix_i32(&mut hash, hit.point.x.to_bits());
            fnv1a_mix_i32(&mut hash, hit.point.y.to_bits());
            fnv1a_mix_i32(&mut hash, hit.point.z.to_bits());
            fnv1a_mix_i32(&mut hash, hit.normal.x().to_bits());
            fnv1a_mix_i32(&mut hash, hit.normal.y().to_bits());
            fnv1a_mix_i32(&mut hash, hit.normal.z().to_bits());
            fnv1a_mix_i32(&mut hash, hit.penetration.to_bits());
            fnv1a_mix_u64(&mut hash, u64::from(hit.surface.to_u8()));
            fnv1a_mix_u64(&mut hash, hit.feature as u64);
        } else {
            fnv1a_mix_u64(&mut hash, 0);
        }
    }

    fnv1a_mix_u64(&mut hash, hit_count);
    hash
}
