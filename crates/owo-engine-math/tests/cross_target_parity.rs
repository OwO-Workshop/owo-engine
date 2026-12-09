//! Tier 2 (Integration: `#![no_std]` native + `wasm32-unknown-unknown`, zero `std`/`libm`)
//! and Tier 3 (Sim: cross-target bit-identical corpus parity across native, `wasm32`, and golden hash).

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_engine_math::{Angle, Fixed, UnitFixed, WorldCoord};

const GOLDEN_CORPUS_HASH: u64 = 0xefef_eabb_e3f6_2c8e;

include!("common/corpus.rs");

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
    base.join("core-01-parity").join(name)
}

fn cargo_bin() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

#[test]
fn zero_dependencies_in_cargo_tree() {
    let out = Command::new(cargo_bin())
        .args(["tree", "-p", "owo-engine-math", "--edges", "normal"])
        .current_dir(crate_dir())
        .output()
        .expect("run cargo tree");
    assert!(
        out.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines.len(),
        1,
        "owo-engine-math must have ZERO normal dependencies (no std/libm crates); got:\n{stdout}"
    );
    assert!(
        lines[0].starts_with("owo-engine-math "),
        "unexpected cargo tree root: {}",
        lines[0]
    );
}

#[test]
fn native_corpus_matches_golden_hash() {
    assert_eq!(run_scalar_corpus(), GOLDEN_CORPUS_HASH);
}

struct DirGuard(PathBuf);

impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn native_and_wasm32_corpus_bit_identical() {
    let native_hash = run_scalar_corpus();
    assert_eq!(native_hash, GOLDEN_CORPUS_HASH);

    // Build a standalone `#![no_std]` `wasm32-unknown-unknown` cdylib that imports
    // `owo-engine-math` directly and exports `corpus_hash() -> u64`.
    let pid = std::process::id();
    let probe_root = scratch_dir(&format!("wasm_probe_{pid}"));
    let _guard = DirGuard(probe_root.clone());
    let probe_src = probe_root.join("src");
    fs::create_dir_all(&probe_src).expect("create wasm probe dir");

    let math_path = crate_dir().display().to_string().replace('\\', "/");
    let cargo_toml = format!(
        r#"[package]
name = "owo-math-wasm-parity-probe"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
owo-engine-math = {{ path = "{math_path}" }}
"#
    );
    fs::write(probe_root.join("Cargo.toml"), cargo_toml).expect("write probe Cargo.toml");

    let corpus_body = include_str!("common/corpus.rs");
    let lib_rs = format!(
        r#"#![no_std]

use core::panic::PanicInfo;
use owo_engine_math::{{Angle, Fixed, UnitFixed, WorldCoord}};

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {{
    loop {{}}
}}

{corpus_body}

#[unsafe(no_mangle)]
pub extern "C" fn corpus_hash() -> u64 {{
    run_scalar_corpus()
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
        "wasm32 #![no_std] build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let wasm_path = target_dir
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("owo_math_wasm_parity_probe.wasm");
    assert!(
        wasm_path.exists(),
        "missing wasm output at {}",
        wasm_path.display()
    );

    // Instantiate with ZERO imports via Node WebAssembly — proves zero std/libm/host imports
    // and compares exact 64-bit hash bit-for-bit against native.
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
const hash = BigInt.asUintN(64, inst.exports.corpus_hash());
console.log(hash.toString(16).padStart(16, '0'));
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

    let wasm_hex = String::from_utf8_lossy(&run.stdout).trim().to_string();
    let native_hex = format!("{native_hash:016x}");
    assert_eq!(
        native_hex, wasm_hex,
        "native ({native_hex}) and wasm32 ({wasm_hex}) corpus hashes diverged"
    );
}
