//! 4-tier verification suite for `SCRP-04`: deterministic substream RNG
//! (`blake3(world_seed || tick_count || stream_id)` -> `ChaCha8Rng`), pure
//! tick-0 procgen recipe runner, and 1,000x headless deterministic AI bot
//! `on_input` seam.

use bytemuck::{Pod, Zeroable};
use owo_engine_script::{
    BotRunner, CommandBufferLimits, CommandValue, Fixed, OrderedMap, ProcgenRunner,
    ScriptErrorCode, ScriptHost, ScriptId, ScriptLimits, ScriptQueryView, ScriptQueryViewBuilder,
    ScriptedInput, StampedCommand, SubstreamRng,
};
use owo_engine_sim::{SimDriver, SimHeader, World};

// ============================================================================
// Layer 2 Test World (`#[repr(C)]`, zero padding, deterministic POD)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct BotWorld {
    header: SimHeader,
    pos_x: i64,
    pos_y: i64,
    vel_x: i64,
    vel_y: i64,
    throttle: i64,
    steer: i64,
    terrain_checksum: u64,
    spawn_count: u64,
    bot_decisions: u64,
    last_step_counter: i64,
    corrupt_tick_on_step: u64,
}

impl BotWorld {
    fn new(seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(seed, map_hash),
            pos_x: 0,
            pos_y: 0,
            vel_x: 0,
            vel_y: 0,
            throttle: 0,
            steer: 0,
            terrain_checksum: 0,
            spawn_count: 0,
            bot_decisions: 0,
            last_step_counter: 0,
            corrupt_tick_on_step: 0,
        }
    }

    fn populate_query(&self, builder: &mut ScriptQueryViewBuilder) {
        builder
            .set_int("pos_x", self.pos_x)
            .set_int("pos_y", self.pos_y)
            .set_int("vel_x", self.vel_x)
            .set_int("vel_y", self.vel_y);
    }

    fn apply_command(&mut self, stamped: &StampedCommand) {
        let cmd = &stamped.command;
        match cmd.kind.as_str() {
            "procgen.tile" => {
                if let Some(CommandValue::Int(h)) = cmd.payload.get("height") {
                    self.terrain_checksum = self
                        .terrain_checksum
                        .wrapping_mul(0x0000_0100_0000_01b3)
                        .wrapping_add(u64::from_le_bytes(h.to_le_bytes()));
                }
            }
            "procgen.spawn" => {
                if let Some(CommandValue::Int(x)) = cmd.payload.get("x") {
                    self.pos_x = self.pos_x.wrapping_add(*x);
                }
                if let Some(CommandValue::Int(y)) = cmd.payload.get("y") {
                    self.pos_y = self.pos_y.wrapping_add(*y);
                }
                self.spawn_count = self.spawn_count.wrapping_add(1);
            }
            "bot.control" => {
                if let Some(CommandValue::Int(t)) = cmd.payload.get("throttle") {
                    self.throttle = (*t).clamp(-100, 100);
                }
                if let Some(CommandValue::Int(s)) = cmd.payload.get("steer") {
                    self.steer = (*s).clamp(-100, 100);
                }
                if let Some(CommandValue::Int(step)) = cmd.payload.get("step") {
                    self.last_step_counter = *step;
                }
                self.bot_decisions = self.bot_decisions.wrapping_add(1);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NativeTickInput {
    wind_x: i64,
}

impl World for BotWorld {
    type Input = ScriptedInput<NativeTickInput>;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        for stamped in input.commands.as_slice() {
            self.apply_command(stamped);
        }
        self.vel_x = self
            .vel_x
            .saturating_add(self.throttle)
            .saturating_add(input.input.wind_x)
            .clamp(-10_000, 10_000);
        self.vel_y = self.vel_y.saturating_add(self.steer).clamp(-10_000, 10_000);
        self.pos_x = self.pos_x.wrapping_add(self.vel_x);
        self.pos_y = self.pos_y.wrapping_add(self.vel_y);

        if self.corrupt_tick_on_step == 1 {
            // Intentionally skip advancing tick_count so SimDriver rejects the tick.
            return;
        }
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
    }
}

fn sid(name: &str) -> ScriptId {
    ScriptId::try_new(name).expect("valid script id")
}

// ============================================================================
// Tier 1 (Unit, < 1 s): Substream RNG isolation & determinism
// ============================================================================

#[test]
fn tier1_substream_isolation_a_never_perturbs_b() {
    let header = SimHeader::new(0x1234_5678_9ABC_DEF0, [0x42; 32]);
    let rng_state_before = header.rng_state;

    // Baseline draws from stream B without touching stream A.
    let mut b_baseline = SubstreamRng::from_header(&header, "stream_b");
    let expected_b: Vec<u64> = (0..64).map(|_| b_baseline.next_u64()).collect();

    // Consume heavy draws from stream A first, then draw from stream B.
    let mut a = SubstreamRng::from_header(&header, "stream_a");
    for _ in 0..4_096 {
        let _ = a.next_u64();
    }
    let mut b_after_a = SubstreamRng::from_header(&header, "stream_b");
    let actual_b: Vec<u64> = (0..64).map(|_| b_after_a.next_u64()).collect();

    assert_eq!(expected_b, actual_b, "stream A must never perturb stream B");
    assert_eq!(
        header.rng_state, rng_state_before,
        "SubstreamRng derivation must never mutate SimHeader::rng_state"
    );

    // Distinct world_seed, tick_count, or stream_id must derive distinct seeds.
    let s0 = SubstreamRng::derive_seed(1, 0, b"ai");
    let s_diff_seed = SubstreamRng::derive_seed(2, 0, b"ai");
    let s_diff_tick = SubstreamRng::derive_seed(1, 1, b"ai");
    let s_diff_id = SubstreamRng::derive_seed(1, 0, b"ai2");
    let s_empty = SubstreamRng::derive_seed(1, 0, b"");
    assert_ne!(s0, s_diff_seed);
    assert_ne!(s0, s_diff_tick);
    assert_ne!(s0, s_diff_id);
    assert_ne!(s0, s_empty);
}

#[test]
fn tier1_substream_range_bounds_and_errors() {
    let mut rng = SubstreamRng::new(999, 7, "bounds");

    // Invalid bounds fail closed with ArithmeticError.
    assert_eq!(
        rng.range_i64(10, 10).unwrap_err().code(),
        ScriptErrorCode::ArithmeticError
    );
    assert_eq!(
        rng.range_i64(11, 10).unwrap_err().code(),
        ScriptErrorCode::ArithmeticError
    );
    assert_eq!(
        rng.range_fixed(Fixed::from_int(5), Fixed::from_int(5))
            .unwrap_err()
            .code(),
        ScriptErrorCode::ArithmeticError
    );

    // Single-value range always returns `min`.
    for _ in 0..32 {
        assert_eq!(rng.range_i64(-42, -41).unwrap(), -42);
    }

    // Standard range stays strictly inside `[min, max)`.
    for _ in 0..512 {
        let v = rng.range_i64(-10, 10).unwrap();
        assert!((-10..10).contains(&v));
    }

    // Extreme full-span range `[i64::MIN, i64::MAX)` succeeds without overflow/panic.
    for _ in 0..64 {
        let v = rng.range_i64(i64::MIN, i64::MAX).unwrap();
        assert!(v < i64::MAX);
    }

    // Fixed unit and fixed range bounds.
    let lo = Fixed::from_int(-3);
    let hi = Fixed::from_int(7);
    for _ in 0..256 {
        let u = rng.next_fixed_unit();
        assert!(u >= Fixed::ZERO && u < Fixed::ONE);
        let f = rng.range_fixed(lo, hi).unwrap();
        assert!(f >= lo && f < hi);
    }
}

#[test]
fn tier1_rhai_query_rng_isolation_and_global_constructor() {
    let host = ScriptHost::new(ScriptLimits::default()).expect("host");
    let header = SimHeader::new(77_001, [0x11; 32]);
    let query = ScriptQueryView::builder(&header, [0x22; 32], [0x33; 32]).build();

    let script = host
        .compile(
            r#"
            fn check(q) {
                let a = q.rng("alpha");
                for i in 0..50 {
                    a.next_i64();
                }
                let b1 = q.rng("beta");
                let b2 = substream_rng(q.world_seed(), q.tick(), "beta");
                let out = [];
                for i in 0..8 {
                    let v1 = b1.range(-500, 500);
                    let v2 = b2.range(-500, 500);
                    if v1 != v2 { throw "mismatch"; }
                    out.push(v1);
                }
                out
            }
            "#,
        )
        .expect("compile");

    let mut scope = owo_engine_script::Scope::new();
    let rep = host
        .call_fn::<rhai::Array>(&mut scope, &script, "check", (query,))
        .expect("check succeeds");

    // Verify exact match with Rust SubstreamRng.
    let mut rust_b = SubstreamRng::from_header(&header, "beta");
    for (idx, val) in rep.value.iter().enumerate() {
        let expected = rust_b.range_i64(-500, 500).unwrap();
        assert_eq!(
            val.as_int().expect("i64"),
            expected,
            "draw {idx} diverged between Rhai and Rust"
        );
    }

    // Negative tick in global constructor fails closed with ArithmeticError.
    let bad = host
        .compile(r#"substream_rng(1, -1, "bad")"#)
        .expect("compile bad");
    assert_eq!(
        host.eval_dynamic(&bad).unwrap_err().code(),
        ScriptErrorCode::ArithmeticError
    );
}

// ============================================================================
// Tier 2 (Integration, 1–5 s): Pure tick-0 procgen & headless AI bot wiring
// ============================================================================

#[test]
fn tier2_procgen_runner_pure_tick0_and_simdriver_bootstrap() {
    let mut runner = ProcgenRunner::new(ScriptLimits::default(), CommandBufferLimits::default())
        .expect("runner");

    // Register out of lexicographical order to confirm canonical ScriptId sorting.
    runner
        .register_recipe(
            sid("20_spawns"),
            r#"
            fn on_procgen(q, cmds) {
                let r = q.rng("spawns");
                for i in 0..4 {
                    cmds.emit("procgen.spawn", #{
                        x: r.range(-100, 100),
                        y: r.range(-100, 100),
                    });
                }
            }
            "#,
        )
        .expect("register spawns");

    runner
        .register_recipe(
            sid("10_terrain"),
            r#"
            fn on_procgen(q, cmds) {
                let r = q.rng("terrain");
                for i in 0..8 {
                    cmds.emit("procgen.tile", #{ height: r.range(0, 64) });
                }
            }
            "#,
        )
        .expect("register terrain");

    // Recipe missing `on_procgen` fails closed at registration.
    let missing_err = runner
        .register_recipe(sid("99_invalid"), "fn helper() { 1 }")
        .unwrap_err();
    assert_eq!(missing_err.code(), ScriptErrorCode::NotFound);

    // Pure run_on_world never mutates World or SimHeader::rng_state.
    let world = BotWorld::new(0xCAFE_1234, [0xAB; 32]);
    let hash_before = world.state_hash();
    let rng_before = world.header.rng_state;

    let out1 = runner
        .run_on_world(&world, BotWorld::populate_query)
        .expect("tick-0 procgen");
    let out2 = runner
        .run_on_world(&world, BotWorld::populate_query)
        .expect("repeat tick-0 procgen");

    assert_eq!(world.state_hash(), hash_before, "procgen must be pure");
    assert_eq!(world.header.rng_state, rng_before);
    assert_eq!(out1, out2, "procgen must be bit-exact deterministic");
    assert_eq!(out1.recipes_executed, 2);
    assert_eq!(out1.commands.len(), 12);
    // First 8 commands must come from `10_terrain`, next 4 from `20_spawns`.
    assert_eq!(out1.commands.as_slice()[0].script_id.as_str(), "10_terrain");
    assert_eq!(out1.commands.as_slice()[8].script_id.as_str(), "20_spawns");

    // Bootstrap a SimDriver at tick 0 with the pure procgen output applied.
    let (mut driver, boot_out) = runner
        .bootstrap_driver(
            world,
            ScriptedInput::default(),
            BotWorld::populate_query,
            |w, batch| {
                for stamped in batch.as_slice() {
                    w.apply_command(stamped);
                }
            },
        )
        .expect("bootstrap driver");

    assert_eq!(driver.tick_count(), 0);
    assert_eq!(boot_out.commands, out1.commands);
    assert_eq!(driver.world().spawn_count, 4);
    assert_ne!(driver.world().terrain_checksum, 0);

    // Once tick_count > 0, ProcgenRunner must fail closed.
    let _ = driver.try_tick().expect("tick 1");
    assert_eq!(driver.tick_count(), 1);
    let late_err = runner
        .run_on_driver(&driver, BotWorld::populate_query)
        .unwrap_err();
    assert_eq!(late_err.code(), ScriptErrorCode::InvalidConfig);
}

#[test]
fn tier2_bot_runner_on_input_wiring_zero_side_channel_and_rollback() {
    // Missing `on_input` fails closed.
    let err = BotRunner::new(
        sid("bad_bot"),
        "fn on_tick(q, cmds) {}",
        ScriptLimits::default(),
        CommandBufferLimits::default(),
    )
    .unwrap_err();
    assert_eq!(err.code(), ScriptErrorCode::NotFound);

    let mut bot = BotRunner::new(
        sid("ai_driver"),
        r#"
        let step_counter = 0;
        fn on_input(q, input, cmds) {
            step_counter += 1;
            if input["fault"] == true {
                let boom = 1 / 0;
            }
            let r = q.rng("bot_brain");
            let throttle = r.range(-20, 50) + input["bias"];
            let steer = r.range(-15, 15);
            cmds.emit("bot.control", #{ throttle: throttle, steer: steer, step: step_counter });
        }
        "#,
        ScriptLimits::default(),
        CommandBufferLimits::default(),
    )
    .expect("bot runner");

    let world = BotWorld::new(54321, [0x77; 32]);
    let rng_before = world.header.rng_state;
    let mut driver = SimDriver::new(world, ScriptedInput::default()).expect("driver");

    // Run 5 valid ticks.
    for _ in 0..5 {
        let mut bot_in = OrderedMap::new();
        bot_in.insert("fault".into(), false.into());
        bot_in.insert("bias".into(), 5_i64.into());
        let receipt = bot
            .step(
                &mut driver,
                NativeTickInput { wind_x: 1 },
                bot_in,
                BotWorld::populate_query,
            )
            .expect("bot tick");
        assert_eq!(receipt.commands_emitted, 1);
    }

    assert_eq!(driver.tick_count(), 5);
    assert_eq!(driver.world().bot_decisions, 5);
    assert_eq!(
        driver.world().header.rng_state,
        rng_before,
        "bot substream RNG must never mutate World::header().rng_state"
    );

    // Faulting tick must atomically roll back World AND bot scope.
    let hash_before_fault = driver.state_hash();
    let chain_before_fault = driver.chain_hash();
    let mut bad_in = OrderedMap::new();
    bad_in.insert("fault".into(), true.into());
    bad_in.insert("bias".into(), 0_i64.into());

    let fault_err = bot
        .step(
            &mut driver,
            NativeTickInput::default(),
            bad_in,
            BotWorld::populate_query,
        )
        .unwrap_err();
    assert_eq!(fault_err.code(), ScriptErrorCode::ArithmeticError);
    assert_eq!(driver.tick_count(), 5);
    assert_eq!(driver.state_hash(), hash_before_fault);
    assert_eq!(driver.chain_hash(), chain_before_fault);

    // SimDriver tick rejection must also roll back cleanly.
    let mut corrupt_world = *driver.world();
    corrupt_world.corrupt_tick_on_step = 1;
    let mut corrupt_driver =
        SimDriver::new(corrupt_world, ScriptedInput::default()).expect("corrupt driver");
    let corrupt_hash = corrupt_driver.state_hash();
    let mut ok_in = OrderedMap::new();
    ok_in.insert("fault".into(), false.into());
    ok_in.insert("bias".into(), 0_i64.into());

    let sim_err = bot
        .step(
            &mut corrupt_driver,
            NativeTickInput::default(),
            ok_in,
            BotWorld::populate_query,
        )
        .unwrap_err();
    assert_eq!(sim_err.code(), ScriptErrorCode::SimError);
    assert_eq!(corrupt_driver.state_hash(), corrupt_hash);

    // One clean tick after both rollbacks proves `step_counter` stayed at 5 -> 6.
    let mut after_in = OrderedMap::new();
    after_in.insert("fault".into(), false.into());
    after_in.insert("bias".into(), 0_i64.into());
    bot.step(
        &mut driver,
        NativeTickInput::default(),
        after_in,
        BotWorld::populate_query,
    )
    .expect("clean tick after rollbacks");
    assert_eq!(
        driver.world().last_step_counter,
        6,
        "bot scope step_counter must roll back on both script faults and SimError"
    );
}

// ============================================================================
// Tier 3 (Sim, 2–10 s): 10,000-tick headless AI bot at >= 1,000x realtime
// ============================================================================

#[test]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn tier3_headless_bot_10000_ticks_1000x_realtime_and_replay_parity() {
    const TICKS: u64 = 10_000;
    const SIM_HZ: u64 = 60;
    const SEED: u64 = 0x5EED_0000_0004_2026;
    const MAP_HASH: [u8; 32] = [0x9A; 32];

    let procgen_src = r#"
        fn on_procgen(q, cmds) {
            let r = q.rng("track_gen");
            for i in 0..16 {
                cmds.emit("procgen.tile", #{ height: r.range(0, 256) });
            }
            cmds.emit("procgen.spawn", #{ x: r.range(-50, 50), y: r.range(-50, 50) });
        }
    "#;

    let bot_src = r#"
        fn on_input(q, input, cmds) {
            let r = q.rng("bot_ai");
            let px = q.get_int("pos_x");
            let steer = if px > 0 { -5 } else { 5 } + r.range(-2, 3);
            let throttle = input["target"] + r.range(0, 4);
            cmds.emit("bot.control", #{ throttle: throttle, steer: steer });
        }
    "#;

    let run_once = || {
        let mut procgen =
            ProcgenRunner::new(ScriptLimits::default(), CommandBufferLimits::default())
                .expect("procgen");
        procgen
            .register_recipe(sid("01_track"), procgen_src)
            .expect("register");

        let (mut driver, _) = procgen
            .bootstrap_driver(
                BotWorld::new(SEED, MAP_HASH),
                ScriptedInput::default(),
                BotWorld::populate_query,
                |w, batch| {
                    for stamped in batch.as_slice() {
                        w.apply_command(stamped);
                    }
                },
            )
            .expect("bootstrap");

        let mut bot = BotRunner::new(
            sid("headless_bot"),
            bot_src,
            ScriptLimits::default(),
            CommandBufferLimits::default(),
        )
        .expect("bot");

        let start = std::time::Instant::now();
        let report = bot
            .run_ticks(
                &mut driver,
                TICKS,
                "bot_host_in",
                BotWorld::populate_query,
                |tick, rng| {
                    let mut m = OrderedMap::new();
                    let target = rng.range_i64(5, 25).expect("valid range");
                    m.insert("target".into(), target.into());
                    let wind = if tick % 128 == 0 { 1 } else { 0 };
                    (NativeTickInput { wind_x: wind }, m)
                },
            )
            .expect("10k bot ticks");
        let elapsed = start.elapsed();
        let elapsed_ns = elapsed
            .as_secs()
            .saturating_mul(1_000_000_000)
            .saturating_add(u64::from(elapsed.subsec_nanos()))
            .max(1);

        (report, *driver.world(), elapsed_ns)
    };

    let (rep1, world1, elapsed_ns) = run_once();
    let (rep2, world2, _) = run_once();

    // Bit-exact replay parity across independent SimDriver runs.
    assert_eq!(rep1, rep2, "10,000-tick bot replay must be bit-exact");
    assert_eq!(world1, world2, "final POD World must be bit-identical");
    assert_eq!(rep1.ticks_executed, TICKS);
    assert_eq!(rep1.final_tick, TICKS);
    assert_eq!(rep1.total_commands, TICKS);
    assert_eq!(world1.bot_decisions, TICKS);

    // Realtime multiplier: simulated_ns / elapsed_ns (60 Hz = 166.67 s for 10k ticks).
    let sim_ns = TICKS.saturating_mul(1_000_000_000) / SIM_HZ;
    let realtime_x = sim_ns / elapsed_ns;

    #[cfg(not(debug_assertions))]
    let min_realtime_x: u64 = 1_000;
    #[cfg(debug_assertions)]
    let min_realtime_x: u64 = 100;

    assert!(
        realtime_x >= min_realtime_x,
        "headless bot throughput {realtime_x}x realtime ({elapsed_ns} ns for {TICKS} ticks) fell below {min_realtime_x}x threshold"
    );
}

// ============================================================================
// Tier 4 (Agent Fuzzing): extreme seeds, empty/huge stream IDs & adversarial bots
// ============================================================================

#[test]
fn tier4_fuzz_extreme_seeds_stream_ids_and_adversarial_bot_inputs() {
    let extreme_seeds: [u64; 6] = [
        0,
        1,
        u64::MAX,
        u64::MAX - 1,
        1_u64 << 63,
        0xDEAD_BEEF_CAFE_BABE,
    ];
    let extreme_ticks: [u64; 4] = [0, 1, 10_000, u64::MAX];
    let huge_id_64k = "x".repeat(64 * 1024);
    let huge_id_256k = "\u{1F980}".repeat(64 * 1024);
    let stream_ids: [&str; 6] = [
        "",
        "\0",
        "a\0b\0c",
        "日本語_stream_🦀",
        &huge_id_64k,
        &huge_id_256k,
    ];

    for &seed in &extreme_seeds {
        for &tick in &extreme_ticks {
            for &stream_id in &stream_ids {
                let mut r1 = SubstreamRng::new(seed, tick, stream_id);
                let mut r2 = SubstreamRng::new(seed, tick, stream_id);
                assert_eq!(r1.state(), r2.state());
                assert_eq!(r1.next_u64(), r2.next_u64());
                assert_eq!(r1.next_i64(), r2.next_i64());
                assert_eq!(r1.next_bool(), r2.next_bool());
                assert_eq!(r1.next_fixed_unit(), r2.next_fixed_unit());
                assert_eq!(
                    r1.range_i64(i64::MIN, i64::MAX).unwrap(),
                    r2.range_i64(i64::MIN, i64::MAX).unwrap()
                );
            }
        }
    }

    // Adversarial bot scripts must fail closed deterministically with zero panics.
    let adversarial_cases: [(&str, ScriptErrorCode); 4] = [
        (
            "fn on_input(q, i, c) { loop {} }",
            ScriptErrorCode::OpLimitExceeded,
        ),
        (
            "fn on_input(q, i, c) { let r = q.rng(\"\"); r.range(10, 5); }",
            ScriptErrorCode::ArithmeticError,
        ),
        (
            "fn on_input(q, i, c) { for k in 0..500 { c.emit(\"bot.control\", #{ throttle: 1 }); } }",
            ScriptErrorCode::CommandBufferOverflow,
        ),
        (
            "fn on_input(q, i, c) { let a = []; for k in 0..2000 { a.push(k); } }",
            ScriptErrorCode::MemoryLimitExceeded,
        ),
    ];

    let small_limits = ScriptLimits {
        max_operations: 10_000,
        max_array_size: 128,
        ..ScriptLimits::default()
    };
    let small_cmds = CommandBufferLimits {
        max_commands_per_script: 16,
        max_commands_per_tick: 16,
        ..CommandBufferLimits::default()
    };

    for (idx, (src, expected_code)) in adversarial_cases.iter().enumerate() {
        let mut bot = BotRunner::new(sid(&format!("adv_{idx}")), src, small_limits, small_cmds)
            .expect("adversarial script compiles");
        let mut driver = SimDriver::new(
            BotWorld::new(u64::MAX, [0xFF; 32]),
            ScriptedInput::default(),
        )
        .expect("driver");
        let before_hash = driver.state_hash();

        let mut adv_in = OrderedMap::new();
        adv_in.insert("min".into(), i64::MIN.into());
        adv_in.insert("max".into(), i64::MAX.into());

        let err = bot
            .step(
                &mut driver,
                NativeTickInput { wind_x: i64::MAX },
                adv_in,
                BotWorld::populate_query,
            )
            .unwrap_err();
        assert_eq!(err.code(), *expected_code, "adversarial case {idx}");
        assert_eq!(
            driver.state_hash(),
            before_hash,
            "adversarial case {idx} must leave World untouched"
        );
    }
}
