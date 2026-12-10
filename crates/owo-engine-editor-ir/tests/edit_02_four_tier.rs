//! 4-Tier verification suite for `[EDIT-02]` (`RULE-030`):
//! 1. Unit (`< 1 s`): Integer raycast picking math, fixed-point-snapped 3D gizmo quantization,
//!    `schemars` Inspector binding, and 256-entry Palette LUT / Modular Kit catalog.
//! 2. Integration (`1–5 s`): Picking -> gizmo drag -> inspector patch round-trip through
//!    `EditorCommand` / `EditorBus` and byte-reproducible `bake_scene`; ADR-0001 Path B viewport.
//! 3. Sim (`2–10 s`): Zero-copy 60 Hz HUD telemetry and 60/120 Hz viewport frame pacing without
//!    perturbing `BakedWorld` `state_hash`.
//! 4. Agent Fuzzing: Rapid gizmo drags, inspector edge values, `StageRectSnapshot` resizes,
//!    and interleaved concurrent `scene_mutate` updates with zero panics or desync.

use std::collections::BTreeMap;

use owo_engine_editor_ir::{
    BakedInput, ComponentIr, DEFAULT_ROTATE_SNAP_BAM, DEFAULT_SCALE_SNAP_BITS,
    DEFAULT_TRANSLATE_SNAP_BITS, EDITOR_HUD_FLAG_DOCKED_METAL_STAGE,
    EDITOR_HUD_FLAG_PACING_OVER_BUDGET, EDITOR_HUD_FLAG_STRICT_CSP_UNMODIFIED,
    EDITOR_HUD_FLAG_VIEWPORT_VISIBLE, EDITOR_HUD_SCHEMA_VERSION, EDITOR_HUD_SLOT_COUNT, EditorBus,
    EditorCommand, EditorError, EditorHudSlot, EditorHudTelemetry, EntityIr, FRAME_BUDGET_60HZ_US,
    FRAME_BUDGET_120HZ_US, GizmoAxis, GizmoDragInput, GizmoMode, GizmoSnapConfig,
    InspectorFieldKind, InspectorPatch, IntAabb, IntRay, IrFixedVec3, IrWorldVec3,
    MAX_GIZMO_SCALE_BITS, MAX_LOCAL_COORD_BITS, MAX_MODULAR_KIT_TRIS, MIN_GIZMO_SCALE_BITS,
    PALETTE_LUT_LEN, PalettePreset, SceneIr, StageRectSnapshot, TransformIr, ValidationContext,
    ViewportPath, ViewportState, bake_scene, build_inspector_command, default_modular_kit,
    generate_palette_256, inspect_entity, quantize_gizmo_drag, raycast_pick_scene,
    reflect_editor_ui_schemas_json, snap_bam, snap_i32, snap_i64,
};
use owo_engine_sim::SimDriver;

fn make_entity(id: &str, x: i32, y: i32, z: i32, asset: &str, palette_idx: u8) -> EntityIr {
    let mut components = BTreeMap::new();
    components.insert(
        "mesh".to_string(),
        ComponentIr::MeshRef {
            asset_path: asset.to_string(),
            palette_index: palette_idx,
            cast_shadow: true,
        },
    );
    components.insert(
        "collider".to_string(),
        ComponentIr::Collider {
            is_static: false,
            surface_tag: 1,
            half_extents: IrFixedVec3::from_ints(1, 1, 1),
        },
    );
    EntityIr {
        id: id.to_string(),
        enabled: true,
        transform: TransformIr {
            yaw_bam: 0,
            position: IrWorldVec3::from_ints(x, y, z),
            scale: IrFixedVec3::one(),
        },
        components,
    }
}

fn sample_scene() -> SceneIr {
    let mut scene = SceneIr::new("edit02_mvp", 42);
    scene
        .entities
        .push(make_entity("hero_sxs", 0, 0, 0, "meshes/kit_box.glb", 24));
    scene
        .entities
        .push(make_entity("ramp_01", 0, 0, 10, "meshes/kit_ramp.glb", 72));
    scene.entities.push(make_entity(
        "arch_01",
        12,
        0,
        0,
        "meshes/kit_canyon_arch.glb",
        40,
    ));
    scene
}

fn sample_assets() -> ValidationContext {
    let kit = default_modular_kit();
    ValidationContext::with_assets(kit.iter().map(|item| item.asset_path.clone()))
}

// ---------------------------------------------------------------------------
// Tier 1: Unit (< 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_integer_raycast_picking_selects_nearest_and_breaks_ties_deterministically() {
    let scene = sample_scene();

    // Ray along +Z from (0, 0, -5) hits hero_sxs (z=0, half=1 -> near face z=-1 -> t=4.0)
    // before ramp_01 (z=10).
    let ray = IntRay::new(
        IrWorldVec3::from_ints(0, 0, -5),
        IrFixedVec3::from_ints(0, 0, 1),
    );
    let hit = raycast_pick_scene(&scene, &ray).expect("ray should hit hero_sxs");
    assert_eq!(hit.entity_id, "hero_sxs");
    assert_eq!(hit.distance_bits, 4_i64 << 16);
    assert_eq!(hit.hit_point, IrWorldVec3::from_ints(0, 0, -1));

    // Ray pointing away (-Z from z=-5) misses everything.
    let miss_ray = IntRay::new(
        IrWorldVec3::from_ints(0, 0, -5),
        IrFixedVec3::from_ints(0, 0, -1),
    );
    assert!(raycast_pick_scene(&scene, &miss_ray).is_none());

    // Zero direction ray fails closed with None.
    let zero_ray = IntRay::new(
        IrWorldVec3::from_ints(0, 0, 0),
        IrFixedVec3::from_ints(0, 0, 0),
    );
    assert!(raycast_pick_scene(&scene, &zero_ray).is_none());

    // Extreme ray origin with dir == -1 must never panic on i64::MIN / -1 signed overflow.
    let extreme_ray = IntRay::new(
        IrWorldVec3::from_bits(i64::MAX, 0, 0),
        IrFixedVec3::from_bits(-1, 0, 0),
    );
    let _ = raycast_pick_scene(&scene, &extreme_ray);

    // Exact distance tie breaks by lexicographical entity ID regardless of Vec order.
    let mut tie_scene = SceneIr::new("tie_test", 1);
    tie_scene
        .entities
        .push(make_entity("z_entity", 0, 0, 0, "meshes/kit_box.glb", 1));
    tie_scene
        .entities
        .push(make_entity("a_entity", 0, 0, 0, "meshes/kit_box.glb", 1));
    let tie_hit = raycast_pick_scene(&tie_scene, &ray).expect("tie hit");
    assert_eq!(tie_hit.entity_id, "a_entity");

    // Disabled entities are skipped.
    tie_scene.entities[1].enabled = false;
    let enabled_hit = raycast_pick_scene(&tie_scene, &ray).expect("z_entity hit");
    assert_eq!(enabled_hit.entity_id, "z_entity");
}

#[test]
fn tier1_fixed_point_gizmo_quantization_snaps_and_clamps() {
    let entity = make_entity("hero_sxs", 0, 0, 0, "meshes/kit_box.glb", 24);
    let snap = GizmoSnapConfig::default();

    assert_eq!(snap_i64(10_000, DEFAULT_TRANSLATE_SNAP_BITS), 16_384);
    assert_eq!(snap_i64(-10_000, DEFAULT_TRANSLATE_SNAP_BITS), -16_384);
    assert_eq!(snap_i32(70_000, DEFAULT_SCALE_SNAP_BITS), 65_536);
    assert_eq!(
        snap_bam(DEFAULT_ROTATE_SNAP_BAM + 1_000, DEFAULT_ROTATE_SNAP_BAM),
        DEFAULT_ROTATE_SNAP_BAM
    );

    // Translate along XZ snaps to 0.25 unit grid and leaves Y untouched.
    let drag_t = GizmoDragInput {
        mode: GizmoMode::Translate,
        axis: GizmoAxis::Xz,
        delta_pos: IrWorldVec3::from_bits(25_000, 999_999, -24_000),
        delta_yaw_bam: 0,
        delta_scale: IrFixedVec3::from_bits(0, 0, 0),
    };
    let cmd = quantize_gizmo_drag(&entity, &drag_t, &snap);
    match cmd {
        EditorCommand::SetTransform { id, transform } => {
            assert_eq!(id, "hero_sxs");
            assert_eq!(transform.position.x_bits, 32_768); // 0.50
            assert_eq!(transform.position.y_bits, 0); // masked out
            assert_eq!(transform.position.z_bits, -16_384); // -0.25
        }
        other => panic!("expected SetTransform, got {other:?}"),
    }

    // Extreme translation clamps cleanly so collider bounds stay within |coord| <= 16384.
    let extreme_drag = GizmoDragInput {
        mode: GizmoMode::Translate,
        axis: GizmoAxis::All,
        delta_pos: IrWorldVec3::from_bits(i64::MAX / 2, -i64::MAX / 2, 0),
        delta_yaw_bam: 0,
        delta_scale: IrFixedVec3::from_bits(0, 0, 0),
    };
    let clamped_cmd = quantize_gizmo_drag(&entity, &extreme_drag, &snap);
    if let EditorCommand::SetTransform { transform, .. } = clamped_cmd {
        assert_eq!(transform.position.x_bits, MAX_LOCAL_COORD_BITS - (1 << 16));
        assert_eq!(
            transform.position.y_bits,
            -(MAX_LOCAL_COORD_BITS - (1 << 16))
        );
    } else {
        panic!("expected SetTransform");
    }

    // Rotate wraps modulo 2^32 and snaps to 22.5 deg BAM.
    let drag_r = GizmoDragInput {
        mode: GizmoMode::Rotate,
        axis: GizmoAxis::Y,
        delta_pos: IrWorldVec3::default(),
        delta_yaw_bam: i64::from(DEFAULT_ROTATE_SNAP_BAM) + 500,
        delta_scale: IrFixedVec3::from_bits(0, 0, 0),
    };
    let rot_cmd = quantize_gizmo_drag(&entity, &drag_r, &snap);
    if let EditorCommand::SetTransform { transform, .. } = rot_cmd {
        assert_eq!(transform.yaw_bam, DEFAULT_ROTATE_SNAP_BAM);
    } else {
        panic!("expected SetTransform");
    }

    // Scale clamps to [MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS].
    let drag_s = GizmoDragInput {
        mode: GizmoMode::Scale,
        axis: GizmoAxis::All,
        delta_pos: IrWorldVec3::default(),
        delta_yaw_bam: 0,
        delta_scale: IrFixedVec3::from_bits(-500_000, 50_000_000, 16_384),
    };
    let scale_cmd = quantize_gizmo_drag(&entity, &drag_s, &snap);
    if let EditorCommand::SetTransform { transform, .. } = scale_cmd {
        assert_eq!(transform.scale.x_bits, MIN_GIZMO_SCALE_BITS);
        assert_eq!(transform.scale.y_bits, MAX_GIZMO_SCALE_BITS);
        assert_eq!(transform.scale.z_bits, 81_920); // 1.25
    } else {
        panic!("expected SetTransform");
    }
}

#[test]
fn tier1_schemars_inspector_binding_and_256_palette_and_modular_kit() {
    let entity = make_entity("hero_sxs", 2, 0, -3, "meshes/kit_box.glb", 24);
    let view = inspect_entity(&entity);
    assert_eq!(view.entity_id, "hero_sxs");
    assert_eq!(view.schema_ref, "#/definitions/EntityIr");
    assert!(view.fields.iter().any(|f| f.path == "id" && f.read_only));
    assert!(
        view.fields
            .iter()
            .any(|f| f.path == "components.mesh.palette_index"
                && matches!(f.value, InspectorFieldKind::Uint8 { value: 24, .. }))
    );

    // Reject path traversal in inspector asset patch.
    let bad_patch = InspectorPatch::SetComponent {
        key: "mesh".to_string(),
        component: ComponentIr::MeshRef {
            asset_path: "../etc/passwd".to_string(),
            palette_index: 1,
            cast_shadow: false,
        },
    };
    assert!(matches!(
        build_inspector_command(&entity, bad_patch),
        Err(EditorError::InvalidComponentKey { .. })
    ));

    // Reject out-of-bounds coordinate patch.
    let oob_patch = InspectorPatch::SetPosition {
        position: IrWorldVec3::from_bits(MAX_LOCAL_COORD_BITS + 1, 0, 0),
    };
    assert!(matches!(
        build_inspector_command(&entity, oob_patch),
        Err(EditorError::CoordOutOfBounds { .. })
    ));

    // Reject non-positive collider half_extents and empty trigger event_name.
    assert!(matches!(
        build_inspector_command(
            &entity,
            InspectorPatch::SetComponent {
                key: "collider".to_string(),
                component: ComponentIr::Collider {
                    is_static: true,
                    surface_tag: 1,
                    half_extents: IrFixedVec3::from_bits(0, 65_536, 65_536),
                },
            }
        ),
        Err(EditorError::InvalidComponentKey { .. })
    ));
    assert!(matches!(
        build_inspector_command(
            &entity,
            InspectorPatch::SetComponent {
                key: "zone".to_string(),
                component: ComponentIr::Trigger {
                    event_name: String::new(),
                    half_extents: IrFixedVec3::one(),
                },
            }
        ),
        Err(EditorError::InvalidComponentKey { .. })
    ));

    // All 5 palette presets produce deterministic 256-entry LUTs with distinct digests.
    let mut digests = Vec::new();
    for preset in PalettePreset::ALL {
        let p1 = generate_palette_256(preset);
        let p2 = generate_palette_256(preset);
        assert_eq!(p1.entries.len(), PALETTE_LUT_LEN);
        assert_eq!(p1, p2);
        assert_eq!(p1.digest_hex.len(), 64);
        digests.push(p1.digest_hex);
    }
    digests.sort();
    digests.dedup();
    assert_eq!(digests.len(), PalettePreset::ALL.len());

    // Modular kit enforces PS1/N64 <= 400 tri prop budget.
    let kit = default_modular_kit();
    assert!(kit.len() >= 6);
    for item in &kit {
        assert!(item.tri_count <= MAX_MODULAR_KIT_TRIS);
    }

    // Reflected editor UI JSON schemas are valid JSON objects.
    let ui_schemas = reflect_editor_ui_schemas_json().expect("reflect UI schemas");
    assert_eq!(ui_schemas.len(), 8);
    for (name, raw) in &ui_schemas {
        let parsed: serde_json::Value = serde_json::from_str(raw).expect("valid schema json");
        assert!(parsed.is_object(), "{name} schema must be an object");
    }
}

// ---------------------------------------------------------------------------
// Tier 2: Integration (1–5 s)
// ---------------------------------------------------------------------------

#[test]
fn tier2_pick_gizmo_inspector_round_trip_and_rebake_cleanly() {
    let mut bus = EditorBus::new(sample_scene());
    let ctx = sample_assets();
    let initial_bake = bake_scene(bus.scene(), &ctx).expect("initial bake");

    // 1. Pick hero_sxs via integer raycast.
    let ray = IntRay::new(
        IrWorldVec3::from_ints(0, 0, -5),
        IrFixedVec3::from_ints(0, 0, 1),
    );
    let hit = raycast_pick_scene(bus.scene(), &ray).expect("pick hit");
    assert_eq!(hit.entity_id, "hero_sxs");

    // 2. Apply quantized gizmo drag through EditorBus.
    let hero = bus
        .scene()
        .entities
        .iter()
        .find(|e| e.id == hit.entity_id)
        .expect("hero exists")
        .clone();
    let drag_cmd = quantize_gizmo_drag(
        &hero,
        &GizmoDragInput {
            mode: GizmoMode::Translate,
            axis: GizmoAxis::X,
            delta_pos: IrWorldVec3::from_ints(3, 0, 0),
            delta_yaw_bam: 0,
            delta_scale: IrFixedVec3::from_bits(0, 0, 0),
        },
        &GizmoSnapConfig::default(),
    );
    bus.apply(drag_cmd).expect("apply drag");

    // 3. Apply schemars inspector palette update through EditorBus.
    let hero_after_drag = bus
        .scene()
        .entities
        .iter()
        .find(|e| e.id == "hero_sxs")
        .expect("hero exists")
        .clone();
    let insp_cmd = build_inspector_command(
        &hero_after_drag,
        InspectorPatch::SetComponent {
            key: "mesh".to_string(),
            component: ComponentIr::MeshRef {
                asset_path: "meshes/kit_box.glb".to_string(),
                palette_index: 128,
                cast_shadow: true,
            },
        },
    )
    .expect("inspector cmd");
    bus.apply(insp_cmd).expect("apply inspector edit");

    // 4. Spawn modular kit prop and verify clean re-bake.
    let kit = default_modular_kit();
    let spawn_cmd = kit[0].to_spawn_command("crate_spawned", IrWorldVec3::from_ints(-6, 0, 4));
    bus.apply(spawn_cmd).expect("spawn kit item");

    let mutated_bake = bake_scene(bus.scene(), &ctx).expect("mutated bake");
    assert_eq!(mutated_bake.entity_count, 4);
    assert_ne!(mutated_bake.world_hash, initial_bake.world_hash);

    // 5. Undo all 3 transactions -> bit-exact restoration of initial BakedWorld.
    bus.undo().expect("undo spawn");
    bus.undo().expect("undo inspector");
    bus.undo().expect("undo drag");
    let restored_bake = bake_scene(bus.scene(), &ctx).expect("restored bake");
    assert_eq!(restored_bake.world_hash, initial_bake.world_hash);
    assert_eq!(restored_bake.map_hash, initial_bake.map_hash);
}

#[test]
fn tier2_adr0001_path_b_viewport_stage_rect_monotonic_and_csp_unmodified() {
    let mut vp = ViewportState::new(ViewportPath::DockedMetalStage);
    assert!(vp.strict_csp_unmodified());
    assert_eq!(vp.pacing.target_hz, 120);
    assert_eq!(vp.pacing.budget_us, FRAME_BUDGET_120HZ_US);

    assert!(vp.apply_stage_rect(StageRectSnapshot {
        seq: 10,
        x_px: 260,
        y_px: 48,
        width_px: 960,
        height_px: 640,
        backing_scale_milli: 2_000,
        visible: true,
        mux_frontmost: true,
    }));
    assert_eq!(vp.physical_drawable_size(), (1920, 1280));

    // Stale seq must be rejected.
    assert!(!vp.apply_stage_rect(StageRectSnapshot {
        seq: 9,
        x_px: 0,
        y_px: 0,
        width_px: 320,
        height_px: 240,
        backing_scale_milli: 1_000,
        visible: false,
        mux_frontmost: false,
    }));
    assert_eq!(vp.physical_drawable_size(), (1920, 1280));

    // Path A fallback sets 60 Hz budget and marks CSP opt-in needed.
    let vp_fallback = ViewportState::new(ViewportPath::WebGpuFallback);
    assert!(!vp_fallback.strict_csp_unmodified());
    assert_eq!(vp_fallback.pacing.target_hz, 60);
    assert_eq!(vp_fallback.pacing.budget_us, FRAME_BUDGET_60HZ_US);
}

// ---------------------------------------------------------------------------
// Tier 3: Sim (2–10 s)
// ---------------------------------------------------------------------------

#[test]
fn tier3_zero_copy_60hz_hud_telemetry_never_perturbs_world_state_hash() {
    let ctx = sample_assets();
    let baked_a = bake_scene(&sample_scene(), &ctx).expect("bake A");
    let baked_b = bake_scene(&sample_scene(), &ctx).expect("bake B");

    let mut driver_with_hud =
        SimDriver::new(baked_a.world, BakedInput::default()).expect("driver with hud");
    let mut driver_headless =
        SimDriver::new(baked_b.world, BakedInput::default()).expect("driver headless");

    let mut vp = ViewportState::new(ViewportPath::DockedMetalStage);
    let mut hud = EditorHudTelemetry::new();
    assert_eq!(hud.as_slice().len(), EDITOR_HUD_SLOT_COUNT);
    assert_eq!(
        hud.get(EditorHudSlot::SchemaVersion),
        EDITOR_HUD_SCHEMA_VERSION
    );

    // Run 600 ticks (10 seconds @ 60 Hz), sampling zero-copy HUD telemetry every tick.
    for tick in 0..600_u64 {
        let input = BakedInput {
            move_x: if tick % 2 == 0 { 1024 } else { -512 },
            move_z: 2048,
            input_ref_yaw: 0,
            buttons: 0,
        };
        driver_with_hud.set_input(input);
        driver_headless.set_input(input);
        driver_with_hud.tick();
        driver_headless.tick();

        // Simulate Path B 120 Hz frame times around 8,330 us (0 over-budget frames).
        vp.record_frame_us(8_200 + u32::try_from(tick % 120).unwrap_or(0));
        hud.sample_from_world(driver_with_hud.world(), 7, &vp);

        assert_eq!(driver_with_hud.state_hash(), driver_headless.state_hash());
        assert_eq!(driver_with_hud.chain_hash(), driver_headless.chain_hash());
        assert_eq!(hud.world_state_hash(), driver_with_hud.state_hash());
    }

    assert_eq!(hud.tick(), 600);
    assert_eq!(hud.get(EditorHudSlot::OverBudgetFrames), 0);
    let flags = hud.get(EditorHudSlot::Flags);
    assert_ne!(flags & EDITOR_HUD_FLAG_DOCKED_METAL_STAGE, 0);
    assert_ne!(flags & EDITOR_HUD_FLAG_STRICT_CSP_UNMODIFIED, 0);
    assert_ne!(flags & EDITOR_HUD_FLAG_VIEWPORT_VISIBLE, 0);
    assert_eq!(flags & EDITOR_HUD_FLAG_PACING_OVER_BUDGET, 0);

    // Verify over-budget flag latches when a frame exceeds budget.
    vp.record_frame_us(FRAME_BUDGET_120HZ_US + 500);
    hud.sample_from_world(driver_with_hud.world(), 7, &vp);
    assert_ne!(
        hud.get(EditorHudSlot::Flags) & EDITOR_HUD_FLAG_PACING_OVER_BUDGET,
        0
    );
}

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing
// ---------------------------------------------------------------------------

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn tier4_fuzz_rapid_gizmo_drags_inspector_edges_and_concurrent_mcp_mutations() {
    let mut rng = XorShift64(0xE017_02F0_CAFE_BABE);
    let mut bus = EditorBus::new(sample_scene());
    let mut vp = ViewportState::new(ViewportPath::DockedMetalStage);
    let snap = GizmoSnapConfig::default();

    let modes = [GizmoMode::Translate, GizmoMode::Rotate, GizmoMode::Scale];
    let axes = [
        GizmoAxis::X,
        GizmoAxis::Y,
        GizmoAxis::Z,
        GizmoAxis::Xy,
        GizmoAxis::Xz,
        GizmoAxis::Yz,
        GizmoAxis::All,
    ];

    for step in 1..=2_000_u64 {
        let r = rng.next();
        match r % 5 {
            0 => {
                // Rapid gizmo drag on a picked/existing entity.
                let entity = bus.scene().entities
                    [usize::try_from(r).unwrap_or(0) % bus.scene().entities.len()]
                .clone();
                let drag = GizmoDragInput {
                    mode: modes[usize::try_from((r >> 8) % 3).unwrap_or(0)],
                    axis: axes[usize::try_from((r >> 12) % 7).unwrap_or(0)],
                    delta_pos: IrWorldVec3::from_bits(
                        i64::from(r as i32) * 256,
                        i64::from((r >> 16) as i32) * 256,
                        i64::from((r >> 32) as i32) * 256,
                    ),
                    delta_yaw_bam: i64::from(r as i32) << 12,
                    delta_scale: IrFixedVec3::from_bits(
                        (r as i32) % 131_072,
                        ((r >> 16) as i32) % 131_072,
                        ((r >> 32) as i32) % 131_072,
                    ),
                };
                let cmd = quantize_gizmo_drag(&entity, &drag, &snap);
                bus.apply(cmd)
                    .expect("gizmo drag always produces valid bounds");
            }
            1 => {
                // Concurrent MCP scene_mutate (spawn/despawn/set_enabled).
                let id = format!("mcp_e_{}", step % 16);
                let exists = bus.scene().entities.iter().any(|e| e.id == id);
                if exists && bus.scene().entities.len() > 2 {
                    let _ = bus.apply(EditorCommand::DespawnEntity { id });
                } else {
                    let _ = bus.apply(EditorCommand::SpawnEntity {
                        entity: make_entity(
                            &id,
                            (step % 40) as i32 - 20,
                            0,
                            0,
                            "meshes/kit_box.glb",
                            10,
                        ),
                    });
                }
            }
            2 => {
                // Adversarial inspector edge values: either accepted or cleanly rejected.
                let entity = bus.scene().entities[0].clone();
                let patch = if r & 1 == 0 {
                    InspectorPatch::SetPosition {
                        position: IrWorldVec3::from_bits(
                            if r & 2 == 0 {
                                MAX_LOCAL_COORD_BITS + 999
                            } else {
                                (r as i32 as i64) * 4
                            },
                            0,
                            0,
                        ),
                    }
                } else {
                    InspectorPatch::SetComponent {
                        key: "mesh".to_string(),
                        component: ComponentIr::MeshRef {
                            asset_path: if r & 4 == 0 {
                                "../escape.glb".to_string()
                            } else {
                                "meshes/kit_box.glb".to_string()
                            },
                            palette_index: (r & 0xFF) as u8,
                            cast_shadow: (r & 8) != 0,
                        },
                    }
                };
                if let Ok(cmd) = build_inspector_command(&entity, patch) {
                    let _ = bus.apply(cmd);
                }
            }
            3 => {
                // Random integer raycast pick against current scene (including extreme rays).
                let ray = IntRay::new(
                    IrWorldVec3::from_bits(
                        i64::from(r as i32) * 16,
                        i64::from((r >> 16) as i32) * 16,
                        -50 << 16,
                    ),
                    IrFixedVec3::from_bits((r as i16) as i32, ((r >> 16) as i16) as i32, 65_536),
                );
                let _ = raycast_pick_scene(bus.scene(), &ray);
                let _ = IntAabb::from_entity(&bus.scene().entities[0]).intersect_ray(&ray);
            }
            _ => {
                // Rapid StageRect resize / HiDPI switch / undo-redo interleaving.
                vp.apply_stage_rect(StageRectSnapshot {
                    seq: step,
                    x_px: (r as i32) % 2000,
                    y_px: ((r >> 16) as i32) % 2000,
                    width_px: u32::try_from(320 + (r % 3840)).unwrap_or(1280),
                    height_px: u32::try_from(240 + ((r >> 12) % 2160)).unwrap_or(720),
                    backing_scale_milli: [1_000, 2_000, 3_000][usize::try_from(r % 3).unwrap_or(0)],
                    visible: (r & 1) == 0,
                    mux_frontmost: (r & 2) == 0,
                });
                if r & 4 == 0 {
                    let _ = bus.undo();
                } else {
                    let _ = bus.redo();
                }
            }
        }
    }

    // Scene remains canonical and bakeable after 2,000 adversarial steps.
    let baked = bake_scene(bus.scene(), &sample_assets()).expect("scene remains bakeable");
    assert_eq!(baked.entity_count as usize, bus.scene().entities.len());
}
