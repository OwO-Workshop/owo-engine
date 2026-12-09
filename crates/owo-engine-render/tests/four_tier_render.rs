//! 4-tier verification suite (`RULE-030`) for `owo-engine-render` (`[RNDR-02]`).
//!
//! 1. Unit: 12B/8B vertex packing, 256-entry Palette LUT, I48F16 rebasing, texel-snapped shadows, 0 Hz idle.
//! 2. Integration: Headless `wgpu 31.0.1` Metal renderer (<50 draw calls, shadows, 0 Hz idle skip).
//! 3. Sim: Large-coordinate `±16,000 m` camera rebasing zero-jitter & deterministic frame state.
//! 4. Agent Fuzzing: Extreme camera coords, zero-sized viewports, NaN inputs, rapid mesh/palette swaps.

use owo_engine_asset::{
    DecodedRenderSection, PALETTE_BYTES, PALETTE_ENTRIES, RenderMeshDesc, RenderSectionHeader,
    RenderVertex,
};
use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, WorldCoord, WorldVec3};
use owo_engine_render::{
    CameraState, CoreRenderer, DEFAULT_QUANT_SCALE, DirectionalLight, DrawInstance, FrameOutcome,
    IdleTracker, MAX_DRAW_CALLS_BUDGET, MegaBuffer, MeshHandle, PackedVertex8, PackedVertex12,
    PaletteLut, PresentationConfig, RenderError, RendererConfig, SceneFrame,
    TARGET_METAL_REFRESH_HZ, VertexLayoutKind, build_surface_config,
    compute_texel_snapped_light_vp, decode_octahedral_i8, decode_octahedral_u8,
    encode_octahedral_i8, encode_octahedral_u8, model_matrix_camera_relative,
    rebase_world_to_camera_f32, select_present_mode,
};
use owo_engine_sim::VisualCamera;

fn unit_cube_faces() -> [([[f32; 3]; 4], [f32; 3]); 6] {
    [
        (
            [
                [-0.5, -0.5, 0.5],
                [0.5, -0.5, 0.5],
                [0.5, 0.5, 0.5],
                [-0.5, 0.5, 0.5],
            ],
            [0.0, 0.0, 1.0],
        ),
        (
            [
                [0.5, -0.5, -0.5],
                [-0.5, -0.5, -0.5],
                [-0.5, 0.5, -0.5],
                [0.5, 0.5, -0.5],
            ],
            [0.0, 0.0, -1.0],
        ),
        (
            [
                [-0.5, 0.5, 0.5],
                [0.5, 0.5, 0.5],
                [0.5, 0.5, -0.5],
                [-0.5, 0.5, -0.5],
            ],
            [0.0, 1.0, 0.0],
        ),
        (
            [
                [-0.5, -0.5, -0.5],
                [0.5, -0.5, -0.5],
                [0.5, -0.5, 0.5],
                [-0.5, -0.5, 0.5],
            ],
            [0.0, -1.0, 0.0],
        ),
        (
            [
                [0.5, -0.5, 0.5],
                [0.5, -0.5, -0.5],
                [0.5, 0.5, -0.5],
                [0.5, 0.5, 0.5],
            ],
            [1.0, 0.0, 0.0],
        ),
        (
            [
                [-0.5, -0.5, -0.5],
                [-0.5, -0.5, 0.5],
                [-0.5, 0.5, 0.5],
                [-0.5, 0.5, -0.5],
            ],
            [-1.0, 0.0, 0.0],
        ),
    ]
}

fn push_unit_cube_12(mb: &mut MegaBuffer, palette_idx: u8) -> Result<MeshHandle, RenderError> {
    let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let mut verts = Vec::with_capacity(24);
    let mut inds = Vec::with_capacity(36);
    for (face_i, (corners, normal)) in unit_cube_faces().into_iter().enumerate() {
        let base = (face_i * 4) as u16;
        for (c, uv) in corners.into_iter().zip(uvs) {
            verts.push(PackedVertex12::pack(
                c,
                normal,
                uv,
                palette_idx,
                0,
                DEFAULT_QUANT_SCALE,
            ));
        }
        inds.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    mb.push_mesh_12(&verts, &inds, DEFAULT_QUANT_SCALE)
}

fn push_unit_cube_8(mb: &mut MegaBuffer, palette_idx: u8) -> Result<MeshHandle, RenderError> {
    let mut verts = Vec::with_capacity(24);
    let mut inds = Vec::with_capacity(36);
    for (face_i, (corners, normal)) in unit_cube_faces().into_iter().enumerate() {
        let base = (face_i * 4) as u16;
        for c in corners {
            verts.push(PackedVertex8::pack(
                c,
                normal,
                palette_idx,
                DEFAULT_QUANT_SCALE,
            ));
        }
        inds.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    mb.push_mesh_8(&verts, &inds, DEFAULT_QUANT_SCALE)
}

// ============================================================================
// Tier 1: Unit (< 1 s)
// ============================================================================

#[test]
fn tier1_vertex_12b_and_8b_packing_roundtrip() {
    assert_eq!(core::mem::size_of::<PackedVertex12>(), 12);
    assert_eq!(core::mem::size_of::<PackedVertex8>(), 8);

    let pos = [1.25f32, -3.5, 7.75];
    let normal = [0.0f32, 1.0, 0.0];
    let v12 = PackedVertex12::pack(pos, normal, [0.5, 0.25], 42, 3, DEFAULT_QUANT_SCALE);
    let v8 = PackedVertex8::pack(pos, normal, 200, DEFAULT_QUANT_SCALE);

    let p12 = v12.unpack_pos(DEFAULT_QUANT_SCALE);
    let p8 = v8.unpack_pos(DEFAULT_QUANT_SCALE);
    for i in 0..3 {
        assert!((p12[i] - pos[i]).abs() <= DEFAULT_QUANT_SCALE);
        assert!((p8[i] - pos[i]).abs() <= DEFAULT_QUANT_SCALE);
    }
    assert_eq!(v12.palette_idx, 42);
    assert_eq!(v12.flags, 3);
    assert_eq!(v8.palette_idx, 200);

    // Octahedral normal round-trip across cardinal and diagonal directions.
    let dirs = [
        [1.0f32, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [0.577_35, 0.577_35, 0.577_35],
        [-0.577_35, -0.577_35, -0.577_35],
    ];
    for d in dirs {
        let dec12 = decode_octahedral_i8(encode_octahedral_i8(d));
        let dot12 = dec12[0] * d[0] + dec12[1] * d[1] + dec12[2] * d[2];
        assert!(dot12 > 0.99, "12B octahedral dot too low: {dot12}");

        let dec8 = decode_octahedral_u8(encode_octahedral_u8(d));
        let dot8 = dec8[0] * d[0] + dec8[1] * d[1] + dec8[2] * d[2];
        assert!(dot8 > 0.90, "8B octahedral dot too low: {dot8}");
    }

    // Conversion from .lpak RenderVertex (I16F16 pos, SNORM16 normal).
    let lpak_v = RenderVertex {
        pos: [
            Fixed::from_int(2).to_bits(),
            Fixed::from_int(-1).to_bits(),
            Fixed::from_int(4).to_bits(),
        ],
        normal: [0, 32_767, 0, 0],
        uv: [32_768, 65_535],
        color_rgba: [220, 44, 44, 255],
    };
    let p12_lpak = PackedVertex12::from_render_vertex(&lpak_v, DEFAULT_QUANT_SCALE, 249, 1);
    let unpacked = p12_lpak.unpack_pos(DEFAULT_QUANT_SCALE);
    assert!((unpacked[0] - 2.0).abs() <= DEFAULT_QUANT_SCALE);
    assert!((unpacked[1] + 1.0).abs() <= DEFAULT_QUANT_SCALE);
    assert!((unpacked[2] - 4.0).abs() <= DEFAULT_QUANT_SCALE);
}

#[test]
fn tier1_palette_lut_256_entries_and_indexing() {
    let pal = PaletteLut::default_retro();
    assert_eq!(pal.entries().len(), PALETTE_ENTRIES);

    // Every u8 index 0..=255 is valid and produces finite linear RGBA values.
    for idx in 0..=255u8 {
        let linear = pal.get_linear_f32(idx);
        assert!(
            linear
                .iter()
                .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
        );
    }

    // Exact match returns same index.
    let sxs_red = pal.get(249);
    assert_eq!(pal.nearest_index(sxs_red), 249);

    // Round-trip from raw 1024-byte slice & error on wrong length.
    let raw: &[u8] = bytemuck::cast_slice(pal.entries());
    assert_eq!(raw.len(), PALETTE_BYTES);
    let parsed = PaletteLut::from_rgba_bytes(raw).expect("valid 1024B palette");
    assert_eq!(parsed, pal);
    assert_eq!(parsed.content_hash(), pal.content_hash());

    let err = PaletteLut::from_rgba_bytes(&[0u8; 100]).unwrap_err();
    assert_eq!(
        err,
        RenderError::PaletteLengthMismatch {
            expected: PALETTE_BYTES,
            actual: 100,
        }
    );
}

#[test]
fn tier1_camera_relative_i48f16_rebasing_is_translation_invariant() {
    let local_obj = WorldVec3::new(
        WorldCoord::from_bits(Fixed::from_int(3).to_bits() as i64 + 1024),
        WorldCoord::from_bits(Fixed::from_int(-2).to_bits() as i64 + 512),
        WorldCoord::from_bits(Fixed::from_int(-10).to_bits() as i64 + 256),
    );
    let local_cam = WorldVec3::new(
        WorldCoord::from_bits(128),
        WorldCoord::from_bits(Fixed::from_int(2).to_bits() as i64 + 64),
        WorldCoord::from_bits(Fixed::from_int(5).to_bits() as i64 + 32),
    );
    let base_rel = rebase_world_to_camera_f32(local_obj, local_cam);

    for shift_m in [16_000, -16_000, 1_000_000, -1_000_000] {
        let shift = WorldVec3::from_ints(shift_m, -shift_m / 2, shift_m);
        let shifted_rel = rebase_world_to_camera_f32(local_obj + shift, local_cam + shift);
        assert_eq!(
            shifted_rel, base_rel,
            "camera-relative rebase drifted at {shift_m} m"
        );
    }

    // VisualCamera -> CameraState stays strictly read-only.
    let mut vc = VisualCamera::new(Angle::ZERO, Fixed::from_int(8));
    vc.follow_offset = FxVec3::new(Fixed::ZERO, Fixed::from_int(3), Fixed::ZERO);
    let cam =
        CameraState::from_visual_camera(&vc, WorldVec3::from_ints(16_000, 0, -16_000), [320, 240]);
    assert_eq!(cam.viewport, [320, 240]);
    assert!(cam.world_pos.x.to_bits() > 0);
}

#[test]
fn tier1_texel_snapped_shadow_eliminates_subtexel_swim() {
    let light = DirectionalLight {
        direction: [0.0, -1.0, 0.0], // straight down -> right=(1,0,0), up=(0,0,-1)
        shadow_half_extent: 32.0,
        shadow_depth: 128.0,
        ..DirectionalLight::default()
    };
    let shadow_size = 512u32;
    let p0 = compute_texel_snapped_light_vp(&light, WorldVec3::ZERO, shadow_size);
    let texel = p0.texel_world_size;
    assert!((texel - 0.125).abs() < 1e-6);

    // Moving by an exact integer number of texels (8 texels = 1.0 m) produces identical snap offset.
    let p1 = compute_texel_snapped_light_vp(&light, WorldVec3::from_ints(1, 0, 0), shadow_size);
    assert!((p1.snap_offset_uv[0] - p0.snap_offset_uv[0]).abs() < 1e-6);
    assert!((p1.snap_offset_uv[1] - p0.snap_offset_uv[1]).abs() < 1e-6);

    // For arbitrary camera positions (including ±16 km), snap offset stays within [-0.5*texel, 0.5*texel].
    for x_bits in [
        0i64,
        1_234,
        65_536 * 16_000 + 7_777,
        -65_536 * 16_000 - 3_333,
    ] {
        let proj = compute_texel_snapped_light_vp(
            &light,
            WorldVec3::new(
                WorldCoord::from_bits(x_bits),
                WorldCoord::ZERO,
                WorldCoord::from_bits(x_bits / 3),
            ),
            shadow_size,
        );
        assert!(proj.snap_offset_uv[0].abs() <= texel * 0.501);
        assert!(proj.snap_offset_uv[1].abs() <= texel * 0.501);
    }
}

#[test]
fn tier1_mega_buffer_bounds_and_present_policy() {
    let mut mb = MegaBuffer::new(128, 36);
    let h1 = push_unit_cube_8(&mut mb, 10);
    assert!(h1.is_err(), "24 * 8B = 192B must exceed 128B cap");

    let mut mb2 = MegaBuffer::with_default_capacities();
    let m12 = push_unit_cube_12(&mut mb2, 249).expect("push 12B cube");
    let m8 = push_unit_cube_8(&mut mb2, 232).expect("push 8B cube");
    assert_eq!(mb2.mesh_count(), 2);
    assert_eq!(mb2.get(m12).unwrap().layout, VertexLayoutKind::Packed12);
    assert_eq!(mb2.get(m8).unwrap().layout, VertexLayoutKind::Packed8);

    // Invalid quant scale rejected.
    assert_eq!(
        mb2.push_mesh_12(&[], &[], 0.0).unwrap_err(),
        RenderError::InvalidQuantScale
    );

    // 120 Hz Metal presentation policy & zero-size surface guard.
    let cfg = PresentationConfig::default();
    assert_eq!(cfg.target_refresh_hz, TARGET_METAL_REFRESH_HZ);
    assert!(cfg.enable_idle_skip);
    assert_eq!(
        select_present_mode(&[wgpu::PresentMode::Immediate, wgpu::PresentMode::Fifo]),
        wgpu::PresentMode::Fifo
    );
    let empty_caps = wgpu::SurfaceCapabilities::default();
    assert!(build_surface_config(&empty_caps, 0, 100, cfg, None).is_none());
    assert!(build_surface_config(&empty_caps, 100, 0, cfg, None).is_none());

    // IdleTracker 0 Hz gating.
    let mut tracker = IdleTracker::new();
    let sig_a = owo_engine_render::FrameSignature([1u8; 32]);
    let sig_b = owo_engine_render::FrameSignature([2u8; 32]);
    assert!(tracker.should_render(sig_a, true));
    tracker.record_rendered(sig_a);
    assert!(!tracker.should_render(sig_a, true));
    assert!(tracker.should_render(sig_b, true));
    tracker.mark_dirty();
    assert!(tracker.should_render(sig_a, true));
}

// ============================================================================
// Tier 2: Integration (1–5 s) — Real wgpu v31.x Apple Silicon Metal / Vulkan
// ============================================================================

fn build_test_scene_instances(
    ground_mesh: MeshHandle,
    hero_mesh: MeshHandle,
    prop_mesh_8: MeshHandle,
    lpak_mesh: MeshHandle,
    origin: WorldVec3,
) -> Vec<DrawInstance> {
    let mut instances = Vec::with_capacity(64);
    // Large ground plane under the camera
    instances.push(DrawInstance {
        mesh: ground_mesh,
        world_pos: origin + WorldVec3::from_ints(0, -2, -10),
        rotation: FxQuat::IDENTITY,
        scale: [30.0, 0.5, 30.0],
        palette_offset: 0,
    });
    // Hero occluder cube casting a directional shadow onto the ground
    instances.push(DrawInstance {
        mesh: hero_mesh,
        world_pos: origin + WorldVec3::from_ints(0, 0, -6),
        rotation: FxQuat::IDENTITY,
        scale: [2.0, 2.0, 2.0],
        palette_offset: 0,
    });
    // 56 instanced 8-byte low-poly props scattered in view (all share 1 instanced draw call!)
    for i in 0..56i32 {
        let gx = (i % 8) - 4;
        let gz = -12 - (i / 8) * 2;
        instances.push(DrawInstance {
            mesh: prop_mesh_8,
            world_pos: origin + WorldVec3::from_ints(gx * 2, -1, gz),
            rotation: FxQuat::IDENTITY,
            scale: [0.6, 0.6, 0.6],
            palette_offset: (i as u8) % 4,
        });
    }
    // 2 instances of an .lpak-imported mesh
    instances.push(DrawInstance {
        mesh: lpak_mesh,
        world_pos: origin + WorldVec3::from_ints(-3, 0, -8),
        rotation: FxQuat::IDENTITY,
        scale: [1.5, 1.5, 1.5],
        palette_offset: 0,
    });
    instances.push(DrawInstance {
        mesh: lpak_mesh,
        world_pos: origin + WorldVec3::from_ints(3, 0, -8),
        rotation: FxQuat::IDENTITY,
        scale: [1.5, 1.5, 1.5],
        palette_offset: 0,
    });
    instances
}

fn make_sample_lpak_render_section() -> DecodedRenderSection {
    let tri_verts = vec![
        RenderVertex {
            pos: [-65_536, -65_536, 0],
            normal: [0, 0, 32_767, 0],
            uv: [0, 0],
            color_rgba: [244, 184, 28, 255],
        },
        RenderVertex {
            pos: [65_536, -65_536, 0],
            normal: [0, 0, 32_767, 0],
            uv: [65_535, 0],
            color_rgba: [244, 184, 28, 255],
        },
        RenderVertex {
            pos: [0, 65_536, 0],
            normal: [0, 0, 32_767, 0],
            uv: [32_768, 65_535],
            color_rgba: [244, 184, 28, 255],
        },
    ];
    DecodedRenderSection {
        header: RenderSectionHeader {
            version: 1,
            mesh_count: 1,
            vertex_count: 3,
            index_count: 3,
            texture_count: 0,
            total_vram_bytes: 0,
        },
        meshes: vec![RenderMeshDesc {
            name_hash: 0xABCD,
            vertex_offset: 0,
            vertex_count: 3,
            index_offset: 0,
            index_count: 3,
            mesh_class: 1,
            texture_index: u16::MAX,
            palette_offset: 0,
            flags: 0,
        }],
        vertices: tri_verts,
        indices: vec![0, 1, 2],
        textures: vec![],
        texture_blob: vec![],
    }
}

#[test]
fn tier2_wgpu_metal_renderer_under_50_draw_calls_shadows_and_zero_hz_idle() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 512,
        ..RendererConfig::default()
    })
    .expect("headless wgpu 31.0.1 device must initialize");

    #[cfg(target_os = "macos")]
    assert_eq!(renderer.adapter_info().backend, wgpu::Backend::Metal);

    let ground = push_unit_cube_12(renderer.mega_buffer_mut(), 236).unwrap(); // desert sand
    let hero = push_unit_cube_12(renderer.mega_buffer_mut(), 249).unwrap(); // SxS red
    let prop8 = push_unit_cube_8(renderer.mega_buffer_mut(), 243).unwrap(); // alpine pine
    let lpak_sec = make_sample_lpak_render_section();
    let pal = renderer.palette().clone();
    let lpak_handles = renderer
        .mega_buffer_mut()
        .push_lpak_render_section(
            &lpak_sec,
            &pal,
            VertexLayoutKind::Packed12,
            DEFAULT_QUANT_SCALE,
        )
        .unwrap();
    let lpak_mesh = lpak_handles[0];

    let instances = build_test_scene_instances(ground, hero, prop8, lpak_mesh, WorldVec3::ZERO);
    let camera = CameraState::new(WorldVec3::from_ints(0, 3, 2), FxQuat::IDENTITY, [128, 96]);
    let frame = SceneFrame {
        camera,
        light: DirectionalLight::default(),
        clear_color: [0.12, 0.18, 0.28, 1.0],
        instances: &instances,
    };

    // Frame 1: renders with < 50 draw calls and zero GPU validation errors.
    let cap1 = renderer
        .render_offscreen_rgba8(&frame)
        .expect("render_offscreen_rgba8 must succeed with zero validation errors");
    let stats1 = match cap1.outcome {
        FrameOutcome::Rendered(s) => s,
        other => panic!("expected Rendered, got {other:?}"),
    };
    assert!(
        stats1.draw_calls < MAX_DRAW_CALLS_BUDGET,
        "draw calls {} exceeded budget {}",
        stats1.draw_calls,
        MAX_DRAW_CALLS_BUDGET
    );
    // 4 unique meshes across 60 instances -> 4 shadow + 4 main = 8 draw calls!
    assert_eq!(stats1.shadow_draw_calls, 4);
    assert_eq!(stats1.main_draw_calls, 4);
    assert_eq!(stats1.draw_calls, 8);
    assert_eq!(stats1.instance_count, 60);

    let pixels1 = cap1.rgba8.expect("RGBA8 readback present");
    assert_eq!(pixels1.len(), 128 * 96 * 4);
    // Confirm actual shaded geometry rendered (multiple distinct pixel colors, not flat clear).
    let first_px = &pixels1.as_chunks::<4>().0[0];
    let distinct_count = pixels1
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| *px != first_px)
        .count();
    assert!(
        distinct_count > 500,
        "expected shaded scene pixels, got only {distinct_count} non-background pixels"
    );

    // Frame 2: identical static scene -> 0 Hz idle skip (zero GPU work submitted).
    let cap2 = renderer
        .render_offscreen_rgba8(&frame)
        .expect("idle frame must succeed");
    assert_eq!(
        cap2.outcome,
        FrameOutcome::SkippedIdle {
            frame_hash: stats1.frame_hash
        }
    );
    assert!(cap2.rgba8.is_none());
    assert_eq!(renderer.idle_tracker().rendered_frames(), 1);
    assert_eq!(renderer.idle_tracker().skipped_frames(), 1);

    // Frame 3: swap palette -> wakes immediately and changes output pixels.
    let mut alt_entries = *renderer.palette().entries();
    alt_entries[249] = [44, 128, 224, 255]; // swap hero red -> cobalt
    renderer.set_palette(PaletteLut::new(alt_entries));
    let cap3 = renderer
        .render_offscreen_rgba8(&frame)
        .expect("palette-swapped frame must render");
    assert!(matches!(cap3.outcome, FrameOutcome::Rendered(_)));
    assert_ne!(cap3.rgba8.unwrap(), pixels1);
    assert_eq!(renderer.idle_tracker().rendered_frames(), 2);
}

#[test]
fn tier2_directional_shadow_map_casts_visible_shadow() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 512,
        presentation: PresentationConfig {
            enable_idle_skip: false,
            ..PresentationConfig::default()
        },
        ..RendererConfig::default()
    })
    .expect("headless wgpu device");

    let ground = push_unit_cube_12(renderer.mega_buffer_mut(), 255).unwrap(); // pure white ground
    let occluder = push_unit_cube_12(renderer.mega_buffer_mut(), 249).unwrap();

    // Camera looking slightly downward at the ground plane centered at (0, -2, -8).
    let pitch = FxQuat::from_axis_angle(owo_engine_math::UnitVec3::X, Angle::from_degrees_int(-15));
    let camera = CameraState::new(WorldVec3::from_ints(0, 3, 2), pitch, [128, 96]);
    let light = DirectionalLight {
        direction: [0.0, -1.0, 0.0],
        ambient: 0.2,
        intensity: 1.0,
        shadow_half_extent: 24.0,
        shadow_depth: 64.0,
        ..DirectionalLight::default()
    };

    let ground_only = [DrawInstance {
        mesh: ground,
        world_pos: WorldVec3::from_ints(0, -2, -8),
        rotation: FxQuat::IDENTITY,
        scale: [24.0, 0.5, 24.0],
        palette_offset: 0,
    }];
    let with_occluder = [
        ground_only[0],
        // High above the ground outside the camera's lower-center sightline, casting a shadow down onto the ground.
        DrawInstance {
            mesh: occluder,
            world_pos: WorldVec3::from_ints(0, 5, -8),
            rotation: FxQuat::IDENTITY,
            scale: [4.0, 1.0, 4.0],
            palette_offset: 0,
        },
    ];

    let lit_px = renderer
        .render_offscreen_rgba8(&SceneFrame {
            camera,
            light,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            instances: &ground_only,
        })
        .unwrap()
        .rgba8
        .unwrap();
    let shadowed_px = renderer
        .render_offscreen_rgba8(&SceneFrame {
            camera,
            light,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            instances: &with_occluder,
        })
        .unwrap()
        .rgba8
        .unwrap();

    // Count pixels on the ground that became significantly darker when the overhead occluder is present.
    let darkened = lit_px
        .as_chunks::<4>()
        .0
        .iter()
        .zip(shadowed_px.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a[0] > 150 && b[0].saturating_add(40) < a[0])
        .count();
    assert!(
        darkened > 100,
        "expected directional shadow to darken >100 ground pixels, got {darkened}"
    );
}

// ============================================================================
// Tier 3: Sim (2–10 s) — Large-Coordinate ±16,000 m Zero-Jitter Parity
// ============================================================================

#[test]
fn tier3_large_coordinate_16000m_rebasing_zero_jitter_and_deterministic_frame() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 512,
        presentation: PresentationConfig {
            enable_idle_skip: false,
            ..PresentationConfig::default()
        },
        ..RendererConfig::default()
    })
    .expect("headless wgpu device");

    let ground = push_unit_cube_12(renderer.mega_buffer_mut(), 236).unwrap();
    let hero = push_unit_cube_12(renderer.mega_buffer_mut(), 249).unwrap();
    let prop8 = push_unit_cube_8(renderer.mega_buffer_mut(), 243).unwrap();
    let lpak_sec = make_sample_lpak_render_section();
    let pal = renderer.palette().clone();
    let lpak_mesh = renderer
        .mega_buffer_mut()
        .push_lpak_render_section(
            &lpak_sec,
            &pal,
            VertexLayoutKind::Packed12,
            DEFAULT_QUANT_SCALE,
        )
        .unwrap()[0];

    // Straight-down light with 64m / 512 = 0.125m texels so ±16,000 m is an exact texel multiple.
    let light = DirectionalLight {
        direction: [0.0, -1.0, 0.0],
        shadow_half_extent: 32.0,
        shadow_depth: 128.0,
        ..DirectionalLight::default()
    };

    let origins = [
        WorldVec3::ZERO,
        WorldVec3::from_ints(16_000, 16_000, 16_000),
        WorldVec3::from_ints(-16_000, -16_000, -16_000),
        WorldVec3::from_ints(16_000, -512, -16_000),
    ];

    let mut reference_pixels: Option<Vec<u8>> = None;
    let mut reference_model: Option<[[f32; 4]; 4]> = None;

    for origin in origins {
        let instances = build_test_scene_instances(ground, hero, prop8, lpak_mesh, origin);
        let cam_pos = origin + WorldVec3::from_ints(0, 3, 2);
        let hero_model = model_matrix_camera_relative(
            instances[1].world_pos,
            instances[1].rotation,
            instances[1].scale,
            cam_pos,
        );
        if let Some(ref_m) = reference_model {
            assert_eq!(
                hero_model, ref_m,
                "hero model matrix jittered at {origin:?}"
            );
        } else {
            reference_model = Some(hero_model);
        }

        let frame = SceneFrame {
            camera: CameraState::new(cam_pos, FxQuat::IDENTITY, [128, 96]),
            light,
            clear_color: [0.1, 0.15, 0.25, 1.0],
            instances: &instances,
        };
        let cap = renderer
            .render_offscreen_rgba8(&frame)
            .expect("render at large world coord must succeed");
        let pixels = cap.rgba8.expect("pixels present");

        if let Some(ref ref_px) = reference_pixels {
            assert_eq!(
                &pixels, ref_px,
                "rendered frame at {origin:?} differed from origin (vertex/shadow jitter detected)"
            );
        } else {
            reference_pixels = Some(pixels);
        }
    }
}

// ============================================================================
// Tier 4: Agent Fuzzing — Extreme Coords, Zero Viewports, Rapid Mesh/Palette Swaps
// ============================================================================

struct XorShift64(u64);
impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn tier4_fuzz_extreme_cameras_zero_viewports_and_rapid_swaps() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 256,
        ..RendererConfig::default()
    })
    .expect("headless wgpu device");

    let mut rng = XorShift64(0x0000_0000_C0DE_14F2);
    let mut m12 = push_unit_cube_12(renderer.mega_buffer_mut(), 249).unwrap();
    let mut m8 = push_unit_cube_8(renderer.mega_buffer_mut(), 236).unwrap();

    // 1. Explicit zero-sized viewports must never panic or trigger GPU validation errors.
    for vp in [[0, 0], [0, 128], [128, 0]] {
        let frame = SceneFrame {
            camera: CameraState::new(WorldVec3::ZERO, FxQuat::IDENTITY, vp),
            light: DirectionalLight::default(),
            clear_color: [0.0, 0.0, 0.0, 1.0],
            instances: &[DrawInstance::new(m12, WorldVec3::from_ints(0, 0, -5))],
        };
        let cap = renderer
            .render_offscreen_rgba8(&frame)
            .expect("zero-sized viewport must not fail");
        assert_eq!(cap.outcome, FrameOutcome::SkippedZeroViewport);
        assert!(cap.rgba8.is_none());
    }

    // 2. Invalid MeshHandle must return a typed RenderError without panicking.
    let bad_frame = SceneFrame {
        camera: CameraState::new(WorldVec3::ZERO, FxQuat::IDENTITY, [32, 32]),
        light: DirectionalLight::default(),
        clear_color: [0.0, 0.0, 0.0, 1.0],
        instances: &[DrawInstance::new(MeshHandle(9999), WorldVec3::ZERO)],
    };
    assert_eq!(
        renderer.render_offscreen_rgba8(&bad_frame).unwrap_err(),
        RenderError::InvalidMeshHandle(9999)
    );

    // 3. 48 adversarial frames: extreme I48F16 coords, NaN/Inf params, rapid mesh & palette swaps.
    let extreme_coords = [
        i64::MIN,
        i64::MAX,
        i64::MIN / 4,
        i64::MAX / 4,
        -16_384 * 65_536,
        16_384 * 65_536,
        0,
    ];
    for step in 0..48u32 {
        // Rapid Mega-Buffer clear & re-upload every 4 steps
        if step % 4 == 0 {
            renderer.mega_buffer_mut().clear();
            m12 = push_unit_cube_12(renderer.mega_buffer_mut(), (rng.next_u64() & 0xFF) as u8)
                .unwrap();
            m8 = push_unit_cube_8(renderer.mega_buffer_mut(), (rng.next_u64() & 0xFF) as u8)
                .unwrap();
        }
        // Rapid Palette LUT swap every 3 steps
        if step % 3 == 0 {
            let mut entries = [[0u8; 4]; PALETTE_ENTRIES];
            for e in &mut entries {
                let r = rng.next_u64();
                *e = [
                    (r & 0xFF) as u8,
                    ((r >> 8) & 0xFF) as u8,
                    ((r >> 16) & 0xFF) as u8,
                    255,
                ];
            }
            renderer.set_palette(PaletteLut::new(entries));
        }

        let cx = extreme_coords[(rng.next_u64() as usize) % extreme_coords.len()];
        let cy = extreme_coords[(rng.next_u64() as usize) % extreme_coords.len()];
        let cz = extreme_coords[(rng.next_u64() as usize) % extreme_coords.len()];
        let cam_pos = WorldVec3::new(
            WorldCoord::from_bits(cx),
            WorldCoord::from_bits(cy),
            WorldCoord::from_bits(cz),
        );

        let vp = match step % 6 {
            0 => [0, 64],
            1 => [64, 0],
            2 => [1, 1],
            3 => [16, 16],
            4 => [64, 48],
            _ => [32, 32],
        };
        let mut camera = CameraState::new(cam_pos, FxQuat::IDENTITY, vp);
        if step % 5 == 0 {
            camera.fov_y_rad = f32::NAN;
            camera.near = -10.0;
            camera.far = f32::INFINITY;
        }

        let light = if step % 7 == 0 {
            DirectionalLight {
                direction: [0.0, 0.0, 0.0],
                color: [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
                intensity: f32::NAN,
                ambient: f32::NEG_INFINITY,
                shadow_half_extent: -5.0,
                shadow_depth: 0.0,
                shadow_bias: f32::NAN,
            }
        } else {
            DirectionalLight::default()
        };

        let instances = [
            DrawInstance {
                mesh: m12,
                world_pos: cam_pos.saturating_add(WorldVec3::from_ints(0, 0, -5)),
                rotation: FxQuat::IDENTITY,
                scale: if step % 9 == 0 {
                    [f32::NAN, f32::INFINITY, 1.0]
                } else if step % 11 == 0 {
                    [0.0, 0.0, 0.0]
                } else {
                    [1.0, 2.5, 0.5]
                },
                palette_offset: (step & 0xFF) as u8,
            },
            DrawInstance::new(m8, cam_pos.saturating_add(WorldVec3::from_ints(2, 0, -6))),
        ];

        let frame = SceneFrame {
            camera,
            light,
            clear_color: if step % 8 == 0 {
                [f32::NAN, 2.0, -1.0, f32::INFINITY]
            } else {
                [0.1, 0.2, 0.3, 1.0]
            },
            instances: &instances,
        };

        let cap = renderer
            .render_offscreen_rgba8(&frame)
            .expect("fuzzed frame must produce zero GPU validation errors and zero panics");
        if vp[0] == 0 || vp[1] == 0 {
            assert_eq!(cap.outcome, FrameOutcome::SkippedZeroViewport);
        }
    }
}
