//! Tier 1 (Unit) & Tier 2 (Integration) tests for `GAME-05` ghost presentation and
//! static web-only dual-WASM `dist/` bundle assembly & fail-closed validation.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use owo_engine_render::MegaBuffer;
use owo_engine_sim::SurfaceTag;
use owo_engine_web::{WEBGL_WASM_FILENAME, WEBGPU_WASM_FILENAME, WasmBackendKind};
use sxs_presentation::{
    BOOT_JS_FILENAME, BUNDLE_MANIFEST_FILENAME, CORE_LPAK_FILENAME, INDEX_HTML_FILENAME,
    LOADER_JS_FILENAME, MAX_LOADER_JS_BYTES, PALETTE_GHOST, SHELL_CSS_FILENAME,
    SXS_DRAW_INSTANCE_COUNT, SxsHudBridge, WASM_MAGIC, WebBundleError, assemble_static_web_dist,
    build_sxs_ghost_draw_instances, upload_sxs_meshes, validate_static_web_dist,
};
use sxs_sandbox::{
    BIOME_COUNT, SXS_HUD_FLAG_GHOST_ACTIVE, SxsArticulation, SxsInput, SxsPreset,
    SxsSandboxSession, build_flat_ground_bvh,
};

fn scratch_dist(name: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    let pid = std::process::id();
    base.join("game-05-dist-tests")
        .join(format!("{name}_{pid}"))
}

struct DirGuard(PathBuf);

impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn minimal_valid_wasm() -> Vec<u8> {
    // Minimal valid WebAssembly v1 module header (`\0asm` + version 1).
    vec![
        WASM_MAGIC[0],
        WASM_MAGIC[1],
        WASM_MAGIC[2],
        WASM_MAGIC[3],
        1,
        0,
        0,
        0,
    ]
}

#[test]
fn tier1_and_tier2_static_web_dist_bundle_assembly_and_fail_closed_gates() {
    let dist = scratch_dist("valid");
    let _guard = DirGuard(dist.clone());

    let webgpu_wasm = minimal_valid_wasm();
    let webgl_wasm = minimal_valid_wasm();

    let manifest =
        assemble_static_web_dist(&dist, &webgpu_wasm, &webgl_wasm).expect("assemble valid dist/");
    assert!(manifest.web_only);
    assert_eq!(manifest.target, "wasm32-unknown-unknown");
    assert_eq!(manifest.chunks.len(), BIOME_COUNT);
    assert!(manifest.loader_js_bytes <= MAX_LOADER_JS_BYTES);

    let json = manifest.to_json();
    assert!(json.contains("\"web_only\": true"));
    assert!(json.contains("\"js_boot_shim_only\": true"));
    assert!(json.contains(WEBGPU_WASM_FILENAME));
    assert!(json.contains(WEBGL_WASM_FILENAME));
    assert!(json.contains(CORE_LPAK_FILENAME));
    assert!(dist.join(INDEX_HTML_FILENAME).is_file());
    assert!(dist.join(SHELL_CSS_FILENAME).is_file());
    assert!(dist.join(BOOT_JS_FILENAME).is_file());
    assert!(dist.join(LOADER_JS_FILENAME).is_file());
    assert!(dist.join(BUNDLE_MANIFEST_FILENAME).is_file());

    // Re-validate cleanly.
    let revalidated = validate_static_web_dist(&dist).expect("revalidate dist/");
    assert_eq!(revalidated.chunks.len(), BIOME_COUNT);

    // Fail-closed 1: injecting ANY extra JS file violates the Hard Web-Ship Constraint.
    fs::write(dist.join("hud.js"), b"export const hud = () => {};").expect("inject extra js");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::ProhibitedArtifact(_))
    ));
    fs::remove_file(dist.join("hud.js")).expect("remove extra js");

    // Fail-closed 2: injecting a native Mach-O binary is rejected.
    fs::write(
        dist.join("sxs-native"),
        [0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0],
    )
    .expect("inject native binary");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::ProhibitedArtifact(_))
    ));
    fs::remove_file(dist.join("sxs-native")).expect("remove native binary");

    // Fail-closed 3: tampering with loader.js (adding game logic) is rejected.
    let orig_loader = fs::read_to_string(dist.join(LOADER_JS_FILENAME)).expect("read loader");
    fs::write(
        dist.join(LOADER_JS_FILENAME),
        format!("{orig_loader}\n// game logic\n"),
    )
    .expect("tamper loader");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::InvalidLoaderShim(_))
    ));
    fs::write(dist.join(LOADER_JS_FILENAME), orig_loader).expect("restore loader");

    // Fail-closed 4: tampering with index.html or emptying bundle-manifest.json is rejected.
    let orig_index = fs::read_to_string(dist.join(INDEX_HTML_FILENAME)).expect("read index");
    fs::write(
        dist.join(INDEX_HTML_FILENAME),
        format!("{orig_index}<script>/* game logic */</script>"),
    )
    .expect("tamper index");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::ProhibitedArtifact(_))
    ));
    fs::write(dist.join(INDEX_HTML_FILENAME), orig_index).expect("restore index");

    // Fail-closed 4b: tampering with boot.js or shell.css is rejected.
    let orig_boot = fs::read_to_string(dist.join(BOOT_JS_FILENAME)).expect("read boot.js");
    fs::write(
        dist.join(BOOT_JS_FILENAME),
        format!("{orig_boot}\n// tamper\n"),
    )
    .expect("tamper boot.js");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::InvalidLoaderShim(_))
    ));
    fs::write(dist.join(BOOT_JS_FILENAME), orig_boot).expect("restore boot.js");

    let orig_shell_css = fs::read_to_string(dist.join(SHELL_CSS_FILENAME)).expect("read shell.css");
    fs::write(
        dist.join(SHELL_CSS_FILENAME),
        format!("{orig_shell_css}\n/* tamper */\n"),
    )
    .expect("tamper shell.css");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::ProhibitedArtifact(_))
    ));
    fs::write(dist.join(SHELL_CSS_FILENAME), orig_shell_css).expect("restore shell.css");

    let orig_manifest =
        fs::read_to_string(dist.join(BUNDLE_MANIFEST_FILENAME)).expect("read manifest");
    fs::write(dist.join(BUNDLE_MANIFEST_FILENAME), b"").expect("empty manifest");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::ProhibitedArtifact(_))
    ));
    fs::write(dist.join(BUNDLE_MANIFEST_FILENAME), orig_manifest).expect("restore manifest");

    // Fail-closed 5: '..' path traversal in dist path is rejected.
    let traversal_path = dist.join("..").join("escaped");
    assert!(matches!(
        validate_static_web_dist(&traversal_path),
        Err(WebBundleError::ProhibitedArtifact(_))
    ));

    // Fail-closed 6: symlinked dist_dir is rejected (Unix).
    #[cfg(unix)]
    {
        let symlink_path = scratch_dist("symlink_dist");
        let _ = fs::remove_file(&symlink_path);
        std::os::unix::fs::symlink(&dist, &symlink_path).expect("create symlink");
        assert!(matches!(
            validate_static_web_dist(&symlink_path),
            Err(WebBundleError::ProhibitedArtifact(_))
        ));
        let _ = fs::remove_file(&symlink_path);
    }

    // Fail-closed 7: corrupting game_webgl.wasm magic is rejected.
    fs::write(dist.join(WEBGL_WASM_FILENAME), b"NOT_WASM_BYTES").expect("corrupt webgl wasm");
    assert!(matches!(
        validate_static_web_dist(&dist),
        Err(WebBundleError::InvalidWasmMagic(_))
    ));
}

#[test]
fn tier2_ghost_draw_instances_and_hud_flag_sync() {
    let bvh = Arc::new(build_flat_ground_bvh(SurfaceTag::Rock));
    let mut session = SxsSandboxSession::new(
        0x41_9999,
        [0xCD; 32],
        SxsPreset::DuneRunner,
        Arc::clone(&bvh),
    )
    .expect("session");
    session
        .step_tick(SxsInput::default(), Arc::clone(&bvh))
        .expect("tick");

    let mut mega = MegaBuffer::new(65_536, 16_384);
    let meshes = upload_sxs_meshes(&mut mega).expect("upload meshes");
    let art = SxsArticulation::derive(&session.world().sxs, session.config());
    let ghost_instances = build_sxs_ghost_draw_instances(&art, &meshes);
    assert_eq!(ghost_instances.len(), SXS_DRAW_INSTANCE_COUNT);
    assert!(
        ghost_instances
            .iter()
            .all(|inst| inst.palette_offset == PALETTE_GHOST),
        "all 13 ghost draw instances must carry PALETTE_GHOST"
    );

    let mut hud = SxsHudBridge::new(WasmBackendKind::WebGpu);
    hud.sync(session.hud());
    assert!(!hud.hud().has_flag(SXS_HUD_FLAG_GHOST_ACTIVE));
    hud.set_ghost_active(true);
    assert!(hud.hud().has_flag(SXS_HUD_FLAG_GHOST_ACTIVE));
    // Ratchet: subsequent sync() must not clobber the ghost-active flag.
    hud.sync(session.hud());
    assert!(hud.hud().has_flag(SXS_HUD_FLAG_GHOST_ACTIVE));
}
