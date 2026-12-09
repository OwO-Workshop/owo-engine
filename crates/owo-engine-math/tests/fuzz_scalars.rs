//! Tier 4 (Agent Fuzzing): 1,000,000 randomized extreme/boundary/overflow operands
//! thrown at every operator on `Fixed`, `WorldCoord`, `UnitFixed`, and `Angle`
//! with zero panics or UB.

use owo_engine_math::{Angle, Fixed, UnitFixed, WorldCoord};

/// Deterministic SplitMix64 PRNG (zero OS entropy, zero external deps).
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn pick_i32_adversarial(&mut self) -> i32 {
        let r = self.next_u64();
        // 50% extreme boundary values, 50% uniform full-range i32.
        match r & 0xF {
            0 => i32::MIN,
            1 => i32::MIN + 1,
            2 => i32::MAX,
            3 => i32::MAX - 1,
            4 => 0,
            5 => -1,
            6 => 1,
            7 => -(1 << 16),
            _ => i32::from_le_bytes((r >> 32).to_le_bytes()[0..4].try_into().unwrap()),
        }
    }

    fn pick_i64_adversarial(&mut self) -> i64 {
        let r = self.next_u64();
        match r & 0xF {
            0 => i64::MIN,
            1 => i64::MIN + 1,
            2 => i64::MAX,
            3 => i64::MAX - 1,
            4 => 0,
            5 => -1,
            6 => 1,
            7 => -(1i64 << 47),
            _ => i64::from_le_bytes(r.to_le_bytes()),
        }
    }

    fn pick_u32_adversarial(&mut self) -> u32 {
        let r = self.next_u64();
        match r & 0xF {
            0 => 0,
            1 => 1,
            2 => u32::MAX,
            3 => u32::MAX - 1,
            4 => 0x4000_0000,
            5 => 0x8000_0000,
            6 => 0xC000_0000,
            7 => 0x7FFF_FFFF,
            _ => u32::from_le_bytes((r >> 32).to_le_bytes()[0..4].try_into().unwrap()),
        }
    }
}

#[test]
fn fuzz_one_million_extreme_operands_zero_panics() {
    const ITERATIONS: usize = 1_000_000;
    let mut rng = SplitMix64(0x0000_0006_C0DE_CAFE);
    let mut sink: u64 = 0;

    for _ in 0..ITERATIONS {
        // Fixed (I16F16)
        let fa_bits = rng.pick_i32_adversarial();
        let fb_bits = rng.pick_i32_adversarial();
        let fc_bits = rng.pick_i32_adversarial();
        let fa = Fixed::from_bits(fa_bits);
        let fb = Fixed::from_bits(fb_bits);
        let fc = Fixed::from_bits(fc_bits);

        let f_res = fa
            .saturating_add(fb)
            .saturating_sub(fc)
            .saturating_mul(fb)
            .saturating_div(fc)
            .saturating_mul_add(fa, fc)
            .saturating_mul_int(fb_bits)
            .saturating_div_int(fc_bits)
            .saturating_neg()
            .saturating_abs()
            .wrapping_add(fb)
            .wrapping_sub(fc)
            .wrapping_mul(fa)
            .wrapping_neg()
            .clamp(fb, fc);
        let _ = fa.checked_add(fb);
        let _ = fa.checked_sub(fb);
        let _ = fa.checked_mul(fb);
        let _ = fa.checked_div(fb);
        let _ = fa.checked_neg();
        let _ = Fixed::from_ratio(fa_bits, fb_bits);
        let _ = Fixed::saturating_from_ratio(fa_bits, fb_bits);
        let _ = Fixed::saturating_from_int(fa_bits);
        let _ = fa.to_int_floor();
        let _ = fa.to_int_trunc();
        let _ = fa.to_int_round();
        let _ = fa.fract();
        let _ = fa.lerp(fb, UnitFixed::from_bits(fc_bits));

        // WorldCoord (I48F16, add/sub/rebase only)
        let wa_bits = rng.pick_i64_adversarial();
        let wb_bits = rng.pick_i64_adversarial();
        let wa = WorldCoord::from_bits(wa_bits);
        let wb = WorldCoord::from_bits(wb_bits);
        let w_res = wa
            .saturating_add(wb)
            .saturating_sub(wa)
            .saturating_add_fixed(fa)
            .saturating_sub_fixed(fb)
            .saturating_neg()
            .saturating_abs()
            .wrapping_add(wb)
            .wrapping_sub(wa)
            .wrapping_neg()
            .clamp(wa, wb);
        let _ = wa.checked_add(wb);
        let _ = wa.checked_sub(wb);
        let _ = wa.checked_neg();
        let _ = wa.rebase_to_fixed(wb);
        let _ = wa.checked_rebase_to_fixed(wb);
        let _ = wa.to_fixed_saturating();
        let _ = wa.checked_to_fixed();
        let _ = WorldCoord::saturating_from_int(wa_bits);

        // UnitFixed (I2F30)
        let ua = UnitFixed::from_bits(fa_bits);
        let ub = UnitFixed::from_bits(fb_bits);
        let uc = UnitFixed::from_bits(fc_bits);
        let u_res = ua
            .saturating_add(ub)
            .saturating_sub(uc)
            .saturating_mul(ub)
            .saturating_div(uc)
            .saturating_neg()
            .saturating_abs()
            .wrapping_add(ub)
            .wrapping_sub(uc)
            .wrapping_mul(ua)
            .wrapping_neg()
            .clamp(ub, uc)
            .clamp_unit();
        debug_assert!(u_res >= UnitFixed::NEG_ONE && u_res <= UnitFixed::ONE);
        let _ = ua.checked_add(ub);
        let _ = ua.checked_sub(ub);
        let _ = ua.checked_mul(ub);
        let _ = ua.checked_div(ub);
        let _ = ua.checked_neg();
        let _ = UnitFixed::from_ratio(fa_bits, fb_bits);
        let _ = UnitFixed::saturating_from_ratio(fa_bits, fb_bits);
        let _ = ua.saturating_mul_fixed(fb);
        let _ = ua.to_fixed();
        let _ = UnitFixed::from_fixed_saturating(fa);

        // Angle (u32 BAM)
        let aa = Angle::from_bits(rng.pick_u32_adversarial());
        let ab = Angle::from_bits(rng.pick_u32_adversarial());
        debug_assert!(aa.octant() < 8);
        debug_assert!(aa.quadrant() < 4);
        let a_res = (aa + ab - aa)
            .wrapping_neg()
            .wrapping_mul_int(fa_bits)
            .saturating_add(ab)
            .saturating_sub(aa)
            .lerp_shortest(ab, ua);
        let _ = aa.signed_diff(ab);
        let _ = aa.abs_diff(ab);
        let _ = Angle::from_degrees_int(fa_bits);
        let _ = Angle::from_degrees_fixed(fa);
        let _ = aa.to_degrees_fixed();

        sink = sink
            .wrapping_add(f_res.to_bits() as u64)
            .wrapping_add(w_res.to_bits() as u64)
            .wrapping_add(u_res.to_bits() as u64)
            .wrapping_add(u64::from(a_res.to_bits()));
    }

    // Prevent dead-code elimination of the entire fuzz loop.
    assert_ne!(sink, 0);
}
