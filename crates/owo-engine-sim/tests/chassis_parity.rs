//! Tier 3 (Sim): Drop-and-tumble deterministic `SimDriver` replay producing bit-identical
//! final rest pose and `chain_hash` across native and `wasm32-unknown-unknown`.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, UnitFixed, WorldCoord, WorldVec3};
use owo_engine_sim::{
    ChassisConfig, ChassisState, ChassisWrench, DualBroadphase, SimDriver, SimHeader, StaticBvh,
    SurfaceTag, Triangle, World, step_chassis,
};

include!("common/phys04_corpus.rs");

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
    base.join("phys-04-parity").join(name)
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
fn tier3_chassis_drop_and_tumble_native_and_wasm32_parity() {
    let (native_hash, native_pose) = run_phys04_drop_and_tumble();
    assert_ne!(
        native_hash, 0,
        "native drop-and-tumble violated tunneling, quat norm, or rest-pose invariants (pose={native_pose:?})"
    );

    // Determinism check: second native run must be bit-identical.
    let (native_hash_2, native_pose_2) = run_phys04_drop_and_tumble();
    assert_eq!(
        native_hash, native_hash_2,
        "native replay non-deterministic"
    );
    assert_eq!(
        native_pose, native_pose_2,
        "native final rest pose non-deterministic"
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
name = "owo-sim-phys04-wasm-parity-probe"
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

    let corpus_body = include_str!("common/phys04_corpus.rs");
    let lib_rs = format!(
        r#"use owo_engine_math::{{Angle, Fixed, FxQuat, FxVec3, UnitFixed, WorldCoord, WorldVec3}};
use owo_engine_sim::{{
    ChassisConfig, ChassisState, ChassisWrench, DualBroadphase, SimDriver, SimHeader, StaticBvh,
    SurfaceTag, Triangle, World, step_chassis,
}};

{corpus_body}

#[unsafe(no_mangle)]
pub extern "C" fn phys04_chain_hash_prefix() -> u64 {{
    run_phys04_drop_and_tumble().0
}}

#[unsafe(no_mangle)]
pub extern "C" fn phys04_final_pos_y() -> i64 {{
    run_phys04_drop_and_tumble().1.pos_y
}}

#[unsafe(no_mangle)]
pub extern "C" fn phys04_final_rot_w() -> i32 {{
    run_phys04_drop_and_tumble().1.rot_w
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
        .join("owo_sim_phys04_wasm_parity_probe.wasm");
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
const h = BigInt.asUintN(64, inst.exports.phys04_chain_hash_prefix()).toString(16).padStart(16, '0');
const py = BigInt(inst.exports.phys04_final_pos_y()).toString(10);
const rw = Number(inst.exports.phys04_final_rot_w()).toString(10);
console.log(`${h} ${py} ${rw}`);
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
    let expected = format!(
        "{native_hash:016x} {} {}",
        native_pose.pos_y, native_pose.rot_w
    );
    assert_eq!(
        expected, out,
        "native ({expected}) and wasm32 ({out}) PHYS-04 drop-and-tumble parity diverged"
    );
}
