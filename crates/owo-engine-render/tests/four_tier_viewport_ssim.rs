//! 4-tier verification suite (`RULE-030`) for `[RNDR-04]`:
//! Headless `wgpu` Metal & Linux Lavapipe `viewport_capture` + SSIM (`>= 0.995`) visual regression runner.
//!
//! 1. Unit (`< 1 s`): Synthetic 2-pixel perturbation SSIM math (`>= 0.995` threshold), pure-Rust
//!    RGBA8 PNG codec round-trip, and 3-up diff PNG (expected / actual / heatmap) generation.
//! 2. Integration (`1–5 s`): Offscreen `viewport_capture` (`compatible_surface: None`) runs
//!    without a display server on macOS Metal / Linux Lavapipe and writes a valid 3-up PNG bundle.
//! 3. Sim (`2–10 s`): Repeated headless captures of identical sim ticks produce stable
//!    `SSIM >= 0.995` across runs.
//! 4. Agent Fuzzing: Unusual capture resolutions, empty scenes, mismatched reference image
//!    dimensions, malformed PNGs, invalid thresholds, and traversal `scene_id`s return typed
//!    errors with zero panics.

use owo_engine_math::{Angle, FxQuat, UnitVec3, WorldVec3};
use owo_engine_render::{
    CameraState, CoreRenderer, DEFAULT_QUANT_SCALE, DEFAULT_SSIM_THRESHOLD, DiffBundle,
    DirectionalLight, DrawInstance, HeadlessBackend, MAX_CAPTURE_DIM, MegaBuffer, MeshHandle,
    PackedVertex12, RenderError, RendererConfig, RgbaImage, SceneFrame, VisualRegressionRunner,
    compute_ssim, decode_rgba8_png, encode_rgba8_png, viewport_capture,
};

fn make_gradient_image(width: u32, height: u32) -> RgbaImage {
    let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255) / width.max(1)) as u8;
            let g = ((y * 255) / height.max(1)) as u8;
            let b = (((x + y) * 127) / (width + height).max(1)) as u8;
            pixels.extend_from_slice(&[r, g, b, 255]);
        }
    }
    RgbaImage::new(width, height, pixels).expect("valid gradient image")
}

fn push_unit_cube_12(mb: &mut MegaBuffer, palette_idx: u8) -> Result<MeshHandle, RenderError> {
    let faces = [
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
    ];
    let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let mut verts = Vec::with_capacity(24);
    let mut inds = Vec::with_capacity(36);
    for (face_i, (corners, normal)) in faces.into_iter().enumerate() {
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

fn sim_camera_for_tick(tick: u32, viewport: [u32; 2]) -> CameraState {
    let yaw = Angle::from_degrees_int(i32::try_from(tick % 360).unwrap_or(0));
    let pos = WorldVec3::from_ints(0, 1, 5);
    let rot = FxQuat::from_axis_angle(UnitVec3::Y, yaw);
    CameraState::new(pos, rot, viewport)
}

// ============================================================================
// Tier 1: Unit (< 1 s)
// ============================================================================

#[test]
fn tier1_ssim_identical_and_two_pixel_perturbation() {
    let expected = make_gradient_image(64, 64);
    let identical = compute_ssim(&expected, &expected, DEFAULT_SSIM_THRESHOLD)
        .expect("identical SSIM must succeed");
    assert!((identical.ssim - 1.0).abs() < 1e-12);
    assert!(identical.passed);
    assert_eq!(identical.differing_pixels, 0);
    assert_eq!(identical.max_channel_diff, 0);

    // Subtle 2-pixel perturbation (+4 on 2 pixels in a 64x64 gradient): stays >= 0.995.
    let mut subtle = expected.clone();
    let p1 = subtle.pixel(10, 12).expect("in-bounds pixel");
    let p2 = subtle.pixel(40, 44).expect("in-bounds pixel");
    assert!(subtle.set_pixel(10, 12, [p1[0].saturating_add(4), p1[1], p1[2], p1[3]]));
    assert!(subtle.set_pixel(40, 44, [p2[0], p2[1].saturating_add(4), p2[2], p2[3]]));

    let subtle_report = compute_ssim(&expected, &subtle, DEFAULT_SSIM_THRESHOLD)
        .expect("subtle perturbation SSIM must succeed");
    assert_eq!(subtle_report.differing_pixels, 2);
    assert_eq!(subtle_report.max_channel_diff, 4);
    assert!(
        subtle_report.ssim >= DEFAULT_SSIM_THRESHOLD && subtle_report.ssim < 1.0,
        "expected subtle 2-pixel perturbation in [0.995, 1.0), got {}",
        subtle_report.ssim
    );
    assert!(subtle_report.passed);

    // Severe 2-pixel perturbation on a tiny 8x8 image (or large block shift): drops < 0.995.
    let small_expected = RgbaImage::solid(8, 8, [32, 64, 96, 255]).expect("8x8 solid");
    let mut small_actual = small_expected.clone();
    assert!(small_actual.set_pixel(1, 1, [255, 255, 255, 255]));
    assert!(small_actual.set_pixel(6, 6, [0, 0, 0, 255]));

    let severe_report = compute_ssim(&small_expected, &small_actual, DEFAULT_SSIM_THRESHOLD)
        .expect("severe perturbation SSIM must succeed");
    assert_eq!(severe_report.differing_pixels, 2);
    assert!(
        severe_report.ssim < DEFAULT_SSIM_THRESHOLD,
        "expected severe 2-pixel perturbation on 8x8 to fail threshold, got {}",
        severe_report.ssim
    );
    assert!(!severe_report.passed);
}

#[test]
fn tier1_png_roundtrip_and_three_up_diff_bundle() {
    let expected = make_gradient_image(48, 32);
    let mut actual = expected.clone();
    assert!(actual.set_pixel(5, 5, [255, 0, 0, 255]));
    assert!(actual.set_pixel(20, 16, [0, 255, 0, 255]));

    // Pure-Rust PNG encode + decode round-trip must be bit-exact.
    let png = encode_rgba8_png(expected.width(), expected.height(), expected.as_bytes())
        .expect("PNG encode must succeed");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let decoded = decode_rgba8_png(&png).expect("PNG decode must succeed");
    assert_eq!(decoded, expected);

    // 3-up diff bundle: [expected | actual | heatmap] -> width * 3 x height.
    let bundle = DiffBundle::generate(&expected, &actual).expect("diff bundle generation");
    assert_eq!(bundle.triptych.width(), expected.width() * 3);
    assert_eq!(bundle.triptych.height(), expected.height());

    // Verify expected panel, actual panel, and heatmap highlight at perturbed pixel (5, 5).
    assert_eq!(bundle.triptych.pixel(5, 5), expected.pixel(5, 5));
    assert_eq!(
        bundle.triptych.pixel(expected.width() + 5, 5),
        actual.pixel(5, 5)
    );
    let heat_perturbed = bundle.heatmap.pixel(5, 5).expect("perturbed heatmap pixel");
    let heat_unchanged = bundle.heatmap.pixel(0, 0).expect("unchanged heatmap pixel");
    assert_ne!(
        heat_perturbed, heat_unchanged,
        "heatmap must visually distinguish perturbed pixels from unchanged pixels"
    );

    // Triptych PNG encodes and decodes cleanly back to the exact 3-up image.
    let triptych_png = bundle
        .encode_triptych_png()
        .expect("triptych PNG encode must succeed");
    let decoded_triptych = decode_rgba8_png(&triptych_png).expect("triptych PNG decode");
    assert_eq!(decoded_triptych, bundle.triptych);

    // Wide 1920px captures (> 1365 px) must produce a valid 5760px-wide 3-up triptych.
    let wide = RgbaImage::solid(1920, 8, [40, 80, 120, 255]).expect("1920x8 image");
    let wide_bundle = DiffBundle::generate(&wide, &wide).expect("1920px triptych must succeed");
    assert_eq!(wide_bundle.triptych.width(), 5760);
    assert_eq!(wide_bundle.triptych.height(), 8);
}

// ============================================================================
// Tier 2: Integration (1–5 s) — Headless Metal / Linux Lavapipe
// ============================================================================

#[test]
fn tier2_headless_viewport_capture_and_bundle_export() {
    let mut renderer = CoreRenderer::init_headless_with_backend_sync(
        RendererConfig::default(),
        HeadlessBackend::Auto,
    )
    .expect("headless Metal or Lavapipe adapter must initialize without display server");

    let mesh = push_unit_cube_12(renderer.mega_buffer_mut(), 7).expect("push cube");
    let instances = [DrawInstance::new(mesh, WorldVec3::ZERO)];
    let frame = SceneFrame {
        camera: CameraState::new(WorldVec3::from_ints(0, 0, 5), FxQuat::IDENTITY, [160, 120]),
        light: DirectionalLight::default(),
        clear_color: [0.08, 0.10, 0.16, 1.0],
        instances: &instances,
    };

    let capture = viewport_capture(&mut renderer, &frame).expect("viewport_capture must succeed");
    assert_eq!(capture.image.width(), 160);
    assert_eq!(capture.image.height(), 120);
    assert_eq!(capture.stats.instance_count, 1);
    assert!(
        capture.stats.draw_calls > 0,
        "rendered capture must record GPU draw calls"
    );
    assert!(
        !capture.adapter_name.is_empty(),
        "adapter metadata should be populated"
    );

    // Verify captured image is not all-zero and encodes/decodes cleanly as PNG.
    let non_zero_pixels = capture
        .image
        .as_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        .count();
    assert!(non_zero_pixels > 0, "capture must contain rendered pixels");

    let png = capture.image.encode_png().expect("encode captured PNG");
    let decoded = RgbaImage::decode_png(&png).expect("decode captured PNG");
    assert_eq!(decoded, capture.image);

    // Verify runner compare/capture_and_compare and 3-up PNG bundle export on disk.
    let runner = VisualRegressionRunner::default();
    let pass_outcome = runner
        .capture_and_compare(&mut renderer, "tier2-cube-scene", &frame, &capture.image)
        .expect("capture_and_compare must succeed");
    assert!(pass_outcome.report.passed);
    assert!(pass_outcome.diff_bundle.is_none());

    // Perturb 1 pixel on a tiny region to verify failing bundle generation + disk write round-trip.
    let mut perturbed = capture.image.clone();
    for y in 0..40 {
        for x in 0..40 {
            assert!(perturbed.set_pixel(x, y, [255, 0, 255, 255]));
        }
    }
    let fail_outcome = runner
        .compare("tier2-cube-diff", &capture.image, &perturbed)
        .expect("failing visual regression compare");
    assert!(!fail_outcome.report.passed);
    let diff_bundle = fail_outcome
        .diff_bundle
        .as_ref()
        .expect("failing comparison must emit a 3-up DiffBundle");

    let out_dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("rndr04-bundle-test");
    let _ = std::fs::remove_dir_all(&out_dir);
    let paths = diff_bundle
        .write_to_dir(&out_dir, "tier2-cube-diff")
        .expect("write_to_dir must succeed");
    for path in [
        &paths.expected_png,
        &paths.actual_png,
        &paths.heatmap_png,
        &paths.triptych_png,
    ] {
        assert!(path.is_file(), "expected PNG file at {}", path.display());
    }
    let triptych_bytes = std::fs::read(&paths.triptych_png).expect("read 3-up PNG");
    let decoded_3up = decode_rgba8_png(&triptych_bytes).expect("decode written 3-up PNG");
    assert_eq!(decoded_3up.width(), capture.image.width() * 3);
    assert_eq!(decoded_3up.height(), capture.image.height());
    let _ = std::fs::remove_dir_all(&out_dir);
}

// ============================================================================
// Tier 3: Sim (2–10 s) — Repeated Headless Captures SSIM >= 0.995
// ============================================================================

#[test]
fn tier3_repeated_headless_captures_identical_sim_ticks_stable_ssim() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig::default())
        .expect("headless renderer init");
    let mesh = push_unit_cube_12(renderer.mega_buffer_mut(), 12).expect("push cube");
    let runner = VisualRegressionRunner::default();

    for tick in [0u32, 30, 90] {
        let angle = Angle::from_degrees_int(i32::try_from(tick * 3).unwrap_or(0));
        let rot = FxQuat::from_axis_angle(UnitVec3::Y, angle);
        let mut inst = DrawInstance::new(mesh, WorldVec3::from_ints(0, 0, 0));
        inst.rotation = rot;
        let instances = [inst];

        let frame = SceneFrame {
            camera: sim_camera_for_tick(tick, [128, 96]),
            light: DirectionalLight::default(),
            clear_color: [0.12, 0.14, 0.22, 1.0],
            instances: &instances,
        };

        let first = renderer
            .viewport_capture(&frame)
            .expect("first capture for tick");
        let second = renderer
            .viewport_capture(&frame)
            .expect("second capture for identical tick");

        let outcome = runner
            .compare(&format!("sim-tick-{tick}"), &first.image, &second.image)
            .expect("SSIM comparison across repeated captures");
        assert!(
            outcome.report.passed && outcome.report.ssim >= DEFAULT_SSIM_THRESHOLD,
            "repeated capture at tick {tick} drifted: SSIM={}",
            outcome.report.ssim
        );
    }
}

// ============================================================================
// Tier 4: Agent Fuzzing — Unusual Resolutions, Empty Scenes, Mismatches
// ============================================================================

#[test]
fn tier4_fuzz_unusual_resolutions_empty_scenes_and_mismatched_refs() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig::default())
        .expect("headless renderer init");

    // 1. Invalid capture resolutions must return typed InvalidCaptureDimensions (never panic).
    let invalid_dims = [
        [0, 0],
        [0, 64],
        [64, 0],
        [MAX_CAPTURE_DIM + 1, 64],
        [64, MAX_CAPTURE_DIM + 1],
        [u32::MAX, u32::MAX],
    ];
    for dims in invalid_dims {
        let frame = SceneFrame {
            camera: CameraState::new(WorldVec3::from_ints(0, 1, 4), FxQuat::IDENTITY, dims),
            light: DirectionalLight::default(),
            clear_color: [0.0, 0.0, 0.0, 1.0],
            instances: &[],
        };
        let err = renderer
            .viewport_capture(&frame)
            .expect_err("invalid resolution must return typed error");
        assert!(
            matches!(err, RenderError::InvalidCaptureDimensions { .. }),
            "unexpected error for {dims:?}: {err:?}"
        );
    }

    // 2. Unusual valid odd/prime/1px resolutions with empty scenes must succeed with zero panics.
    let weird_valid_dims = [[1, 1], [1, 37], [37, 1], [13, 29], [63, 65]];
    for dims in weird_valid_dims {
        let frame = SceneFrame {
            camera: CameraState::new(WorldVec3::from_ints(0, 1, 4), FxQuat::IDENTITY, dims),
            light: DirectionalLight::default(),
            clear_color: [0.25, 0.5, 0.75, 1.0],
            instances: &[],
        };
        let cap = renderer
            .viewport_capture(&frame)
            .expect("odd/empty scene capture must succeed");
        assert_eq!([cap.image.width(), cap.image.height()], dims);
        let report = compute_ssim(&cap.image, &cap.image, DEFAULT_SSIM_THRESHOLD)
            .expect("SSIM on unusual dimension");
        assert!(report.passed && (report.ssim - 1.0).abs() < 1e-12);
    }

    // 3. Mismatched reference image dimensions must return typed ImageDimensionMismatch.
    let img_a = RgbaImage::solid(16, 16, [10, 20, 30, 255]).expect("16x16");
    let img_b = RgbaImage::solid(16, 17, [10, 20, 30, 255]).expect("16x17");
    assert!(matches!(
        compute_ssim(&img_a, &img_b, DEFAULT_SSIM_THRESHOLD),
        Err(RenderError::ImageDimensionMismatch {
            expected: [16, 16],
            actual: [16, 17]
        })
    ));
    assert!(matches!(
        DiffBundle::generate(&img_a, &img_b),
        Err(RenderError::ImageDimensionMismatch {
            expected: [16, 16],
            actual: [16, 17]
        })
    ));

    // 4. Invalid SSIM thresholds and malformed PNG bytes must return typed errors.
    for bad_t in [f64::NAN, f64::INFINITY, -0.1, 0.0, 1.001] {
        assert!(matches!(
            VisualRegressionRunner::new(bad_t),
            Err(RenderError::InvalidSsimThreshold(_))
        ));
    }
    for bad_png in [
        &[][..],
        b"not a png",
        b"\x89PNG\r\n\x1a\n\x00\x00\x00",
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x00\x00\x00\x00\x00\x08\x06\x00\x00\x00",
    ] {
        assert!(matches!(
            decode_rgba8_png(bad_png),
            Err(RenderError::PngCodec(_))
        ));
    }

    // 5. Path-traversal scene IDs, traversal dirs, and trailing PNG bytes must be rejected.
    let bundle = DiffBundle::generate(&img_a, &img_a).expect("bundle");
    for bad_id in ["", "../escape", "a/b", "a\\b", "bad\0id", "."] {
        let err = bundle
            .write_to_dir(std::path::Path::new("."), bad_id)
            .expect_err("unsafe scene_id must be rejected");
        assert!(
            matches!(err, RenderError::InvalidSceneId(_)),
            "expected InvalidSceneId for {bad_id:?}, got {err:?}"
        );
    }
    let traversal_err = bundle
        .write_to_dir(std::path::Path::new("../escape-dir"), "valid-scene")
        .expect_err("dir with '..' traversal must be rejected");
    assert!(matches!(traversal_err, RenderError::IoError(_)));

    let mut png_with_trailing = img_a.encode_png().expect("encode valid PNG");
    png_with_trailing.push(0x00);
    assert!(matches!(
        decode_rgba8_png(&png_with_trailing),
        Err(RenderError::PngCodec(_))
    ));
}
