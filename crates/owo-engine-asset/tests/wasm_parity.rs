//! Tier 3 native vs. `wasm32-unknown-unknown` `map_hash` parity test (`RNDR-01`).
//!
//! Bakes a real `core.lpak` on native, compiles a standalone `wasm32-unknown-unknown`
//! `cdylib` probe linking `owo-engine-asset` that decodes the exact same `core.lpak`
//! bytes into `owo-engine-sim` (`SimHeader` + `Triangle`s), runs it in Node.js with
//! zero host imports, and asserts bit-identical 32-byte `map_hash` parity.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_engine_asset::{
    BakeBudgets, BakerInput, LpakArchive, SimColliderTri, SimTrigger, bake_project,
};
use owo_engine_math::{Fixed, FxVec3};
use owo_engine_sim::{SurfaceTag, Triangle};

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
    base.join("rndr-01-wasm-parity").join(name)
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
fn tier3_native_and_wasm32_lpak_sim_map_hash_are_bit_identical() {
    let mut scripts = BTreeMap::new();
    scripts.insert(
        "rules/parity.rhai".to_owned(),
        "fn on_tick(t) { t + 1 }".to_owned(),
    );
    let input = BakerInput {
        world_seed: 0x0123_4567_89AB_CDEF,
        colliders: vec![
            SimColliderTri::from_sim_triangle(Triangle::new(
                FxVec3::new(Fixed::from_int(-50), Fixed::ZERO, Fixed::from_int(-50)),
                FxVec3::new(Fixed::from_int(50), Fixed::ZERO, Fixed::from_int(-50)),
                FxVec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(50)),
                SurfaceTag::Rock,
            )),
            SimColliderTri::from_sim_triangle(Triangle::new(
                FxVec3::new(Fixed::from_int(10), Fixed::from_int(1), Fixed::ZERO),
                FxVec3::new(Fixed::from_int(20), Fixed::from_int(3), Fixed::ZERO),
                FxVec3::new(Fixed::from_int(10), Fixed::from_int(1), Fixed::from_int(10)),
                SurfaceTag::Ice,
            )),
        ],
        triggers: vec![SimTrigger {
            min: [0, 0, 0],
            max: [Fixed::from_int(8).to_bits(); 3],
            trigger_id: 7,
            kind: 1,
        }],
        scripts,
        base_palette: [[12, 34, 56, 255]; 256],
        core_fallback_meshes: vec![],
        chunks: BTreeMap::new(),
    };

    let baked = bake_project(&input, &BakeBudgets::default()).expect("bake core.lpak");
    let native_arch = LpakArchive::parse(&baked.core_bytes).expect("native parse");
    let native_sim = native_arch.decode_sim().expect("native decode sim");
    let native_hdr = native_sim.into_sim_header(input.world_seed);
    let native_tris = native_sim.to_sim_triangles().expect("native sim tris");
    assert_eq!(native_hdr.map_hash, baked.core_sim_hash);
    assert_eq!(native_tris.len(), 2);

    let pid = std::process::id();
    let probe_root = scratch_dir(&format!("wasm_probe_{pid}"));
    let _guard = DirGuard(probe_root.clone());
    let probe_src = probe_root.join("src");
    fs::create_dir_all(&probe_src).expect("create probe src");
    fs::write(probe_src.join("core.lpak"), &baked.core_bytes).expect("write baked core.lpak");

    let asset_crate_path = crate_dir().display().to_string().replace('\\', "/");
    let cargo_toml = format!(
        r#"[workspace]

[package]
name = "owo-asset-wasm-parity-probe"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
owo-engine-asset = {{ path = "{asset_crate_path}" }}
"#
    );
    fs::write(probe_root.join("Cargo.toml"), cargo_toml).expect("write probe Cargo.toml");

    let ws_lock = crate_dir()
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("Cargo.lock");
    fs::copy(&ws_lock, probe_root.join("Cargo.lock")).expect("copy Cargo.lock");

    let lib_rs = r#"use owo_engine_asset::LpakArchive;

const CORE_LPAK: &[u8] = include_bytes!("core.lpak");
const SEED: u64 = 0x0123_4567_89AB_CDEF;

#[unsafe(no_mangle)]
pub extern "C" fn map_hash_word(word_idx: u32) -> u32 {
    let arch = LpakArchive::parse(CORE_LPAK).expect("wasm parse core.lpak");
    let sim = arch.decode_sim().expect("wasm decode sim");
    let hdr = sim.into_sim_header(SEED);
    let tris = sim.to_sim_triangles().expect("wasm sim tris");
    if tris.len() != 2 {
        return 0xDEAD_BEEF;
    }
    let idx = (word_idx as usize) * 4;
    u32::from_le_bytes([
        hdr.map_hash[idx],
        hdr.map_hash[idx + 1],
        hdr.map_hash[idx + 2],
        hdr.map_hash[idx + 3],
    ])
}
"#;
    fs::write(probe_src.join("lib.rs"), lib_rs).expect("write probe lib.rs");

    let probe_target = scratch_dir("wasm_target");
    let build = Command::new(cargo_bin())
        .args([
            "build",
            "--offline",
            "--release",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .current_dir(&probe_root)
        .env("CARGO_TARGET_DIR", &probe_target)
        .output()
        .expect("spawn cargo build wasm32");
    assert!(
        build.status.success(),
        "wasm32 probe build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let wasm_path = probe_target
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("owo_asset_wasm_parity_probe.wasm");
    assert!(wasm_path.is_file(), "missing wasm output at {wasm_path:?}");

    let node_script = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
const mod = new WebAssembly.Module(bytes);
const imports = WebAssembly.Module.imports(mod);
if (imports.length !== 0) {
  console.error('unexpected wasm imports:', imports);
  process.exit(2);
}
const inst = new WebAssembly.Instance(mod, {});
const words = [];
for (let i = 0; i < 8; i++) {
  words.push((inst.exports.map_hash_word(i) >>> 0).toString(16).padStart(8, '0'));
}
console.log(words.join(','));
"#;
    let node = Command::new("node")
        .args(["-e", node_script])
        .arg(&wasm_path)
        .output()
        .expect("run node wasm32 parity probe");
    assert!(
        node.status.success(),
        "node wasm32 parity probe failed:\nstderr:\n{}",
        String::from_utf8_lossy(&node.stderr)
    );

    let expected_words: Vec<String> = native_hdr
        .map_hash
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&w| format!("{:08x}", u32::from_le_bytes(w)))
        .collect();
    let actual = String::from_utf8_lossy(&node.stdout).trim().to_owned();
    assert_eq!(
        actual,
        expected_words.join(","),
        "native vs wasm32 map_hash mismatch"
    );
}
