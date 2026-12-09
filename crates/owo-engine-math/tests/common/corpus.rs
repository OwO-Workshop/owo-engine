const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

fn fnv_mix_u64(mut h: u64, v: u64) -> u64 {
    for b in v.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

fn run_scalar_corpus() -> u64 {
    let mut h = FNV_OFFSET;

    let f_vals: [i32; 10] = [
        i32::MIN,
        i32::MIN + 1,
        -(1 << 16),
        -1,
        0,
        1,
        1 << 15,
        1 << 16,
        i32::MAX - 1,
        i32::MAX,
    ];
    for &a_bits in &f_vals {
        let a = Fixed::from_bits(a_bits);
        h = fnv_mix_u64(h, a.saturating_neg().to_bits() as u64);
        h = fnv_mix_u64(h, a.saturating_abs().to_bits() as u64);
        h = fnv_mix_u64(h, a.wrapping_neg().to_bits() as u64);
        h = fnv_mix_u64(h, a.to_int_floor() as u64);
        h = fnv_mix_u64(h, a.to_int_trunc() as u64);
        h = fnv_mix_u64(h, a.to_int_round() as u64);
        h = fnv_mix_u64(h, a.fract().to_bits() as u64);
        h = fnv_mix_u64(h, a.signum().to_bits() as u64);
        for &b_bits in &f_vals {
            let b = Fixed::from_bits(b_bits);
            h = fnv_mix_u64(h, a.saturating_add(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_sub(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_mul(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_div(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.wrapping_add(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.wrapping_sub(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.wrapping_mul(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_mul_add(b, Fixed::HALF).to_bits() as u64);
            h = fnv_mix_u64(h, a.lerp(b, UnitFixed::HALF).to_bits() as u64);
            h = fnv_mix_u64(
                h,
                Fixed::saturating_from_ratio(a_bits, b_bits).to_bits() as u64,
            );
        }
    }

    let w_vals: [i64; 8] = [
        i64::MIN,
        i64::MIN + 1,
        -(1i64 << 40),
        -1,
        0,
        1,
        1i64 << 40,
        i64::MAX,
    ];
    for &a_bits in &w_vals {
        let a = WorldCoord::from_bits(a_bits);
        h = fnv_mix_u64(h, a.saturating_neg().to_bits() as u64);
        h = fnv_mix_u64(h, a.saturating_abs().to_bits() as u64);
        h = fnv_mix_u64(h, a.to_int_floor() as u64);
        h = fnv_mix_u64(h, a.to_int_trunc() as u64);
        h = fnv_mix_u64(h, a.to_fixed_saturating().to_bits() as u64);
        for &b_bits in &w_vals {
            let b = WorldCoord::from_bits(b_bits);
            h = fnv_mix_u64(h, a.saturating_add(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_sub(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.wrapping_add(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.wrapping_sub(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.rebase_to_fixed(b).to_bits() as u64);
        }
    }

    let u_vals: [i32; 8] = [
        i32::MIN,
        -(1 << 30),
        -(1 << 29),
        -1,
        0,
        1,
        1 << 30,
        i32::MAX,
    ];
    for &a_bits in &u_vals {
        let a = UnitFixed::from_bits(a_bits);
        h = fnv_mix_u64(h, a.clamp_unit().to_bits() as u64);
        h = fnv_mix_u64(h, a.to_fixed().to_bits() as u64);
        for &b_bits in &u_vals {
            let b = UnitFixed::from_bits(b_bits);
            h = fnv_mix_u64(h, a.saturating_add(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_sub(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_mul(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.saturating_div(b).to_bits() as u64);
            h = fnv_mix_u64(h, a.wrapping_mul(b).to_bits() as u64);
            h = fnv_mix_u64(
                h,
                a.saturating_mul_fixed(Fixed::from_bits(b_bits)).to_bits() as u64,
            );
        }
    }

    let ang_vals: [u32; 8] = [
        0,
        1,
        0x2000_0000,
        0x4000_0000,
        0x7FFF_FFFF,
        0x8000_0000,
        0xC000_0000,
        u32::MAX,
    ];
    for &a_bits in &ang_vals {
        let a = Angle::from_bits(a_bits);
        h = fnv_mix_u64(h, u64::from(a.octant()));
        h = fnv_mix_u64(h, u64::from(a.quadrant()));
        h = fnv_mix_u64(h, a.to_degrees_fixed().to_bits() as u64);
        h = fnv_mix_u64(
            h,
            Angle::from_degrees_fixed(a.to_degrees_fixed()).to_bits() as u64,
        );
        h = fnv_mix_u64(h, a.wrapping_neg().to_bits() as u64);
        for &b_bits in &ang_vals {
            let b = Angle::from_bits(b_bits);
            h = fnv_mix_u64(h, (a + b).to_bits() as u64);
            h = fnv_mix_u64(h, (a - b).to_bits() as u64);
            h = fnv_mix_u64(h, a.signed_diff(b) as u64);
            h = fnv_mix_u64(h, u64::from(a.abs_diff(b)));
            h = fnv_mix_u64(h, a.lerp_shortest(b, UnitFixed::HALF).to_bits() as u64);
        }
    }

    h
}

/// 100,000-input deterministic corpus for CORE-02 zero-`libm` transcendentals
/// (`isqrt_u64`, quarter-wave `sin`/`cos` LUT, CORDIC `atan2`) and spatial types
/// (`FxVec3`, `WorldVec3`, `UnitVec3`, `FxQuat`, `FxMat3`, `FxAabb`).
fn run_core02_corpus() -> u64 {
    let mut h = FNV_OFFSET;
    let mut state: u64 = 0x517c_c1b7_2722_0a95;

    let mut next_u64 = || -> u64 {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };

    let mut i = 0u32;
    while i < 100_000 {
        let r0 = next_u64();
        let r1 = next_u64();
        let b0 = r0.to_le_bytes();
        let b1 = r1.to_le_bytes();

        let ang = Angle::from_bits(u32::from_le_bytes([b0[0], b0[1], b0[2], b0[3]]));
        let x0 = i32::from_le_bytes([b0[4], b0[5], b0[6], b0[7]]);
        let y0 = i32::from_le_bytes([b1[0], b1[1], b1[2], b1[3]]);
        let z0 = i32::from_le_bytes([b1[4], b1[5], b1[6], b1[7]]);

        // Transcendentals: isqrt_u64, quarter-wave sin/cos LUT, CORDIC atan2
        h = fnv_mix_u64(h, u64::from(isqrt_u64(r0)));
        let (s, c) = sin_cos(ang);
        h = fnv_mix_u64(h, s.to_bits() as u64);
        h = fnv_mix_u64(h, c.to_bits() as u64);
        let a_fx = atan2_fixed(Fixed::from_bits(y0), Fixed::from_bits(x0));
        let a_unit = atan2_unit(s, c);
        h = fnv_mix_u64(h, u64::from(a_fx.to_bits()));
        h = fnv_mix_u64(h, u64::from(a_unit.to_bits()));

        // Every 256th iteration, also exercise all spatial types in `#![no_std]`
        if (i & 0xFF) == 0 {
            let v0 = FxVec3::new(
                Fixed::from_bits(x0),
                Fixed::from_bits(y0),
                Fixed::from_bits(z0),
            );
            let v1 = FxVec3::new(
                Fixed::from_bits(y0),
                Fixed::from_bits(z0),
                Fixed::from_bits(x0),
            );
            let u0 = v0.normalize_or(UnitVec3::X);
            let u1 = v1.normalize_or(UnitVec3::Y);
            let q = FxQuat::from_axis_angle(u0, ang) * FxQuat::from_rotation_arc(u0, u1);
            let m = q.to_mat3();
            let rv = q.rotate_vec3(v0);
            let mv = m * v0;
            let w0 = WorldVec3::from_fx_vec3(v0);
            let w1 = w0.saturating_add_fixed(rv);
            let rebased = w1.rebase_to_fixed(w0);
            let aabb = FxAabb::from_min_max(v0, v1).expand_to_include(rebased);
            let cp = aabb.closest_point(mv);

            h = fnv_mix_u64(h, rv.x.to_bits() as u64);
            h = fnv_mix_u64(h, mv.y.to_bits() as u64);
            h = fnv_mix_u64(h, m.determinant().to_bits() as u64);
            h = fnv_mix_u64(h, cp.z.to_bits() as u64);
            h = fnv_mix_u64(h, aabb.center().x.to_bits() as u64);
        }

        i += 1;
    }

    h
}
