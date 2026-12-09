//! 4-tier verification suite for `SCRP-05`: `<5 ms` live script hot-reload,
//! `blake3`-keyed compiled AST cache, between-tick atomic swap, last-known-good
//! (LKG) preservation on syntax error, and deterministic runtime fault quarantine.

use bytemuck::{Pod, Zeroable};
use owo_engine_script::{
    AstCache, CommandBufferLimits, CommandValue, FaultPolicy, HookInvocation, LifecycleHook,
    ReloadStageOutcome, ScriptErrorCode, ScriptHealth, ScriptHost, ScriptId, ScriptLimits,
    ScriptQueryView, ScriptQueryViewBuilder, ScriptReloadInbox, ScriptRuntime, ScriptedInput,
    StampedCommand,
};
use owo_engine_sim::{SimDriver, SimHeader, World};

#[cfg(not(target_arch = "wasm32"))]
use owo_engine_script::FileHotReloader;

// ============================================================================
// Layer 2 Test World (`#[repr(C)]`, zero padding, deterministic POD)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct HotReloadWorld {
    header: SimHeader,
    healthy_sum: i64,
    hot_sum: i64,
    faulty_sum: i64,
    commands_applied: u64,
}

impl HotReloadWorld {
    fn new(seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(seed, map_hash),
            healthy_sum: 0,
            hot_sum: 0,
            faulty_sum: 0,
            commands_applied: 0,
        }
    }

    fn populate_query(&self, builder: &mut ScriptQueryViewBuilder) {
        builder
            .set_int("healthy_sum", self.healthy_sum)
            .set_int("hot_sum", self.hot_sum)
            .set_int("faulty_sum", self.faulty_sum);
    }

    fn apply_command(&mut self, stamped: &StampedCommand) {
        self.commands_applied = self.commands_applied.saturating_add(1);
        let delta = match stamped.command.payload.get("delta") {
            Some(CommandValue::Int(v)) => *v,
            _ => 0,
        };
        match stamped.command.kind.as_str() {
            "healthy.add" => self.healthy_sum = self.healthy_sum.wrapping_add(delta),
            "hot.add" => self.hot_sum = self.hot_sum.wrapping_add(delta),
            "faulty.add" => self.faulty_sum = self.faulty_sum.wrapping_add(delta),
            _ => {}
        }
    }
}

impl World for HotReloadWorld {
    type Input = ScriptedInput<()>;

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
        self.header.tick_count = self.header.tick_count.saturating_add(1);
    }
}

fn sid(name: &str) -> ScriptId {
    ScriptId::try_new(name).expect("valid script id")
}

fn empty_query() -> ScriptQueryView {
    let header = SimHeader::new(1, [0x11; 32]);
    let mut b = ScriptQueryView::builder(&header, [0x22; 32], [0x33; 32]);
    b.set_int("v", 1);
    b.build()
}

// ============================================================================
// Tier 1 (Unit, < 1 s): AstCache hit/miss/eviction, LKG fallback, quarantine FSM
// ============================================================================

#[test]
fn tier1_ast_cache_rejects_zero_capacity_and_tracks_hits_misses_evictions() {
    let err = AstCache::new(0).expect_err("zero capacity must fail closed");
    assert_eq!(err.code(), ScriptErrorCode::InvalidConfig);

    let host = ScriptHost::new(ScriptLimits::default()).expect("host");
    let mut cache = AstCache::new(2).expect("cache cap 2");

    let src_a = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 1 }); }";
    let src_b = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 2 }); }";
    let src_c = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 3 }); }";

    // Miss A, miss B.
    let a1 = cache.compile_or_get(&host, src_a).expect("compile A");
    assert!(!a1.cache_hit);
    assert_eq!(
        a1.compiled.source_hash(),
        *blake3::hash(src_a.as_bytes()).as_bytes()
    );

    let b1 = cache.compile_or_get(&host, src_b).expect("compile B");
    assert!(!b1.cache_hit);

    // Hit A (makes A most-recently-used, B least-recently-used).
    let a2 = cache.compile_or_get(&host, src_a).expect("hit A");
    assert!(a2.cache_hit);
    assert_eq!(a2.compiled.source_hash(), a1.compiled.source_hash());

    // Miss C -> evicts LRU (B), retains A and C.
    let c1 = cache.compile_or_get(&host, src_c).expect("compile C");
    assert!(!c1.cache_hit);
    assert!(cache.contains_hash(&a1.compiled.source_hash()));
    assert!(!cache.contains_hash(&b1.compiled.source_hash()));
    assert!(cache.contains_hash(&c1.compiled.source_hash()));

    let stats = cache.stats();
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.misses, 3);
    assert_eq!(stats.evictions, 1);
    assert_eq!(stats.entries, 2);
}

#[test]
fn tier1_lkg_preserved_on_syntax_float_and_top_level_errors() {
    let mut rt = ScriptRuntime::new(ScriptLimits::default(), CommandBufferLimits::default())
        .expect("runtime");
    let v1 = "let bonus = 10; fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: bonus }); }";
    rt.register_script(sid("hot"), v1).expect("register v1");
    let v1_hash = rt.script_hash(&sid("hot")).expect("hash");

    // Syntax error -> rejected, LKG preserved.
    let bad_syntax = rt
        .stage_reload(sid("hot"), "fn on_tick(q, cmds) { let x = ; }")
        .expect("stage returns outcome");
    match bad_syntax {
        ReloadStageOutcome::RejectedPreservedLkg(diag) => {
            assert_eq!(diag.script_id, sid("hot"));
            assert_eq!(diag.error.code(), ScriptErrorCode::ParseError);
            assert!(diag.error.line().is_some());
        }
        other => panic!("expected RejectedPreservedLkg, got {other:?}"),
    }

    // Float literal -> rejected with FloatLiteralForbidden, LKG preserved.
    let bad_float = rt
        .stage_reload(sid("hot"), "let x = 1.5; fn on_tick(q, cmds) {}")
        .expect("stage returns outcome");
    match bad_float {
        ReloadStageOutcome::RejectedPreservedLkg(diag) => {
            assert_eq!(diag.error.code(), ScriptErrorCode::FloatLiteralForbidden);
        }
        other => panic!("expected RejectedPreservedLkg, got {other:?}"),
    }

    // Top-level runtime error -> rejected, LKG preserved.
    let bad_top = rt
        .stage_reload(sid("hot"), "let boom = 1 / 0; fn on_tick(q, cmds) {}")
        .expect("stage returns outcome");
    match bad_top {
        ReloadStageOutcome::RejectedPreservedLkg(diag) => {
            assert_eq!(diag.error.code(), ScriptErrorCode::ArithmeticError);
        }
        other => panic!("expected RejectedPreservedLkg, got {other:?}"),
    }

    assert_eq!(rt.pending_swap_count(), 0);
    assert_eq!(rt.script_hash(&sid("hot")), Some(v1_hash));

    // Active LKG still runs and emits delta=10.
    let rep = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("LKG tick succeeds");
    assert_eq!(rep.commands.len(), 1);
    assert_eq!(
        rep.commands.as_slice()[0].command.payload.get("delta"),
        Some(&CommandValue::Int(10))
    );
}

#[test]
fn tier1_quarantine_state_machine_transitions_and_recovery() {
    let mut rt = ScriptRuntime::new(ScriptLimits::default(), CommandBufferLimits::default())
        .expect("runtime")
        .with_fault_policy(FaultPolicy::Quarantine);

    let faulty_v1 = r#"
        fn on_tick(q, cmds) {
            cmds.emit("faulty.add", #{ delta: 999 });
            let boom = 1 / 0;
        }
    "#;
    rt.register_script(sid("faulty"), faulty_v1)
        .expect("register faulty");
    assert!(
        rt.script_health(&sid("faulty"))
            .expect("health")
            .is_active()
    );

    // Tick 1: faults -> commands discarded, script transitions Active -> Quarantined.
    let rep1 = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("quarantine policy keeps tick alive");
    assert_eq!(rep1.commands.len(), 0);
    assert_eq!(rt.last_tick_faults().len(), 1);
    assert_eq!(rt.last_tick_faults()[0].script_id, sid("faulty"));
    assert_eq!(rt.last_tick_faults()[0].hook, LifecycleHook::OnTick);
    assert_eq!(
        rt.last_tick_faults()[0].error.code(),
        ScriptErrorCode::ArithmeticError
    );
    assert!(matches!(
        rt.script_health(&sid("faulty")),
        Some(ScriptHealth::Quarantined(_))
    ));

    // Reloading the exact same broken source keeps it quarantined.
    let same = rt
        .stage_reload(sid("faulty"), faulty_v1)
        .expect("stage same");
    assert!(matches!(
        same,
        ReloadStageOutcome::Unchanged {
            still_quarantined: true,
            ..
        }
    ));

    // Tick 2: quarantined script is deterministically skipped (0 ops, 0 faults).
    let rep2 = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("tick 2 succeeds");
    assert_eq!(rep2.commands.len(), 0);
    assert_eq!(rep2.total_ops, 0);
    assert_eq!(rt.last_tick_faults().len(), 0);

    // Hot-reload with a fixed source -> staged, then atomic swap unquarantines it!
    let fixed_v2 = r#"
        fn on_tick(q, cmds) {
            cmds.emit("faulty.add", #{ delta: 7 });
        }
    "#;
    let staged = rt
        .stage_reload(sid("faulty"), fixed_v2)
        .expect("stage fixed");
    assert!(matches!(staged, ReloadStageOutcome::Staged { .. }));
    // Still quarantined until between-tick swap applies!
    assert!(
        rt.script_health(&sid("faulty"))
            .expect("health")
            .is_quarantined()
    );

    let applied = rt.apply_pending_swaps();
    assert_eq!(applied.len(), 1);
    assert!(applied[0].unquarantined);
    assert!(
        rt.script_health(&sid("faulty"))
            .expect("health")
            .is_active()
    );

    // Tick 3: recovered script now emits delta=7.
    let rep3 = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("tick 3 succeeds");
    assert_eq!(rep3.commands.len(), 1);
    assert_eq!(
        rep3.commands.as_slice()[0].command.payload.get("delta"),
        Some(&CommandValue::Int(7))
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tier1_file_hot_reloader_rejects_path_traversal_and_symlink_escape() {
    let base = temp_test_dir("path_guards");
    let root = base.join("scripts");
    let outside = base.join("outside");
    std::fs::create_dir_all(&root).expect("create root");
    std::fs::create_dir_all(&outside).expect("create outside");
    let outside_file = outside.join("secret.rhai");
    std::fs::write(&outside_file, "fn on_tick(q, cmds) {}").expect("write outside");

    let mut reloader = FileHotReloader::new(&root).expect("reloader");

    // Reject parent traversal `..`.
    let err_parent = reloader
        .watch_file(sid("bad1"), "../outside/secret.rhai")
        .expect_err(".. must be rejected");
    assert_eq!(err_parent.code(), ScriptErrorCode::InvalidConfig);

    // Reject absolute path.
    let err_abs = reloader
        .watch_file(sid("bad2"), &outside_file)
        .expect_err("absolute path must be rejected");
    assert_eq!(err_abs.code(), ScriptErrorCode::InvalidConfig);

    // Reject NUL byte.
    let err_nul = reloader
        .watch_file(sid("bad3"), "good\0.rhai")
        .expect_err("NUL must be rejected");
    assert_eq!(err_nul.code(), ScriptErrorCode::InvalidConfig);

    // Reject symlink escaping root_dir.
    #[cfg(unix)]
    {
        let link = root.join("escape.rhai");
        std::os::unix::fs::symlink(&outside_file, &link).expect("create symlink");
        let err_sym = reloader
            .watch_file(sid("bad4"), "escape.rhai")
            .expect_err("symlink escape must be rejected");
        assert_eq!(err_sym.code(), ScriptErrorCode::InvalidConfig);
    }

    let _ = std::fs::remove_dir_all(&base);
}

// ============================================================================
// Tier 2 (Integration, 1-5 s): <5 ms live file hot-reload & LKG diagnostic
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
#[test]
fn tier2_live_file_edit_swaps_between_ticks_under_5ms_and_preserves_lkg() {
    let base = temp_test_dir("live_edit");
    std::fs::create_dir_all(&base).expect("create dir");
    let script_path = base.join("rules.rhai");

    let v1 = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 10 }); }";
    let v2 = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 42 }); }";
    let broken = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: ??? }); }";

    std::fs::write(&script_path, v1).expect("write v1");

    let mut rt = ScriptRuntime::new(ScriptLimits::default(), CommandBufferLimits::default())
        .expect("runtime");
    rt.register_script(sid("rules"), v1).expect("register v1");

    let mut reloader = FileHotReloader::new(&base).expect("reloader");
    reloader
        .watch_file(sid("rules"), "rules.rhai")
        .expect("watch rules.rhai");

    // Initial poll sees v1 (unchanged vs active).
    let init_rep = reloader.poll_and_swap(&mut rt);
    assert!(init_rep.applied.is_empty());

    // Live edit to v2 and measure end-to-end hot-reload + between-tick swap latency.
    std::fs::write(&script_path, v2).expect("write v2");
    let start = std::time::Instant::now();
    let rep_v2 = reloader.poll_and_swap(&mut rt);
    let elapsed = start.elapsed();

    assert_eq!(rep_v2.applied.len(), 1);
    assert_eq!(rep_v2.applied[0].script_id, sid("rules"));
    assert!(!rep_v2.applied[0].cache_hit);

    #[cfg(not(debug_assertions))]
    let budget = std::time::Duration::from_millis(5);
    #[cfg(debug_assertions)]
    let budget = std::time::Duration::from_millis(50);
    assert!(
        elapsed < budget,
        "hot-reload took {elapsed:?}, exceeding {budget:?} budget"
    );

    // Tick uses v2 (delta=42).
    let tick_v2 = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("tick v2");
    assert_eq!(
        tick_v2.commands.as_slice()[0].command.payload.get("delta"),
        Some(&CommandValue::Int(42))
    );

    // Live edit to broken syntax -> preserves v2 LKG with structured diagnostic.
    std::fs::write(&script_path, broken).expect("write broken");
    let rep_broken = reloader.poll_and_swap(&mut rt);
    assert!(rep_broken.applied.is_empty());
    assert_eq!(rep_broken.staged.len(), 1);
    assert!(matches!(
        rep_broken.staged[0],
        ReloadStageOutcome::RejectedPreservedLkg(ref d)
            if d.error.code() == ScriptErrorCode::ParseError
    ));

    // Tick still executes v2 (delta=42).
    let tick_lkg = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("tick lkg");
    assert_eq!(
        tick_lkg.commands.as_slice()[0].command.payload.get("delta"),
        Some(&CommandValue::Int(42))
    );

    // Revert back to v1 -> AST cache HIT + fast swap!
    std::fs::write(&script_path, v1).expect("write v1 again");
    let start_hit = std::time::Instant::now();
    let rep_v1_hit = reloader.poll_and_swap(&mut rt);
    let elapsed_hit = start_hit.elapsed();
    assert_eq!(rep_v1_hit.applied.len(), 1);
    assert!(rep_v1_hit.applied[0].cache_hit);
    assert!(
        elapsed_hit < budget,
        "cache-hit hot-reload took {elapsed_hit:?}, exceeding {budget:?} budget"
    );

    let tick_v1 = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("tick v1");
    assert_eq!(
        tick_v1.commands.as_slice()[0].command.payload.get("delta"),
        Some(&CommandValue::Int(10))
    );

    let _ = std::fs::remove_dir_all(&base);
}

// ============================================================================
// Tier 3 (Sim, 2-10 s): Deterministic fault quarantine & replay hash parity
// ============================================================================

#[test]
fn tier3_quarantined_faulting_script_preserves_world_and_replay_hashes() {
    let healthy_src = r#"
        fn on_tick(q, cmds) {
            cmds.emit("healthy.add", #{ delta: 3 });
        }
    "#;
    // Emits a command, then faults on tick 5 (when healthy_sum == 12).
    let faulty_src = r#"
        fn on_tick(q, cmds) {
            let h = q.get_int("healthy_sum");
            cmds.emit("faulty.add", #{ delta: 5 });
            if h >= 12 {
                let crash = 1 / 0;
            }
        }
    "#;

    let run_sim = || {
        let mut driver = SimDriver::new(
            HotReloadWorld::new(0x5C89_0505, [0xA5; 32]),
            ScriptedInput::default(),
        )
        .expect("driver");
        let mut rt = ScriptRuntime::new(ScriptLimits::default(), CommandBufferLimits::default())
            .expect("runtime")
            .with_fault_policy(FaultPolicy::Quarantine);
        rt.register_script(sid("a_healthy"), healthy_src)
            .expect("register healthy");
        rt.register_script(sid("b_faulty"), faulty_src)
            .expect("register faulty");

        let mut last_receipt = None;
        for _ in 0..20 {
            let r = rt
                .step_driver(
                    &mut driver,
                    (),
                    &[HookInvocation::Tick],
                    HotReloadWorld::populate_query,
                )
                .expect("step_driver must not crash under quarantine");
            last_receipt = Some(r);
        }
        (
            *driver.world(),
            last_receipt.expect("receipt"),
            rt.script_health(&sid("b_faulty")).cloned(),
        )
    };

    let (w1, r1, h1) = run_sim();
    let (w2, r2, h2) = run_sim();

    // Bit-exact deterministic replay across independent runs.
    assert_eq!(w1, w2);
    assert_eq!(r1.tick_receipt.state_hash, r2.tick_receipt.state_hash);
    assert_eq!(r1.tick_receipt.chain_hash, r2.tick_receipt.chain_hash);
    assert_eq!(h1, h2);

    // Healthy script ran all 20 ticks (20 * 3 = 60).
    assert_eq!(w1.healthy_sum, 60);
    // Faulty script ran ticks 0..4 (4 * 5 = 20); on tick 4 (healthy_sum == 12) it faulted,
    // its partial command for tick 4 was discarded, and it stayed quarantined for ticks 5..20!
    assert_eq!(w1.faulty_sum, 20);
    assert!(matches!(h1, Some(ScriptHealth::Quarantined(_))));
}

// ============================================================================
// Tier 4 (Agent Fuzzing): Rapid concurrent file edits during active sim ticks
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tier4_fuzz_concurrent_file_edits_during_active_sim_ticks_zero_torn_state() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let base = temp_test_dir("fuzz_concurrent");
    std::fs::create_dir_all(&base).expect("create fuzz dir");
    let hot_path = base.join("hot.rhai");

    let valid_variants = [
        "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 1 }); }",
        "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 2 }); }",
        "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 4 }); }",
    ];
    let invalid_variants = [
        "fn on_tick(q, cmds) { let broken = ; }",
        "let f = 3.14; fn on_tick(q, cmds) {}",
        "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: ", // truncated
    ];
    let faulting_variants = [
        "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 1000 }); let x = 1 / 0; }",
        "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 1000 }); loop {} }",
    ];

    std::fs::write(&hot_path, valid_variants[0]).expect("seed hot.rhai");

    let mut driver = SimDriver::new(
        HotReloadWorld::new(0xF022_0005, [0x5A; 32]),
        ScriptedInput::default(),
    )
    .expect("driver");
    let limits = ScriptLimits {
        max_operations: 500,
        ..ScriptLimits::default()
    };
    let mut rt = ScriptRuntime::new(limits, CommandBufferLimits::default())
        .expect("runtime")
        .with_fault_policy(FaultPolicy::Quarantine);
    rt.register_script(
        sid("a_healthy"),
        "fn on_tick(q, cmds) { cmds.emit(\"healthy.add\", #{ delta: 1 }); }",
    )
    .expect("register healthy");
    rt.register_script(sid("b_hot"), valid_variants[0])
        .expect("register hot");

    let mut reloader = FileHotReloader::new(&base).expect("reloader");
    reloader
        .watch_file(sid("b_hot"), "hot.rhai")
        .expect("watch hot.rhai");

    let inbox = ScriptReloadInbox::new();
    let inbox_writer = inbox.clone();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_writer = Arc::clone(&stop);
    let writer_path = hot_path.clone();

    // Concurrent fuzzer thread rapidly alternating valid / invalid / faulting edits
    // on both disk and the thread-safe inbox while the sim thread ticks.
    let writer = std::thread::spawn(move || {
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut iter: u64 = 0;
        while !stop_writer.load(Ordering::Relaxed) && iter < 400 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let pick = (state % 8) as usize;
            let payload: &[u8] = match pick {
                0..=2 => valid_variants[pick].as_bytes(),
                3..=5 => invalid_variants[pick - 3].as_bytes(),
                6 => faulting_variants[0].as_bytes(),
                _ => faulting_variants[1].as_bytes(),
            };
            let _ = std::fs::write(&writer_path, payload);
            if iter.is_multiple_of(5) {
                inbox_writer.push_bytes(sid("b_hot"), payload.to_vec());
            }
            iter += 1;
        }
    });

    const TICKS: u64 = 120;
    for _ in 0..TICKS {
        let prev_hot = driver.world().hot_sum;
        // Between-tick poll & atomic swap only.
        let _ = reloader.poll_and_swap(&mut rt);
        let _ = inbox.drain_into(&mut rt);
        let _ = rt.apply_pending_swaps();

        rt.step_driver(
            &mut driver,
            (),
            &[HookInvocation::Tick],
            HotReloadWorld::populate_query,
        )
        .expect("sim tick must never crash during concurrent hot-reload fuzz");

        // Invariant: faulting script's delta=1000 must NEVER leak into hot_sum!
        let step_delta = driver.world().hot_sum - prev_hot;
        assert!(
            matches!(step_delta, 0 | 1 | 2 | 4),
            "torn or leaked faulting delta detected: {step_delta}"
        );
    }

    stop.store(true, Ordering::Relaxed);
    writer.join().expect("writer thread joined cleanly");

    // Healthy script ran every single tick undisturbed.
    assert_eq!(
        driver.world().healthy_sum,
        i64::try_from(TICKS).expect("fits")
    );
    assert_eq!(driver.world().header().tick_count, TICKS);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tier1_multi_hook_quarantine_discards_earlier_hooks_and_refunds_tick_budget() {
    let limits = CommandBufferLimits {
        max_commands_per_script: 2,
        max_commands_per_tick: 2,
        ..CommandBufferLimits::default()
    };
    let mut rt = ScriptRuntime::new(ScriptLimits::default(), limits)
        .expect("runtime")
        .with_fault_policy(FaultPolicy::Quarantine);

    // Script A emits 1 command in on_input, then faults in on_tick.
    let script_a = r#"
        let count = 0;
        fn on_input(q, input, cmds) {
            count += 1;
            cmds.emit("faulty.add", #{ delta: 100 });
        }
        fn on_tick(q, cmds) {
            let boom = 1 / 0;
        }
    "#;
    // Script B emits 2 commands in on_tick — only succeeds if A's discarded
    // on_input command was refunded from max_commands_per_tick (2)!
    let script_b = r#"
        fn on_tick(q, cmds) {
            cmds.emit("healthy.add", #{ delta: 1 });
            cmds.emit("healthy.add", #{ delta: 2 });
        }
    "#;
    rt.register_script(sid("a_faulty"), script_a)
        .expect("register a");
    rt.register_script(sid("b_healthy"), script_b)
        .expect("register b");

    let (batch, _) = rt
        .dispatch_hooks(
            &[
                HookInvocation::Input(owo_engine_script::OrderedMap::new()),
                HookInvocation::Tick,
            ],
            &empty_query(),
        )
        .expect("dispatch_hooks succeeds under quarantine");

    assert_eq!(batch.len(), 2);
    assert!(
        batch
            .as_slice()
            .iter()
            .all(|c| c.script_id == sid("b_healthy"))
    );
    assert!(
        rt.script_health(&sid("a_faulty"))
            .expect("health")
            .is_quarantined()
    );
    assert_eq!(rt.quarantined_scripts(), vec![&sid("a_faulty")]);

    // Explicit unquarantine transitions back to Active.
    assert!(rt.unquarantine(&sid("a_faulty")));
    assert!(!rt.unquarantine(&sid("a_faulty")));
    assert!(
        rt.script_health(&sid("a_faulty"))
            .expect("health")
            .is_active()
    );

    // Unregistered script_id fails closed with NotFound.
    let err = rt
        .stage_reload(sid("missing"), "fn on_tick(q, cmds) {}")
        .expect_err("unregistered must fail");
    assert_eq!(err.code(), ScriptErrorCode::NotFound);

    // ScriptReloadInbox rejects invalid UTF-8 cleanly and cancels any pending swap.
    let v2 = "fn on_tick(q, cmds) { cmds.emit(\"healthy.add\", #{ delta: 99 }); }";
    let staged = rt.stage_reload(sid("b_healthy"), v2).expect("stage v2");
    assert!(matches!(staged, ReloadStageOutcome::Staged { .. }));
    assert_eq!(rt.pending_swap_count(), 1);

    let inbox = ScriptReloadInbox::new();
    inbox.push_bytes(sid("b_healthy"), vec![0xFF, 0xFE, 0xFD]);
    let outcomes = inbox.drain_into(&mut rt);
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(
        outcomes[0],
        ReloadStageOutcome::RejectedPreservedLkg(ref d)
            if d.error.code() == ScriptErrorCode::ParseError
    ));
    assert_eq!(
        rt.pending_swap_count(),
        0,
        "early rejection must cancel stale pending swap"
    );
    assert!(rt.apply_pending_swaps().is_empty());
}

#[test]
fn tier1_ast_cache_enforces_compile_time_limits_across_hosts() {
    let lenient = ScriptHost::new(ScriptLimits {
        max_functions: 8,
        ..ScriptLimits::default()
    })
    .expect("lenient host");
    let strict = ScriptHost::new(ScriptLimits {
        max_functions: 1,
        ..ScriptLimits::default()
    })
    .expect("strict host");

    let two_fns = "fn a() { 1 } fn b() { 2 }";
    let mut cache = AstCache::new(4).expect("cache");
    let ok = cache
        .compile_or_get(&lenient, two_fns)
        .expect("lenient compiles");
    assert!(!ok.cache_hit);

    let err = cache
        .compile_or_get(&strict, two_fns)
        .expect_err("strict host must not reuse lenient cached AST");
    assert_eq!(err.code(), ScriptErrorCode::MemoryLimitExceeded);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tier1_file_hot_reloader_rejects_oversized_file_and_preserves_lkg() {
    let base = temp_test_dir("oversized_file");
    std::fs::create_dir_all(&base).expect("create dir");
    let script_path = base.join("big.rhai");
    let v1 = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 3 }); }";
    std::fs::write(&script_path, v1).expect("write v1");

    let limits = ScriptLimits {
        max_source_bytes: 128,
        ..ScriptLimits::default()
    };
    let mut rt = ScriptRuntime::new(limits, CommandBufferLimits::default()).expect("runtime");
    rt.register_script(sid("big"), v1).expect("register v1");

    let mut reloader = FileHotReloader::new(&base).expect("reloader");
    reloader
        .watch_file(sid("big"), "big.rhai")
        .expect("watch big.rhai");

    // Write a file exceeding max_source_bytes (128 bytes).
    let oversized = format!("// {}\n{v1}", "x".repeat(256));
    std::fs::write(&script_path, oversized).expect("write oversized");

    let rep = reloader.poll_and_swap(&mut rt);
    assert!(rep.applied.is_empty());
    assert_eq!(rep.staged.len(), 1);
    assert!(matches!(
        rep.staged[0],
        ReloadStageOutcome::RejectedPreservedLkg(ref d)
            if d.error.code() == ScriptErrorCode::SourceTooLarge
    ));

    // LKG v1 still active.
    let tick = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("tick lkg");
    assert_eq!(
        tick.commands.as_slice()[0].command.payload.get("delta"),
        Some(&CommandValue::Int(3))
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
#[test]
fn tier1_file_hot_reloader_rejects_runtime_symlink_swap_and_preserves_lkg() {
    let base = temp_test_dir("runtime_symlink_swap");
    let root = base.join("scripts");
    let outside = base.join("outside");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&outside).expect("outside");

    let good_file = root.join("mod.rhai");
    let v1 = "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 5 }); }";
    std::fs::write(&good_file, v1).expect("write v1");

    let outside_file = outside.join("evil.rhai");
    std::fs::write(
        &outside_file,
        "fn on_tick(q, cmds) { cmds.emit(\"hot.add\", #{ delta: 999 }); }",
    )
    .expect("write outside");

    let mut rt = ScriptRuntime::new(ScriptLimits::default(), CommandBufferLimits::default())
        .expect("runtime");
    rt.register_script(sid("mod"), v1).expect("register v1");

    let mut reloader = FileHotReloader::new(&root).expect("reloader");
    reloader
        .watch_file(sid("mod"), "mod.rhai")
        .expect("watch mod.rhai");

    // Replace regular file with symlink escaping root_dir at runtime.
    std::fs::remove_file(&good_file).expect("remove good");
    std::os::unix::fs::symlink(&outside_file, &good_file).expect("swap symlink");

    let rep = reloader.poll_and_swap(&mut rt);
    assert!(rep.applied.is_empty());
    assert_eq!(rep.staged.len(), 1);
    assert!(matches!(
        rep.staged[0],
        ReloadStageOutcome::RejectedPreservedLkg(ref d)
            if d.error.code() == ScriptErrorCode::InvalidConfig
    ));

    // LKG v1 (delta=5) still active.
    let tick = rt
        .dispatch_hook(&HookInvocation::Tick, &empty_query())
        .expect("tick lkg");
    assert_eq!(
        tick.commands.as_slice()[0].command.payload.get("delta"),
        Some(&CommandValue::Int(5))
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(not(target_arch = "wasm32"))]
fn temp_test_dir(tag: &str) -> std::path::PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(std::path::Path::parent)
                .expect("workspace root")
                .join("target")
        });
    base.join(format!("scrp-05-{tag}-{}", std::process::id()))
}
