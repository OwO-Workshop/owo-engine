//! Tier 1 unit tests for `owo-engine-math` scalar fixed-point and BAM angle types.

use core::mem::{align_of, size_of};
use owo_engine_math::{Angle, Fixed, UnitFixed, WorldCoord};

#[test]
fn layout_invariants() {
    assert_eq!(size_of::<Fixed>(), size_of::<i32>());
    assert_eq!(align_of::<Fixed>(), align_of::<i32>());
    assert_eq!(size_of::<WorldCoord>(), size_of::<i64>());
    assert_eq!(align_of::<WorldCoord>(), align_of::<i64>());
    assert_eq!(size_of::<UnitFixed>(), size_of::<i32>());
    assert_eq!(align_of::<UnitFixed>(), align_of::<i32>());
    assert_eq!(size_of::<Angle>(), size_of::<u32>());
    assert_eq!(align_of::<Angle>(), align_of::<u32>());
}

#[test]
fn fixed_constants_and_conversions() {
    assert_eq!(Fixed::ZERO.to_bits(), 0);
    assert_eq!(Fixed::ONE.to_bits(), 1 << 16);
    assert_eq!(Fixed::NEG_ONE.to_bits(), -(1 << 16));
    assert_eq!(Fixed::HALF.to_bits(), 1 << 15);
    assert_eq!(Fixed::EPSILON.to_bits(), 1);
    assert_eq!(Fixed::MIN.to_bits(), i32::MIN);
    assert_eq!(Fixed::MAX.to_bits(), i32::MAX);

    assert_eq!(Fixed::from_int(0), Fixed::ZERO);
    assert_eq!(Fixed::from_int(1), Fixed::ONE);
    assert_eq!(Fixed::from_int(-1), Fixed::NEG_ONE);
    assert_eq!(Fixed::from_int(i16::MIN), Fixed::MIN);
    assert_eq!(Fixed::from_int(i16::MAX).to_int_floor(), 32_767);

    assert_eq!(Fixed::saturating_from_int(40_000), Fixed::MAX);
    assert_eq!(Fixed::saturating_from_int(-40_000), Fixed::MIN);
    assert_eq!(Fixed::saturating_from_int(-32_768), Fixed::MIN);
    assert_eq!(Fixed::saturating_from_int(32_767), Fixed::from_int(32_767));

    assert_eq!(Fixed::from_ratio(1, 2), Some(Fixed::HALF));
    assert_eq!(Fixed::from_ratio(1, 0), None);
    assert_eq!(Fixed::from_ratio(100_000, 1), None);
    assert_eq!(Fixed::saturating_from_ratio(1, 0), Fixed::MAX);
    assert_eq!(Fixed::saturating_from_ratio(-1, 0), Fixed::MIN);
    assert_eq!(Fixed::saturating_from_ratio(0, 0), Fixed::ZERO);
    assert_eq!(Fixed::saturating_from_ratio(100_000, 1), Fixed::MAX);
    assert_eq!(Fixed::saturating_from_ratio(-100_000, 1), Fixed::MIN);

    // Floor vs trunc vs round
    let neg_half = Fixed::from_bits(-(1 << 15));
    assert_eq!(neg_half.to_int_floor(), -1);
    assert_eq!(neg_half.to_int_trunc(), 0);
    assert_eq!(neg_half.to_int_round(), -1);
    assert_eq!(Fixed::HALF.to_int_round(), 1);
    assert_eq!(Fixed::MIN.to_int_floor(), -32_768);
    assert_eq!(Fixed::MIN.to_int_trunc(), -32_768);
    assert_eq!(Fixed::MIN.to_int_round(), -32_768);
    assert_eq!(Fixed::MAX.to_int_floor(), 32_767);
    assert_eq!(Fixed::MAX.to_int_round(), 32_768);
}

#[test]
fn fixed_saturating_wrapping_checked_ops() {
    // Add / sub boundaries
    assert_eq!(Fixed::MAX.saturating_add(Fixed::EPSILON), Fixed::MAX);
    assert_eq!(Fixed::MIN.saturating_sub(Fixed::EPSILON), Fixed::MIN);
    assert_eq!(Fixed::MAX + Fixed::ONE, Fixed::MAX);
    assert_eq!(Fixed::MIN - Fixed::ONE, Fixed::MIN);
    assert_eq!(Fixed::MAX.wrapping_add(Fixed::EPSILON), Fixed::MIN);
    assert_eq!(Fixed::MIN.wrapping_sub(Fixed::EPSILON), Fixed::MAX);
    assert_eq!(Fixed::MAX.checked_add(Fixed::EPSILON), None);
    assert_eq!(Fixed::MIN.checked_sub(Fixed::EPSILON), None);

    // Neg / abs boundaries
    assert_eq!(Fixed::MIN.saturating_neg(), Fixed::MAX);
    assert_eq!(-Fixed::MIN, Fixed::MAX);
    assert_eq!(Fixed::MIN.saturating_abs(), Fixed::MAX);
    assert_eq!(Fixed::MIN.wrapping_neg(), Fixed::MIN);
    assert_eq!(Fixed::MIN.checked_neg(), None);

    // Mul boundaries
    assert_eq!(
        Fixed::from_int(3).saturating_mul(Fixed::from_int(4)),
        Fixed::from_int(12)
    );
    assert_eq!(Fixed::from_int(200) * Fixed::from_int(200), Fixed::MAX);
    assert_eq!(Fixed::from_int(-200) * Fixed::from_int(200), Fixed::MIN);
    assert_eq!(Fixed::MIN * Fixed::MIN, Fixed::MAX);
    assert_eq!(Fixed::MIN.checked_mul(Fixed::NEG_ONE), None);
    assert_eq!(Fixed::from_int(2).wrapping_mul(Fixed::HALF), Fixed::ONE);

    // Div boundaries (including MIN / -1 and div-by-zero)
    assert_eq!(
        Fixed::from_int(7) / Fixed::from_int(2),
        Fixed::from_ratio(7, 2).unwrap()
    );
    assert_eq!(Fixed::ONE.saturating_div(Fixed::ZERO), Fixed::MAX);
    assert_eq!(Fixed::NEG_ONE.saturating_div(Fixed::ZERO), Fixed::MIN);
    assert_eq!(Fixed::ZERO.saturating_div(Fixed::ZERO), Fixed::ZERO);
    assert_eq!(Fixed::MIN.saturating_div(Fixed::from_bits(-1)), Fixed::MAX);
    assert_eq!(Fixed::MIN.checked_div(Fixed::ZERO), None);
    assert_eq!(Fixed::MIN.checked_div(Fixed::NEG_ONE), None);

    // Fused mul_add: 30_000 * 2 + (-32_768) = 27_232 (fits without premature saturation)
    let a = Fixed::from_int(30_000);
    let b = Fixed::from_int(2);
    assert_eq!(
        a.saturating_mul_add(b, Fixed::from_int(-32_768)),
        Fixed::from_int(27_232)
    );

    // Clamp with inverted bounds never panics
    assert_eq!(
        Fixed::from_int(5).clamp(Fixed::from_int(10), Fixed::from_int(0)),
        Fixed::from_int(5)
    );
    assert_eq!(
        Fixed::from_int(20).clamp(Fixed::from_int(10), Fixed::from_int(0)),
        Fixed::from_int(10)
    );

    // Int scaling, fract, signum, lerp
    assert_eq!(Fixed::from_int(100).saturating_mul_int(1000), Fixed::MAX);
    assert_eq!(
        Fixed::from_int(10).saturating_div_int(2),
        Fixed::from_int(5)
    );
    assert_eq!(Fixed::ONE.saturating_div_int(0), Fixed::MAX);
    assert_eq!(Fixed::NEG_ONE.saturating_div_int(0), Fixed::MIN);
    assert_eq!(Fixed::ZERO.saturating_div_int(0), Fixed::ZERO);
    assert_eq!(Fixed::from_bits(-(1 << 15)).fract(), Fixed::HALF);
    assert_eq!(Fixed::ONE.signum(), Fixed::ONE);
    assert_eq!(Fixed::NEG_ONE.signum(), Fixed::NEG_ONE);
    assert_eq!(Fixed::ZERO.signum(), Fixed::ZERO);
    assert_eq!(
        Fixed::from_int(10).lerp(Fixed::from_int(20), UnitFixed::HALF),
        Fixed::from_int(15)
    );
    assert_eq!(
        Fixed::MIN.lerp(Fixed::MAX, UnitFixed::HALF),
        Fixed::from_bits(-1)
    );
}

#[test]
fn world_coord_add_sub_and_rebasing() {
    assert_eq!(WorldCoord::ZERO.to_bits(), 0);
    assert_eq!(WorldCoord::ONE.to_bits(), 1 << 16);
    assert_eq!(WorldCoord::MIN.to_bits(), i64::MIN);
    assert_eq!(WorldCoord::MAX.to_bits(), i64::MAX);

    let big = WorldCoord::from_int(1_000_000);
    let cam = WorldCoord::from_int(999_990);
    assert_eq!(big.rebase_to_fixed(cam), Fixed::from_int(10));
    assert_eq!(big.checked_rebase_to_fixed(cam), Some(Fixed::from_int(10)));

    let huge = WorldCoord::from_int(1_000_000);
    let far = WorldCoord::from_int(-1_000_000);
    assert_eq!(huge.rebase_to_fixed(far), Fixed::MAX);
    assert_eq!(far.rebase_to_fixed(huge), Fixed::MIN);
    assert_eq!(huge.checked_rebase_to_fixed(far), None);

    // Saturation & wrapping
    assert_eq!(WorldCoord::MAX + WorldCoord::ONE, WorldCoord::MAX);
    assert_eq!(WorldCoord::MIN - WorldCoord::ONE, WorldCoord::MIN);
    assert_eq!(
        WorldCoord::MAX.wrapping_add(WorldCoord::EPSILON),
        WorldCoord::MIN
    );
    assert_eq!(
        WorldCoord::MIN.wrapping_sub(WorldCoord::EPSILON),
        WorldCoord::MAX
    );
    assert_eq!(WorldCoord::MIN.saturating_neg(), WorldCoord::MAX);
    assert_eq!(WorldCoord::MIN.checked_neg(), None);

    // Local offset integration
    let moved = big.saturating_add_fixed(Fixed::HALF);
    assert_eq!(moved.rebase_to_fixed(big), Fixed::HALF);
    let back = moved.saturating_sub_fixed(Fixed::HALF);
    assert_eq!(back, big);

    // Saturating from_int & trunc/floor
    assert_eq!(WorldCoord::saturating_from_int(i64::MAX), WorldCoord::MAX);
    assert_eq!(WorldCoord::saturating_from_int(i64::MIN), WorldCoord::MIN);
    assert_eq!(WorldCoord::saturating_from_int(42).to_int_floor(), 42);
    let neg_half = WorldCoord::from_bits(-(1 << 15));
    assert_eq!(neg_half.to_int_floor(), -1);
    assert_eq!(neg_half.to_int_trunc(), 0);
    assert_eq!(WorldCoord::MIN.to_int_trunc(), -(1i64 << 47));
}

#[test]
fn unit_fixed_i2f30_arithmetic_and_conversions() {
    assert_eq!(UnitFixed::ZERO.to_bits(), 0);
    assert_eq!(UnitFixed::ONE.to_bits(), 1 << 30);
    assert_eq!(UnitFixed::NEG_ONE.to_bits(), -(1 << 30));
    assert_eq!(UnitFixed::HALF.to_bits(), 1 << 29);
    assert_eq!(UnitFixed::MIN.to_bits(), i32::MIN);
    assert_eq!(UnitFixed::MAX.to_bits(), i32::MAX);

    // High-precision mul without i64 overflow even at MIN * MIN (-2.0 * -2.0 = +4.0 -> saturates to MAX)
    assert_eq!(UnitFixed::MIN * UnitFixed::MIN, UnitFixed::MAX);
    assert_eq!(
        UnitFixed::HALF * UnitFixed::HALF,
        UnitFixed::from_bits(1 << 28)
    );
    assert_eq!(UnitFixed::ONE * UnitFixed::NEG_ONE, UnitFixed::NEG_ONE);
    assert_eq!(UnitFixed::MIN.checked_mul(UnitFixed::MIN), None);

    // Div boundaries
    assert_eq!(UnitFixed::ONE / UnitFixed::ZERO, UnitFixed::MAX);
    assert_eq!(UnitFixed::NEG_ONE / UnitFixed::ZERO, UnitFixed::MIN);
    assert_eq!(UnitFixed::ZERO / UnitFixed::ZERO, UnitFixed::ZERO);
    assert_eq!(UnitFixed::HALF / UnitFixed::ONE, UnitFixed::HALF);
    assert_eq!(
        UnitFixed::MIN.saturating_div(UnitFixed::from_bits(-1)),
        UnitFixed::MAX
    );

    // Fixed interop
    assert_eq!(UnitFixed::ONE.to_fixed(), Fixed::ONE);
    assert_eq!(UnitFixed::NEG_ONE.to_fixed(), Fixed::NEG_ONE);
    assert_eq!(UnitFixed::HALF.to_fixed(), Fixed::HALF);
    assert_eq!(
        UnitFixed::from_fixed_saturating(Fixed::HALF),
        UnitFixed::HALF
    );
    assert_eq!(
        UnitFixed::from_fixed_saturating(Fixed::from_int(5)),
        UnitFixed::MAX
    );
    assert_eq!(
        UnitFixed::from_fixed_saturating(Fixed::from_int(-5)),
        UnitFixed::MIN
    );

    // Scale Fixed by UnitFixed
    assert_eq!(
        UnitFixed::HALF.saturating_mul_fixed(Fixed::from_int(100)),
        Fixed::from_int(50)
    );
    assert_eq!(UnitFixed::MIN.saturating_mul_fixed(Fixed::MIN), Fixed::MAX);

    // clamp_unit & ratio constructors
    assert_eq!(UnitFixed::MAX.clamp_unit(), UnitFixed::ONE);
    assert_eq!(UnitFixed::MIN.clamp_unit(), UnitFixed::NEG_ONE);
    assert_eq!(UnitFixed::HALF.clamp_unit(), UnitFixed::HALF);
    assert_eq!(UnitFixed::from_ratio(1, 2), Some(UnitFixed::HALF));
    assert_eq!(UnitFixed::from_ratio(1, 0), None);
    assert_eq!(UnitFixed::from_ratio(5, 1), None);
    assert_eq!(UnitFixed::saturating_from_ratio(1, 0), UnitFixed::MAX);
    assert_eq!(UnitFixed::saturating_from_ratio(-1, 0), UnitFixed::MIN);
    assert_eq!(UnitFixed::saturating_from_ratio(0, 0), UnitFixed::ZERO);
}

#[test]
fn angle_bam_wrapping_octants_and_degrees() {
    assert_eq!(Angle::ZERO.to_bits(), 0);
    assert_eq!(Angle::OCTANT.to_bits(), 0x2000_0000);
    assert_eq!(Angle::QUARTER_TURN.to_bits(), 0x4000_0000);
    assert_eq!(Angle::HALF_TURN.to_bits(), 0x8000_0000);
    assert_eq!(Angle::THREE_QUARTER_TURN.to_bits(), 0xC000_0000);

    // Wrapping mod 1 turn
    assert_eq!(Angle::HALF_TURN + Angle::HALF_TURN, Angle::ZERO);
    assert_eq!(Angle::ZERO - Angle::QUARTER_TURN, Angle::THREE_QUARTER_TURN);
    assert_eq!(-Angle::QUARTER_TURN, Angle::THREE_QUARTER_TURN);
    assert_eq!(-Angle::ZERO, Angle::ZERO);
    assert_eq!(-Angle::HALF_TURN, Angle::HALF_TURN);

    // Top 3 bits index octant 0..=7 directly
    for oct in 0u32..8 {
        let a = Angle::from_bits(oct << 29);
        assert_eq!(a.octant(), oct as u8);
        assert_eq!(a.quadrant(), (oct >> 1) as u8);
    }

    // Degree conversions
    assert_eq!(Angle::from_degrees_int(0), Angle::ZERO);
    assert_eq!(Angle::from_degrees_int(90), Angle::QUARTER_TURN);
    assert_eq!(Angle::from_degrees_int(180), Angle::HALF_TURN);
    assert_eq!(Angle::from_degrees_int(270), Angle::THREE_QUARTER_TURN);
    assert_eq!(Angle::from_degrees_int(360), Angle::ZERO);
    assert_eq!(Angle::from_degrees_int(-90), Angle::THREE_QUARTER_TURN);
    assert!(Angle::from_degrees_int(i32::MIN).octant() < 8);
    assert!(Angle::from_degrees_int(i32::MAX).octant() < 8);

    assert_eq!(
        Angle::from_degrees_fixed(Fixed::from_int(90)),
        Angle::QUARTER_TURN
    );
    assert_eq!(
        Angle::from_degrees_fixed(Fixed::from_int(-90)),
        Angle::THREE_QUARTER_TURN
    );
    assert_eq!(Angle::QUARTER_TURN.to_degrees_fixed(), Fixed::from_int(90));
    assert_eq!(Angle::HALF_TURN.to_degrees_fixed(), Fixed::from_int(180));
    assert_eq!(
        Angle::THREE_QUARTER_TURN.to_degrees_fixed(),
        Fixed::from_int(270)
    );

    // Shortest signed & unsigned diff
    assert_eq!(Angle::QUARTER_TURN.signed_diff(Angle::ZERO), 0x4000_0000);
    assert_eq!(Angle::ZERO.signed_diff(Angle::QUARTER_TURN), -0x4000_0000);
    assert_eq!(
        Angle::from_bits(10).signed_diff(Angle::from_bits(u32::MAX - 9)),
        20
    );
    assert_eq!(
        Angle::from_bits(10).abs_diff(Angle::from_bits(u32::MAX - 9)),
        20
    );
    assert_eq!(Angle::HALF_TURN.abs_diff(Angle::ZERO), 0x8000_0000);

    // Shortest-arc lerp across 0°/360° seam
    let a = Angle::from_degrees_int(350);
    let b = Angle::from_degrees_int(10);
    let mid = a.lerp_shortest(b, UnitFixed::HALF);
    // Midpoint between 350° and 10° is 0° (within 1 BAM tick)
    assert!(mid.abs_diff(Angle::ZERO) <= 2);

    // Modular integer scaling & exact 0..360 degree round-trips
    assert_eq!(Angle::QUARTER_TURN.wrapping_mul_int(4), Angle::ZERO);
    assert_eq!(
        Angle::QUARTER_TURN.wrapping_mul_int(-1),
        Angle::THREE_QUARTER_TURN
    );
    for deg in 0..360_i16 {
        let bam = Angle::from_degrees_int(i32::from(deg));
        assert_eq!(bam.to_degrees_fixed(), Fixed::from_int(deg));
    }
    assert_eq!(Angle::from_bits(u32::MAX).to_degrees_fixed(), Fixed::ZERO);
}
