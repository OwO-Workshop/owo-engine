//! Tier 3 (Sim): Rock-crawl, jump-landing, and ice-drift golden trajectories verified
//! bit-exact across native and `wasm32-unknown-unknown`.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_engine_math::{Fixed, FxQuat, FxVec3, UnitFixed, WorldCoord, WorldVec3};
use owo_engine_sim::{
    DrivetrainMode, DualBroadphase, SimDriver, SimHeader, StaticBvh, SurfaceTag, SxsConfig,
    SxsInput, SxsState, Triangle, World, step_sxs,
};

include!("common/phys05_corpus.rs");

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            crate_dir()
                .parent()
                .and_then(Path::parent)
                .expect("workspace root")
                .join("target")
        });
    base.join("phys-05-parity").join(name)
}

fn cargo_bin() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

struct DirGuard(PathBuf);

impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn tier3_sxs_rock_crawl_jump_landing_ice_drift_native_and_wasm32_parity() {
    let (rock, jump, ice) = run_phys05_trajectories();
    assert_ne!(rock, 0, "native rock-crawl trajectory failed invariants");
    assert_ne!(jump, 0, "native jump-landing trajectory failed invariants");
    assert_ne!(ice, 0, "native ice-drift trajectory failed invariants");

    // Determinism check: second native run must be bit-identical across all three trajectories.
    let (rock2, jump2, ice2) = run_phys05_trajectories();
    assert_eq!(
        (rock, jump, ice),
        (rock2, jump2, ice2),
        "native replay non-deterministic"
    );

    let pid = std::process::id();
    let probe_root = scratch_dir(&format!("wasm_probe_{pid}"));
    let _guard = DirGuard(probe_root.clone());
    let probe_src = probe_root.join("src");
    fs::create_dir_all(&probe_src).expect("create wasm probe dir");

    let sim_path = crate_dir().display().to_string().replace('\\', "/");
    let math_path = crate_dir()
        .parent()
        .expect("crates dir")
        .join("owo-engine-math")
        .display()
        .to_string()
        .replace('\\', "/");

    let cargo_toml = format!(
        r#"[package]
name = "owo-sim-phys05-wasm-parity-probe"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
bytemuck = {{ version = "1", default-features = false, features = ["derive"] }}
owo-engine-math = {{ path = "{math_path}" }}
owo-engine-sim = {{ path = "{sim_path}" }}

[workspace]
"#
    );
    fs::write(probe_root.join("Cargo.toml"), cargo_toml).expect("write probe Cargo.toml");

    let corpus_body = include_str!("common/phys05_corpus.rs");
    let lib_rs = format!(
        r#"use owo_engine_math::{{Fixed, FxQuat, FxVec3, UnitFixed, WorldCoord, WorldVec3}};
use owo_engine_sim::{{
    DrivetrainMode, DualBroadphase, SimDriver, SimHeader, StaticBvh, SurfaceTag, SxsConfig,
    SxsInput, SxsState, Triangle, World, step_sxs,
}};

{corpus_body}

#[unsafe(no_mangle)]
pub extern "C" fn phys05_rock_crawl_hash() -> u64 {{
    run_phys05_rock_crawl()
}}

#[unsafe(no_mangle)]
pub extern "C" fn phys05_jump_landing_hash() -> u64 {{
    run_phys05_jump_landing()
}}

#[unsafe(no_mangle)]
pub extern "C" fn phys05_ice_drift_hash() -> u64 {{
    run_phys05_ice_drift()
}}
"#
    );
    fs::write(probe_src.join("lib.rs"), lib_rs).expect("write probe lib.rs");

    let target_dir = scratch_dir("wasm_target");
    let build = Command::new(cargo_bin())
        .args([
            "build",
            "--release",
            "--target",
            "wasm32-unknown-unknown",
            "--manifest-path",
        ])
        .arg(probe_root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()
        .expect("build wasm32 parity probe");
    assert!(
        build.status.success(),
        "wasm32 build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let wasm_path = target_dir
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("owo_sim_phys05_wasm_parity_probe.wasm");
    assert!(
        wasm_path.exists(),
        "missing wasm output at {}",
        wasm_path.display()
    );

    let js = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
const mod = new WebAssembly.Module(bytes);
const imports = WebAssembly.Module.imports(mod);
if (imports.length !== 0) {
  console.error('unexpected wasm imports:', JSON.stringify(imports));
  process.exit(2);
}
const inst = new WebAssembly.Instance(mod, {});
const fmt = (v) => BigInt.asUintN(64, v).toString(16).padStart(16, '0');
console.log([
  fmt(inst.exports.phys05_rock_crawl_hash()),
  fmt(inst.exports.phys05_jump_landing_hash()),
  fmt(inst.exports.phys05_ice_drift_hash()),
].join(','));
"#;
    let run = Command::new("node")
        .args(["-e", js])
        .arg(&wasm_path)
        .output()
        .expect("execute wasm32 probe in node");
    assert!(
        run.status.success(),
        "node wasm execution failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let out = String::from_utf8_lossy(&run.stdout).trim().to_string();
    let expected = format!("{rock:016x},{jump:016x},{ice:016x}");
    assert_eq!(
        expected, out,
        "native ({expected}) and wasm32 ({out}) PHYS-05 trajectory parity diverged"
    );
}
