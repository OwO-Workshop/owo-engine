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

/// Executes `SCRP-02` zero-float/zero-`i128` math (`Fixed`, `WorldFixed`,
/// `Angle` BAM, `FxVec3`) and `BTreeMap` ordered-map helpers, folding every
/// output, error code, key order, and exact `ops_executed` count into a
/// single 64-bit digest.
pub fn run_scrp02_parity_corpus() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let host = owo_engine_script::ScriptHost::new(owo_engine_script::ScriptLimits::default())
        .expect("default limits");

    // 1. Math types bit-exact arithmetic + methods + ops count.
    let math_script = host
        .compile(
            r#"
            let a = fixed(12) + fixed_half();
            let b = fixed_ratio(-7, 4);
            let f_res = ((a * b) + (a / b) - (-b)).clamp(fixed(-100), fixed(100));
            let w1 = world_fixed(1_000_000) + fixed_ratio(3, 2);
            let w2 = world_fixed(999_990);
            let rebased = w1.rebase_to_fixed(w2);
            let ang = angle_deg(90) + angle_deg_fixed(fixed(45)) - angle_bits(0x1000_0000);
            let v1 = fx_vec3_ints(3, 4, 0);
            let v2 = fx_vec3(fixed(1), fixed(-2), fixed(5));
            let cross = v1.cross(v2);
            let norm = v1.normalize_or_zero();
            [
                f_res.to_bits(),
                (fixed_max() + fixed_one()).to_bits(),
                (fixed_one() / fixed_zero()).to_bits(),
                w1.to_bits(),
                rebased.to_bits(),
                ang.to_bits(),
                ang.sin_fixed().to_bits(),
                ang.cos_fixed().to_bits(),
                v1.dot(v2).to_bits(),
                cross.x.to_bits(),
                cross.y.to_bits(),
                cross.z.to_bits(),
                v1.distance(v2).to_bits(),
                norm.x.to_bits(),
                norm.y.to_bits(),
            ]
            "#,
        )
        .expect("math parity script compiles");
    let math_rep: owo_engine_script::EvalReport<Vec<owo_engine_script::Dynamic>> =
        host.eval(&math_script).expect("math parity script runs");
    hash = fnv1a_u64(hash, math_rep.ops_executed);
    for item in math_rep.value {
        hash = fnv1a_i64(hash, item.as_int().expect("math bit int"));
    }

    // 2. Rejections (WorldFixed * WorldFixed, out-of-range bits, div-by-zero ratio).
    for bad in [
        "world_fixed(10) * world_fixed(20)",
        "world_fixed(10) / world_fixed(2)",
        "fixed_bits(3_000_000_000)",
        "fixed_ratio(1, 0)",
        "angle_bits(-1)",
    ] {
        let compiled = host.compile(bad).expect("bad expr compiles");
        let code = host
            .eval_dynamic(&compiled)
            .expect_err("bad expr must fail")
            .code();
        hash = fnv1a_step(hash, code.as_str().as_bytes());
    }

    // 3. Deterministic BTreeMap ordered-map helpers + ops count.
    let map_script = host
        .compile(
            r#"
            let m = ordered_map();
            m["z"] = fixed(3);
            m["a"] = fixed(1);
            m["m"] = fixed(2);
            m["b"] = fixed_half();
            let folded = m.ordered_fold("", |acc, k, v| {
                acc + k + "=" + v.to_bits().to_string() + ";"
            });
            let scaled = m.ordered_map_values(|k, v| v * fixed(2));
            let kept = scaled.ordered_filter(|k, v| v >= fixed(2));
            let entries = kept.ordered_entries();
            [folded, kept.ordered_keys(), entries]
            "#,
        )
        .expect("map helper parity script compiles");
    let map_rep: owo_engine_script::EvalReport<Vec<owo_engine_script::Dynamic>> = host
        .eval(&map_script)
        .expect("map helper parity script runs");
    hash = fnv1a_u64(hash, map_rep.ops_executed);
    let folded_str = map_rep.value[0].clone().cast::<String>();
    hash = fnv1a_step(hash, folded_str.as_bytes());
    for key in map_rep.value[1]
        .clone()
        .cast::<Vec<owo_engine_script::Dynamic>>()
    {
        hash = fnv1a_step(hash, key.cast::<String>().as_bytes());
    }
    for pair in map_rep.value[2]
        .clone()
        .cast::<Vec<owo_engine_script::Dynamic>>()
    {
        let p = pair.cast::<Vec<owo_engine_script::Dynamic>>();
        hash = fnv1a_step(hash, p[0].clone().cast::<String>().as_bytes());
        let fx: owo_engine_script::Fixed = p[1].clone().cast();
        hash = fnv1a_i64(hash, i64::from(fx.to_bits()));
    }

    hash
}

/// Executes `SCRP-04` deterministic substream RNG (`blake3` -> `ChaCha8Rng`),
/// Rhai `substream_rng(...)` / `query.rng(...)`, and unbiased range draws,
/// folding all outputs and op counts into a single 64-bit digest.
pub fn run_scrp04_parity_corpus() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;

    let mut rng_a = owo_engine_script::SubstreamRng::new(0x5EED_CAFE, 0, "terrain");
    let mut rng_b = owo_engine_script::SubstreamRng::new(0x5EED_CAFE, 0, "spawns");
    for _ in 0..8 {
        hash = fnv1a_u64(hash, rng_a.next_u64());
        hash = fnv1a_i64(hash, rng_b.range_i64(-1_000, 1_000).expect("valid range"));
        hash = fnv1a_i64(hash, i64::from(rng_b.next_fixed_unit().to_bits()));
    }

    let host = owo_engine_script::ScriptHost::new(owo_engine_script::ScriptLimits::default())
        .expect("host");
    let script = host
        .compile(
            r#"
            let a = substream_rng(42, 7, "alpha");
            let b = substream_rng(42, 7, "beta");
            let acc = 0;
            for i in 0..8 {
                acc += a.range(-500, 500);
                acc += b.next_fixed().to_bits();
            }
            acc
            "#,
        )
        .expect("scrp04 parity script compiles");
    let rep: owo_engine_script::EvalReport<i64> =
        host.eval(&script).expect("scrp04 parity script runs");
    hash = fnv1a_u64(hash, rep.ops_executed);
    hash = fnv1a_i64(hash, rep.value);

    hash
}

/// Executes `SCRP-05` `blake3` AST cache, between-tick hot-reload with LKG
/// preservation, and deterministic fault quarantine, folding all hashes,
/// cache stats, emitted commands, and op counts into a single 64-bit digest.
pub fn run_scrp05_parity_corpus() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;

    let mut rt = owo_engine_script::ScriptRuntime::new(
        owo_engine_script::ScriptLimits::default(),
        owo_engine_script::CommandBufferLimits::default(),
    )
    .expect("runtime")
    .with_fault_policy(owo_engine_script::FaultPolicy::Quarantine)
    .with_ast_cache_capacity(4)
    .expect("cache cap");

    let sid_a = owo_engine_script::ScriptId::try_new("a_hot").expect("sid a");
    let sid_b = owo_engine_script::ScriptId::try_new("b_faulty").expect("sid b");
    let v1 = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 10 }); }";
    let v2 = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 25 }); }";
    let faulty = "fn on_tick(q, cmds) { cmds.emit(\"bad\", #{ delta: 9 }); let z = 1 / 0; }";

    rt.register_script(sid_a.clone(), v1).expect("reg a");
    rt.register_script(sid_b.clone(), faulty).expect("reg b");

    let header = owo_engine_sim::SimHeader::new(77, [0x42; 32]);
    let query = owo_engine_script::ScriptQueryView::builder(&header, [0x11; 32], [0x22; 32]).build();

    // Tick 1: a emits 10, b faults and gets quarantined.
    let rep1 = rt
        .dispatch_hook(&owo_engine_script::HookInvocation::Tick, &query)
        .expect("tick 1");
    hash = fnv1a_u64(hash, rep1.total_ops);
    hash = fnv1a_u64(hash, u64::try_from(rep1.commands.len()).expect("len"));
    hash = fnv1a_u64(hash, u64::try_from(rt.last_tick_faults().len()).expect("faults"));

    // Stage syntax error -> LKG preserved.
    let bad = rt
        .stage_reload(sid_a.clone(), "fn on_tick(q, cmds) { let x = ; }")
        .expect("stage bad");
    hash = fnv1a_u64(
        hash,
        u64::from(matches!(
            bad,
            owo_engine_script::ReloadStageOutcome::RejectedPreservedLkg(_)
        )),
    );

    // Stage v2 -> swap -> tick -> revert to v1 (cache hit!) -> swap -> tick.
    let _ = rt.stage_reload(sid_a.clone(), v2).expect("stage v2");
    let applied_v2 = rt.apply_pending_swaps();
    hash = fnv1a_step(hash, &applied_v2[0].new_hash);
    hash = fnv1a_u64(hash, u64::from(applied_v2[0].cache_hit));

    let rep2 = rt
        .dispatch_hook(&owo_engine_script::HookInvocation::Tick, &query)
        .expect("tick 2");
    hash = fnv1a_u64(hash, rep2.total_ops);

    let _ = rt.stage_reload(sid_a, v1).expect("stage v1 hit");
    let applied_v1 = rt.apply_pending_swaps();
    hash = fnv1a_step(hash, &applied_v1[0].new_hash);
    hash = fnv1a_u64(hash, u64::from(applied_v1[0].cache_hit));

    let stats = rt.ast_cache_stats();
    hash = fnv1a_u64(hash, stats.hits);
    hash = fnv1a_u64(hash, stats.misses);
    hash = fnv1a_u64(hash, stats.evictions);

    hash
}
