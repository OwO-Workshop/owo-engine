//! 4-tier verification suite for `SCRP-02`: zero-float/zero-`i128` math types
//! (`Fixed`, `WorldFixed`, `Angle` BAM, `FxVec3`) and `BTreeMap`-backed ordered-map
//! iteration helpers in Rhai.

use owo_engine_script::{
    Angle, Fixed, FxVec3, OrderedMap, ScriptErrorCode, ScriptHost, ScriptLimits, WorldFixed,
};

fn default_host() -> ScriptHost {
    ScriptHost::new(ScriptLimits::default()).expect("default limits are valid")
}

// ============================================================================
// Tier 1 (Unit): Bit-for-bit parity with Rust `owo-engine-math`
// ============================================================================

#[test]
fn tier1_fixed_matches_rust_bit_for_bit() {
    let host = default_host();

    let script = host
        .compile(
            r#"
            let a = fixed(12) + fixed_half();
            let b = fixed_ratio(-7, 4);
            let sum = a + b;
            let diff = a - b;
            let prod = a * b;
            let quot = a / b;
            let neg = -b;
            let sat_add = fixed_max() + fixed_one();
            let sat_sub = fixed_min() - fixed_one();
            let div_zero_pos = fixed_one() / fixed_zero();
            let div_zero_neg = (-fixed_one()) / fixed_zero();
            let div_zero_zero = fixed_zero() / fixed_zero();
            let clamped = fixed(50).clamp(fixed(10), fixed(-5));
            let root = fixed(9).sqrt();
            let exact_bits = fixed_bits(0x0001_8000);
            [
                type_of(a),
                a.to_bits(),
                b.to_bits(),
                sum.to_bits(),
                diff.to_bits(),
                prod.to_bits(),
                quot.to_bits(),
                neg.to_bits(),
                sat_add.to_bits(),
                sat_sub.to_bits(),
                div_zero_pos.to_bits(),
                div_zero_neg.to_bits(),
                div_zero_zero.to_bits(),
                a.to_int_floor(),
                b.to_int_floor(),
                b.to_int_trunc(),
                a.to_int_round(),
                a.fract().to_bits(),
                b.abs().to_bits(),
                b.signum().to_bits(),
                a.min(b).to_bits(),
                a.max(b).to_bits(),
                clamped.to_bits(),
                root.to_bits(),
                exact_bits.to_bits(),
                a > b,
                a >= b,
                b < a,
                b <= a,
                a == a,
                a != b,
            ]
            "#,
        )
        .expect("fixed script compiles");

    let arr: rhai::Array = host.eval(&script).expect("fixed script runs").value;

    let a = Fixed::from_int(12) + Fixed::HALF;
    let b = Fixed::from_ratio(-7, 4).expect("valid ratio");
    assert_eq!(arr[0].clone().cast::<String>(), "Fixed");
    assert_eq!(arr[1].as_int().unwrap(), i64::from(a.to_bits()));
    assert_eq!(arr[2].as_int().unwrap(), i64::from(b.to_bits()));
    assert_eq!(arr[3].as_int().unwrap(), i64::from((a + b).to_bits()));
    assert_eq!(arr[4].as_int().unwrap(), i64::from((a - b).to_bits()));
    assert_eq!(arr[5].as_int().unwrap(), i64::from((a * b).to_bits()));
    assert_eq!(arr[6].as_int().unwrap(), i64::from((a / b).to_bits()));
    assert_eq!(arr[7].as_int().unwrap(), i64::from((-b).to_bits()));
    assert_eq!(
        arr[8].as_int().unwrap(),
        i64::from((Fixed::MAX + Fixed::ONE).to_bits())
    );
    assert_eq!(
        arr[9].as_int().unwrap(),
        i64::from((Fixed::MIN - Fixed::ONE).to_bits())
    );
    assert_eq!(
        arr[10].as_int().unwrap(),
        i64::from((Fixed::ONE / Fixed::ZERO).to_bits())
    );
    assert_eq!(
        arr[11].as_int().unwrap(),
        i64::from((-Fixed::ONE / Fixed::ZERO).to_bits())
    );
    assert_eq!(
        arr[12].as_int().unwrap(),
        i64::from((Fixed::ZERO / Fixed::ZERO).to_bits())
    );
    assert_eq!(arr[13].as_int().unwrap(), i64::from(a.to_int_floor()));
    assert_eq!(arr[14].as_int().unwrap(), i64::from(b.to_int_floor()));
    assert_eq!(arr[15].as_int().unwrap(), i64::from(b.to_int_trunc()));
    assert_eq!(arr[16].as_int().unwrap(), i64::from(a.to_int_round()));
    assert_eq!(arr[17].as_int().unwrap(), i64::from(a.fract().to_bits()));
    assert_eq!(
        arr[18].as_int().unwrap(),
        i64::from(b.saturating_abs().to_bits())
    );
    assert_eq!(arr[19].as_int().unwrap(), i64::from(b.signum().to_bits()));
    assert_eq!(arr[20].as_int().unwrap(), i64::from(a.min(b).to_bits()));
    assert_eq!(arr[21].as_int().unwrap(), i64::from(a.max(b).to_bits()));
    assert_eq!(
        arr[22].as_int().unwrap(),
        i64::from(
            Fixed::from_int(50)
                .clamp(Fixed::from_int(10), Fixed::from_int(-5))
                .to_bits()
        )
    );
    assert_eq!(
        arr[23].as_int().unwrap(),
        i64::from(Fixed::from_int(9).sqrt().to_bits())
    );
    assert_eq!(
        arr[24].as_int().unwrap(),
        i64::from(Fixed::from_bits(0x0001_8000).to_bits())
    );
    assert!(arr[25].as_bool().unwrap());
    assert!(arr[26].as_bool().unwrap());
    assert!(arr[27].as_bool().unwrap());
    assert!(arr[28].as_bool().unwrap());
    assert!(arr[29].as_bool().unwrap());
    assert!(arr[30].as_bool().unwrap());

    // Out-of-range bits and zero-denominator ratio return ArithmeticError.
    for bad in [
        "fixed_bits(3_000_000_000)",
        "fixed_bits(-3_000_000_000)",
        "fixed_ratio(1, 0)",
        "fixed_ratio(3_000_000_000, 1)",
    ] {
        let compiled = host.compile(bad).expect("compiles");
        let err = host
            .eval_dynamic(&compiled)
            .expect_err("invalid fixed constructor must error");
        assert_eq!(err.code(), ScriptErrorCode::ArithmeticError, "case: {bad}");
    }
}

#[test]
fn tier1_world_fixed_add_sub_rebase_and_rejects_mul_div() {
    let host = default_host();

    let script = host
        .compile(
            r#"
            let w1 = world_fixed(1_000_000);
            let w2 = world_fixed(999_990);
            let off = fixed_ratio(3, 2);
            let w3 = w1 + off;
            let w4 = w3 - off;
            let rebased = w1.rebase_to_fixed(w2);
            let from_fx = fixed(42).to_world();
            let from_bits = world_fixed_bits(w1.to_bits());
            let sum = w1 + w2;
            let diff = w1 - w2;
            let neg = -w2;
            [
                type_of(w1),
                w1.to_bits(),
                w3.to_bits(),
                w4.to_bits(),
                rebased.to_bits(),
                from_fx.to_bits(),
                from_bits.to_bits(),
                sum.to_bits(),
                diff.to_bits(),
                neg.to_bits(),
                w1.to_int_floor(),
                w1.to_int_trunc(),
                w2.to_fixed_saturating().to_bits(),
                w1 > w2,
                w1 == w4,
                w1 != w2,
            ]
            "#,
        )
        .expect("world_fixed script compiles");

    let arr: rhai::Array = host.eval(&script).expect("world_fixed script runs").value;
    let w1 = WorldFixed::from_int(1_000_000);
    let w2 = WorldFixed::from_int(999_990);
    let off = Fixed::from_ratio(3, 2).unwrap();
    let w3 = w1.saturating_add_fixed(off);
    let w4 = w3.saturating_sub_fixed(off);

    assert_eq!(arr[0].clone().cast::<String>(), "WorldFixed");
    assert_eq!(arr[1].as_int().unwrap(), w1.to_bits());
    assert_eq!(arr[2].as_int().unwrap(), w3.to_bits());
    assert_eq!(arr[3].as_int().unwrap(), w4.to_bits());
    assert_eq!(
        arr[4].as_int().unwrap(),
        i64::from(w1.rebase_to_fixed(w2).to_bits())
    );
    assert_eq!(
        arr[5].as_int().unwrap(),
        WorldFixed::from_fixed(Fixed::from_int(42)).to_bits()
    );
    assert_eq!(arr[6].as_int().unwrap(), w1.to_bits());
    assert_eq!(arr[7].as_int().unwrap(), (w1 + w2).to_bits());
    assert_eq!(arr[8].as_int().unwrap(), (w1 - w2).to_bits());
    assert_eq!(arr[9].as_int().unwrap(), (-w2).to_bits());
    assert_eq!(arr[10].as_int().unwrap(), w1.to_int_floor());
    assert_eq!(arr[11].as_int().unwrap(), w1.to_int_trunc());
    assert_eq!(
        arr[12].as_int().unwrap(),
        i64::from(w2.to_fixed_saturating().to_bits())
    );
    assert!(arr[13].as_bool().unwrap());
    assert!(arr[14].as_bool().unwrap());
    assert!(arr[15].as_bool().unwrap());

    // WorldFixed * WorldFixed and WorldFixed / WorldFixed MUST be rejected (zero-i128 invariant).
    for forbidden in [
        "world_fixed(10) * world_fixed(20)",
        "world_fixed(10) / world_fixed(2)",
        "world_fixed(10) * fixed(2)",
        "world_fixed(10) / fixed(2)",
        "world_fixed(10) * 2",
    ] {
        let compiled = host.compile(forbidden).expect("compiles");
        let err = host
            .eval_dynamic(&compiled)
            .expect_err("WorldFixed mul/div must be rejected");
        assert_eq!(err.code(), ScriptErrorCode::NotFound, "case: {forbidden}");
    }
}

#[test]
fn tier1_angle_bam_matches_rust_bit_for_bit() {
    let host = default_host();

    let script = host
        .compile(
            r#"
            let a = angle_deg(90);
            let b = angle_deg(270);
            let c = angle_deg_fixed(fixed_ratio(45, 1));
            let d = angle_bits(0xC000_0000);
            let wrap_sum = a + b;
            let wrap_diff = a - b;
            let neg = -c;
            [
                type_of(a),
                a.to_bits(),
                b.to_bits(),
                c.to_bits(),
                d.to_bits(),
                wrap_sum.to_bits(),
                wrap_diff.to_bits(),
                neg.to_bits(),
                c.to_degrees_fixed().to_bits(),
                c.octant(),
                a.quadrant(),
                a.signed_diff(b),
                a.abs_diff(b),
                a.sin_fixed().to_bits(),
                a.cos_fixed().to_bits(),
                b == d,
                a < b,
            ]
            "#,
        )
        .expect("angle script compiles");

    let arr: rhai::Array = host.eval(&script).expect("angle script runs").value;
    let a = Angle::from_degrees_int(90);
    let b = Angle::from_degrees_int(270);
    let c = Angle::from_degrees_fixed(Fixed::from_int(45));
    let d = Angle::from_bits(0xC000_0000);

    assert_eq!(arr[0].clone().cast::<String>(), "Angle");
    assert_eq!(arr[1].as_int().unwrap(), i64::from(a.to_bits()));
    assert_eq!(arr[2].as_int().unwrap(), i64::from(b.to_bits()));
    assert_eq!(arr[3].as_int().unwrap(), i64::from(c.to_bits()));
    assert_eq!(arr[4].as_int().unwrap(), i64::from(d.to_bits()));
    assert_eq!(arr[5].as_int().unwrap(), i64::from((a + b).to_bits()));
    assert_eq!(arr[6].as_int().unwrap(), i64::from((a - b).to_bits()));
    assert_eq!(arr[7].as_int().unwrap(), i64::from((-c).to_bits()));
    assert_eq!(
        arr[8].as_int().unwrap(),
        i64::from(c.to_degrees_fixed().to_bits())
    );
    assert_eq!(arr[9].as_int().unwrap(), i64::from(c.octant()));
    assert_eq!(arr[10].as_int().unwrap(), i64::from(a.quadrant()));
    assert_eq!(arr[11].as_int().unwrap(), i64::from(a.signed_diff(b)));
    assert_eq!(arr[12].as_int().unwrap(), i64::from(a.abs_diff(b)));
    assert_eq!(
        arr[13].as_int().unwrap(),
        i64::from(a.sin().to_fixed().to_bits())
    );
    assert_eq!(
        arr[14].as_int().unwrap(),
        i64::from(a.cos().to_fixed().to_bits())
    );
    assert!(arr[15].as_bool().unwrap());
    assert!(arr[16].as_bool().unwrap());

    for bad in ["angle_bits(-1)", "angle_bits(5_000_000_000)"] {
        let compiled = host.compile(bad).expect("compiles");
        let err = host
            .eval_dynamic(&compiled)
            .expect_err("out-of-range angle_bits must error");
        assert_eq!(err.code(), ScriptErrorCode::ArithmeticError, "case: {bad}");
    }
}

#[test]
fn tier1_fx_vec3_matches_rust_bit_for_bit() {
    let host = default_host();

    let script = host
        .compile(
            r#"
            let v1 = fx_vec3_ints(3, 4, 0);
            let v2 = fx_vec3(fixed(1), fixed(-2), fixed(5));
            let s = fx_vec3_splat(fixed(2));
            let m = fx_vec3_ints(1, 2, 3);
            m.x = fixed(10);
            m.y = fixed(20);
            m.z = fixed(30);
            let add = v1 + v2;
            let sub = v1 - v2;
            let neg = -v2;
            let scaled_r = v1 * fixed(2);
            let scaled_l = fixed(2) * v1;
            let div = v1 / fixed(2);
            let cross = v1.cross(v2);
            let norm = v1.normalize_or_zero();
            [
                type_of(v1),
                add.x.to_bits(), add.y.to_bits(), add.z.to_bits(),
                sub.x.to_bits(), sub.y.to_bits(), sub.z.to_bits(),
                neg.x.to_bits(), neg.y.to_bits(), neg.z.to_bits(),
                scaled_r == scaled_l,
                div.x.to_bits(), div.y.to_bits(),
                v1.dot(v2).to_bits(),
                cross.x.to_bits(), cross.y.to_bits(), cross.z.to_bits(),
                v1.length().to_bits(),
                v1.length_sq().to_bits(),
                v1.distance(v2).to_bits(),
                norm.x.to_bits(), norm.y.to_bits(), norm.z.to_bits(),
                m.x.to_bits(), m.y.to_bits(), m.z.to_bits(),
                s.component_mul(v2).y.to_bits(),
                v1 != v2,
            ]
            "#,
        )
        .expect("fx_vec3 script compiles");

    let arr: rhai::Array = host.eval(&script).expect("fx_vec3 script runs").value;
    let v1 = FxVec3::from_ints(3, 4, 0);
    let v2 = FxVec3::from_ints(1, -2, 5);
    let s = FxVec3::splat(Fixed::from_int(2));
    let add = v1 + v2;
    let sub = v1 - v2;
    let neg = -v2;
    let div = v1.saturating_div_scalar(Fixed::from_int(2));
    let cross = v1.cross(v2);
    let norm = v1.normalize_or_zero();

    assert_eq!(arr[0].clone().cast::<String>(), "FxVec3");
    assert_eq!(arr[1].as_int().unwrap(), i64::from(add.x.to_bits()));
    assert_eq!(arr[2].as_int().unwrap(), i64::from(add.y.to_bits()));
    assert_eq!(arr[3].as_int().unwrap(), i64::from(add.z.to_bits()));
    assert_eq!(arr[4].as_int().unwrap(), i64::from(sub.x.to_bits()));
    assert_eq!(arr[5].as_int().unwrap(), i64::from(sub.y.to_bits()));
    assert_eq!(arr[6].as_int().unwrap(), i64::from(sub.z.to_bits()));
    assert_eq!(arr[7].as_int().unwrap(), i64::from(neg.x.to_bits()));
    assert_eq!(arr[8].as_int().unwrap(), i64::from(neg.y.to_bits()));
    assert_eq!(arr[9].as_int().unwrap(), i64::from(neg.z.to_bits()));
    assert!(arr[10].as_bool().unwrap());
    assert_eq!(arr[11].as_int().unwrap(), i64::from(div.x.to_bits()));
    assert_eq!(arr[12].as_int().unwrap(), i64::from(div.y.to_bits()));
    assert_eq!(arr[13].as_int().unwrap(), i64::from(v1.dot(v2).to_bits()));
    assert_eq!(arr[14].as_int().unwrap(), i64::from(cross.x.to_bits()));
    assert_eq!(arr[15].as_int().unwrap(), i64::from(cross.y.to_bits()));
    assert_eq!(arr[16].as_int().unwrap(), i64::from(cross.z.to_bits()));
    assert_eq!(arr[17].as_int().unwrap(), i64::from(v1.length().to_bits()));
    assert_eq!(
        arr[18].as_int().unwrap(),
        i64::from(v1.length_sq().to_bits())
    );
    assert_eq!(
        arr[19].as_int().unwrap(),
        i64::from(v1.distance(v2).to_bits())
    );
    assert_eq!(arr[20].as_int().unwrap(), i64::from(norm.x.to_bits()));
    assert_eq!(arr[21].as_int().unwrap(), i64::from(norm.y.to_bits()));
    assert_eq!(arr[22].as_int().unwrap(), i64::from(norm.z.to_bits()));
    assert_eq!(
        arr[23].as_int().unwrap(),
        i64::from(Fixed::from_int(10).to_bits())
    );
    assert_eq!(
        arr[24].as_int().unwrap(),
        i64::from(Fixed::from_int(20).to_bits())
    );
    assert_eq!(
        arr[25].as_int().unwrap(),
        i64::from(Fixed::from_int(30).to_bits())
    );
    assert_eq!(
        arr[26].as_int().unwrap(),
        i64::from(s.component_mul(v2).y.to_bits())
    );
    assert!(arr[27].as_bool().unwrap());
}

// ============================================================================
// Tier 2 (Integration): Deterministic BTreeMap ordered-map helpers & caps
// ============================================================================

#[test]
fn tier2_ordered_map_helpers_iterate_canonically() {
    let host = default_host();

    let script = host
        .compile(
            r#"
            let m = ordered_map();
            m["zeta"] = 40;
            m["alpha"] = 10;
            m["mu"] = 30;
            m["beta"] = 20;

            let ks = m.ordered_keys();
            let vs = m.ordered_values();
            let es = m.ordered_entries();

            let fold_log = m.ordered_fold("", |acc, k, v| {
                acc + k + ":" + v.to_string() + ";"
            });

            let doubled = m.ordered_map_values(|k, v| v * 2);
            let filtered = m.ordered_filter(|k, v| v >= 25);

            [ks, vs, es, fold_log, doubled, filtered]
            "#,
        )
        .expect("ordered map script compiles");

    let arr: rhai::Array = host.eval(&script).expect("ordered map script runs").value;

    let keys: Vec<String> = arr[0]
        .clone()
        .cast::<rhai::Array>()
        .into_iter()
        .map(|d| d.cast::<String>())
        .collect();
    assert_eq!(keys, vec!["alpha", "beta", "mu", "zeta"]);

    let vals: Vec<i64> = arr[1]
        .clone()
        .cast::<rhai::Array>()
        .into_iter()
        .map(|d| d.as_int().unwrap())
        .collect();
    assert_eq!(vals, vec![10, 20, 30, 40]);

    let entries: Vec<(String, i64)> = arr[2]
        .clone()
        .cast::<rhai::Array>()
        .into_iter()
        .map(|pair| {
            let p = pair.cast::<rhai::Array>();
            (p[0].clone().cast::<String>(), p[1].as_int().unwrap())
        })
        .collect();
    assert_eq!(
        entries,
        vec![
            ("alpha".into(), 10),
            ("beta".into(), 20),
            ("mu".into(), 30),
            ("zeta".into(), 40),
        ]
    );

    assert_eq!(
        arr[3].clone().cast::<String>(),
        "alpha:10;beta:20;mu:30;zeta:40;"
    );

    let doubled: OrderedMap = arr[4].clone().cast();
    let doubled_pairs: Vec<(String, i64)> = doubled
        .into_iter()
        .map(|(k, v)| (k.into(), v.as_int().unwrap()))
        .collect();
    assert_eq!(
        doubled_pairs,
        vec![
            ("alpha".into(), 20),
            ("beta".into(), 40),
            ("mu".into(), 60),
            ("zeta".into(), 80),
        ]
    );

    let filtered: OrderedMap = arr[5].clone().cast();
    let filtered_keys: Vec<String> = filtered.keys().map(|k| k.to_string()).collect();
    assert_eq!(filtered_keys, vec!["mu", "zeta"]);
}

#[test]
fn tier2_ordered_for_each_respects_op_cap_and_order() {
    let limits = ScriptLimits {
        max_operations: 500,
        ..ScriptLimits::default()
    };
    let host = ScriptHost::new(limits).expect("valid limits");

    // Verify ordered_for_each visits keys in deterministic order and propagates errors.
    let stop_script = host
        .compile(
            r#"
            let m = #{ z: 3, a: 1, m: 2 };
            m.ordered_for_each(|k, v| {
                if k == "a" { throw "first-is-a"; }
            });
            "#,
        )
        .expect("compiles");
    let err = host
        .eval_dynamic(&stop_script)
        .expect_err("first visited key must be 'a'");
    assert_eq!(err.code(), ScriptErrorCode::RuntimeError);
    assert!(err.detail().contains("first-is-a"));

    // Verify op cap is enforced inside ordered_for_each callback.
    let spin_script = host
        .compile(
            r#"
            let m = #{ a: 1 };
            m.ordered_for_each(|k, v| {
                loop { let x = v + 1; }
            });
            "#,
        )
        .expect("compiles");
    let err = host
        .eval_dynamic(&spin_script)
        .expect_err("infinite loop inside callback must abort");
    assert_eq!(err.code(), ScriptErrorCode::OpLimitExceeded, "got: {err}");
}

#[test]
fn tier2_ordered_map_helpers_enforce_cumulative_op_and_memory_caps() {
    // Cumulative ops across multiple callback invocations and nested ordered_for_each
    // must abort with OpLimitExceeded (cannot reset num_operations per callback frame).
    let op_limits = ScriptLimits {
        max_operations: 400,
        ..ScriptLimits::default()
    };
    let op_host = ScriptHost::new(op_limits).expect("valid limits");

    let nested_bomb = op_host
        .compile(
            r#"
            let m1 = #{ a: 1, b: 2, c: 3, d: 4 };
            let m2 = #{ a: 1, b: 2, c: 3, d: 4 };
            let m3 = #{ a: 1, b: 2, c: 3, d: 4 };
            m1.ordered_for_each(|k1, v1| {
                m2.ordered_for_each(|k2, v2| {
                    m3.ordered_for_each(|k3, v3| {
                        let s = 0;
                        for i in 0..10 { s += i; }
                    });
                });
            });
            "#,
        )
        .expect("compiles");
    let err = op_host
        .eval_dynamic(&nested_bomb)
        .expect_err("nested ordered_for_each must hit cumulative op cap");
    assert_eq!(err.code(), ScriptErrorCode::OpLimitExceeded, "got: {err}");

    // Ops executed inside ordered_fold must be included in EvalReport::ops_executed.
    let count_script = op_host
        .compile(
            r#"
            let m = #{ a: 1, b: 2, c: 3, d: 4 };
            m.ordered_fold(0, |acc, k, v| {
                let s = acc + v;
                for i in 0..5 { s += i; }
                s
            })
            "#,
        )
        .expect("compiles");
    let rep = op_host
        .eval::<i64>(&count_script)
        .expect("fold within cap succeeds");
    assert_eq!(rep.value, 50);
    assert!(
        rep.ops_executed >= 40,
        "ops_executed ({}) must include callback body ops",
        rep.ops_executed
    );

    // Oversized map built via `m[k] = v` must fail closed up front in helpers,
    // and ordered_map_values must reject cumulative string amplification mid-loop.
    let mem_limits = ScriptLimits {
        max_map_size: 4,
        max_array_size: 8,
        max_string_size: 32,
        ..ScriptLimits::default()
    };
    let mem_host = ScriptHost::new(mem_limits).expect("valid limits");

    for helper in [
        "m.ordered_keys()",
        "m.ordered_values()",
        "m.ordered_entries()",
        "m.ordered_for_each(|k, v| {})",
        "m.ordered_fold(0, |acc, k, v| acc + v)",
        "m.ordered_map_values(|k, v| v)",
        "m.ordered_filter(|k, v| true)",
    ] {
        let src = format!(
            "let m = ordered_map(); for i in 0..6 {{ m[\"k\" + i.to_string()] = i; }} {helper}"
        );
        let compiled = mem_host.compile(&src).expect("compiles");
        let err = mem_host
            .eval_dynamic(&compiled)
            .expect_err("oversized map must fail closed in helper");
        assert_eq!(
            err.code(),
            ScriptErrorCode::MemoryLimitExceeded,
            "helper: {helper}"
        );
    }

    let amp_script = mem_host
        .compile(
            r#"
            let m = #{ a: 1, b: 2, c: 3, d: 4 };
            m.ordered_map_values(|k, v| "123456789012")
            "#,
        )
        .expect("compiles");
    let err = mem_host
        .eval_dynamic(&amp_script)
        .expect_err("cumulative string amplification in ordered_map_values must abort");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);
}

#[test]
fn tier2_ordered_filter_rejects_non_bool_predicate() {
    let host = default_host();
    let script = host
        .compile(r#"#{ a: 1 }.ordered_filter(|k, v| v)"#)
        .expect("compiles");
    let err = host
        .eval_dynamic(&script)
        .expect_err("non-bool predicate must return TypeMismatch");
    assert_eq!(err.code(), ScriptErrorCode::TypeMismatch);
}

// ============================================================================
// Tier 4 (Agent Fuzzing): Deterministic seeded fuzzing of boundary math & maps
// ============================================================================

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = usize::try_from(self.next_u64() % (items.len() as u64)).expect("in bounds");
        &items[idx]
    }
}

#[test]
fn tier4_fuzz_math_boundaries_invalid_types_and_map_mutations_never_panic() {
    let limits = ScriptLimits {
        max_operations: 5_000,
        max_call_levels: 16,
        max_expr_depth: 16,
        max_function_expr_depth: 16,
        max_variables: 32,
        max_functions: 16,
        max_string_size: 1_024,
        max_array_size: 128,
        max_map_size: 64,
        max_source_bytes: 4_096,
        max_strings_interned: 512,
    };
    let host = ScriptHost::new(limits).expect("valid limits");
    let mut rng = SplitMix64(0x5C82_0002_F022_1337);

    let fixed_exprs = [
        "fixed_zero()",
        "fixed_one()",
        "fixed_half()",
        "fixed_min()",
        "fixed_max()",
        "fixed(0)",
        "fixed(32767)",
        "fixed(-32768)",
        "fixed(1_000_000_000)",
        "fixed_bits(0)",
        "fixed_bits(1)",
        "fixed_bits(-1)",
        "fixed_bits(2147483647)",
        "fixed_bits(-2147483648)",
        "fixed_bits(9_000_000_000)",
        "fixed_ratio(1, 3)",
        "fixed_ratio(-1, 0)",
        "fixed_ratio(2147483647, 1)",
    ];
    let world_exprs = [
        "world_fixed(0)",
        "world_fixed(1_000_000)",
        "world_fixed(-1_000_000)",
        "world_fixed(9223372036854775807)",
        "world_fixed_bits(0)",
        "world_fixed_bits(-1)",
        "world_fixed_bits(9223372036854775807)",
        "world_fixed_from_fixed(fixed_max())",
    ];
    let angle_exprs = [
        "angle_deg(0)",
        "angle_deg(90)",
        "angle_deg(-45)",
        "angle_deg(720)",
        "angle_deg(9223372036854775807)",
        "angle_bits(0)",
        "angle_bits(4294967295)",
        "angle_bits(-5)",
        "angle_bits(5_000_000_000)",
        "angle_deg_fixed(fixed_min())",
    ];
    let vec_exprs = [
        "fx_vec3_ints(0, 0, 0)",
        "fx_vec3_ints(32767, -32768, 1)",
        "fx_vec3_splat(fixed_max())",
        "fx_vec3_splat(fixed_min())",
        "fx_vec3(fixed_one(), fixed_half(), -fixed_one())",
    ];
    let ops = ["+", "-", "*", "/", "==", "!=", "<", "<=", ">", ">="];

    let mut ok_count = 0_u32;
    let mut err_count = 0_u32;

    for i in 0..1_200_u32 {
        let src = match i % 6 {
            0 => {
                // Random Fixed binary expression
                let a = rng.pick(&fixed_exprs);
                let b = rng.pick(&fixed_exprs);
                let op = rng.pick(&ops);
                format!("({a}) {op} ({b})")
            }
            1 => {
                // Random WorldFixed binary expression (including forbidden * and /)
                let a = rng.pick(&world_exprs);
                let b = rng.pick(&world_exprs);
                let op = rng.pick(&ops);
                format!("({a}) {op} ({b})")
            }
            2 => {
                // Random Angle expression
                let a = rng.pick(&angle_exprs);
                let b = rng.pick(&angle_exprs);
                let op = rng.pick(&ops);
                format!("(({a}) {op} ({b}))")
            }
            3 => {
                // Random FxVec3 + Fixed expression
                let v1 = rng.pick(&vec_exprs);
                let v2 = rng.pick(&vec_exprs);
                let s = rng.pick(&fixed_exprs);
                let op = rng.pick(&ops);
                format!(
                    "let a = {v1}; let b = {v2}; let s = {s}; a.dot(b) + (a.cross(b).length()); a {op} s"
                )
            }
            4 => {
                // Cross-type invalid pairings
                let a = rng.pick(&world_exprs);
                let b = rng.pick(&angle_exprs);
                let c = rng.pick(&vec_exprs);
                let op = rng.pick(&ops);
                if rng.next_u64().is_multiple_of(2) {
                    format!("({a}) {op} ({b})")
                } else {
                    format!("({b}) {op} ({c})")
                }
            }
            _ => {
                // Random ordered map mutations & helper calls
                let k1 = format!("k{}", rng.next_u64() % 11);
                let k2 = format!("k{}", rng.next_u64() % 11);
                let k3 = format!("k{}", rng.next_u64() % 11);
                let v1 = rng.pick(&fixed_exprs);
                let v2 = rng.pick(&world_exprs);
                let v3 = rng.pick(&angle_exprs);
                match rng.next_u64() % 4 {
                    0 => format!(
                        "let m = ordered_map(); m[\"{k1}\"] = {v1}; m[\"{k2}\"] = {v2}; m[\"{k3}\"] = {v3}; m.ordered_entries()"
                    ),
                    1 => format!(
                        "let m = ordered_map(); m[\"{k1}\"] = {v1}; m[\"{k2}\"] = {v1}; m.ordered_fold(fixed_zero(), |acc, k, v| acc + v)"
                    ),
                    2 => format!(
                        "let m = ordered_map(); m[\"{k1}\"] = {v1}; m[\"{k2}\"] = {v2}; m.ordered_filter(|k, v| k >= \"{k3}\")"
                    ),
                    _ => format!(
                        "let m = ordered_map(); m[\"{k1}\"] = {v1}; m.ordered_filter(|k, v| 123)"
                    ),
                }
            }
        };

        match host.compile(&src) {
            Err(e) => {
                assert_ne!(e.code(), ScriptErrorCode::InternalError);
                err_count += 1;
            }
            Ok(compiled) => match host.eval_dynamic(&compiled) {
                Ok(_) => ok_count += 1,
                Err(e) => {
                    assert_ne!(
                        e.code(),
                        ScriptErrorCode::InternalError,
                        "unexpected InternalError on `{src}`: {e}"
                    );
                    err_count += 1;
                }
            },
        }
    }

    assert!(ok_count > 100, "fuzzer must exercise valid expressions");
    assert!(err_count > 100, "fuzzer must exercise typed error paths");
}
