//! 4-tier verification suite (`RULE-030`) for `[RNDR-03]`:
//! modular `wesl` WGSL shaders, crash-free `push_error_scope` atomic hot-reload,
//! indexed 4-bit/8-bit CLUT texture sampling, and Built-In Retro Stylization Suite.

use owo_engine_asset::RenderTextureDesc;
use owo_engine_math::{Angle, FxQuat, UnitVec3, WorldVec3};
use owo_engine_render::{
    BUILTIN_MAIN_WESL, CameraState, ClutBitDepth, ClutTexture, CoreRenderer, DEFAULT_QUANT_SCALE,
    DirectionalLight, DrawInstance, FrameOutcome, LowResMode, MAX_CLUT_TEXTURE_DIM, MegaBuffer,
    MeshHandle, PackedVertex12, PresentationConfig, RenderError, RendererConfig,
    RetroStylizationConfig, SceneFrame, ShaderRegistry, ShadingMode, VERTEX_FLAG_USE_CLUT,
};

fn push_quad_12(
    mb: &mut MegaBuffer,
    palette_idx: u8,
    flags: u8,
) -> Result<MeshHandle, RenderError> {
    let normal = [0.0f32, 0.0, 1.0];
    let verts = [
        PackedVertex12::pack(
            [-1.0, -1.0, 0.0],
            normal,
            [0.0, 1.0],
            palette_idx,
            flags,
            DEFAULT_QUANT_SCALE,
        ),
        PackedVertex12::pack(
            [1.0, -1.0, 0.0],
            normal,
            [1.0, 1.0],
            palette_idx,
            flags,
            DEFAULT_QUANT_SCALE,
        ),
        PackedVertex12::pack(
            [1.0, 1.0, 0.0],
            normal,
            [1.0, 0.0],
            palette_idx,
            flags,
            DEFAULT_QUANT_SCALE,
        ),
        PackedVertex12::pack(
            [-1.0, 1.0, 0.0],
            normal,
            [0.0, 0.0],
            palette_idx,
            flags,
            DEFAULT_QUANT_SCALE,
        ),
    ];
    let inds = [0u16, 1, 2, 0, 2, 3];
    mb.push_mesh_12(&verts, &inds, DEFAULT_QUANT_SCALE)
}

fn push_smooth_cube_12(mb: &mut MegaBuffer, palette_idx: u8) -> Result<MeshHandle, RenderError> {
    // 8 shared corners with averaged outward normals so Smooth, Flat, and Gouraud shading visibly differ.
    let corners: [[f32; 3]; 8] = [
        [-0.5, -0.5, 0.5],
        [0.5, -0.5, 0.5],
        [0.5, 0.5, 0.5],
        [-0.5, 0.5, 0.5],
        [-0.5, -0.5, -0.5],
        [0.5, -0.5, -0.5],
        [0.5, 0.5, -0.5],
        [-0.5, 0.5, -0.5],
    ];
    let verts: Vec<PackedVertex12> = corners
        .iter()
        .map(|&c| PackedVertex12::pack(c, c, [0.5, 0.5], palette_idx, 0, DEFAULT_QUANT_SCALE))
        .collect();
    #[rustfmt::skip]
    let inds: [u16; 36] = [
        0, 1, 2, 0, 2, 3, // front
        5, 4, 7, 5, 7, 6, // back
        3, 2, 6, 3, 6, 7, // top
        4, 5, 1, 4, 1, 0, // bottom
        1, 5, 6, 1, 6, 2, // right
        4, 0, 3, 4, 3, 7, // left
    ];
    mb.push_mesh_12(&verts, &inds, DEFAULT_QUANT_SCALE)
}

// ============================================================================
// Tier 1: Unit (< 1 s) — WESL Composition, Retro Uniform Packing, CLUT Validation
// ============================================================================

#[test]
fn tier1_wesl_modular_composition_and_override() {
    let reg = ShaderRegistry::builtin();
    assert_eq!(
        reg.module_names(),
        vec!["clut", "common", "lighting", "main", "retro_post"]
    );
    assert!(reg.get_module("main").is_some());
    assert!(reg.get_module("package::common").is_some());

    let bundle = reg.compile_bundle().expect("built-in WESL must compile");
    for entry in [
        "vs_shadow_12",
        "vs_shadow_8",
        "vs_main_12",
        "vs_main_8",
        "fs_main",
    ] {
        assert!(
            bundle.main_wgsl.contains(entry),
            "compiled main WGSL missing entry point {entry}"
        );
    }
    assert!(bundle.retro_post_wgsl.contains("vs_retro_post"));
    assert!(bundle.retro_post_wgsl.contains("fs_retro_post"));

    // Pure override produces a new deterministic hash without mutating the original registry.
    let tweaked_main = BUILTIN_MAIN_WESL.replace(
        "return vec4<f32>(lit, base_color.a);",
        "return vec4<f32>(lit * 0.5, base_color.a);",
    );
    let next_reg = reg
        .with_module("main", tweaked_main)
        .expect("override main");
    let next_bundle = next_reg.compile_bundle().expect("tweaked WESL compiles");
    assert_ne!(next_bundle.bundle_hash, bundle.bundle_hash);
    assert_eq!(
        reg.compile_bundle().unwrap().bundle_hash,
        bundle.bundle_hash,
        "original registry must remain immutable"
    );

    // Invalid module names and broken WESL syntax return ShaderCompile errors.
    for bad_name in ["", "../escape", "bad\0name", "foo::"] {
        assert!(matches!(
            reg.with_module(bad_name, ""),
            Err(RenderError::ShaderCompile(_))
        ));
    }
    let broken_reg = reg
        .with_module("common", "struct Broken { @@@ }")
        .expect("register broken");
    assert!(matches!(
        broken_reg.compile_bundle(),
        Err(RenderError::ShaderCompile(_))
    ));
}

#[test]
fn tier1_retro_stylization_uniform_packing_and_clut_validation() {
    let def = RetroStylizationConfig::default();
    assert!(!def.needs_post_pass());
    assert_eq!(def.internal_resolution([1280, 720]), [1280, 720]);
    let u_def = def.to_gpu_uniform([1, 1], [1280, 720]);
    assert_eq!(u_def.snap_and_shading, [0.0, 320.0, 240.0, 0.0]);
    assert_eq!(u_def.dither_and_outline, [0.0, 1.0, 32.0, 0.0]);

    let ps1 = RetroStylizationConfig::preset_ps1();
    assert!(ps1.needs_post_pass());
    assert_eq!(ps1.internal_resolution([1280, 720]), [320, 240]);
    let u_ps1 = ps1.to_gpu_uniform([64, 64], [320, 240]);
    assert_eq!(u_ps1.snap_and_shading, [1.0, 320.0, 240.0, 2.0]);
    assert_eq!(u_ps1.dither_and_outline, [1.0, 1.0, 32.0, 0.0]);
    assert_eq!(u_ps1.clut_and_viewport, [64.0, 64.0, 320.0, 240.0]);

    assert_eq!(
        LowResMode::Res640x360.internal_resolution([1920, 1080]),
        [640, 360]
    );

    // Non-finite inputs sanitize cleanly to bounded defaults.
    let nasty = RetroStylizationConfig {
        ps1_vertex_snap: true,
        ps1_snap_grid: [0, 99_999],
        shading_mode: ShadingMode::Flat,
        bayer_dither: true,
        dither_strength: f32::NAN,
        color_quantize_steps: 0,
        outlines: true,
        outline_depth_threshold: f32::INFINITY,
        outline_color: [f32::NEG_INFINITY, 2.5, -1.0],
        low_res_mode: LowResMode::Res640x360,
    };
    let u_nasty = nasty.to_gpu_uniform([0, 0], [0, 0]);
    assert_eq!(u_nasty.snap_and_shading, [1.0, 16.0, 4096.0, 1.0]);
    assert_eq!(u_nasty.dither_and_outline, [1.0, 1.0, 2.0, 1.0]);
    assert!(
        u_nasty
            .outline_color_and_thresh
            .iter()
            .all(|v| v.is_finite())
    );

    // 4-bit CLUT .lpak decode (low nibble = even pixel, high nibble = odd pixel).
    let packed_4bit = vec![0x21u8, 0x43u8]; // 2x2 pixels: [1, 2, 3, 4]
    let desc4 = RenderTextureDesc {
        width: 2,
        height: 2,
        clut_bits: 4,
        filter: 0,
        _pad: 0,
        clut_offset: 0,
        clut_len: 64,
        pixel_offset: 0,
        pixel_len: 2,
    };
    let clut4 = ClutTexture::from_lpak_texture(&desc4, &packed_4bit).expect("decode 4-bit CLUT");
    assert_eq!(clut4.indices(), &[1, 2, 3, 4]);
    assert_eq!(clut4.sample_nearest(0.0, 0.0), 1);
    assert_eq!(clut4.sample_nearest(0.99, 0.99), 4);

    // Budget enforcement: reject >128, non-POT, invalid 4-bit index, and non-Nearest filter.
    assert!(ClutTexture::from_indices(256, 64, ClutBitDepth::Bits8, vec![0; 256 * 64]).is_err());
    assert!(ClutTexture::from_indices(48, 48, ClutBitDepth::Bits8, vec![0; 48 * 48]).is_err());
    assert!(ClutTexture::from_indices(2, 2, ClutBitDepth::Bits4, vec![0, 16, 0, 0]).is_err());
    assert!(
        ClutTexture::from_indices(
            MAX_CLUT_TEXTURE_DIM,
            MAX_CLUT_TEXTURE_DIM,
            ClutBitDepth::Bits8,
            vec![0; (MAX_CLUT_TEXTURE_DIM * MAX_CLUT_TEXTURE_DIM) as usize]
        )
        .is_ok()
    );
    let bad_filter = RenderTextureDesc { filter: 1, ..desc4 };
    assert!(ClutTexture::from_lpak_texture(&bad_filter, &packed_4bit).is_err());
}

// ============================================================================
// Tier 2: Integration (1–5 s) — Atomic Hot-Reload & CLUT Texture Sampling
// ============================================================================

#[test]
fn tier2_atomic_hot_reload_catches_malformed_wgsl_and_keeps_prior_pipeline_active() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 256,
        ..RendererConfig::default()
    })
    .expect("headless wgpu device");

    let cube = push_smooth_cube_12(renderer.mega_buffer_mut(), 249).unwrap();
    let instances = [DrawInstance::new(cube, WorldVec3::from_ints(0, 0, -4))];
    let frame = SceneFrame {
        camera: CameraState::new(WorldVec3::ZERO, FxQuat::IDENTITY, [96, 72]),
        light: DirectionalLight::default(),
        clear_color: [0.05, 0.08, 0.12, 1.0],
        instances: &instances,
    };

    let baseline = renderer
        .render_offscreen_rgba8(&frame)
        .expect("baseline render")
        .rgba8
        .expect("baseline pixels");
    assert_eq!(renderer.shader_generation(), 0);
    assert_eq!(renderer.hot_reload_failures(), 0);

    // 1. Malformed WESL module syntax -> rejected at WESL compile stage, prior pipeline untouched.
    let err_wesl = renderer
        .hot_reload_shader_module("main", "fn broken( { !!!")
        .unwrap_err();
    assert!(matches!(err_wesl, RenderError::ShaderCompile(_)));
    assert_eq!(renderer.shader_generation(), 0);
    assert_eq!(renderer.hot_reload_failures(), 1);

    // 2. Malformed raw WGSL -> caught by `device.push_error_scope` without panicking.
    let err_wgsl = renderer
        .hot_reload_raw_wgsl(
            "@fragment fn fs_main() -> @location(0) vec4<f32> { return undeclared_var; }",
            None,
        )
        .unwrap_err();
    assert!(matches!(err_wgsl, RenderError::ShaderHotReload(_)));
    assert_eq!(renderer.shader_generation(), 0);
    assert_eq!(renderer.hot_reload_failures(), 2);

    // 3. Valid WGSL syntax but incompatible bind-group layout / missing entry points -> caught by error scope.
    let bad_layout_wgsl = r#"
        @group(0) @binding(0) var<storage, read> wrong_binding: array<u32>;
        @vertex fn vs_main_12() -> @builtin(position) vec4<f32> { return vec4<f32>(f32(wrong_binding[0])); }
        @fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
    "#;
    let err_layout = renderer
        .hot_reload_raw_wgsl(bad_layout_wgsl, None)
        .unwrap_err();
    assert!(matches!(err_layout, RenderError::ShaderHotReload(_)));
    assert_eq!(renderer.shader_generation(), 0);
    assert_eq!(renderer.hot_reload_failures(), 3);

    // Prior pipeline must still render bit-for-bit identically with zero GPU validation errors.
    renderer.mark_dirty();
    let after_fail = renderer
        .render_offscreen_rgba8(&frame)
        .expect("prior pipeline must stay active after failed hot-reloads")
        .rgba8
        .expect("after-fail pixels");
    assert_eq!(after_fail, baseline);

    // 4. Valid modular WESL hot-reload swaps atomically, increments generation, and updates output.
    let tinted_main = BUILTIN_MAIN_WESL.replace(
        "return vec4<f32>(lit, base_color.a);",
        "return vec4<f32>(lit.bgr, base_color.a);",
    );
    let report = renderer
        .hot_reload_shader_module("main", &tinted_main)
        .expect("valid WESL hot-reload must succeed");
    assert_eq!(report.generation, 1);
    assert_eq!(renderer.shader_generation(), 1);

    let after_reload = renderer
        .render_offscreen_rgba8(&frame)
        .expect("reloaded pipeline must render cleanly")
        .rgba8
        .expect("reloaded pixels");
    assert_ne!(after_reload, baseline);
}

#[test]
fn tier2_clut_texture_sampling_4bit_and_8bit_nearest() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 256,
        ..RendererConfig::default()
    })
    .expect("headless wgpu device");

    // 2x2 8-bit CLUT: left column = palette 249 (SxS red), right column = palette 251 (cobalt blue).
    let clut_a =
        ClutTexture::from_indices(2, 2, ClutBitDepth::Bits8, vec![249, 251, 249, 251]).unwrap();
    renderer.set_clut_texture(clut_a);

    let quad = push_quad_12(renderer.mega_buffer_mut(), 0, VERTEX_FLAG_USE_CLUT).unwrap();
    let instances = [DrawInstance::new(quad, WorldVec3::from_ints(0, 0, -2))];
    let frame = SceneFrame {
        camera: CameraState::new(WorldVec3::ZERO, FxQuat::IDENTITY, [64, 64]),
        light: DirectionalLight {
            direction: [0.0, 0.0, -1.0],
            ambient: 0.4,
            intensity: 0.8,
            ..DirectionalLight::default()
        },
        clear_color: [0.0, 0.0, 0.0, 1.0],
        instances: &instances,
    };

    let cap_a = renderer
        .render_offscreen_rgba8(&frame)
        .expect("CLUT quad render");
    let px_a = cap_a.rgba8.expect("pixels");

    // Left-center pixel should be predominantly red; right-center pixel predominantly blue.
    let left = &px_a[(32 * 64 + 20) * 4..][..4];
    let right = &px_a[(32 * 64 + 44) * 4..][..4];
    assert!(
        left[0] > left[2].saturating_add(40),
        "expected red CLUT texel on left, got {left:?}"
    );
    assert!(
        right[2] > right[0].saturating_add(40),
        "expected blue CLUT texel on right, got {right:?}"
    );

    // Swap to a 4-bit CLUT texture (all index 15 = bright white in grayscale ramp) -> wakes idle & changes pixels.
    let clut_b =
        ClutTexture::from_indices(2, 2, ClutBitDepth::Bits4, vec![15, 15, 15, 15]).unwrap();
    renderer.set_clut_texture(clut_b);
    let cap_b = renderer
        .render_offscreen_rgba8(&frame)
        .expect("4-bit CLUT swap render");
    assert!(matches!(cap_b.outcome, FrameOutcome::Rendered(_)));
    assert_ne!(cap_b.rgba8.unwrap(), px_a);
}

// ============================================================================
// Tier 3: Sim (2–10 s) — All Retro Stylization Toggles & Deterministic Goldens
// ============================================================================

#[test]
fn tier3_retro_stylization_suite_toggles_and_deterministic_golden_captures() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 256,
        presentation: PresentationConfig {
            enable_idle_skip: false,
            ..PresentationConfig::default()
        },
        ..RendererConfig::default()
    })
    .expect("headless wgpu device");

    let cube = push_smooth_cube_12(renderer.mega_buffer_mut(), 249).unwrap();
    let ground = push_smooth_cube_12(renderer.mega_buffer_mut(), 236).unwrap();
    let rot = FxQuat::from_axis_angle(UnitVec3::Y, Angle::from_degrees_int(32));
    let instances = [
        DrawInstance {
            mesh: ground,
            world_pos: WorldVec3::from_ints(0, -2, -6),
            rotation: FxQuat::IDENTITY,
            scale: [16.0, 0.5, 16.0],
            palette_offset: 0,
        },
        DrawInstance {
            mesh: cube,
            world_pos: WorldVec3::from_ints(0, 0, -4),
            rotation: rot,
            scale: [2.2, 2.2, 2.2],
            palette_offset: 0,
        },
    ];
    let frame = SceneFrame {
        camera: CameraState::new(WorldVec3::from_ints(0, 1, 1), FxQuat::IDENTITY, [160, 120]),
        light: DirectionalLight::default(),
        clear_color: [0.10, 0.14, 0.22, 1.0],
        instances: &instances,
    };

    let modes: [(&str, RetroStylizationConfig); 9] = [
        ("baseline", RetroStylizationConfig::default()),
        (
            "ps1_vertex_snap",
            RetroStylizationConfig {
                ps1_vertex_snap: true,
                ps1_snap_grid: [48, 36],
                ..RetroStylizationConfig::default()
            },
        ),
        (
            "flat_shading",
            RetroStylizationConfig {
                shading_mode: ShadingMode::Flat,
                ..RetroStylizationConfig::default()
            },
        ),
        (
            "gouraud_shading",
            RetroStylizationConfig {
                shading_mode: ShadingMode::Gouraud,
                ..RetroStylizationConfig::default()
            },
        ),
        (
            "bayer_4x4_dither",
            RetroStylizationConfig {
                bayer_dither: true,
                dither_strength: 1.5,
                color_quantize_steps: 6,
                ..RetroStylizationConfig::default()
            },
        ),
        (
            "depth_outlines",
            RetroStylizationConfig {
                outlines: true,
                outline_depth_threshold: 0.001,
                outline_color: [0.02, 0.02, 0.03],
                ..RetroStylizationConfig::default()
            },
        ),
        (
            "low_res_320x240",
            RetroStylizationConfig {
                low_res_mode: LowResMode::Res320x240,
                ..RetroStylizationConfig::default()
            },
        ),
        (
            "low_res_640x360",
            RetroStylizationConfig {
                low_res_mode: LowResMode::Res640x360,
                ..RetroStylizationConfig::default()
            },
        ),
        (
            "full_ps1_combo",
            RetroStylizationConfig {
                outlines: true,
                ..RetroStylizationConfig::preset_ps1()
            },
        ),
    ];

    let mut baseline_pixels: Option<Vec<u8>> = None;

    for (label, cfg) in modes {
        renderer.set_retro_config(cfg);
        let cap1 = renderer
            .render_offscreen_rgba8(&frame)
            .unwrap_or_else(|e| panic!("retro mode '{label}' failed: {e}"));
        let stats1 = match cap1.outcome {
            FrameOutcome::Rendered(s) => s,
            other => panic!("retro mode '{label}' expected Rendered, got {other:?}"),
        };
        let expected_main_draws = if cfg.needs_post_pass() { 3 } else { 2 };
        assert_eq!(
            stats1.main_draw_calls, expected_main_draws,
            "retro mode '{label}' main draw count mismatch"
        );
        let run1 = cap1.rgba8.expect("pixels present");
        let run2 = renderer
            .render_offscreen_rgba8(&frame)
            .unwrap_or_else(|e| panic!("retro mode '{label}' repeat failed: {e}"))
            .rgba8
            .expect("repeat pixels present");

        assert_eq!(
            run1, run2,
            "retro mode '{label}' was non-deterministic across identical frames"
        );

        if let Some(ref base) = baseline_pixels {
            if !matches!(label, "low_res_320x240" | "low_res_640x360") {
                assert_ne!(
                    &run1, base,
                    "retro mode '{label}' produced identical pixels to baseline (toggle had no effect)"
                );
            }
        } else {
            baseline_pixels = Some(run1);
        }
    }

    // Directly verify low-res 320x240 downscale + Nearest upscale visibly differs from Native at 640x480.
    let hires_frame = SceneFrame {
        camera: CameraState::new(WorldVec3::from_ints(0, 1, 1), FxQuat::IDENTITY, [640, 480]),
        ..frame
    };
    renderer.set_retro_config(RetroStylizationConfig::default());
    let native_640 = renderer
        .render_offscreen_rgba8(&hires_frame)
        .expect("640x480 native render")
        .rgba8
        .expect("native pixels");
    renderer.set_retro_config(RetroStylizationConfig {
        low_res_mode: LowResMode::Res320x240,
        ..RetroStylizationConfig::default()
    });
    let lowres_320 = renderer
        .render_offscreen_rgba8(&hires_frame)
        .expect("640x480 -> 320x240 low-res render")
        .rgba8
        .expect("lowres pixels");
    assert_ne!(
        lowres_320, native_640,
        "320x240 low-res pass must visibly differ from native 640x480 output"
    );
}

// ============================================================================
// Tier 4: Agent Fuzzing — Broken WGSL, Invalid Bind Groups, Rapid Hot-Reloads
// ============================================================================

#[test]
fn tier4_fuzz_broken_wgsl_invalid_bind_groups_and_rapid_hot_reload_bursts() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig {
        shadow_map_size: 256,
        presentation: PresentationConfig {
            enable_idle_skip: false,
            ..PresentationConfig::default()
        },
        ..RendererConfig::default()
    })
    .expect("headless wgpu device");

    let cube = push_smooth_cube_12(renderer.mega_buffer_mut(), 249).unwrap();
    let instances = [DrawInstance::new(cube, WorldVec3::from_ints(0, 0, -4))];
    let frame = SceneFrame {
        camera: CameraState::new(WorldVec3::ZERO, FxQuat::IDENTITY, [64, 48]),
        light: DirectionalLight::default(),
        clear_color: [0.08, 0.1, 0.14, 1.0],
        instances: &instances,
    };

    // Enable retro post pass so both main and retro_post pipelines are exercised under fuzzing.
    renderer.set_retro_config(RetroStylizationConfig::preset_ps1());
    let _ = renderer
        .render_offscreen_rgba8(&frame)
        .expect("initial render");

    let broken_wesl_cases: [(&str, &str); 10] = [
        ("main", ""),
        ("main", "import package::missing_mod::nope;"),
        ("common", "struct FrameUniform { broken: ??? }"),
        ("lighting", "fn select_ndotl() -> f32 { return nope; }"),
        (
            "clut",
            "fn sample_clut_palette_index() -> u32 { return 1.0; }",
        ),
        (
            "retro_post",
            "@fragment fn fs_retro_post() -> f32 { return 0.0; }",
        ),
        (
            "main",
            "@vertex fn wrong_name() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }",
        ),
        (
            "main",
            "@group(0) @binding(0) var<storage, read_write> bad_bg: array<f32>; @vertex fn vs_shadow_12() -> @builtin(position) vec4<f32> { return vec4<f32>(bad_bg[0]); }",
        ),
        (
            "retro_post",
            "@group(0) @binding(0) var bad_tex: texture_3d<f32>; @vertex fn vs_retro_post(@builtin(vertex_index) v: u32) -> @builtin(position) vec4<f32> { return vec4<f32>(f32(v)); } @fragment fn fs_retro_post() -> @location(0) vec4<f32> { return textureLoad(bad_tex, vec3<i32>(0), 0); }",
        ),
        ("main", "/* unterminated comment"),
    ];

    let mut expected_gen = 0u64;
    let mut expected_failures = 0u64;

    for round in 0..3u32 {
        for (module, src) in broken_wesl_cases {
            let res = renderer.hot_reload_shader_module(module, src);
            assert!(
                res.is_err(),
                "round {round} broken WESL '{module}' must be rejected"
            );
            expected_failures += 1;
            assert_eq!(renderer.shader_generation(), expected_gen);
            assert_eq!(renderer.hot_reload_failures(), expected_failures);
        }

        // Also fuzz raw WGSL directly against `device.push_error_scope`.
        for raw in [
            "",
            "not valid wgsl at all {{{",
            "@group(9) @binding(99) var<uniform> oob: vec4<f32>; @fragment fn fs_main() -> @location(0) vec4<f32> { return oob; }",
        ] {
            let res = renderer.hot_reload_raw_wgsl(raw, Some(raw));
            assert!(res.is_err(), "raw broken WGSL must be rejected");
            expected_failures += 1;
            assert_eq!(renderer.shader_generation(), expected_gen);
            assert_eq!(renderer.hot_reload_failures(), expected_failures);
        }

        // Interleave a valid hot-reload burst and verify clean frame rendering.
        let valid_main = if round % 2 == 0 {
            BUILTIN_MAIN_WESL.replace(
                "return vec4<f32>(lit, base_color.a);",
                "return vec4<f32>(lit * 0.85, base_color.a);",
            )
        } else {
            BUILTIN_MAIN_WESL.to_string()
        };
        let report = renderer
            .hot_reload_shader_module("main", &valid_main)
            .expect("valid reload after fuzz burst must succeed");
        expected_gen += 1;
        assert_eq!(report.generation, expected_gen);

        let cap = renderer
            .render_offscreen_rgba8(&frame)
            .expect("render after fuzz burst must succeed with zero validation errors");
        assert!(matches!(cap.outcome, FrameOutcome::Rendered(_)));
    }
}
