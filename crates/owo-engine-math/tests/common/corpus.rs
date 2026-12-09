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
