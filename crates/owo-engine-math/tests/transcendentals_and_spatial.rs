//! Tier 1 unit tests (< 1 s) for `owo-engine-math` zero-`libm` transcendentals and spatial types.
//!
//! Covers:
//! - Exact `isqrt_u64`, `Fixed::sqrt`, and `UnitFixed::sqrt` bounds
//! - Exhaustive quadrant symmetry for quarter-wave `sin`/`cos` LUT
//! - Max-ULP error bounds against high-precision integer reference vectors (zero floats in Rust)
//! - CORDIC `atan2` quadrant symmetry, axis exactness, and ULP bounds
//! - `FxQuat` (`I2F30`) normalization, composition, `from_rotation_arc`, and `to_mat3` invariants
//! - `FxVec3`, `WorldVec3`, `UnitVec3`, `FxMat3`, and `FxAabb` algebraic invariants

use owo_engine_math::{
    Angle, Fixed, FxAabb, FxMat3, FxQuat, FxVec3, UnitFixed, UnitVec3, WorldCoord, WorldVec3,
    atan2_fixed, atan2_i64, atan2_unit, cos, isqrt_u64, sin, sin_cos,
};

const SIN_COS_REFS: [(u32, i32, i32); 64] = [
    (0x0000_0000, 0, 1_073_741_824),
    (0x0413_579B, 107_226_492, 1_068_374_459),
    (0x0826_AF36, 213_380_987, 1_052_326_023),
    (0x0C3A_06D1, 317_402_206, 1_025_756_962),
    (0x104D_5E6C, 418_250_198, 988_932_898),
    (0x1460_B607, 514_916_735, 942_221_981),
    (0x1874_0DA2, 606_435_393, 886_091_202),
    (0x1C87_653D, 691_891_216, 821_101_730),
    (0x209A_BCD8, 770_429_858, 747_903_295),
    (0x24AE_1473, 841_266_130, 667_227_700),
    (0x28C1_6C0E, 903_691_847, 579_881_498),
    (0x2CD4_C3A9, 957_082_907, 486_737_932),
    (0x30E8_1B44, 1_000_905_534, 388_728_205),
    (0x34FB_72DF, 1_034_721_610, 286_832_170),
    (0x390E_CA7A, 1_058_193_061, 182_068_530),
    (0x3D22_2215, 1_071_085_230, 75_484_662),
    (0x4135_79B0, 1_073_269_228, -31_853_865),
    (0x4548_D14B, 1_064_723_220, -138_873_933),
    (0x495C_28E6, 1_045_532_645, -244_505_609),
    (0x4D6F_8081, 1_015_889_361, -347_692_840),
    (0x5182_D81C, 976_089_726, -447_404_014),
    (0x5596_2FB7, 926_531_637, -542_642_268),
    (0x59A9_8752, 867_710_551, -632_455_457),
    (0x5DBC_DEED, 800_214_531, -715_945_675),
    (0x61D0_3688, 724_718_369, -792_278_228),
    (0x65E3_8E23, 641_976_837, -860_689_982),
    (0x69F6_E5BE, 552_817_145, -920_496_990),
    (0x6E0A_3D59, 458_130_664, -971_101_333),
    (0x721D_94F4, 358_864_023, -1_011_997_094),
    (0x7630_EC8F, 256_009_641, -1_042_775_416),
    (0x7A44_442A, 150_595_803, -1_063_128_595),
    (0x7E57_9BC5, 43_676_384, -1_072_853_148),
    (0x826A_F360, -63_679_690, -1_071_851_856),
    (0x867E_4AFB, -170_399_126, -1_060_134_728),
    (0x8A91_A296, -275_414_997, -1_037_818_907),
    (0x8EA4_FA31, -377_677_408, -1_005_127_494),
    (0x92B8_51CC, -476_163_990, -962_387_323),
    (0x96CB_A967, -569_890_124, -910_025_687),
    (0x9ADF_0102, -657_918_784, -848_566_072),
    (0x9EF2_589D, -739_369_902, -778_622_921),
    (0xA305_B038, -813_429_172, -700_895_489),
    (0xA719_07D3, -879_356_187, -616_160_857),
    (0xAB2C_5F6E, -936_491_841, -525_266_158),
    (0xAF3F_B709, -984_264_920, -429_120_113),
    (0xB353_0EA4, -1_022_197_814, -328_683_941),
    (0xB766_663F, -1_049_911_289, -224_961_752),
    (0xBB79_BDDA, -1_067_128_279, -118_990_509),
    (0xBF8D_1575, -1_073_676_657, -11_829_659),
    (0xC3A0_6D10, -1_069_490_956, 95_449_459),
    (0xC7B3_C4AB, -1_054_613_023, 201_774_320),
    (0xCBC7_1C46, -1_029_191_599, 306_081_944),
    (0xCFDA_73E1, -993_480_836, 407_329_514),
    (0xD3ED_CB7C, -947_837_751, 504_504_809),
    (0xD801_2317, -892_718_661, 596_636_319),
    (0xDC14_7AB2, -828_674_619, 682_802_959),
    (0xE027_D24D, -756_345_905, 762_143_278),
    (0xE43B_29E8, -676_455_626, 833_864_072),
    (0xE84E_8183, -589_802_483, 897_248_313),
    (0xEC61_D91E, -497_252_792, 951_662_317),
    (0xF075_30B9, -399_731_817, 996_562_080),
    (0xF488_8854, -298_214_526, 1_031_498_716),
    (0xF89B_DFEF, -193_715_835, 1_056_122_947),
    (0xFCAF_378A, -87_280_471, 1_070_188_593),
    (0x00C2_8F25, 20_027_480, 1_073_555_031),
];

const ATAN2_REFS: [(i32, i32, u32); 64] = [
    (367, 3782, 0x03F0_FD7F),
    (1441, 7360, 0x07E0_A23E),
    (3203, 10732, 0x0BD1_326F),
    (5619, 13800, 0x0FC1_2BD4),
    (8644, 16469, 0x13B1_6E2E),
    (12221, 18653, 0x17A1_ACE4),
    (63, 78, 0x1BAE_8B05),
    (2654, 2719, 0x1F81_D30C),
    (5732, 4836, 0x2372_38D3),
    (9217, 6362, 0x2762_7D2B),
    (13022, 7241, 0x2B52_C257),
    (17052, 7428, 0x2F42_F8D8),
    (21209, 6891, 0x3333_4C76),
    (98, 22, 0x3700_AC21),
    (3772, 458, 0x3B13_B3D4),
    (7498, 181, 0x3F04_430F),
    (11171, -811, 0x42F3_E7DB),
    (14687, -2509, 0x46E4_CCB2),
    (17947, -4886, 0x4AD4_6FF1),
    (20851, -7908, 0x4EC5_0947),
    (90, -44, 0x5286_E4E2),
    (3228, -2005, 0x56A5_4E96),
    (5959, -4554, 0x5A96_40CC),
    (8201, -7627, 0x5E85_E8DC),
    (9881, -11153, 0x6275_FE95),
    (10933, -15048, 0x6666_67CA),
    (11305, -19222, 0x6A56_BF30),
    (42, -91, 0x6E61_D2C4),
    (1261, -3585, 0x7238_29D8),
    (1795, -7282, 0x7627_2F3B),
    (1618, -11082, 0x7A17_D2A9),
    (720, -14883, 0x7E07_CC92),
    (-899, -18578, 0x81F8_56AA),
    (-3222, -22066, 0x85E8_51DC),
    (-24, -97, 0x89E1_E75C),
    (-1261, -3585, 0x8DC7_D628),
    (-3161, -6802, 0x91B9_77F5),
    (-5678, -9654, 0x95A9_6C12),
    (-8758, -12054, 0x9999_BEC5),
    (-12334, -13922, 0x9D89_EC6A),
    (-16330, -15187, 0xA17A_1A98),
    (-79, -61, 0xA535_BB4C),
    (-3228, -2005, 0xA95A_B16A),
    (-6723, -3324, 0xAD4A_A090),
    (-10472, -3972, 0xB13A_A584),
    (-14377, -3914, 0xB52B_9E2A),
    (-18335, -3131, 0xB91B_DC15),
    (-22241, -1615, 0xBD0B_F071),
    (-100, 2, 0xC0D0_946B),
    (-3772, 458, 0xC4EC_4C2C),
    (-7323, 1618, 0xC8DC_20D5),
    (-10652, 3461, 0xCCCC_C2B0),
    (-13660, 5951, 0xD0BD_673C),
    (-16256, 9039, 0xD4AD_18AF),
    (-18353, 12668, 0xD89D_79F6),
    (-76, 64, 0xDC84_25BE),
    (-2654, 2719, 0xE07E_2CF4),
    (-4696, 5848, 0xE46F_157B),
    (-6138, 9368, 0xE85E_153F),
    (-6924, 13193, 0xEC4E_E7EC),
    (-7014, 17227, 0xF03F_075D),
    (-6377, 21369, 0xF42F_17CB),
    (-19, 98, 0xF832_908B),
    (-367, 3782, 0xFC0F_0281),
];

#[test]
fn isqrt_u64_exact_floor_property() {
    let edges: [u64; 14] = [
        0,
        1,
        2,
        3,
        4,
        8,
        9,
        15,
        16,
        (1u64 << 32) - 1,
        1u64 << 32,
        (1u64 << 62) - 1,
        u64::MAX - 1,
        u64::MAX,
    ];
    for &n in &edges {
        let r = isqrt_u64(n) as u64;
        assert!(r * r <= n, "r^2 > n for n={n}, r={r}");
        if r < u32::MAX as u64 {
            assert!((r + 1) * (r + 1) > n, "(r+1)^2 <= n for n={n}, r={r}");
        }
    }
    assert_eq!(isqrt_u64(u64::MAX), u32::MAX);
    assert_eq!(Fixed::from_int(9).sqrt(), Fixed::from_int(3));
    assert_eq!(Fixed::from_int(-4).sqrt(), Fixed::ZERO);
    assert_eq!(Fixed::ZERO.sqrt(), Fixed::ZERO);
    assert_eq!(UnitFixed::ONE.sqrt(), UnitFixed::ONE);
    assert_eq!(UnitFixed::NEG_ONE.sqrt(), UnitFixed::ZERO);
}

#[test]
fn sin_cos_cardinals_and_exhaustive_quadrant_symmetry() {
    assert_eq!(sin_cos(Angle::ZERO), (UnitFixed::ZERO, UnitFixed::ONE));
    assert_eq!(
        sin_cos(Angle::QUARTER_TURN),
        (UnitFixed::ONE, UnitFixed::ZERO)
    );
    assert_eq!(
        sin_cos(Angle::HALF_TURN),
        (UnitFixed::ZERO, UnitFixed::NEG_ONE)
    );
    assert_eq!(
        sin_cos(Angle::THREE_QUARTER_TURN),
        (UnitFixed::NEG_ONE, UnitFixed::ZERO)
    );

    // Exhaustive symmetry sweep across 4096 angles spanning all 4 quadrants.
    for k in 0u32..4096 {
        let a = Angle::from_bits(k << 20);
        let (s, c) = sin_cos(a);
        assert_eq!(s, sin(a));
        assert_eq!(c, cos(a));
        assert_eq!(a.sin_cos(), (s, c));

        // Odd/even symmetry
        assert_eq!(sin(-a), -s, "sin(-a) != -sin(a) for {a:?}");
        assert_eq!(cos(-a), c, "cos(-a) != cos(a) for {a:?}");

        // Quarter-turn & half-turn shifts
        assert_eq!(sin(a + Angle::QUARTER_TURN), c);
        assert_eq!(cos(a + Angle::QUARTER_TURN), -s);
        assert_eq!(sin(a + Angle::HALF_TURN), -s);
        assert_eq!(cos(a + Angle::HALF_TURN), -c);

        // Pythagorean identity: sin^2 + cos^2 == 1 within <= 2600 I2F30 ULPs (~2.4e-6)
        let norm_sq = s.saturating_mul(s).saturating_add(c.saturating_mul(c));
        let err = (norm_sq.to_bits() - UnitFixed::ONE.to_bits()).abs();
        assert!(err <= 2600, "sin^2+cos^2 drift {err} at {a:?}");
    }
}

#[test]
fn sin_cos_max_ulp_vs_high_precision_reference() {
    let mut max_err = 0i32;
    for &(bam, exp_s, exp_c) in &SIN_COS_REFS {
        let (s, c) = sin_cos(Angle::from_bits(bam));
        let err_s = (s.to_bits() - exp_s).abs();
        let err_c = (c.to_bits() - exp_c).abs();
        if err_s > max_err {
            max_err = err_s;
        }
        if err_c > max_err {
            max_err = err_c;
        }
        // Quarter-wave 513-entry LUT linear interp max error is 1264 I2F30 ULPs (< 0.08 I16F16 ULPs).
        assert!(
            err_s <= 1300 && err_c <= 1300,
            "sin_cos({bam:#010x}) err_s={err_s} err_c={err_c}"
        );
    }
    assert!(max_err <= 1300);
}

#[test]
fn cordic_atan2_axes_symmetry_and_ulp_bounds() {
    assert_eq!(atan2_i64(0, 0), Angle::ZERO);
    assert_eq!(atan2_i64(0, 10), Angle::ZERO);
    assert_eq!(atan2_i64(0, -10), Angle::HALF_TURN);
    assert_eq!(atan2_i64(10, 0), Angle::QUARTER_TURN);
    assert_eq!(atan2_i64(-10, 0), Angle::THREE_QUARTER_TURN);
    assert_eq!(atan2_i64(10, 10), Angle::OCTANT);
    assert_eq!(atan2_i64(i64::MIN, i64::MIN).octant(), 5);

    for &(y, x, expected_bam) in &ATAN2_REFS {
        let got = atan2_fixed(Fixed::from_bits(y), Fixed::from_bits(x));
        let diff = got.abs_diff(Angle::from_bits(expected_bam));
        assert!(
            diff <= 8,
            "atan2({y}, {x}) got={:#010x} exp={:#010x} diff={diff}",
            got.to_bits(),
            expected_bam
        );

        // Quadrant reflection symmetries
        let neg_y = atan2_fixed(Fixed::from_bits(-y), Fixed::from_bits(x));
        assert_eq!(neg_y, -got, "atan2(-y, x) != -atan2(y, x)");
        let neg_x = atan2_fixed(Fixed::from_bits(y), Fixed::from_bits(-x));
        assert_eq!(
            neg_x,
            Angle::HALF_TURN - got,
            "atan2(y, -x) != pi - atan2(y, x)"
        );
    }

    // Round-trip atan2_unit(sin(a), cos(a)) ≈ a across all quadrants.
    for k in 0u32..512 {
        let a = Angle::from_bits(k << 23);
        let (s, c) = sin_cos(a);
        let recovered = atan2_unit(s, c);
        assert!(
            recovered.abs_diff(a) <= 1024,
            "roundtrip failed at {a:?}: got {recovered:?} diff={}",
            recovered.abs_diff(a)
        );
    }
}

#[test]
fn fx_vec3_and_world_vec3_invariants() {
    let a = FxVec3::from_ints(3, 4, 0);
    assert_eq!(a.length(), Fixed::from_int(5));
    assert_eq!(a.length_sq(), Fixed::from_int(25));
    assert_eq!(a.distance(FxVec3::ZERO), Fixed::from_int(5));

    assert_eq!(FxVec3::X.cross(FxVec3::Y), FxVec3::Z);
    assert_eq!(FxVec3::Y.cross(FxVec3::Z), FxVec3::X);
    assert_eq!(FxVec3::Z.cross(FxVec3::X), FxVec3::Y);
    assert_eq!(FxVec3::X.dot(FxVec3::Y), Fixed::ZERO);
    assert_eq!(FxVec3::X.dot(FxVec3::X), Fixed::ONE);

    // Small-vector normalization preserves full I2F30 precision (no premature rounding to 0).
    let tiny = FxVec3::new(Fixed::EPSILON, Fixed::EPSILON, Fixed::ZERO);
    let u = tiny.try_normalize().expect("non-zero tiny vector");
    let norm_err = (u.length_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
    assert!(norm_err <= 8, "UnitVec3 norm_sq drift {norm_err}");
    assert_eq!(FxVec3::ZERO.try_normalize(), None);
    assert_eq!(FxVec3::ZERO.normalize_or(UnitVec3::Y), UnitVec3::Y);

    // WorldVec3 rebasing preserves local precision far from origin.
    let origin = WorldVec3::from_ints(1_000_000_000, -2_000_000_000, 500_000_000);
    let offset = FxVec3::from_ints(12, -34, 56);
    let world_pos = origin.saturating_add_fixed(offset);
    assert_eq!(world_pos.rebase_to_fixed(origin), offset);
    assert_eq!(world_pos.checked_rebase_to_fixed(origin), Some(offset));
    assert_eq!(
        WorldVec3::new(WorldCoord::MAX, WorldCoord::ZERO, WorldCoord::ZERO)
            .checked_rebase_to_fixed(WorldVec3::ZERO),
        None
    );
}

#[test]
fn fx_quat_normalization_rotation_and_mat3_equivalence() {
    assert_eq!(FxQuat::IDENTITY.norm_sq(), UnitFixed::ONE);
    assert_eq!(
        FxQuat::from_xyzw_normalized(
            UnitFixed::ZERO,
            UnitFixed::ZERO,
            UnitFixed::ZERO,
            UnitFixed::ZERO
        ),
        FxQuat::IDENTITY
    );

    // 90° around Z rotates +X to +Y and +Y to -X.
    let qz90 = FxQuat::from_rotation_z(Angle::QUARTER_TURN);
    let rx = qz90.rotate_vec3(FxVec3::X);
    assert!((rx.x.to_bits()).abs() <= 2);
    assert!((rx.y.to_bits() - Fixed::ONE.to_bits()).abs() <= 2);
    assert!((rx.z.to_bits()).abs() <= 2);

    // Composition: 4 * 90° == identity rotation.
    let q_full = qz90 * qz90 * qz90 * qz90;
    assert!((q_full.norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs() <= 16);
    let v = FxVec3::from_ints(3, -5, 7);
    let v_rot = q_full.rotate_vec3(v);
    assert!((v_rot.x.to_bits() - v.x.to_bits()).abs() <= 4);
    assert!((v_rot.y.to_bits() - v.y.to_bits()).abs() <= 4);
    assert!((v_rot.z.to_bits() - v.z.to_bits()).abs() <= 4);

    // Conjugate inverts rotation.
    let axis = FxVec3::from_ints(1, 2, 3)
        .try_normalize()
        .expect("non-zero axis");
    let q = FxQuat::from_axis_angle(axis, Angle::from_degrees_int(37));
    assert!((q.norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs() <= 16);
    let back = q.conjugate().rotate_vec3(q.rotate_vec3(v));
    assert!((back.x.to_bits() - v.x.to_bits()).abs() <= 4);
    assert!((back.y.to_bits() - v.y.to_bits()).abs() <= 4);
    assert!((back.z.to_bits() - v.z.to_bits()).abs() <= 4);

    // FxQuat::to_mat3 agrees with rotate_vec3 and has det ≈ 1.
    let m = q.to_mat3();
    let mv = m * v;
    let qv = q.rotate_vec3(v);
    assert!((mv.x.to_bits() - qv.x.to_bits()).abs() <= 16);
    assert!((mv.y.to_bits() - qv.y.to_bits()).abs() <= 16);
    assert!((mv.z.to_bits() - qv.z.to_bits()).abs() <= 16);
    assert!((m.determinant().to_bits() - Fixed::ONE.to_bits()).abs() <= 16);
    assert_eq!(FxMat3::IDENTITY.determinant(), Fixed::ONE);
    assert_eq!(FxMat3::IDENTITY.trace(), Fixed::from_int(3));

    // Collinear and antiparallel from_rotation_arc.
    assert_eq!(
        FxQuat::from_rotation_arc(UnitVec3::X, UnitVec3::X),
        FxQuat::IDENTITY
    );
    let q_flip = FxQuat::from_rotation_arc(UnitVec3::X, UnitVec3::NEG_X);
    assert!((q_flip.norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs() <= 16);
    let flipped = q_flip.rotate_unit_vec3(UnitVec3::X);
    assert!((flipped.dot(UnitVec3::NEG_X).to_bits() - UnitFixed::ONE.to_bits()).abs() <= 16);
}

#[test]
fn fx_aabb_operations_and_inverted_normalization() {
    let a = FxAabb::from_min_max(FxVec3::from_ints(10, 20, 30), FxVec3::from_ints(-2, 4, 6));
    assert!(a.is_valid());
    assert_eq!(a.min, FxVec3::from_ints(-2, 4, 6));
    assert_eq!(a.max, FxVec3::from_ints(10, 20, 30));
    assert_eq!(a.center(), FxVec3::from_ints(4, 12, 18));
    assert_eq!(a.size(), FxVec3::from_ints(12, 16, 24));
    assert_eq!(a.half_extents(), FxVec3::from_ints(6, 8, 12));
    assert!(a.contains_point(FxVec3::from_ints(4, 12, 18)));
    assert!(!a.contains_point(FxVec3::from_ints(11, 12, 18)));
    assert_eq!(
        a.closest_point(FxVec3::from_ints(100, -100, 10)),
        FxVec3::from_ints(10, 4, 10)
    );

    let b = FxAabb::from_min_max(FxVec3::from_ints(5, 10, 15), FxVec3::from_ints(20, 30, 40));
    assert!(a.intersects(b));
    let inter = a.intersection(b).expect("overlapping boxes");
    assert_eq!(inter.min, FxVec3::from_ints(5, 10, 15));
    assert_eq!(inter.max, FxVec3::from_ints(10, 20, 30));
    let uni = a.union(b);
    assert_eq!(uni.min, FxVec3::from_ints(-2, 4, 6));
    assert_eq!(uni.max, FxVec3::from_ints(20, 30, 40));

    // Inverted raw AABB reports !is_valid() yet never panics on any query.
    let inv = FxAabb::from_raw(
        FxVec3::from_ints(10, 10, 10),
        FxVec3::from_ints(-10, -10, -10),
    );
    assert!(!inv.is_valid());
    assert!(inv.normalized().is_valid());
    assert_eq!(inv.center(), FxVec3::ZERO);
    assert!(inv.contains_point(FxVec3::ZERO));
}
