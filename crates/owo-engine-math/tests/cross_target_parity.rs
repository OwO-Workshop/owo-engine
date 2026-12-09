//! Tier 2 (Integration: `#![no_std]` native + `wasm32-unknown-unknown`, zero `std`/`libm`)
//! and Tier 3 (Sim: cross-target bit-identical corpus parity across native, `wasm32`, and golden hash).

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_engine_math::{
    Angle, Fixed, FxAabb, FxQuat, FxVec3, UnitFixed, UnitVec3, WorldCoord, WorldVec3, atan2_fixed,
    atan2_unit, isqrt_u64, sin_cos,
};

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

[workspace]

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
use owo_engine_math::{{
    Angle, Fixed, FxAabb, FxQuat, FxVec3, UnitFixed, UnitVec3, WorldCoord, WorldVec3,
    atan2_fixed, atan2_unit, isqrt_u64, sin_cos,
}};

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {{
    loop {{}}
}}

{corpus_body}

#[unsafe(no_mangle)]
pub extern "C" fn corpus_hash() -> u64 {{
    run_scalar_corpus()
}}

#[unsafe(no_mangle)]
pub extern "C" fn core02_corpus_hash() -> u64 {{
    run_core02_corpus()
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
const h1 = BigInt.asUintN(64, inst.exports.corpus_hash()).toString(16).padStart(16, '0');
const h2 = BigInt.asUintN(64, inst.exports.core02_corpus_hash()).toString(16).padStart(16, '0');
console.log(h1 + ' ' + h2);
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

    let out_str = String::from_utf8_lossy(&run.stdout).trim().to_string();
    let mut parts = out_str.split_whitespace();
    let wasm_scalar_hex = parts.next().expect("scalar hash");
    let wasm_core02_hex = parts.next().expect("core02 hash");

    let native_scalar_hex = format!("{native_hash:016x}");
    assert_eq!(
        native_scalar_hex, wasm_scalar_hex,
        "native ({native_scalar_hex}) and wasm32 ({wasm_scalar_hex}) scalar hashes diverged"
    );

    let native_core02_hash = run_core02_corpus();
    let native_core02_hex = format!("{native_core02_hash:016x}");
    assert_eq!(
        native_core02_hex, wasm_core02_hex,
        "native ({native_core02_hex}) and wasm32 ({wasm_core02_hex}) CORE-02 100k hashes diverged"
    );
}

#[test]
fn zero_libm_symbols_in_compiled_rlib() {
    let target_dir = scratch_dir("rlib_symbol_check");
    let build = Command::new(cargo_bin())
        .args(["build", "--release", "-p", "owo-engine-math"])
        .current_dir(crate_dir())
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()
        .expect("build owo-engine-math release rlib");
    assert!(
        build.status.success(),
        "release build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let rlib = target_dir.join("release").join("libowo_engine_math.rlib");
    assert!(rlib.exists(), "missing rlib at {}", rlib.display());

    // Extract `.o` members before running `nm -u`: GNU binutils `nm` on Linux exits non-zero
    // when invoked directly on `.rlib` archives containing non-ELF `lib.rmeta`.
    let extract_dir = scratch_dir(&format!("rlib_objs_{}", std::process::id()));
    let _extract_guard = DirGuard(extract_dir.clone());
    fs::create_dir_all(&extract_dir).expect("create rlib extract dir");
    let ar = Command::new("ar")
        .args(["x"])
        .arg(&rlib)
        .current_dir(&extract_dir)
        .output()
        .expect("extract rlib archive with ar");
    assert!(
        ar.status.success(),
        "ar x failed: {}",
        String::from_utf8_lossy(&ar.stderr)
    );

    let obj_files: Vec<PathBuf> = fs::read_dir(&extract_dir)
        .expect("read extract dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("o"))
        .collect();
    assert!(
        !obj_files.is_empty(),
        "expected at least one .o member in {}",
        rlib.display()
    );

    let banned = [
        "sin", "sinf", "cos", "cosf", "tan", "tanf", "atan", "atanf", "atan2", "atan2f", "sqrt",
        "sqrtf", "pow", "powf", "fma", "fmaf", "fmod", "fmodf", "libm",
    ];
    for obj in &obj_files {
        let nm = Command::new("nm")
            .args(["-u"])
            .arg(obj)
            .output()
            .expect("run nm -u on object file");
        assert!(
            nm.status.success(),
            "nm -u failed on {}: {}",
            obj.display(),
            String::from_utf8_lossy(&nm.stderr)
        );
        let symbols = String::from_utf8_lossy(&nm.stdout);
        for line in symbols.lines() {
            let sym = line
                .split_whitespace()
                .last()
                .unwrap_or("")
                .trim_start_matches('_');
            for &b in &banned {
                assert_ne!(
                    sym,
                    b,
                    "forbidden libm symbol `{sym}` found in {}:\n{line}",
                    obj.display()
                );
            }
        }
    }
}
