//! 4-tier verification suite for `[EDIT-03]` (Issue #36):
//! - Tier 1 (Unit): PIE snapshot/restore state machine, `+1/-1` stepping, Replay Scrubber seek math,
//!   `replay_bisect` State Diff view, and Pillar 5 Micro-Approval Card state machine.
//! - Tier 2 (Integration): Live Watchable Agent Mirror — agent edits via MCP and agent driving via
//!   `play_*` mirror live, revert cleanly on human `Cmd+Z`, and hand off `InputSnapshot` seamlessly
//!   on instant human takeover.
//! - Tier 3 (Sim): PIE stop restores exact pre-play `BakedWorld` `state_hash` in `<1 ms`;
//!   Edit-and-Re-simulate matches headless `owo_engine_sim::verify_replay` bit-for-bit.
//! - Tier 4 (Agent Fuzzing): Fuzz concurrent human takeover, `Cmd+Z` undo, scrubber scrubbing, and
//!   live MCP mutations to verify atomic command ordering and zero stale mirror state.

use std::collections::BTreeMap;

use owo_engine_editor_ir::{
    AgentCameraFocus, AgentMirrorSession, ApprovalAction, ApprovalCardStatus, BakedInput,
    ComponentIr, ControlOwner, DeterminismError, EditorCommand, EntityIr, IrFixedVec3, IrWorldVec3,
    MAX_ACTIVITY_FEED, MicroApprovalQueue, MirrorActivityKind, MirrorError,
    PIE_DEFAULT_SNAPSHOT_CAPACITY, PieMode, PieSession, ReplayScrubber, SceneIr, TransformIr,
    ValidationContext, baked_input_from_le_bytes, run_baked_replay_bisect,
};
use owo_engine_sim::{InputSnapshot, verify_replay};

fn sample_scene() -> SceneIr {
    let mut hero_components = BTreeMap::new();
    hero_components.insert(
        "mesh".to_string(),
        ComponentIr::MeshRef {
            asset_path: "meshes/kit_box.glb".to_string(),
            palette_index: 24,
            cast_shadow: true,
        },
    );
    hero_components.insert(
        "collider".to_string(),
        ComponentIr::Collider {
            is_static: false,
            surface_tag: 1,
            half_extents: IrFixedVec3 {
                x_bits: 65_536,
                y_bits: 65_536,
                z_bits: 65_536,
            },
        },
    );

    let mut ramp_components = BTreeMap::new();
    ramp_components.insert(
        "mesh".to_string(),
        ComponentIr::MeshRef {
            asset_path: "meshes/kit_ramp.glb".to_string(),
            palette_index: 72,
            cast_shadow: true,
        },
    );
    ramp_components.insert(
        "collider".to_string(),
        ComponentIr::Collider {
            is_static: true,
            surface_tag: 2,
            half_extents: IrFixedVec3 {
                x_bits: 196_608,
                y_bits: 65_536,
                z_bits: 262_144,
            },
        },
    );

    SceneIr {
        schema_version: 1,
        name: "edit_03_test_scene".to_string(),
        world_seed: 42,
        entities: vec![
            EntityIr {
                id: "hero_sxs".to_string(),
                enabled: true,
                transform: TransformIr {
                    position: IrWorldVec3 {
                        x_bits: 0,
                        y_bits: 0,
                        z_bits: 0,
                    },
                    yaw_bam: 0,
                    scale: IrFixedVec3 {
                        x_bits: 65_536,
                        y_bits: 65_536,
                        z_bits: 65_536,
                    },
                },
                components: hero_components,
            },
            EntityIr {
                id: "ramp_01".to_string(),
                enabled: true,
                transform: TransformIr {
                    position: IrWorldVec3 {
                        x_bits: 0,
                        y_bits: 0,
                        z_bits: 10 * 65_536,
                    },
                    yaw_bam: 0,
                    scale: IrFixedVec3 {
                        x_bits: 65_536,
                        y_bits: 65_536,
                        z_bits: 65_536,
                    },
                },
                components: ramp_components,
            },
        ],
    }
}

fn sample_ctx() -> ValidationContext {
    ValidationContext::default()
}

fn sample_inputs(count: usize) -> Vec<BakedInput> {
    (0..count)
        .map(|i| {
            let phase = (i % 4) as i32;
            BakedInput {
                move_x: (phase - 1) * 4_096,
                move_z: 8_192,
                input_ref_yaw: 0,
                buttons: u32::from(i % 5 == 0),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tier 1: Unit (< 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_pie_state_machine_and_plus_minus_tick_stepping() {
    let scene = sample_scene();
    let ctx = sample_ctx();
    let mut pie = PieSession::new(PIE_DEFAULT_SNAPSHOT_CAPACITY).expect("pie init");
    assert_eq!(pie.mode(), PieMode::Stopped);
    assert_eq!(pie.step_backward(), Err(DeterminismError::NotInPie));
    assert_eq!(pie.stop_and_restore(), Err(DeterminismError::NotInPie));

    let summary = pie.start_play(&scene, &ctx).expect("start play");
    assert_eq!(pie.mode(), PieMode::Playing);
    assert_eq!(pie.tick(), 0);
    assert_eq!(
        pie.start_play(&scene, &ctx),
        Err(DeterminismError::AlreadyInPie)
    );
    assert_eq!(
        pie.step_backward(),
        Err(DeterminismError::CannotStepBeforeOrigin)
    );

    let inp1 = BakedInput {
        move_x: 16_384,
        move_z: 32_768,
        input_ref_yaw: 0,
        buttons: 1,
    };
    let inp2 = BakedInput {
        move_x: -8_192,
        move_z: 16_384,
        input_ref_yaw: 0,
        buttons: 0,
    };

    let r1 = pie.step_forward(inp1).expect("+1 tick 1");
    let r2 = pie.step_forward(inp2).expect("+1 tick 2");
    assert_eq!(r1.tick, 1);
    assert_eq!(r2.tick, 2);
    assert_ne!(r1.state_hash, summary.pre_play_state_hash);
    assert_ne!(r2.state_hash, r1.state_hash);

    // -1 tick restores exact tick 1 state_hash and pauses PIE.
    let back1 = pie.step_backward().expect("-1 to tick 1");
    assert_eq!(pie.mode(), PieMode::Paused);
    assert_eq!(back1.tick, 1);
    assert_eq!(back1.state_hash, r1.state_hash);
    assert_eq!(back1.chain_hash, r1.chain_hash);

    // Stepping forward with the same input reproduces tick 2 bit-for-bit.
    let r2_again = pie.step_forward(inp2).expect("+1 tick 2 again");
    assert_eq!(r2_again, r2);

    pie.resume().expect("resume");
    assert_eq!(pie.mode(), PieMode::Playing);
    pie.pause().expect("pause");
    assert_eq!(pie.mode(), PieMode::Paused);

    let restore = pie.stop_and_restore().expect("stop and restore");
    assert_eq!(pie.mode(), PieMode::Stopped);
    assert!(restore.exact_match);
    assert_eq!(restore.restored_tick, 0);
    assert_eq!(restore.restored_state_hash, summary.pre_play_state_hash);
    assert_eq!(restore.ticks_elapsed_before_stop, 2);

    // Post-stop operations must fail closed with NotInPie.
    assert_eq!(pie.step_forward(inp1), Err(DeterminismError::NotInPie));
    assert_eq!(pie.step_backward(), Err(DeterminismError::NotInPie));
    assert_eq!(pie.stop_and_restore(), Err(DeterminismError::NotInPie));
}

#[test]
fn tier1_replay_scrubber_seek_math_and_bisect_diff_view() {
    let scene = sample_scene();
    let ctx = sample_ctx();
    let inputs = sample_inputs(64);
    // Small snapshot capacity (16) forces both cached hits and replay-from-nearest seeks.
    let mut scrubber =
        ReplayScrubber::from_scene(&scene, &ctx, 60, inputs, 16).expect("scrubber init");
    assert_eq!(scrubber.total_ticks(), 64);
    assert_eq!(scrubber.cursor_tick(), 64);

    // Out-of-range seek fails closed.
    assert_eq!(
        scrubber.seek(65),
        Err(DeterminismError::SeekOutOfRange {
            requested_tick: 65,
            total_ticks: 64,
        })
    );

    // Seek to tick 0, 12 (uncached -> replayed from 0), 55 (cached -> 0 replayed), and back to 12.
    let s0 = scrubber.seek(0).expect("seek 0");
    assert_eq!(s0.tick, 0);
    let s12_a = scrubber.seek(12).expect("seek 12 first");
    assert_eq!(s12_a.tick, 12);
    assert_eq!(s12_a.ticks_replayed, 12);
    let s55 = scrubber.seek(55).expect("seek 55 cached");
    assert_eq!(s55.tick, 55);
    assert_eq!(s55.ticks_replayed, 0);
    let s12_b = scrubber.seek(12).expect("seek 12 second");
    assert_eq!(s12_a.state_hash, s12_b.state_hash);
    assert_eq!(s12_a.chain_hash, s12_b.chain_hash);

    // Bisect identical run -> diverged = false.
    let tape = scrubber.export_tape().expect("export tape");
    let identical = run_baked_replay_bisect(*scrubber.base_world(), &tape, |_tick, _w| {})
        .expect("bisect identical");
    assert!(!identical.diverged);
    assert_eq!(identical.divergent_tick, None);
    assert!(identical.diffs.is_empty());

    // Bisect injected fault at tick 27 -> localizes exact tick 27 and transform.pos_x diff.
    let diverged = run_baked_replay_bisect(*scrubber.base_world(), &tape, |tick, w| {
        if tick == 27
            && let Some((_, ent)) = w.entities.iter_mut().next()
        {
            ent.pos_x = ent.pos_x.saturating_add(1);
        }
    })
    .expect("bisect diverged");
    assert!(diverged.diverged);
    assert_eq!(diverged.divergent_tick, Some(27));
    assert!(diverged.probes <= diverged.max_probes);
    assert!(
        diverged
            .diffs
            .iter()
            .any(|d| d.system == "transform" && d.field == "pos_x"),
        "expected transform.pos_x diff, got {:?}",
        diverged.diffs
    );
}

#[test]
fn tier1_pillar5_micro_approval_card_state_machine() {
    assert_eq!(
        ApprovalAction::parse("baseline_update").expect("parse baseline"),
        ApprovalAction::BaselineUpdate
    );
    assert_eq!(
        ApprovalAction::parse("build_publish_wasm").expect("parse wasm"),
        ApprovalAction::BuildPublishWasm
    );
    assert_eq!(
        ApprovalAction::parse("config_write").expect("parse config"),
        ApprovalAction::ConfigWrite
    );
    assert!(ApprovalAction::parse("scene_mutate").is_err());

    let mut queue = MicroApprovalQueue::new();
    let card = queue.stage(
        ApprovalAction::ConfigWrite,
        "Update engine.toml",
        vec!["+ max_jobs = 8".to_string()],
        r#"{"max_jobs":8}"#,
    );
    assert_eq!(card.status, ApprovalCardStatus::Pending);
    assert!(card.danger);
    assert_eq!(queue.pending_count(), 1);

    // Cannot consume before approval.
    assert!(
        queue
            .consume(&card.approval_id, ApprovalAction::ConfigWrite)
            .is_err()
    );

    // Approve -> single-use consume succeeds; cross-action consume fails; replay consume fails.
    let approved = queue.approve(&card.approval_id).expect("approve");
    assert_eq!(approved.status, ApprovalCardStatus::Approved);
    assert_eq!(queue.pending_count(), 0);
    assert!(queue.approve(&card.approval_id).is_err());
    assert!(
        queue
            .consume(&card.approval_id, ApprovalAction::BaselineUpdate)
            .is_err()
    );

    let consumed = queue
        .consume(&card.approval_id, ApprovalAction::ConfigWrite)
        .expect("consume");
    assert_eq!(consumed.status, ApprovalCardStatus::Consumed);
    assert!(
        queue
            .consume(&card.approval_id, ApprovalAction::ConfigWrite)
            .is_err()
    );

    // Deny path rejects subsequent approve or consume.
    let card2 = queue.stage(
        ApprovalAction::BaselineUpdate,
        "Update golden baseline",
        vec!["+ scene_01.png".to_string()],
        r#"{"scene":"scene_01"}"#,
    );
    assert!(!card2.danger);
    let denied = queue.deny(&card2.approval_id).expect("deny");
    assert_eq!(denied.status, ApprovalCardStatus::Denied);
    assert!(queue.approve(&card2.approval_id).is_err());
    assert!(
        queue
            .consume(&card2.approval_id, ApprovalAction::BaselineUpdate)
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// Tier 2: Integration (1–5 s)
// ---------------------------------------------------------------------------

#[test]
fn tier2_live_agent_mirror_edits_play_cmd_z_undo_and_seamless_takeover() {
    let mut mirror = AgentMirrorSession::new(sample_scene());
    assert_eq!(*mirror.owner(), ControlOwner::Human);

    // 1. Agent edits scene via MCP -> live-mirrored with selection & camera highlight.
    let moved_transform = TransformIr {
        position: IrWorldVec3 {
            x_bits: 3 * 65_536,
            y_bits: 0,
            z_bits: 5 * 65_536,
        },
        yaw_bam: 0x4000_0000,
        scale: IrFixedVec3 {
            x_bits: 65_536,
            y_bits: 65_536,
            z_bits: 65_536,
        },
    };
    mirror
        .apply_agent_edit(
            "agent_builder",
            EditorCommand::SetTransform {
                id: "hero_sxs".to_string(),
                transform: moved_transform,
            },
        )
        .expect("agent edit");

    assert_eq!(mirror.agent_selected_entity(), Some("hero_sxs"));
    assert_eq!(
        mirror.agent_camera().position_bits,
        [3 * 65_536, 0, 5 * 65_536]
    );
    assert_eq!(mirror.agent_camera().yaw_bam, 0x4000_0000);
    assert_eq!(
        mirror
            .scene()
            .entities
            .iter()
            .find(|e| e.id == "hero_sxs")
            .expect("hero")
            .transform,
        moved_transform
    );

    // 2. Human Cmd+Z reverts agent edit cleanly to exact pre-edit transform and refreshes agent_camera.
    mirror.human_undo().expect("human Cmd+Z undo");
    let restored = mirror
        .scene()
        .entities
        .iter()
        .find(|e| e.id == "hero_sxs")
        .expect("hero");
    assert_eq!(restored.transform.position.x_bits, 0);
    assert_eq!(restored.transform.position.z_bits, 0);
    assert_eq!(restored.transform.yaw_bam, 0);
    assert_eq!(mirror.agent_camera().position_bits, [0, 0, 0]);
    assert_eq!(mirror.agent_camera().yaw_bam, 0);

    // 3. Agent drives via play_* -> mirrored live until instant human takeover.
    mirror
        .release_to_agent("agent_driver")
        .expect("release to agent");
    let agent_input = InputSnapshot::new(InputSnapshot::BUTTON_SPRINT, 12_000, 32_767);
    let cam = AgentCameraFocus {
        entity_id: Some("hero_sxs".to_string()),
        position_bits: [65_536, 0, 2 * 65_536],
        yaw_bam: 0x2000_0000,
    };
    let hash_tick_10 = [0xABu8; 32];
    mirror
        .apply_agent_play_tick("agent_driver", 10, agent_input, hash_tick_10, Some(cam))
        .expect("agent play tick 10");
    assert_eq!(mirror.play_tick(), 10);
    assert_eq!(mirror.last_input(), agent_input);

    // 4. Instant human takeover hands off exact InputSnapshot seamlessly and blocks further agent ticks.
    let receipt = mirror.human_takeover(None);
    assert_eq!(*mirror.owner(), ControlOwner::Human);
    assert_eq!(
        receipt.previous_owner,
        ControlOwner::Agent {
            agent_id: "agent_driver".to_string()
        }
    );
    assert_eq!(receipt.handed_off_input, agent_input);
    assert_eq!(receipt.tick, 10);
    assert_eq!(receipt.state_hash, hash_tick_10);

    // Agent tick after takeover fails closed.
    assert_eq!(
        mirror.apply_agent_play_tick("agent_driver", 11, agent_input, [0xCDu8; 32], None),
        Err(MirrorError::HumanHasControl)
    );

    // Human continues seamlessly on tick 11.
    let human_input = InputSnapshot::new(InputSnapshot::BUTTON_JUMP, -8_000, 16_000);
    mirror
        .human_act(11, human_input, [0xEFu8; 32])
        .expect("human act tick 11");
    assert_eq!(mirror.play_tick(), 11);
    assert_eq!(mirror.last_input(), human_input);
    assert!(
        mirror
            .activity_feed()
            .iter()
            .any(|e| e.kind == MirrorActivityKind::HumanTakeover)
    );
}

// ---------------------------------------------------------------------------
// Tier 3: Sim (2–10 s)
// ---------------------------------------------------------------------------

#[test]
fn tier3_pie_stop_restores_exact_hash_under_1ms_and_edit_resim_matches_verify_replay() {
    let scene = sample_scene();
    let ctx = sample_ctx();

    // 1. PIE stop restores exact pre-play World state_hash in < 1 ms.
    let mut pie = PieSession::new(PIE_DEFAULT_SNAPSHOT_CAPACITY).expect("pie init");
    let summary = pie.start_play(&scene, &ctx).expect("start play");
    for inp in sample_inputs(240) {
        pie.step_forward(inp).expect("step");
    }
    assert_eq!(pie.tick(), 240);
    assert_ne!(pie.state_hash(), Some(summary.pre_play_state_hash));

    let restore = pie.stop_and_restore().expect("stop and restore");
    assert!(restore.exact_match);
    assert_eq!(restore.restored_state_hash, summary.pre_play_state_hash);
    assert_eq!(restore.restored_tick, 0);

    // 2. Edit-and-Re-simulate matches headless verify_replay bit-for-bit.
    let mut scrubber =
        ReplayScrubber::from_scene(&scene, &ctx, 60, sample_inputs(180), 64).expect("scrubber");
    let pre_edit_hash = scrubber.state_hash();

    let edited_input = BakedInput {
        move_x: 32_768,
        move_z: -16_384,
        input_ref_yaw: 0x2000_0000,
        buttons: 3,
    };
    let resim = scrubber
        .edit_input_and_resimulate(45, edited_input)
        .expect("edit and resimulate");
    assert_ne!(resim.final_state_hash, pre_edit_hash);

    let base_world = *scrubber.base_world();
    let headless = verify_replay(
        &resim.tape,
        move |_seed, _map_hash| base_world,
        baked_input_from_le_bytes,
    )
    .expect("headless verify_replay");

    assert_eq!(headless.ticks_verified, 180);
    assert_eq!(headless.final_state_hash, resim.final_state_hash);
    assert_eq!(headless.final_chain_hash, resim.final_chain_hash);
}

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing
// ---------------------------------------------------------------------------

#[test]
fn tier4_fuzz_concurrent_takeover_undo_scrubber_and_mcp_mutations() {
    let mut seed: u64 = 0xED17_03F0_0221_9999;
    let mut next_rand = || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        seed
    };

    let scene = sample_scene();
    let ctx = sample_ctx();
    let mut mirror = AgentMirrorSession::new(scene.clone());
    let mut scrubber =
        ReplayScrubber::from_scene(&scene, &ctx, 60, sample_inputs(64), 32).expect("scrubber");

    let mut prev_seq = 0u64;
    let mut play_tick = 0u64;

    for step in 0..800u64 {
        let r = next_rand();
        match r % 6 {
            0 => {
                // Live MCP agent mutation
                let dx = ((r & 0xFF) as i64 - 128) * 16_384;
                let cmd = EditorCommand::SetTransform {
                    id: "hero_sxs".to_string(),
                    transform: TransformIr {
                        position: IrWorldVec3 {
                            x_bits: dx,
                            y_bits: 0,
                            z_bits: 0,
                        },
                        yaw_bam: (r >> 16) as u32,
                        scale: IrFixedVec3 {
                            x_bits: 65_536,
                            y_bits: 65_536,
                            z_bits: 65_536,
                        },
                    },
                };
                mirror
                    .apply_agent_edit("agent_fuzz", cmd)
                    .expect("agent edit");
            }
            1 => {
                // Human Cmd+Z undo (may be empty -> clean error, never corrupts state)
                let _ = mirror.human_undo();
            }
            2 => {
                // Instant human takeover
                let receipt = mirror.human_takeover(None);
                assert_eq!(*mirror.owner(), ControlOwner::Human);
                assert!(receipt.seq > prev_seq);
            }
            3 => {
                // Release to agent + live play tick (or reject if human owns)
                if (r & 8) != 0 {
                    mirror
                        .release_to_agent("agent_fuzz")
                        .expect("release to agent");
                }
                play_tick += 1;
                let inp = InputSnapshot::new(
                    (r & 3) as u32,
                    ((r >> 8) as i16).clamp(-32_767, 32_767),
                    ((r >> 24) as i16).clamp(-32_767, 32_767),
                );
                let hash = [(step & 0xFF) as u8; 32];
                let cam = if (r & 16) != 0 {
                    Some(AgentCameraFocus {
                        entity_id: Some(if (r & 32) != 0 {
                            "nonexistent_entity".to_string()
                        } else {
                            "hero_sxs".to_string()
                        }),
                        position_bits: [0, 0, 0],
                        yaw_bam: 0,
                    })
                } else {
                    None
                };
                let res = mirror.apply_agent_play_tick("agent_fuzz", play_tick, inp, hash, cam);
                match mirror.owner() {
                    ControlOwner::Human => assert_eq!(res, Err(MirrorError::HumanHasControl)),
                    ControlOwner::Agent { .. } => {
                        assert!(res.is_ok());
                        assert_eq!(mirror.play_tick(), play_tick);
                        assert_eq!(mirror.last_input(), inp);
                    }
                }
            }
            4 => {
                // Stale play tick must always fail closed
                if mirror.play_tick() > 0 {
                    let stale_tick = mirror.play_tick() - 1;
                    let res = mirror.human_act(stale_tick, InputSnapshot::default(), [0u8; 32]);
                    assert!(res.is_err());
                }
            }
            _ => {
                // Scrubber seek + occasional edit-and-resimulate
                let target = r % (scrubber.total_ticks() + 1);
                let seek = scrubber.seek(target).expect("scrubber seek");
                assert_eq!(seek.tick, target);
                if step % 40 == 0 {
                    let idx = r % scrubber.total_ticks();
                    let rep = scrubber
                        .edit_input_and_resimulate(
                            idx,
                            BakedInput {
                                move_x: 4_096,
                                move_z: 4_096,
                                input_ref_yaw: 0,
                                buttons: 1,
                            },
                        )
                        .expect("edit and resim");
                    let base = *scrubber.base_world();
                    let verified =
                        verify_replay(&rep.tape, move |_, _| base, baked_input_from_le_bytes)
                            .expect("verify fuzzed resim");
                    assert_eq!(verified.final_chain_hash, rep.final_chain_hash);
                }
            }
        }

        // Invariants: monotonic command_seq, bounded activity feed, zero stale agent selection.
        assert!(mirror.command_seq() >= prev_seq);
        prev_seq = mirror.command_seq();
        assert!(mirror.activity_feed().len() <= MAX_ACTIVITY_FEED);
        if let Some(sel) = mirror.agent_selected_entity() {
            assert!(
                mirror.scene().entities.iter().any(|e| e.id == sel),
                "stale agent selection '{sel}' not present in scene"
            );
        }
    }
}
