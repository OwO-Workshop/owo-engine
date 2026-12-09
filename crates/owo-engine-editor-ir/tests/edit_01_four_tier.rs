//! 4-Tier verification suite for `[EDIT-01]` (`RULE-030`):
//! 1. Unit: Nested transactional undo/redo round-trip to bit-identical `.ron`/`.toml` & `World` hash.
//! 2. Integration: Static `level_validate` gates + `schemars` JSON Schema reflection.
//! 3. Sim: Byte-reproducible live bake to runtime `BakedWorld` + `SimDriver` execution.
//! 4. Agent Fuzzing: Randomized edit/undo/redo sequences and malformed `.ron`/`.toml` inputs.

use std::collections::BTreeMap;

use owo_engine_editor_ir::{
    BakeError, BakedInput, BakedWorld, ComponentIr, DEFAULT_MAX_LOCAL_COORD, EditorBus,
    EditorCommand, EditorError, EditorEvent, EntityIr, IrError, IrFixedVec3, IrWorldVec3,
    MAX_BATCH_DEPTH, MAX_HISTORY_CAPACITY, MAX_IR_BYTES, MAX_LOCAL_COORD_BITS, MAX_SCENE_ENTITIES,
    SCENE_IR_VERSION, SceneFormat, SceneIr, TransformIr, ValidationCode, ValidationContext,
    bake_scene, is_safe_relative_asset_path, level_validate, reflect_schemas_json,
};
use owo_engine_sim::{SimDriver, World};

fn sample_assets() -> ValidationContext {
    ValidationContext::with_assets([
        "meshes/sxs_hero.glb",
        "meshes/pine_prop.glb",
        "scripts/sxs_driver.rhai",
        "scripts/checkpoint.rhai",
    ])
}

fn sample_hero_entity(id: &str, x: i32, z: i32) -> EntityIr {
    let mut components = BTreeMap::new();
    components.insert(
        "mesh".to_string(),
        ComponentIr::MeshRef {
            asset_path: "meshes/sxs_hero.glb".to_string(),
            palette_index: 3,
            cast_shadow: true,
        },
    );
    components.insert(
        "script".to_string(),
        ComponentIr::ScriptRef {
            script_path: "scripts/sxs_driver.rhai".to_string(),
            entry_hook: "on_tick".to_string(),
        },
    );
    components.insert(
        "collider".to_string(),
        ComponentIr::Collider {
            is_static: false,
            surface_tag: 1,
            half_extents: IrFixedVec3::from_ints(2, 1, 3),
        },
    );
    components.insert(
        "role".to_string(),
        ComponentIr::Tag {
            value: "hero".to_string(),
        },
    );
    EntityIr {
        id: id.to_string(),
        enabled: true,
        transform: TransformIr {
            yaw_bam: 0x4000_0000,
            position: IrWorldVec3::from_ints(x, 0, z),
            scale: IrFixedVec3::one(),
        },
        components,
    }
}

fn sample_prop_entity(id: &str, x: i32, z: i32) -> EntityIr {
    let mut components = BTreeMap::new();
    components.insert(
        "mesh".to_string(),
        ComponentIr::MeshRef {
            asset_path: "meshes/pine_prop.glb".to_string(),
            palette_index: 7,
            cast_shadow: false,
        },
    );
    components.insert(
        "collider".to_string(),
        ComponentIr::Collider {
            is_static: true,
            surface_tag: 2,
            half_extents: IrFixedVec3::from_ints(1, 4, 1),
        },
    );
    components.insert(
        "zone".to_string(),
        ComponentIr::Trigger {
            event_name: "enter_grove".to_string(),
            half_extents: IrFixedVec3::from_ints(5, 5, 5),
        },
    );
    EntityIr {
        id: id.to_string(),
        enabled: true,
        transform: TransformIr {
            yaw_bam: 0x8000_0000,
            position: IrWorldVec3::from_ints(x, 1, z),
            scale: IrFixedVec3::from_ints(2, 2, 2),
        },
        components,
    }
}

// ============================================================================
// Tier 1 (Unit): Transactional nested undo/redo -> bit-identical IR & World hash
// ============================================================================

#[test]
fn tier1_nested_undo_redo_round_trips_bit_identical_ron_toml_and_world_hash() {
    let ctx = sample_assets();
    let initial = SceneIr::new("canyon_track", -42);
    let mut bus = EditorBus::new(initial);

    let snap0_ron = bus.scene().to_ron().expect("initial ron");
    let snap0_toml = bus.scene().to_toml().expect("initial toml");
    let snap0_world = bake_scene(bus.scene(), &ctx)
        .expect("initial bake")
        .world_hash;

    // Arbitrarily nested Batch (3 levels deep)
    let nested_tx = EditorCommand::Batch {
        label: "build_track_segment".to_string(),
        commands: vec![
            EditorCommand::SetSceneMeta {
                name: Some("canyon_track_v2".to_string()),
                world_seed: Some(i64::MIN + 77),
            },
            EditorCommand::SpawnEntity {
                entity: sample_hero_entity("sxs_01", 10, -25),
            },
            EditorCommand::Batch {
                label: "place_props".to_string(),
                commands: vec![
                    EditorCommand::SpawnEntity {
                        entity: sample_prop_entity("pine_02", 120, 40),
                    },
                    EditorCommand::Batch {
                        label: "fine_tune_pine".to_string(),
                        commands: vec![
                            EditorCommand::SetTransform {
                                id: "pine_02".to_string(),
                                transform: TransformIr {
                                    yaw_bam: 0x1234_5678,
                                    position: IrWorldVec3::from_ints(124, 2, 44),
                                    scale: IrFixedVec3::from_ints(1, 3, 1),
                                },
                            },
                            EditorCommand::SetComponent {
                                id: "pine_02".to_string(),
                                key: "biome".to_string(),
                                component: ComponentIr::Tag {
                                    value: "redrock".to_string(),
                                },
                            },
                        ],
                    },
                ],
            },
        ],
    };

    let ev1 = bus.apply(nested_tx).expect("apply nested batch");
    assert!(matches!(ev1, EditorEvent::TransactionApplied { .. }));

    let snap1_ron = bus.scene().to_ron().expect("snap1 ron");
    let snap1_toml = bus.scene().to_toml().expect("snap1 toml");
    let snap1_world = bake_scene(bus.scene(), &ctx)
        .expect("snap1 bake")
        .world_hash;
    assert_ne!(snap0_world, snap1_world);

    // Second edit: remove component and disable entity
    let ev2 = bus
        .apply(EditorCommand::Batch {
            label: "disable_and_strip".to_string(),
            commands: vec![
                EditorCommand::RemoveComponent {
                    id: "pine_02".to_string(),
                    key: "biome".to_string(),
                },
                EditorCommand::SetEntityEnabled {
                    id: "pine_02".to_string(),
                    enabled: false,
                },
            ],
        })
        .expect("apply tx2");
    assert!(matches!(ev2, EditorEvent::TransactionApplied { .. }));

    let snap2_ron = bus.scene().to_ron().expect("snap2 ron");
    let snap2_toml = bus.scene().to_toml().expect("snap2 toml");
    let snap2_world = bake_scene(bus.scene(), &ctx)
        .expect("snap2 bake")
        .world_hash;

    // Undo twice -> bit-identical to snap1 and snap0
    let u1 = bus.undo().expect("undo tx2");
    assert!(matches!(u1, EditorEvent::TransactionUndone { .. }));
    assert_eq!(bus.scene().to_ron().expect("u1 ron"), snap1_ron);
    assert_eq!(bus.scene().to_toml().expect("u1 toml"), snap1_toml);
    assert_eq!(
        bake_scene(bus.scene(), &ctx).expect("u1 bake").world_hash,
        snap1_world
    );

    let u2 = bus.undo().expect("undo tx1");
    assert!(matches!(u2, EditorEvent::TransactionUndone { .. }));
    assert_eq!(bus.scene().to_ron().expect("u2 ron"), snap0_ron);
    assert_eq!(bus.scene().to_toml().expect("u2 toml"), snap0_toml);
    assert_eq!(
        bake_scene(bus.scene(), &ctx).expect("u2 bake").world_hash,
        snap0_world
    );
    assert_eq!(bus.undo(), Err(EditorError::NothingToUndo));

    // Redo twice -> bit-identical to snap1 and snap2
    let r1 = bus.redo().expect("redo tx1");
    assert!(matches!(r1, EditorEvent::TransactionRedone { .. }));
    assert_eq!(bus.scene().to_ron().expect("r1 ron"), snap1_ron);
    assert_eq!(bus.scene().to_toml().expect("r1 toml"), snap1_toml);
    assert_eq!(
        bake_scene(bus.scene(), &ctx).expect("r1 bake").world_hash,
        snap1_world
    );

    let r2 = bus.redo().expect("redo tx2");
    assert!(matches!(r2, EditorEvent::TransactionRedone { .. }));
    assert_eq!(bus.scene().to_ron().expect("r2 ron"), snap2_ron);
    assert_eq!(bus.scene().to_toml().expect("r2 toml"), snap2_toml);
    assert_eq!(
        bake_scene(bus.scene(), &ctx).expect("r2 bake").world_hash,
        snap2_world
    );
    assert_eq!(bus.redo(), Err(EditorError::NothingToRedo));

    // Round-trip both RON and TOML back through parser -> bit-identical
    let from_ron = SceneIr::from_ron(&snap2_ron).expect("parse ron");
    let from_toml = SceneIr::from_toml(&snap2_toml).expect("parse toml");
    assert_eq!(from_ron, from_toml);
    assert_eq!(from_ron.to_ron().expect("re-ron"), snap2_ron);
    assert_eq!(from_toml.to_toml().expect("re-toml"), snap2_toml);
}

#[test]
fn tier1_failed_nested_batch_rolls_back_atomically() {
    let mut bus = EditorBus::new(SceneIr::new("atomic_test", 7));
    bus.apply(EditorCommand::SpawnEntity {
        entity: sample_hero_entity("hero", 0, 0),
    })
    .expect("seed hero");

    let before_ron = bus.scene().to_ron().expect("before ron");
    let before_rev = bus.revision();
    let before_undo = bus.undo_len();

    // Batch succeeds on step 1 (spawns temp) and step 2 (updates meta) then fails on step 3 (out of bounds)
    let bad_batch = EditorCommand::Batch {
        label: "partial_fail".to_string(),
        commands: vec![
            EditorCommand::SpawnEntity {
                entity: sample_prop_entity("temp_prop", 10, 10),
            },
            EditorCommand::SetSceneMeta {
                name: Some("corrupted_name".to_string()),
                world_seed: Some(999),
            },
            EditorCommand::SetTransform {
                id: "hero".to_string(),
                transform: TransformIr {
                    yaw_bam: 0,
                    position: IrWorldVec3::from_ints(DEFAULT_MAX_LOCAL_COORD + 1, 0, 0),
                    scale: IrFixedVec3::one(),
                },
            },
        ],
    };

    let err = bus.apply(bad_batch).expect_err("batch must fail");
    assert!(matches!(err, EditorError::CoordOutOfBounds { .. }));
    assert_eq!(bus.scene().to_ron().expect("after ron"), before_ron);
    assert_eq!(bus.revision(), before_rev);
    assert_eq!(bus.undo_len(), before_undo);
}

#[test]
fn tier1_excessive_batch_depth_rejected() {
    let mut bus = EditorBus::new(SceneIr::new("depth_test", 1));
    let mut cmd = EditorCommand::SetSceneMeta {
        name: Some("deep".to_string()),
        world_seed: None,
    };
    for i in 0..=MAX_BATCH_DEPTH {
        cmd = EditorCommand::Batch {
            label: format!("lvl_{i}"),
            commands: vec![cmd],
        };
    }
    let err = bus.apply(cmd).expect_err("must reject excessive depth");
    assert_eq!(
        err,
        EditorError::BatchDepthExceeded {
            max_depth: MAX_BATCH_DEPTH
        }
    );
}

// ============================================================================
// Tier 2 (Integration): Static level_validate & schemars JSON Schema export
// ============================================================================

#[test]
fn tier2_level_validate_catches_missing_assets_oob_coords_duplicates_and_traversal() {
    let ctx = sample_assets();
    let mut scene = SceneIr::new("bad_level", 123);

    // 1. Valid baseline entity
    scene.entities.push(sample_hero_entity("dup_id", 0, 0));

    // 2. Duplicate ID + out-of-bounds position (|coord| > 16384)
    let mut oob = sample_prop_entity("dup_id", DEFAULT_MAX_LOCAL_COORD + 1, 0);
    oob.transform.position.z_bits = i64::MIN;
    scene.entities.push(oob);

    // 3. Missing asset
    let mut missing_asset = EntityIr::new("missing_mesh_ent");
    missing_asset.components.insert(
        "mesh".to_string(),
        ComponentIr::MeshRef {
            asset_path: "meshes/does_not_exist.glb".to_string(),
            palette_index: 0,
            cast_shadow: false,
        },
    );
    scene.entities.push(missing_asset);

    // 4. Path traversal asset
    let mut traversal = EntityIr::new("traversal_ent");
    traversal.components.insert(
        "script".to_string(),
        ComponentIr::ScriptRef {
            script_path: "../secrets/evil.rhai".to_string(),
            entry_hook: "main".to_string(),
        },
    );
    scene.entities.push(traversal);

    // 5. Collider pushing bounds past 16384 even though center is at 16384
    let mut collider_oob = EntityIr::new("edge_collider");
    collider_oob.transform.position = IrWorldVec3::from_ints(DEFAULT_MAX_LOCAL_COORD, 0, 0);
    collider_oob.components.insert(
        "col".to_string(),
        ComponentIr::Collider {
            is_static: true,
            surface_tag: 0,
            half_extents: IrFixedVec3::from_ints(1, 1, 1),
        },
    );
    scene.entities.push(collider_oob);

    // 6. Invalid collider (zero extent) and invalid scale
    let mut bad_geom = EntityIr::new("bad_geom");
    bad_geom.transform.scale = IrFixedVec3::from_bits(0, 65536, 65536);
    bad_geom.components.insert(
        "col".to_string(),
        ComponentIr::Collider {
            is_static: false,
            surface_tag: 0,
            half_extents: IrFixedVec3::from_bits(0, 65536, 65536),
        },
    );
    scene.entities.push(bad_geom);

    let report = level_validate(&scene, &ctx);
    assert!(!report.is_ok());
    assert!(report.has_code(ValidationCode::DuplicateEntityId));
    assert!(report.has_code(ValidationCode::CoordOutOfBounds));
    assert!(report.has_code(ValidationCode::MissingAsset));
    assert!(report.has_code(ValidationCode::InvalidAssetPath));
    assert!(report.has_code(ValidationCode::InvalidCollider));
    assert!(report.has_code(ValidationCode::InvalidScale));

    // bake_scene must fail closed on invalid scene
    let bake_err = bake_scene(&scene, &ctx).expect_err("bake must reject invalid scene");
    assert!(matches!(bake_err, BakeError::ValidationFailed(_)));
}

#[test]
fn tier2_schemars_reflection_exports_valid_json_schemas() {
    let schemas = reflect_schemas_json().expect("reflect all schemas");
    let expected_types = [
        "ComponentIr",
        "EditorCommand",
        "EditorEvent",
        "EntityIr",
        "SceneIr",
        "TransformIr",
        "ValidationReport",
    ];
    assert_eq!(schemas.len(), expected_types.len());

    for name in expected_types {
        let json_text = schemas
            .get(name)
            .unwrap_or_else(|| panic!("missing schema for {name}"));
        let parsed: serde_json::Value = serde_json::from_str(json_text)
            .unwrap_or_else(|err| panic!("invalid JSON schema for {name}: {err}"));
        let obj = parsed
            .as_object()
            .unwrap_or_else(|| panic!("schema for {name} must be a JSON object"));
        assert!(
            obj.contains_key("$schema") && obj.contains_key("title"),
            "schema for {name} missing $schema or title"
        );
    }

    // Verify SceneIr schema declares required fields
    let scene_schema: serde_json::Value =
        serde_json::from_str(&schemas["SceneIr"]).expect("parse SceneIr schema");
    let props = scene_schema["properties"]
        .as_object()
        .expect("SceneIr properties");
    for field in ["schema_version", "name", "world_seed", "entities"] {
        assert!(
            props.contains_key(field),
            "SceneIr schema missing property '{field}'"
        );
    }
}

// ============================================================================
// Tier 3 (Sim): Byte-reproducible live bake & SimDriver determinism
// ============================================================================

#[test]
fn tier3_live_bake_is_byte_reproducible_across_order_formats_and_sim_ticks() {
    let ctx = sample_assets();

    let mut scene_a = SceneIr::new("desert_loop", 0x55AA_1234_9988_7766u64 as i64);
    scene_a
        .entities
        .push(sample_hero_entity("alpha_hero", 12, -8));
    scene_a
        .entities
        .push(sample_prop_entity("zeta_pine", -300, 420));
    scene_a
        .entities
        .push(sample_prop_entity("mid_rock", 50, 75));

    // Same entities declared in reverse order
    let mut scene_b = SceneIr::new("desert_loop", 0x55AA_1234_9988_7766u64 as i64);
    scene_b
        .entities
        .push(sample_prop_entity("mid_rock", 50, 75));
    scene_b
        .entities
        .push(sample_prop_entity("zeta_pine", -300, 420));
    scene_b
        .entities
        .push(sample_hero_entity("alpha_hero", 12, -8));

    let bake_a = bake_scene(&scene_a, &ctx).expect("bake a");
    let bake_b = bake_scene(&scene_b, &ctx).expect("bake b");

    assert!(bake_a.world.header_is_at_offset_zero());
    assert_eq!(bake_a.map_hash, bake_b.map_hash);
    assert_eq!(bake_a.world_hash, bake_b.world_hash);
    assert_eq!(bake_a.world.as_bytes(), bake_b.world.as_bytes());
    assert_eq!(bake_a.entity_count, 3);

    // Round-trip through RON and TOML and re-bake -> identical bytes
    let ron_scene = SceneIr::from_ron(&scene_a.to_ron().expect("to ron")).expect("from ron");
    let toml_scene = SceneIr::from_toml(&scene_a.to_toml().expect("to toml")).expect("from toml");
    let bake_ron = bake_scene(&ron_scene, &ctx).expect("bake ron");
    let bake_toml = bake_scene(&toml_scene, &ctx).expect("bake toml");
    assert_eq!(bake_a.world.as_bytes(), bake_ron.world.as_bytes());
    assert_eq!(bake_a.world.as_bytes(), bake_toml.world.as_bytes());

    // Drive two independent SimDrivers from baked worlds for 120 ticks -> identical hashes
    let mut driver_a: SimDriver<BakedWorld> =
        SimDriver::new(bake_a.world, BakedInput::default()).expect("driver a");
    let mut driver_b: SimDriver<BakedWorld> =
        SimDriver::new(bake_toml.world, BakedInput::default()).expect("driver b");
    for tick in 0..120i32 {
        let input = BakedInput {
            move_x: (tick % 7) * 256,
            move_z: -(tick % 5) * 128,
            input_ref_yaw: (tick as u32).wrapping_mul(0x0100_0000),
            buttons: (tick as u32) & 0x3,
        };
        driver_a.set_input(input);
        driver_b.set_input(input);
        let ra = driver_a.tick();
        let rb = driver_b.tick();
        assert_eq!(ra, rb);
    }
    assert_eq!(driver_a.state_hash(), driver_b.state_hash());
    assert_eq!(driver_a.chain_hash(), driver_b.chain_hash());
}

// ============================================================================
// Tier 4 (Agent Fuzzing): Randomized edit/undo/redo + malformed .ron/.toml
// ============================================================================

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[test]
fn tier4_fuzz_randomized_edit_undo_redo_and_atomic_rollback() {
    let ctx = sample_assets();
    let mut rng = SplitMix64(0xED17_0100_CAFE_BABEu64);
    let mut bus = EditorBus::with_max_history(SceneIr::new("fuzz_scene", 1337), 512)
        .expect("bus with 512 history");

    let initial_ron = bus.scene().to_ron().expect("init ron");
    let initial_toml = bus.scene().to_toml().expect("init toml");
    let initial_hash = bake_scene(bus.scene(), &ctx).expect("init bake").world_hash;

    let mut applied_count = 0usize;
    let mut rolled_back_count = 0usize;

    for step in 0..400usize {
        let id = format!("ent_{}", rng.next_usize(12));
        let op = rng.next_usize(9);
        let cmd = match op {
            0 => EditorCommand::SpawnEntity {
                entity: sample_hero_entity(
                    &id,
                    (rng.next_usize(2000) as i32) - 1000,
                    (rng.next_usize(2000) as i32) - 1000,
                ),
            },
            1 => EditorCommand::DespawnEntity { id },
            2 => {
                // Occasionally inject out-of-bounds coord to exercise atomic rollback
                let coord = if step % 7 == 0 {
                    DEFAULT_MAX_LOCAL_COORD + 50
                } else {
                    (rng.next_usize(10000) as i32) - 5000
                };
                EditorCommand::SetTransform {
                    id,
                    transform: TransformIr {
                        yaw_bam: rng.next_u64() as u32,
                        position: IrWorldVec3::from_ints(coord, 0, -coord / 2),
                        scale: IrFixedVec3::one(),
                    },
                }
            }
            3 => EditorCommand::SetComponent {
                id,
                key: format!("tag_{}", rng.next_usize(4)),
                component: ComponentIr::Tag {
                    value: format!("v_{step}"),
                },
            },
            4 => EditorCommand::RemoveComponent {
                id,
                key: format!("tag_{}", rng.next_usize(4)),
            },
            5 => EditorCommand::SetEntityEnabled {
                id,
                enabled: (rng.next_u64() & 1) == 0,
            },
            6 => EditorCommand::SetSceneMeta {
                name: Some(format!("fuzz_scene_{step}")),
                world_seed: Some(rng.next_u64() as i64),
            },
            7 => {
                // Nested batch mixing valid + potentially failing subcommands
                EditorCommand::Batch {
                    label: format!("batch_{step}"),
                    commands: vec![
                        EditorCommand::SetSceneMeta {
                            name: Some(format!("batch_name_{step}")),
                            world_seed: None,
                        },
                        EditorCommand::SpawnEntity {
                            entity: sample_prop_entity(
                                &format!("ent_{}", rng.next_usize(12)),
                                5,
                                5,
                            ),
                        },
                    ],
                }
            }
            _ => {
                // Invalid entity ID to force rollback
                EditorCommand::SpawnEntity {
                    entity: EntityIr::new("bad\0id"),
                }
            }
        };

        let pre_ron = bus.scene().to_ron().expect("pre ron");
        let pre_rev = bus.revision();
        let pre_undo = bus.undo_len();
        let pre_redo = bus.redo_len();

        match bus.apply(cmd) {
            Ok(_) => {
                applied_count += 1;
                // Every committed state must serialize cleanly and bake cleanly
                let r = bus.scene().to_ron().expect("post ron");
                let t = bus.scene().to_toml().expect("post toml");
                assert_eq!(
                    SceneIr::from_ron(&r).expect("roundtrip ron"),
                    SceneIr::from_toml(&t).expect("roundtrip toml")
                );
                let _ = bake_scene(bus.scene(), &ctx).expect("post bake");
            }
            Err(_) => {
                rolled_back_count += 1;
                assert_eq!(bus.scene().to_ron().expect("rollback ron"), pre_ron);
                assert_eq!(bus.revision(), pre_rev);
                assert_eq!(bus.undo_len(), pre_undo);
                assert_eq!(bus.redo_len(), pre_redo);
            }
        }
    }

    assert!(applied_count > 50, "expected meaningful applied edits");
    assert!(rolled_back_count > 20, "expected meaningful rollbacks");

    let final_ron = bus.scene().to_ron().expect("final ron");
    let final_toml = bus.scene().to_toml().expect("final toml");
    let final_hash = bake_scene(bus.scene(), &ctx)
        .expect("final bake")
        .world_hash;

    // Unwind every single applied edit -> bit-identical to initial state
    while bus.can_undo() {
        bus.undo().expect("undo step");
    }
    assert_eq!(bus.scene().to_ron().expect("rewound ron"), initial_ron);
    assert_eq!(bus.scene().to_toml().expect("rewound toml"), initial_toml);
    assert_eq!(
        bake_scene(bus.scene(), &ctx)
            .expect("rewound bake")
            .world_hash,
        initial_hash
    );

    // Re-apply every single edit via redo -> bit-identical to final state
    while bus.can_redo() {
        bus.redo().expect("redo step");
    }
    assert_eq!(bus.scene().to_ron().expect("redone ron"), final_ron);
    assert_eq!(bus.scene().to_toml().expect("redone toml"), final_toml);
    assert_eq!(
        bake_scene(bus.scene(), &ctx)
            .expect("redone bake")
            .world_hash,
        final_hash
    );
}

#[test]
fn tier4_fuzz_malformed_ron_and_toml_never_corrupt_scene_ir() {
    let mut bus = EditorBus::new(SceneIr::new("shielded", 99));
    bus.apply(EditorCommand::SpawnEntity {
        entity: sample_hero_entity("survivor", 4, 8),
    })
    .expect("spawn survivor");

    let golden_ron = bus.scene().to_ron().expect("golden ron");
    let golden_toml = bus.scene().to_toml().expect("golden toml");
    let golden_rev = bus.revision();

    let malformed_cases = [
        "",
        "   \n\t  ",
        "SceneIr(",
        "SceneIr(schema_version: 999, name: \"x\", world_seed: 0, entities: [])",
        "schema_version = 999\nname = \"x\"\nworld_seed = 0\n",
        "schema_version = \"not_a_number\"\n",
        "[[entities]]\nid = \"orphan\"\n",
        "((((((((((((((((((((((",
        "\0\0\0\0",
        "SceneIr(schema_version: 1, name: \"x\", world_seed: 1.5, entities: [])",
        "schema_version = 1\nname = \"x\"\nworld_seed = 1.5\n",
    ];

    for payload in malformed_cases {
        assert!(bus.load_from_str(payload, SceneFormat::Ron).is_err());
        assert!(bus.load_from_str(payload, SceneFormat::Toml).is_err());
        assert_eq!(bus.scene().to_ron().expect("intact ron"), golden_ron);
        assert_eq!(bus.revision(), golden_rev);
    }

    // Mutated / truncated slices of valid RON and TOML must fail cleanly without corrupting state
    for cut in 0..golden_ron.len() {
        if golden_ron.is_char_boundary(cut) {
            let _ = bus.load_from_str(&golden_ron[..cut], SceneFormat::Ron);
            if cut < golden_ron.len() {
                assert_eq!(
                    bus.scene().to_ron().expect("intact after ron cut"),
                    golden_ron
                );
            }
        }
    }
    for cut in 0..golden_toml.len() {
        if golden_toml.is_char_boundary(cut) {
            let truncated = &golden_toml[..cut];
            // Only assert non-corruption when decode fails (some prefixes of TOML with
            // empty entities are valid TOML documents on their own).
            let pre = bus.scene().clone();
            if bus.load_from_str(truncated, SceneFormat::Toml).is_err() {
                assert_eq!(bus.scene(), &pre);
            }
        }
    }

    // Oversized payload fails closed immediately
    let oversized = " ".repeat(MAX_IR_BYTES + 1);
    assert_eq!(
        SceneIr::from_ron(&oversized),
        Err(IrError::InputTooLarge {
            actual: MAX_IR_BYTES + 1,
            max: MAX_IR_BYTES,
        })
    );
    assert_eq!(
        SceneIr::from_toml(&oversized),
        Err(IrError::InputTooLarge {
            actual: MAX_IR_BYTES + 1,
            max: MAX_IR_BYTES,
        })
    );

    // Unsupported schema version rejected on decode
    let mut bad_ver = SceneIr::new("v2", 0);
    bad_ver.schema_version = SCENE_IR_VERSION + 1;
    let bad_ver_ron = bad_ver.to_ron().expect("encode v2");
    assert_eq!(
        SceneIr::from_ron(&bad_ver_ron),
        Err(IrError::UnsupportedSchemaVersion {
            found: SCENE_IR_VERSION + 1,
            supported: SCENE_IR_VERSION,
        })
    );

    // Over-capacity entity count rejected on decode
    let mut huge = SceneIr::new("too_many", 0);
    for i in 0..=MAX_SCENE_ENTITIES {
        huge.entities.push(EntityIr::new(format!("e_{i:04}")));
    }
    let huge_ron = huge.to_ron().expect("encode huge");
    assert_eq!(
        SceneIr::from_ron(&huge_ron),
        Err(IrError::EntityLimitExceeded {
            count: MAX_SCENE_ENTITIES + 1,
            max: MAX_SCENE_ENTITIES,
        })
    );

    // Sanity check MAX_LOCAL_COORD_BITS constant matches 16384 << 16
    assert_eq!(
        MAX_LOCAL_COORD_BITS,
        i64::from(DEFAULT_MAX_LOCAL_COORD) << 16
    );
}

#[test]
fn tier2_review_regressions_duplicate_component_history_cap_and_load_dedup() {
    let ctx = sample_assets();

    // 1. Duplicate Collider kind per entity fails closed in level_validate and bake_scene
    let mut dup_comp = EntityIr::new("two_colliders");
    dup_comp.components.insert(
        "col_a".to_string(),
        ComponentIr::Collider {
            is_static: true,
            surface_tag: 1,
            half_extents: IrFixedVec3::one(),
        },
    );
    dup_comp.components.insert(
        "col_b".to_string(),
        ComponentIr::Collider {
            is_static: false,
            surface_tag: 2,
            half_extents: IrFixedVec3::from_ints(2, 2, 2),
        },
    );
    let mut scene = SceneIr::new("dup_comp_scene", 1);
    scene.entities.push(dup_comp);
    let report = level_validate(&scene, &ctx);
    assert!(report.has_code(ValidationCode::DuplicateComponentKind));
    assert!(matches!(
        bake_scene(&scene, &ctx),
        Err(BakeError::ValidationFailed(_))
    ));

    // 2. Drive/scheme colon prefix rejected in relative asset paths
    assert!(!is_safe_relative_asset_path("C:meshes/hero.glb"));
    assert!(!is_safe_relative_asset_path("file:///etc/passwd"));
    assert!(is_safe_relative_asset_path("meshes/sxs_hero.glb"));

    // 3. max_local_coord == 0 still accepts origin entity with unit scale (1, 1, 1)
    let origin_ctx = ValidationContext {
        max_local_coord: 0,
        ..ValidationContext::default()
    };
    let mut origin_scene = SceneIr::new("origin_only", 0);
    origin_scene.entities.push(EntityIr::new("origin_ent"));
    assert!(level_validate(&origin_scene, &origin_ctx).is_ok());

    // 4. Excessive history capacity fails closed without OOM panic
    let err = EditorBus::with_max_history(SceneIr::new("cap", 0), usize::MAX)
        .expect_err("must reject usize::MAX history");
    assert_eq!(
        err,
        EditorError::HistoryCapacityExceeded {
            requested: usize::MAX,
            max: MAX_HISTORY_CAPACITY,
        }
    );

    // 5. load_from_str rejects duplicate entity IDs without corrupting existing bus state
    let mut bus = EditorBus::new(SceneIr::new("clean", 5));
    let before_ron = bus.scene().to_ron().expect("before ron");
    let mut dup_scene = SceneIr::new("dup_load", 5);
    dup_scene.entities.push(EntityIr::new("same"));
    dup_scene.entities.push(EntityIr::new("same"));
    let dup_ron = dup_scene.to_ron().expect("encode dup");
    assert_eq!(
        bus.load_from_str(&dup_ron, SceneFormat::Ron),
        Err(IrError::DuplicateEntityId {
            id: "same".to_string(),
        })
    );
    assert_eq!(bus.scene().to_ron().expect("after ron"), before_ron);
}
