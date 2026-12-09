// Shared deterministic parity corpus included by both native tests and the
// standalone `wasm32-unknown-unknown` cdylib probe.

fn fnv1a_step(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn fnv1a_u64(hash: u64, value: u64) -> u64 {
    fnv1a_step(hash, &value.to_le_bytes())
}

fn fnv1a_i64(hash: u64, value: i64) -> u64 {
    fnv1a_step(hash, &value.to_le_bytes())
}

/// Executes sandbox error checks, `BTreeMap` key ordering, and a 50-tick
/// stateful scripted workload, folding every output, error code, and exact
/// `ops_executed` count into a single 64-bit digest.
pub fn run_scrp01_parity_corpus() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;

    let limits = owo_engine_script::ScriptLimits {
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
    };
    let host = owo_engine_script::ScriptHost::new(limits).expect("valid limits");

    // 1. Deterministic sandbox abort codes across targets.
    let error_cases = [
        "let x = 1.5;",
        "loop { let i = 1; }",
        "fn dive(n) { dive(n + 1) } dive(0)",
        "let a = []; for i in 0..200 { a.push(i); } a",
        "timestamp()",
        "10 / 0",
    ];
    for src in error_cases {
        let code = match host.compile(src) {
            Err(e) => e.code(),
            Ok(compiled) => host
                .eval_dynamic(&compiled)
                .expect_err("error case must fail")
                .code(),
        };
        hash = fnv1a_step(hash, code.as_str().as_bytes());
    }

    // 2. Deterministic BTreeMap key order + ops count.
    let map_script = host
        .compile("let m = #{}; m[\"z\"] = 3; m[\"a\"] = 1; m[\"m\"] = 2; m")
        .expect("map compiles");
    let map_rep: owo_engine_script::EvalReport<owo_engine_script::OrderedMap> =
        host.eval(&map_script).expect("map eval");
    hash = fnv1a_u64(hash, map_rep.ops_executed);
    for (k, v) in &map_rep.value {
        hash = fnv1a_step(hash, k.as_bytes());
        hash = fnv1a_i64(hash, v.as_int().expect("int value"));
    }

    // 3. 50-tick stateful workload + exact op-counter trace.
    let default_host =
        owo_engine_script::ScriptHost::new(owo_engine_script::ScriptLimits::default())
            .expect("default limits");
    let tick_script = default_host
        .compile(
            r#"
            fn tick(state, throttle, steer) {
                let speed = state["speed"] + throttle * 3 - (state["speed"] / 8);
                let yaw = (state["yaw"] + steer * 17) % 360;
                let pos = state["pos"] + speed;
                let score = state["score"] + (speed.abs() * 2);
                #{ pos: pos, score: score, speed: speed, yaw: yaw }
            }
            "#,
        )
        .expect("tick script compiles");

    let mut scope = owo_engine_script::Scope::new();
    let mut state = owo_engine_script::OrderedMap::new();
    state.insert("pos".into(), owo_engine_script::Dynamic::from(0_i64));
    state.insert("score".into(), owo_engine_script::Dynamic::from(0_i64));
    state.insert("speed".into(), owo_engine_script::Dynamic::from(0_i64));
    state.insert("yaw".into(), owo_engine_script::Dynamic::from(0_i64));

    for t in 0..50_i64 {
        let throttle: i64 = if t % 7 == 0 { -1 } else { 2 };
        let steer: i64 = (t % 5) - 2;
        let rep: owo_engine_script::EvalReport<owo_engine_script::OrderedMap> = default_host
            .call_fn(&mut scope, &tick_script, "tick", (state, throttle, steer))
            .expect("tick succeeds");
        state = rep.value;
        hash = fnv1a_u64(hash, rep.ops_executed);
        for key in ["pos", "score", "speed", "yaw"] {
            hash = fnv1a_i64(hash, state[key].as_int().expect("tick field"));
        }
    }

    hash
}
