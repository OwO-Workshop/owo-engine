//! 4-tier verification suite for `SCRP-03`: 3-Layer Cake seam (lifecycle hooks,
//! immutable `ScriptQueryView`, bounded canonical `(script_id, emit_seq)` Command
//! Buffer, atomic rollback on mid-tick faults, and `SimDriver` integration).

use bytemuck::{Pod, Zeroable};
use owo_engine_script::{
    Angle, CommandBatch, CommandBufferLimits, CommandValue, Fixed, FxVec3, HookInvocation,
    LifecycleHook, OrderedMap, QueryValue, ScriptCommand, ScriptErrorCode, ScriptId, ScriptLimits,
    ScriptQueryView, ScriptQueryViewBuilder, ScriptRuntime, ScriptedInput, StampedCommand,
    WorldFixed,
};
use owo_engine_sim::{SimDriver, SimHeader, World};

// ============================================================================
// Layer 2 Test World (`#[repr(C)]`, zero padding, deterministic POD)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct SeamWorld {
    header: SimHeader,
    score: i64,
    accum: i64,
    speed_bits: i32,
    pos_x_bits: i32,
    pos_y_bits: i32,
    pos_z_bits: i32,
    angle_bits: u32,
    flags: u32,
    trigger_hits: u32,
    checkpoint_hits: u32,
    input_hits: u32,
    init_hits: u32,
    entity_hp: [i64; 4],
    corrupt_tick_on_step: u64,
}

impl SeamWorld {
    fn new(seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(seed, map_hash),
            score: 0,
            accum: 1,
            speed_bits: Fixed::from_int(10).to_bits(),
            pos_x_bits: 0,
            pos_y_bits: 0,
            pos_z_bits: 0,
            angle_bits: 0,
            flags: 0,
            trigger_hits: 0,
            checkpoint_hits: 0,
            input_hits: 0,
            init_hits: 0,
            entity_hp: [100, 200, 300, 400],
            corrupt_tick_on_step: 0,
        }
    }

    fn populate_query(&self, builder: &mut ScriptQueryViewBuilder) {
        builder
            .set_int("score", self.score)
            .set_int("accum", self.accum)
            .set_bool("active", (self.flags & 1) != 0)
            .set_fixed("speed", Fixed::from_bits(self.speed_bits))
            .set_world_fixed("origin_x", WorldFixed::from_int(42))
            .set_angle("heading", Angle::from_bits(self.angle_bits))
            .set_vec3(
                "pos",
                FxVec3::new(
                    Fixed::from_bits(self.pos_x_bits),
                    Fixed::from_bits(self.pos_y_bits),
                    Fixed::from_bits(self.pos_z_bits),
                ),
            )
            .set_text("mode", "race");

        for (idx, hp) in self.entity_hp.iter().enumerate() {
            let entity_id = i64::try_from(idx).expect("small index fits i64");
            builder
                .set_entity_value(entity_id, "hp", QueryValue::Int(*hp))
                .set_entity_value(
                    entity_id,
                    "speed",
                    QueryValue::Fixed(Fixed::from_bits(self.speed_bits)),
                )
                .set_entity_value(
                    entity_id,
                    "pos",
                    QueryValue::Vec3(FxVec3::new(
                        Fixed::from_bits(self.pos_x_bits),
                        Fixed::from_bits(self.pos_y_bits),
                        Fixed::from_bits(self.pos_z_bits),
                    )),
                );
        }
    }

    fn apply_command(&mut self, stamped: &StampedCommand) {
        let cmd = &stamped.command;
        match cmd.kind.as_str() {
            "init_done" => {
                self.init_hits = self.init_hits.wrapping_add(1);
                self.flags |= 1;
            }
            "add_score" => {
                if let Some(CommandValue::Int(delta)) = cmd.payload.get("delta") {
                    self.score = self.score.wrapping_add(*delta);
                }
            }
            // Non-commutative affine update: `(accum * mul + add)` makes any
            // ordering discrepancy immediately change `state_hash` and `chain_hash`.
            "mix_accum" => {
                let mul = match cmd.payload.get("mul") {
                    Some(CommandValue::Int(v)) => *v,
                    _ => 1,
                };
                let add = match cmd.payload.get("add") {
                    Some(CommandValue::Int(v)) => *v,
                    _ => 0,
                };
                self.accum = self.accum.wrapping_mul(mul).wrapping_add(add);
            }
            "set_motion" => {
                if let Some(CommandValue::Fixed(spd)) = cmd.payload.get("speed") {
                    self.speed_bits = spd.to_bits();
                }
                if let Some(CommandValue::Vec3(pos)) = cmd.payload.get("pos") {
                    self.pos_x_bits = pos.x.to_bits();
                    self.pos_y_bits = pos.y.to_bits();
                    self.pos_z_bits = pos.z.to_bits();
                }
                if let Some(CommandValue::Angle(ang)) = cmd.payload.get("heading") {
                    self.angle_bits = ang.to_bits();
                }
            }
            "damage_entity" => {
                if let Some(eid) = cmd.target_entity
                    && let Ok(idx) = usize::try_from(eid)
                    && idx < self.entity_hp.len()
                    && let Some(CommandValue::Int(dmg)) = cmd.payload.get("amount")
                {
                    self.entity_hp[idx] = self.entity_hp[idx].saturating_sub(*dmg);
                }
            }
            "record_trigger" => {
                self.trigger_hits = self.trigger_hits.wrapping_add(1);
            }
            "record_checkpoint" => {
                self.checkpoint_hits = self.checkpoint_hits.wrapping_add(1);
            }
            "record_input" => {
                self.input_hits = self.input_hits.wrapping_add(1);
                if let Some(CommandValue::Int(throttle)) = cmd.payload.get("throttle") {
                    self.score = self.score.wrapping_add(*throttle);
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NativeInput {
    base_bonus: i64,
}

impl World for SeamWorld {
    type Input = ScriptedInput<NativeInput>;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.score = self.score.wrapping_add(input.input.base_bonus);
        for stamped in input.commands.iter() {
            self.apply_command(stamped);
        }
        if self.corrupt_tick_on_step == 0 {
            self.header.tick_count = self.header.tick_count.wrapping_add(1);
        }
        // When `corrupt_tick_on_step != 0`, intentionally skip tick increment to
        // exercise `SimDriver` stamp-assert rollback in `step_driver`.
    }
}

fn sid(name: &str) -> ScriptId {
    ScriptId::try_new(name).expect("valid script id")
}

fn make_driver(seed: u64) -> SimDriver<SeamWorld> {
    let world = SeamWorld::new(seed, [0x5A_u8; 32]);
    SimDriver::new(world, ScriptedInput::default()).expect("valid SeamWorld")
}

fn make_runtime(cmd_limits: CommandBufferLimits) -> ScriptRuntime {
    ScriptRuntime::new(ScriptLimits::default(), cmd_limits).expect("valid runtime")
}

// ============================================================================
// Tier 1 (Unit, < 1 s): Atomic rollback, overflow, read-only view, config caps
// ============================================================================

#[test]
fn tier1_faulting_script_rolls_back_commands_and_leaves_world_untouched() {
    let mut driver = make_driver(101);
    let mut rt = make_runtime(CommandBufferLimits::default());

    // Healthy script A emits a command dependent on its scope variable `calls`.
    rt.register_script(
        sid("01_healthy"),
        r#"
        let calls = 0;
        fn on_tick(q, cmds) {
            calls += 1;
            cmds.emit("add_score", #{ delta: calls * 50 });
        }
        "#,
    )
    .expect("register healthy");

    // Faulting script B emits a command, then throws mid-tick.
    rt.register_script(
        sid("02_faulting"),
        r#"
        fn on_tick(q, cmds) {
            cmds.emit("add_score", #{ delta: 999 });
            throw "mid-tick boom";
        }
        "#,
    )
    .expect("register faulting");

    let before_world = *driver.world();
    let before_state = driver.state_hash();
    let before_chain = driver.chain_hash();

    let err = rt
        .step_driver(
            &mut driver,
            NativeInput { base_bonus: 5 },
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect_err("faulting script must abort tick");
    assert_eq!(err.code(), ScriptErrorCode::RuntimeError);

    // World, tick count, state_hash, and chain_hash are 100% untouched.
    assert_eq!(*driver.world(), before_world);
    assert_eq!(driver.tick_count(), 0);
    assert_eq!(driver.state_hash(), before_state);
    assert_eq!(driver.chain_hash(), before_chain);

    // Remove the faulting script and verify healthy script's scope was also rolled back
    // (calls starts from 0, not 1).
    assert!(rt.unregister_script(&sid("02_faulting")));
    rt.register_script(
        sid("03_probe"),
        r#"
        fn on_tick(q, cmds) {
            cmds.emit("add_score", #{ delta: 1 });
        }
        "#,
    )
    .expect("register probe");

    let receipt = rt
        .step_driver(
            &mut driver,
            NativeInput { base_bonus: 5 },
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect("healthy tick succeeds");
    assert_eq!(receipt.tick_receipt.tick, 1);
    assert_eq!(driver.world().score, 56);
}

#[test]
fn tier1_command_buffer_overflow_returns_deterministic_error_and_rolls_back() {
    let mut driver = make_driver(202);
    let limits = CommandBufferLimits {
        max_commands_per_script: 3,
        max_commands_per_tick: 5,
        max_command_kind_bytes: 32,
        max_payload_fields: 4,
        max_text_value_bytes: 16,
    };
    let mut rt = make_runtime(limits);

    rt.register_script(
        sid("flooder"),
        r#"
        fn on_tick(q, cmds) {
            for i in 0..4 {
                cmds.emit("add_score", #{ delta: 10 });
            }
        }
        "#,
    )
    .expect("register flooder");

    let before_hash = driver.state_hash();
    let err = rt
        .step_driver(
            &mut driver,
            NativeInput::default(),
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect_err("per-script overflow must fail");
    assert_eq!(err.code(), ScriptErrorCode::CommandBufferOverflow);
    assert_eq!(driver.state_hash(), before_hash);
    assert_eq!(driver.tick_count(), 0);

    // Also verify per-tick overflow across two scripts (3 + 3 > 5).
    assert!(rt.unregister_script(&sid("flooder")));
    rt.register_script(
        sid("s_a"),
        r#"
        fn on_tick(q, cmds) {
            cmds.emit_signal("init_done");
            cmds.emit_signal("init_done");
            cmds.emit_signal("init_done");
        }
        "#,
    )
    .expect("register s_a");
    rt.register_script(
        sid("s_b"),
        r#"
        fn on_tick(q, cmds) {
            cmds.emit_signal("init_done");
            cmds.emit_signal("init_done");
            cmds.emit_signal("init_done");
        }
        "#,
    )
    .expect("register s_b");

    let err_tick = rt
        .step_driver(
            &mut driver,
            NativeInput::default(),
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect_err("per-tick overflow must fail");
    assert_eq!(err_tick.code(), ScriptErrorCode::CommandBufferOverflow);
    assert_eq!(driver.state_hash(), before_hash);
    assert_eq!(driver.world().init_hits, 0);

    // Rhai `try/catch` must NOT be able to swallow CommandBufferOverflow to bypass rollback.
    assert!(rt.unregister_script(&sid("s_a")));
    assert!(rt.unregister_script(&sid("s_b")));
    rt.register_script(
        sid("try_catch_flooder"),
        r#"
        fn on_tick(q, cmds) {
            try {
                for i in 0..10 {
                    cmds.emit("add_score", #{ delta: 10 });
                }
            } catch (e) {
                // Attempt to swallow overflow and commit partial commands.
            }
        }
        "#,
    )
    .expect("register try_catch_flooder");

    let err_swallow = rt
        .step_driver(
            &mut driver,
            NativeInput::default(),
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect_err("try/catch must not suppress CommandBufferOverflow");
    assert_eq!(err_swallow.code(), ScriptErrorCode::CommandBufferOverflow);
    assert_eq!(driver.state_hash(), before_hash);
    assert_eq!(driver.world().score, 0);

    // Oversized text payload value must also fail with CommandBufferOverflow.
    assert!(rt.unregister_script(&sid("try_catch_flooder")));
    rt.register_script(
        sid("big_text"),
        r#"
        fn on_tick(q, cmds) {
            cmds.emit("note", #{ msg: "0123456789abcdef_overflow" });
        }
        "#,
    )
    .expect("register big_text");

    let err_text = rt
        .step_driver(
            &mut driver,
            NativeInput::default(),
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect_err("oversized text value must fail");
    assert_eq!(err_text.code(), ScriptErrorCode::CommandBufferOverflow);
    assert_eq!(driver.state_hash(), before_hash);
}

#[test]
fn tier1_invalid_limits_and_script_ids_fail_closed() {
    let invalid_configs = [
        CommandBufferLimits {
            max_commands_per_script: 0,
            ..CommandBufferLimits::default()
        },
        CommandBufferLimits {
            max_commands_per_tick: 0,
            ..CommandBufferLimits::default()
        },
        CommandBufferLimits {
            max_command_kind_bytes: 0,
            ..CommandBufferLimits::default()
        },
        CommandBufferLimits {
            max_payload_fields: 0,
            ..CommandBufferLimits::default()
        },
        CommandBufferLimits {
            max_text_value_bytes: 0,
            ..CommandBufferLimits::default()
        },
        CommandBufferLimits {
            max_commands_per_script: 10,
            max_commands_per_tick: 5,
            ..CommandBufferLimits::default()
        },
    ];
    for cfg in invalid_configs {
        let err = ScriptRuntime::new(ScriptLimits::default(), cfg)
            .err()
            .expect("invalid limits must fail");
        assert_eq!(err.code(), ScriptErrorCode::InvalidConfig);
    }

    assert_eq!(
        ScriptId::try_new("").unwrap_err().code(),
        ScriptErrorCode::InvalidConfig
    );
    assert_eq!(
        ScriptId::try_new("bad\0id").unwrap_err().code(),
        ScriptErrorCode::InvalidConfig
    );

    let mut rt = make_runtime(CommandBufferLimits::default());
    rt.register_script(sid("dup"), "fn on_tick(q, c) {}")
        .expect("first register");
    let dup_err = rt
        .register_script(sid("dup"), "fn on_tick(q, c) {}")
        .expect_err("duplicate id must fail");
    assert_eq!(dup_err.code(), ScriptErrorCode::InvalidConfig);
}

#[test]
fn tier1_query_view_is_read_only_and_leaked_command_sink_fails_closed() {
    let world = SeamWorld::new(7, [0x11_u8; 32]);
    let query = ScriptQueryView::from_world(&world, SeamWorld::populate_query);

    let mut rt = make_runtime(CommandBufferLimits::default());
    rt.register_script(
        sid("mutator"),
        r#"
        fn on_tick(q, cmds) {
            q.set_int("score", 999);
        }
        "#,
    )
    .expect("register mutator");

    let err = rt
        .dispatch_hook(&HookInvocation::Tick, &query)
        .expect_err("mutating ScriptQueryView must fail");
    assert_eq!(err.code(), ScriptErrorCode::NotFound);

    // Persisting CommandBuffer or ScriptQueryView in script scope must fail closed immediately.
    assert!(rt.unregister_script(&sid("mutator")));
    rt.register_script(
        sid("leaker_cmds"),
        r#"
        let saved = ();
        fn on_init(q, cmds) {
            saved = cmds;
            cmds.emit_signal("init_done");
        }
        "#,
    )
    .expect("register leaker_cmds");

    let leak_cmds_err = rt
        .dispatch_hook(&HookInvocation::Init, &query)
        .expect_err("retaining CommandBuffer in scope must fail closed");
    assert_eq!(leak_cmds_err.code(), ScriptErrorCode::RuntimeError);

    assert!(rt.unregister_script(&sid("leaker_cmds")));
    rt.register_script(
        sid("leaker_query"),
        r#"
        let saved_q = ();
        fn on_tick(q, cmds) {
            saved_q = q;
        }
        "#,
    )
    .expect("register leaker_query");

    let leak_query_err = rt
        .dispatch_hook(&HookInvocation::Tick, &query)
        .expect_err("retaining ScriptQueryView in scope must fail closed");
    assert_eq!(leak_query_err.code(), ScriptErrorCode::RuntimeError);
}

#[test]
fn tier1_command_batch_enforces_canonical_script_id_emit_seq_order() {
    let scrambled = vec![
        StampedCommand {
            script_id: sid("z_script"),
            emit_seq: 1,
            command: ScriptCommand {
                kind: "k".into(),
                target_entity: None,
                payload: Default::default(),
            },
        },
        StampedCommand {
            script_id: sid("a_script"),
            emit_seq: 2,
            command: ScriptCommand {
                kind: "k".into(),
                target_entity: None,
                payload: Default::default(),
            },
        },
        StampedCommand {
            script_id: sid("z_script"),
            emit_seq: 0,
            command: ScriptCommand {
                kind: "k".into(),
                target_entity: None,
                payload: Default::default(),
            },
        },
        StampedCommand {
            script_id: sid("a_script"),
            emit_seq: 0,
            command: ScriptCommand {
                kind: "k".into(),
                target_entity: None,
                payload: Default::default(),
            },
        },
    ];

    let batch = CommandBatch::from_unsorted(scrambled);
    let keys: Vec<(&str, u32)> = batch
        .iter()
        .map(|c| (c.script_id.as_str(), c.emit_seq))
        .collect();
    assert_eq!(
        keys,
        vec![
            ("a_script", 0),
            ("a_script", 2),
            ("z_script", 0),
            ("z_script", 1),
        ]
    );
}

#[test]
fn tier1_sim_driver_stamp_failure_rolls_back_script_scopes() {
    let mut world = SeamWorld::new(33, [0x22_u8; 32]);
    world.corrupt_tick_on_step = 1;
    let mut driver = SimDriver::new(world, ScriptedInput::default()).expect("valid driver");
    let mut rt = make_runtime(CommandBufferLimits::default());

    rt.register_script(
        sid("counter"),
        r#"
        let count = 0;
        fn on_tick(q, cmds) {
            count += 1;
            cmds.emit("add_score", #{ delta: count });
        }
        "#,
    )
    .expect("register counter");

    let before_hash = driver.state_hash();
    let err = rt
        .step_driver(
            &mut driver,
            NativeInput::default(),
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect_err("corrupt tick must fail with SimError");
    assert_eq!(err.code(), ScriptErrorCode::SimError);
    assert_eq!(driver.state_hash(), before_hash);

    // Fix the world by constructing a clean driver and verify `count` was rolled back to 0.
    let mut clean_driver = make_driver(33);
    rt.step_driver(
        &mut clean_driver,
        NativeInput::default(),
        &[HookInvocation::Tick],
        SeamWorld::populate_query,
    )
    .expect("clean tick succeeds");
    // If scope had NOT been rolled back, delta would have been 2 instead of 1.
    assert_eq!(clean_driver.world().score, 1);
}

// ============================================================================
// Tier 2 (Integration, 1–5 s): All 5 lifecycle hooks + ScriptQueryView + SimDriver
// ============================================================================

#[test]
fn tier2_all_five_lifecycle_hooks_wire_into_sim_driver() {
    let mut driver = make_driver(404);
    let mut rt = make_runtime(CommandBufferLimits::default());

    rt.register_script(
        sid("01_lifecycle"),
        r#"
        fn on_init(q, cmds) {
            if q.tick() == 0 && q.get_text("mode") == "race" {
                cmds.emit_signal("init_done");
            }
        }

        fn on_input(q, inp, cmds) {
            cmds.emit("record_input", #{ throttle: inp["throttle"] });
        }

        fn on_tick(q, cmds) {
            let next_speed = q.get_fixed("speed") + fixed(2);
            let next_pos = q.get_vec3("pos") + fx_vec3(fixed(1), fixed(0), fixed(-1));
            let next_heading = q.get_angle("heading") + angle_deg(15);
            cmds.emit("set_motion", #{
                speed: next_speed,
                pos: next_pos,
                heading: next_heading
            });
            cmds.emit_entity("damage_entity", 1, #{ amount: 25 });
        }

        fn on_trigger(q, trig, cmds) {
            if trig["zone"] == "boost" {
                cmds.emit_signal("record_trigger");
                cmds.emit("add_score", #{ delta: trig["bonus"] });
            }
        }

        fn on_checkpoint(q, cp, cmds) {
            if cp["gate"] >= 1 {
                cmds.emit_signal("record_checkpoint");
                cmds.emit("add_score", #{ delta: cp["reward"] });
            }
        }
        "#,
    )
    .expect("register lifecycle script");

    // Partial script only defines `on_tick` — must be skipped cleanly on other hooks.
    rt.register_script(
        sid("02_tick_only"),
        r#"
        fn on_tick(q, cmds) {
            let hp = q.entity_get_int(0, "hp");
            if hp > 0 && q.entity_count() == 4 {
                cmds.emit("add_score", #{ delta: 3 });
            }
        }
        "#,
    )
    .expect("register tick-only script");

    let mut inp = OrderedMap::new();
    inp.insert("throttle".into(), 7_i64.into());

    let mut trig = OrderedMap::new();
    trig.insert("zone".into(), "boost".into());
    trig.insert("bonus".into(), 100_i64.into());

    let mut cp = OrderedMap::new();
    cp.insert("gate".into(), 1_i64.into());
    cp.insert("reward".into(), 250_i64.into());

    assert_eq!(LifecycleHook::OnInit.fn_name(), "on_init");
    assert_eq!(LifecycleHook::OnTick.fn_name(), "on_tick");
    assert_eq!(LifecycleHook::OnTrigger.fn_name(), "on_trigger");
    assert_eq!(LifecycleHook::OnCheckpoint.fn_name(), "on_checkpoint");
    assert_eq!(LifecycleHook::OnInput.fn_name(), "on_input");

    // Step 1: exercise all 5 hooks inside a single atomic SimDriver tick.
    let receipt = rt
        .step_driver(
            &mut driver,
            NativeInput { base_bonus: 1 },
            &[
                HookInvocation::Init,
                HookInvocation::Input(inp),
                HookInvocation::Tick,
                HookInvocation::Trigger(trig),
                HookInvocation::Checkpoint(cp),
            ],
            SeamWorld::populate_query,
        )
        .expect("all 5 lifecycle hooks succeed");

    assert_eq!(receipt.tick_receipt.tick, 1);
    assert_eq!(receipt.commands_emitted, 9);
    assert!(receipt.total_ops > 0);

    let w = driver.world();
    assert_eq!(w.init_hits, 1);
    assert_eq!(w.input_hits, 1);
    assert_eq!(w.trigger_hits, 1);
    assert_eq!(w.checkpoint_hits, 1);
    // Score = base_bonus(1) + throttle(7) + trigger(100) + checkpoint(250) + tick_only(3)
    assert_eq!(w.score, 361);
    assert_eq!(w.speed_bits, Fixed::from_int(12).to_bits());
    assert_eq!(w.pos_x_bits, Fixed::from_int(1).to_bits());
    assert_eq!(w.pos_z_bits, Fixed::from_int(-1).to_bits());
    assert_eq!(w.entity_hp[1], 175);

    // Snapshot & rewind parity check.
    let snap = driver.snapshot();
    let r2 = rt
        .step_driver(
            &mut driver,
            NativeInput::default(),
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect("tick 2 succeeds");
    driver.restore(&snap).expect("restore tick 1");
    let r2_replay = rt
        .step_driver(
            &mut driver,
            NativeInput::default(),
            &[HookInvocation::Tick],
            SeamWorld::populate_query,
        )
        .expect("tick 2 replay succeeds");
    assert_eq!(r2.tick_receipt, r2_replay.tick_receipt);
}

// ============================================================================
// Tier 3 (Sim, 2–10 s): Multi-script concurrent emission replay chain_hash parity
// ============================================================================

fn run_multi_script_sim(registration_order: &[usize], reverse_map_keys: bool) -> Vec<[u8; 32]> {
    let scripts: [(&str, &str); 6] = [
        (
            "s0_alpha",
            r#"
            fn on_tick(q, cmds) {
                cmds.emit("mix_accum", #{ mul: 3, add: q.tick() + 1 });
                cmds.emit("add_score", #{ delta: 11 });
            }
            "#,
        ),
        (
            "s1_beta",
            r#"
            fn on_tick(q, cmds) {
                cmds.emit("mix_accum", #{ add: 7, mul: 5 });
                cmds.emit_entity("damage_entity", q.tick() % 4, #{ amount: 1 });
            }
            "#,
        ),
        (
            "s2_gamma",
            r#"
            fn on_tick(q, cmds) {
                cmds.emit("mix_accum", #{ mul: 7, add: q.get_int("score") % 13 });
            }
            "#,
        ),
        (
            "s3_delta",
            r#"
            fn on_trigger(q, ev, cmds) {
                cmds.emit("mix_accum", #{ mul: 2, add: ev["k1"] + ev["k2"] });
            }
            "#,
        ),
        (
            "s4_epsilon",
            r#"
            fn on_tick(q, cmds) {
                cmds.emit("mix_accum", #{ mul: 11, add: 19 });
                cmds.emit("mix_accum", #{ mul: 13, add: 23 });
            }
            "#,
        ),
        (
            "s5_zeta",
            r#"
            fn on_checkpoint(q, cp, cmds) {
                cmds.emit("mix_accum", #{ mul: 17, add: cp["seq"] });
            }
            "#,
        ),
    ];

    let mut driver = make_driver(0xCAFE_BABE_1234_5678);
    let mut rt = make_runtime(CommandBufferLimits::default());

    for &idx in registration_order {
        let (id, src) = scripts[idx];
        rt.register_script(sid(id), src).expect("register script");
    }

    let mut chain_hashes = Vec::with_capacity(100);
    for tick in 0..100_i64 {
        let mut trig = OrderedMap::new();
        if reverse_map_keys {
            trig.insert("k2".into(), (tick * 3).into());
            trig.insert("k1".into(), (tick + 5).into());
        } else {
            trig.insert("k1".into(), (tick + 5).into());
            trig.insert("k2".into(), (tick * 3).into());
        }

        let mut cp = OrderedMap::new();
        cp.insert("seq".into(), tick.into());

        let mut hooks = vec![HookInvocation::Tick, HookInvocation::Trigger(trig)];
        if tick % 5 == 0 {
            hooks.push(HookInvocation::Checkpoint(cp));
        }

        let receipt = rt
            .step_driver(
                &mut driver,
                NativeInput { base_bonus: 2 },
                &hooks,
                SeamWorld::populate_query,
            )
            .expect("sim tick succeeds");
        chain_hashes.push(receipt.tick_receipt.chain_hash);
    }

    chain_hashes
}

#[test]
fn tier3_multi_script_replay_chain_hash_invariant_to_registration_and_map_order() {
    let forward = run_multi_script_sim(&[0, 1, 2, 3, 4, 5], false);
    let reversed = run_multi_script_sim(&[5, 4, 3, 2, 1, 0], true);
    let shuffled = run_multi_script_sim(&[3, 0, 5, 1, 4, 2], true);

    assert_eq!(forward.len(), 100);
    assert_eq!(forward, reversed);
    assert_eq!(forward, shuffled);
}

// ============================================================================
// Tier 4 (Agent Fuzzing): Random mid-tick faults & command floods never leak
// ============================================================================

#[test]
fn tier4_fuzz_random_mid_tick_faults_and_command_floods_never_leak_mutations() {
    let mut header = SimHeader::new(0xDEAD_BEEF_F00D_1337, [0x3C_u8; 32]);
    let mut driver = make_driver(0xDEAD_BEEF_F00D_1337);

    let script_limits = ScriptLimits {
        max_operations: 500,
        ..ScriptLimits::default()
    };
    let cmd_limits = CommandBufferLimits {
        max_commands_per_script: 4,
        max_commands_per_tick: 10,
        max_command_kind_bytes: 32,
        max_payload_fields: 8,
        max_text_value_bytes: 64,
    };

    let mut rt = ScriptRuntime::new(script_limits, cmd_limits).expect("valid fuzz runtime");

    // 4 scripts driven by deterministic input payload `fault_mask` so each fuzz
    // step can inject faults or floods on any random subset of scripts.
    for idx in 0..4_i64 {
        let script_src = format!(
            r#"
            let local_ticks = 0;
            fn on_input(q, inp, cmds) {{
                let mode = inp["m{idx}"];
                local_ticks += 1;
                // Always emit at least one mutation before any fault/flood.
                cmds.emit("mix_accum", #{{ mul: 3, add: {idx} + 1 }});
                cmds.emit("add_score", #{{ delta: 10 + {idx} }});
                if mode == 1 {{
                    throw "fuzz_throw_{idx}";
                }} else if mode == 2 {{
                    let x = 0;
                    loop {{ x += 1; }}
                }} else if mode == 3 {{
                    let _z = 1 / 0;
                }} else if mode == 4 {{
                    for k in 0..6 {{
                        cmds.emit("add_score", #{{ delta: 1 }});
                    }}
                }}
            }}
            "#
        );
        rt.register_script(sid(&format!("fuzz_{idx}")), &script_src)
            .expect("register fuzz script");
    }

    let mut healthy_ticks: u64 = 0;
    let mut faulted_ticks: u64 = 0;

    for _round in 0..200 {
        let mut inp = OrderedMap::new();
        let mut expect_fault = false;
        let mut expected_cmds = 0_usize;

        for idx in 0..4_i64 {
            // 0 = healthy (60%), 1 = throw, 2 = op_limit, 3 = div0, 4 = cmd flood
            let roll = header.rng_state.next_u32() % 10;
            let mode: i64 = match roll {
                0..=5 => 0,
                6 => 1,
                7 => 2,
                8 => 3,
                _ => 4,
            };
            if mode != 0 {
                expect_fault = true;
            }
            expected_cmds += 2;
            inp.insert(format!("m{idx}").into(), mode.into());
        }

        let before_world = *driver.world();
        let before_tick = driver.tick_count();
        let before_state = driver.state_hash();
        let before_chain = driver.chain_hash();

        let res = rt.step_driver(
            &mut driver,
            NativeInput { base_bonus: 1 },
            &[HookInvocation::Input(inp)],
            SeamWorld::populate_query,
        );

        if expect_fault {
            let err = res.expect_err("injected fault/flood must fail atomically");
            assert!(
                matches!(
                    err.code(),
                    ScriptErrorCode::RuntimeError
                        | ScriptErrorCode::OpLimitExceeded
                        | ScriptErrorCode::ArithmeticError
                        | ScriptErrorCode::CommandBufferOverflow
                ),
                "unexpected error code: {:?}",
                err.code()
            );
            // Zero partial mutations leaked into World or SimDriver.
            assert_eq!(*driver.world(), before_world);
            assert_eq!(driver.tick_count(), before_tick);
            assert_eq!(driver.state_hash(), before_state);
            assert_eq!(driver.chain_hash(), before_chain);
            faulted_ticks += 1;
        } else {
            let receipt = res.expect("healthy fuzz round must succeed");
            assert_eq!(receipt.commands_emitted, expected_cmds);
            assert_eq!(driver.tick_count(), before_tick + 1);
            assert_ne!(driver.state_hash(), before_state);
            healthy_ticks += 1;
        }
    }

    // Confirm fuzz harness actually exercised both healthy and faulting paths.
    assert!(
        healthy_ticks > 10,
        "expected healthy ticks, got {healthy_ticks}"
    );
    assert!(
        faulted_ticks > 50,
        "expected faulted ticks, got {faulted_ticks}"
    );
    assert_eq!(driver.tick_count(), healthy_ticks);
}
