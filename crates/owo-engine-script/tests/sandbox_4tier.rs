//! 4-tier verification suite for `owo-engine-script` (`SCRP-01`, `RULE-030`).
//!
//! - Tier 1 (Unit): infinite loops, deep recursion, memory bombs (runtime,
//!   compile-time literals, nested cumulative maps, closure captures), float
//!   literals, blocked FS/net/clock/eval/import bindings, transactional scope
//!   rollback, and invalid zero-cap configs (all 11 fields).
//! - Tier 2 (Integration): `BTreeMap`-backed ordered maps, `Scope` & `call_fn`
//!   round-trips, and safe host extension without weakening sandbox caps.
//! - Tier 3 (Sim): repeated multi-tick scripted workloads produce bit-exact
//!   outputs and identical `ops_executed` traces across runs and fresh hosts.
//! - Tier 4 (Agent Fuzzing): adversarial and seeded malformed Rhai payloads
//!   (nested closures, huge arrays/maps, deep expressions, Unicode/NUL edge
//!   cases) proving sandbox caps hold with zero host panics.

use owo_engine_script::{
    Dynamic, EvalReport, Module, OrderedMap, Scope, ScriptErrorCode, ScriptHost, ScriptLimits,
};

fn tight_limits() -> ScriptLimits {
    ScriptLimits {
        max_operations: 2_000,
        max_call_levels: 16,
        max_expr_depth: 16,
        max_function_expr_depth: 16,
        max_variables: 64,
        max_functions: 32,
        max_string_size: 256,
        max_array_size: 64,
        max_map_size: 32,
        max_source_bytes: 4_096,
        max_strings_interned: 128,
    }
}

#[test]
fn tier1_infinite_loop_aborts_with_op_limit() {
    let host = ScriptHost::new(tight_limits()).expect("valid tight limits");
    let script = host
        .compile("let i = 0; loop { i += 1; }")
        .expect("loop script compiles");

    let err = host
        .eval_dynamic(&script)
        .expect_err("infinite loop must abort");
    assert_eq!(err.code(), ScriptErrorCode::OpLimitExceeded);
}

#[test]
fn tier1_deep_recursion_aborts_with_stack_overflow() {
    let host = ScriptHost::new(tight_limits()).expect("valid tight limits");
    let script = host
        .compile("fn dive(n) { dive(n + 1) } dive(0)")
        .expect("recursive script compiles");

    let err = host
        .eval_dynamic(&script)
        .expect_err("deep recursion must abort");
    assert_eq!(err.code(), ScriptErrorCode::StackOverflow);
}

#[test]
fn tier1_memory_bombs_abort_with_memory_limit() {
    let host = ScriptHost::new(tight_limits()).expect("valid tight limits");

    // String doubling bomb.
    let str_bomb = host
        .compile("let s = \"aaaaaaaa\"; loop { s += s; }")
        .expect("string bomb compiles");
    let err = host
        .eval_dynamic(&str_bomb)
        .expect_err("string bomb must abort");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);

    // Array growth bomb.
    let arr_bomb = host
        .compile("let a = []; for i in 0..500 { a.push(i); } a")
        .expect("array bomb compiles");
    let err = host
        .eval_dynamic(&arr_bomb)
        .expect_err("array bomb must abort");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);

    // Map growth bomb via index assignment.
    let map_bomb = host
        .compile("let m = #{}; for i in 0..200 { m[\"k\" + i] = i; } m")
        .expect("map bomb compiles");
    let err = host
        .eval_dynamic(&map_bomb)
        .expect_err("map bomb must abort");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);

    // Nested cumulative map bomb (8 outer x 10 inner = 80 > max_map_size 32).
    let nested_map_bomb = host
        .compile(
            r#"
            let outer = #{};
            for i in 0..8 {
                let inner = #{};
                for j in 0..10 {
                    inner["v" + j] = j;
                }
                outer["g" + i] = inner;
            }
            outer
            "#,
        )
        .expect("nested map bomb compiles");
    let err = host
        .eval_dynamic(&nested_map_bomb)
        .expect_err("cumulative nested map bomb must abort");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);

    // Closure-captured oversized map must not escape via FnPtr::curry().
    let closure_bomb = host
        .compile("let m = #{}; for i in 0..40 { m[\"k\" + i] = i; } || m")
        .expect("closure bomb compiles");
    let err = host
        .eval_dynamic(&closure_bomb)
        .expect_err("closure-captured map bomb must abort");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);

    // Compile-time oversized array and map literals fail with MemoryLimitExceeded.
    let big_arr_lit = format!("[{}]", "1,".repeat(100));
    let err = host
        .compile(&big_arr_lit)
        .expect_err("oversized array literal must fail");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);

    let big_map_lit = format!(
        "#{{{}}}",
        (0..40)
            .map(|i| format!("k{i}: {i}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let err = host
        .compile(&big_map_lit)
        .expect_err("oversized map literal must fail");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);

    // Oversized source payload rejected before parsing.
    let huge_src = "let x = 1;\n".repeat(1_000);
    let err = host
        .compile(&huge_src)
        .expect_err("oversized source must be rejected");
    assert_eq!(err.code(), ScriptErrorCode::SourceTooLarge);
}

#[test]
fn tier1_scope_is_transactional_on_post_eval_memory_limit() {
    let host = ScriptHost::new(tight_limits()).expect("valid tight limits");
    let script = host
        .compile("let m = #{}; for i in 0..40 { m[\"k\" + i] = i; } 1")
        .expect("script compiles");

    let mut scope = Scope::new();
    scope.push("safe", 7_i64);

    let err = host
        .eval_with_scope::<i64>(&mut scope, &script)
        .expect_err("oversized scope binding must abort");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);
    assert_eq!(scope.get_value::<i64>("safe"), Some(7));
    assert!(
        scope.get("m").is_none(),
        "failed eval must not commit oversized binding into caller scope"
    );
}

#[test]
fn tier1_float_literals_abort_with_float_forbidden() {
    let host = ScriptHost::new(tight_limits()).expect("valid tight limits");

    for src in [
        "let x = 1.5;",
        "0.25 + 1",
        "let y = 3.14159;",
        "let z = 1e5;",
        "let w = 1E-3;",
    ] {
        let err = host
            .compile(src)
            .expect_err("float literal must be rejected under no_float");
        assert_eq!(
            err.code(),
            ScriptErrorCode::FloatLiteralForbidden,
            "source `{src}` returned unexpected error: {err}"
        );
    }

    // Invalid numeric property access on a digit-ending identifier is ParseError,
    // not FloatLiteralForbidden.
    let err = host
        .compile("let a1 = #{}; a1.2")
        .expect_err("invalid property access must fail to compile");
    assert_eq!(err.code(), ScriptErrorCode::ParseError);

    // Legitimate integer method calls and range operators must still work.
    let valid = host
        .compile("let sum = 0; for i in 0..5 { sum += i; } sum.abs()")
        .expect("integer range and method call compile");
    let report: EvalReport<i64> = host.eval(&valid).expect("valid int script runs");
    assert_eq!(report.value, 10);
    assert!(report.ops_executed > 0);
}

#[test]
fn tier1_sandbox_has_zero_fs_net_clock_eval_bindings() {
    let host = ScriptHost::new(tight_limits()).expect("valid tight limits");

    // Wall-clock `timestamp()` is compiled out via `no_time`.
    let ts = host.compile("timestamp()").expect("call syntax parses");
    let err = host
        .eval_dynamic(&ts)
        .expect_err("timestamp() must not exist");
    assert_eq!(err.code(), ScriptErrorCode::NotFound);

    // Dynamic `eval` is disabled on the host.
    let eval_call = host.compile("eval(\"1 + 1\")");
    match eval_call {
        Err(err) => assert_eq!(err.code(), ScriptErrorCode::ParseError),
        Ok(script) => {
            let err = host
                .eval_dynamic(&script)
                .expect_err("eval() must not execute");
            assert_eq!(err.code(), ScriptErrorCode::NotFound);
        }
    }

    // Module `import` (and FileModuleResolver) is compiled out via `no_module`.
    let import_err = host
        .compile("import \"secret\" as s; s")
        .expect_err("import must be rejected under no_module");
    assert_eq!(import_err.code(), ScriptErrorCode::ParseError);

    // Filesystem / network probe functions do not exist.
    for probe in [
        "open_file(\"/etc/passwd\")",
        "read_file(\"Cargo.toml\")",
        "http_get(\"http://127.0.0.1\")",
    ] {
        let script = host.compile(probe).expect("probe call syntax parses");
        let err = host
            .eval_dynamic(&script)
            .expect_err("host I/O function must not exist");
        assert_eq!(err.code(), ScriptErrorCode::NotFound);
    }

    // `print` / `debug` are silenced deterministic no-ops (identical on native and wasm32).
    let silent = host
        .compile("print(\"silent\"); debug(\"silent\"); 42")
        .expect("print/debug compile");
    let report: EvalReport<i64> = host.eval(&silent).expect("silenced print/debug run");
    assert_eq!(report.value, 42);
}

#[test]
fn tier1_zero_cap_config_fails_closed() {
    let cases = [
        ScriptLimits {
            max_operations: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_call_levels: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_expr_depth: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_function_expr_depth: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_variables: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_functions: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_string_size: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_array_size: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_map_size: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_source_bytes: 0,
            ..ScriptLimits::default()
        },
        ScriptLimits {
            max_strings_interned: 0,
            ..ScriptLimits::default()
        },
    ];
    for bad in cases {
        let err = ScriptHost::new(bad).expect_err("zero cap must fail closed");
        assert_eq!(err.code(), ScriptErrorCode::InvalidConfig);
    }
}

#[test]
fn tier1_arithmetic_errors_and_call_site_positions_are_deterministic() {
    let host = ScriptHost::new(tight_limits()).expect("valid limits");
    let div_zero = host
        .compile("fn bad(a) { a / 0 }\nbad(10)")
        .expect("div zero compiles");
    let err = host
        .eval_dynamic(&div_zero)
        .expect_err("divide by zero must error");
    assert_eq!(err.code(), ScriptErrorCode::ArithmeticError);
    assert!(
        err.line().is_some(),
        "call-site or inner line should be preserved: {err}"
    );

    let overflow = host
        .compile("9223372036854775807 + 1")
        .expect("overflow compiles");
    let err = host
        .eval_dynamic(&overflow)
        .expect_err("i64 overflow must error");
    assert_eq!(err.code(), ScriptErrorCode::ArithmeticError);
}

#[test]
fn tier2_ordered_map_btreemap_iteration_is_deterministic() {
    let host = ScriptHost::new(ScriptLimits::default()).expect("default limits");
    let script = host
        .compile(
            r#"
            let m = #{};
            m["zebra"] = 3;
            m["alpha"] = 1;
            m["middle"] = 2;
            m["beta"] = 4;
            m
            "#,
        )
        .expect("map script compiles");

    let report: EvalReport<OrderedMap> = host.eval(&script).expect("map script runs");
    let keys: Vec<String> = report.value.keys().map(|k| k.to_string()).collect();
    assert_eq!(keys, vec!["alpha", "beta", "middle", "zebra"]);
}

#[test]
fn tier2_compile_and_call_fn_with_scope_roundtrip() {
    let host = ScriptHost::new(ScriptLimits::default()).expect("default limits");
    let script = host
        .compile(
            r#"
            fn step_actor(pos, vel, accel) {
                let next_vel = vel + accel;
                let next_pos = pos + next_vel;
                #{ pos: next_pos, vel: next_vel }
            }
            "#,
        )
        .expect("fn script compiles");

    let mut scope = Scope::new();
    let report: EvalReport<OrderedMap> = host
        .call_fn(&mut scope, &script, "step_actor", (100_i64, 10_i64, -2_i64))
        .expect("call_fn succeeds");

    assert_eq!(
        report.value.get("vel").and_then(|v| v.as_int().ok()),
        Some(8)
    );
    assert_eq!(
        report.value.get("pos").and_then(|v| v.as_int().ok()),
        Some(108)
    );
    assert!(report.ops_executed > 0);
}

#[test]
fn tier2_register_custom_type_and_module_preserves_sandbox() {
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct FixedTick(i64);

    let mut host = ScriptHost::new(tight_limits()).expect("valid tight limits");
    host.register_type::<FixedTick>("FixedTick");

    let mut module = Module::new();
    module.set_native_fn("fixed_tick", |v: i64| Ok(FixedTick(v)));
    module.set_native_fn("raw_value", |t: &mut FixedTick| Ok(t.0));
    host.register_global_module(module);

    let ok_script = host
        .compile("let t = fixed_tick(77); raw_value(t)")
        .expect("custom type script compiles");
    let report: EvalReport<i64> = host.eval(&ok_script).expect("custom type executes");
    assert_eq!(report.value, 77);

    // Sandbox op limit remains enforced after registration.
    let loop_script = host
        .compile("loop { let tmp = fixed_tick(1); }")
        .expect("loop compiles");
    let err = host
        .eval_dynamic(&loop_script)
        .expect_err("op limit still holds");
    assert_eq!(err.code(), ScriptErrorCode::OpLimitExceeded);
}

#[test]
fn tier3_repeated_scripted_tick_workloads_are_bit_exact_with_identical_op_traces() {
    let workload = r#"
        fn tick(state, input_throttle, input_steer) {
            let speed = state["speed"] + input_throttle * 3 - (state["speed"] / 8);
            let yaw = (state["yaw"] + input_steer * 17) % 360;
            let pos = state["pos"] + speed;
            let score = state["score"] + (speed.abs() * 2);
            #{
                pos: pos,
                score: score,
                speed: speed,
                yaw: yaw,
            }
        }
    "#;

    type TickSnapshot = (i64, i64, i64, i64);
    let run_once = || -> (Vec<TickSnapshot>, Vec<u64>) {
        let host = ScriptHost::new(ScriptLimits::default()).expect("default limits");
        let script = host.compile(workload).expect("workload compiles");
        let mut scope = Scope::new();
        let mut state = OrderedMap::new();
        state.insert("pos".into(), Dynamic::from(0_i64));
        state.insert("score".into(), Dynamic::from(0_i64));
        state.insert("speed".into(), Dynamic::from(0_i64));
        state.insert("yaw".into(), Dynamic::from(0_i64));

        let mut outputs = Vec::with_capacity(50);
        let mut op_trace = Vec::with_capacity(50);

        for t in 0..50_i64 {
            let throttle: i64 = if t % 7 == 0 { -1 } else { 2 };
            let steer: i64 = (t % 5) - 2;
            let report: EvalReport<OrderedMap> = host
                .call_fn(&mut scope, &script, "tick", (state, throttle, steer))
                .expect("tick succeeds");
            state = report.value;
            let tuple = (
                state["pos"].as_int().expect("pos"),
                state["score"].as_int().expect("score"),
                state["speed"].as_int().expect("speed"),
                state["yaw"].as_int().expect("yaw"),
            );
            outputs.push(tuple);
            op_trace.push(report.ops_executed);
        }

        (outputs, op_trace)
    };

    let (baseline_out, baseline_ops) = run_once();
    for _ in 0..5 {
        let (out, ops) = run_once();
        assert_eq!(out, baseline_out, "tick outputs must be bit-exact");
        assert_eq!(ops, baseline_ops, "op-counter traces must be identical");
    }
    assert!(baseline_ops.iter().all(|&ops| ops > 0));
}

#[test]
fn tier4_fuzz_hostile_and_malformed_rhai_payloads_hold_caps_zero_panics() {
    let limits = tight_limits();
    let host = ScriptHost::new(limits).expect("valid tight limits");

    // Static adversarial payloads: nested closures, huge literals, deep exprs, Unicode & NUL.
    let adversarial: Vec<String> = vec![
        format!("{}1{}", "(".repeat(128), ")".repeat(128)),
        "let f = |x| |y| |z| x + y + z; f.call(1).call(2).call(3)".to_string(),
        "let a = |x| x + 1; let b = |f, x| f.call(f.call(x)); b.call(a, 1)".to_string(),
        "let a = []; let f = || a; a.push(f); a".to_string(),
        format!("[{}]", "1,".repeat(500)),
        format!(
            "#{{{}}}",
            (0..100)
                .map(|i| format!("k{i}: {i}"))
                .collect::<Vec<_>>()
                .join(",")
        ),
        // Lexical block local map growth stays bounded by max_operations.
        "{ let m = #{}; for i in 0..10000 { m[\"k\" + i] = i; } } 0".to_string(),
        "let s = \"🦀\u{200D}\u{202E}hello\0world\"; s.len()".to_string(),
        "let \u{202E}x = 1;".to_string(),
        "\0\0\0\0".to_string(),
        "fn f(a, b { loop { [1, 2, #{ a: \"unterminated".to_string(),
        "1.0".to_string(),
        "0.0".to_string(),
        "1e10".to_string(),
        "1E-3".to_string(),
        "fn a(n) { b(n + 1) } fn b(n) { a(n + 1) } a(0)".to_string(),
        "let c = 0; for i in 0..1000 { for j in 0..1000 { c += 1; } } c".to_string(),
    ];

    for payload in &adversarial {
        if let Ok(compiled) = host.compile(payload) {
            match host.eval_dynamic(&compiled) {
                Ok(report) => assert!(report.ops_executed <= limits.max_operations),
                Err(err) => assert!(!err.code().as_str().is_empty()),
            }
        }
    }

    // Deterministic seeded xorshift64 token-soup fuzzer (500 cases).
    let tokens = [
        "let ", "fn ", "loop ", "for ", "in ", "0..999 ", "{", "}", "(", ")", "[", "]", "#{",
        "|x| ", "x", "y", "+", "-", "*", "/", ".", "1", "0", "1.5", "\"a\"", " ", ";", "\n", "\0",
        "🦀",
    ];
    let mut seed: u64 = 0x5EED_C0DE_1101_2026;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for _ in 0..500 {
        let len = usize::try_from(next_u64() % 48).unwrap_or(0) + 1;
        let mut src = String::with_capacity(len * 4);
        for _ in 0..len {
            let idx =
                usize::try_from(next_u64() % u64::try_from(tokens.len()).unwrap_or(1)).unwrap_or(0);
            src.push_str(tokens[idx]);
        }
        if let Ok(compiled) = host.compile(&src) {
            match host.eval_dynamic(&compiled) {
                Ok(report) => assert!(report.ops_executed <= limits.max_operations),
                Err(err) => assert!(!err.code().as_str().is_empty()),
            }
        }
    }
}
