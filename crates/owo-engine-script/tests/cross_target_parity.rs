//! Tier 2 & Tier 3 cross-target parity test for `owo-engine-script` (`SCRP-01`).
//!
//! Compiles a standalone `wasm32-unknown-unknown` `cdylib` probe that links
//! `owo-engine-script`, instantiates it in Node.js with **zero** host imports
//! (proving no `wasm-bindgen`/`web-time`/`getrandom` JS shims leak into the
//! compiled `.wasm` binary), and asserts bit-identical outputs, `ScriptErrorCode`s,
//! `BTreeMap` iteration order, and `ops_executed` traces between native and `wasm32`.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

include!("common/parity_corpus.rs");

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
    base.join("scrp-01-parity").join(name)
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
fn tier3_native_and_wasm32_script_outputs_and_op_traces_are_bit_identical() {
    let native_scrp01_hash = run_scrp01_parity_corpus();
    let native_scrp02_hash = run_scrp02_parity_corpus();
    let native_scrp04_hash = run_scrp04_parity_corpus();
    let native_scrp05_hash = run_scrp05_parity_corpus();

    let pid = std::process::id();
    let probe_root = scratch_dir(&format!("wasm_probe_{pid}"));
    let _guard = DirGuard(probe_root.clone());
    let probe_src = probe_root.join("src");
    fs::create_dir_all(&probe_src).expect("create wasm probe dir");

    let script_crate_path = crate_dir().display().to_string().replace('\\', "/");
    let sim_crate_path = crate_dir()
        .parent()
        .expect("crates dir")
        .join("owo-engine-sim")
        .display()
        .to_string()
        .replace('\\', "/");
    let cargo_toml = format!(
        r#"[workspace]

[package]
name = "owo-script-wasm-parity-probe"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
owo-engine-script = {{ path = "{script_crate_path}" }}
owo-engine-sim = {{ path = "{sim_crate_path}" }}
"#
    );
    fs::write(probe_root.join("Cargo.toml"), cargo_toml).expect("write probe Cargo.toml");

    // Reuse workspace lockfile so the probe builds offline with identical versions.
    let ws_lock = crate_dir()
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("Cargo.lock");
    fs::copy(&ws_lock, probe_root.join("Cargo.lock")).expect("copy workspace Cargo.lock");

    let corpus_body = include_str!("common/parity_corpus.rs");
    let lib_rs = format!(
        r#"{corpus_body}

#[unsafe(no_mangle)]
pub extern "C" fn scrp01_parity_hash() -> u64 {{
    run_scrp01_parity_corpus()
}}

#[unsafe(no_mangle)]
pub extern "C" fn scrp02_parity_hash() -> u64 {{
    run_scrp02_parity_corpus()
}}

#[unsafe(no_mangle)]
pub extern "C" fn scrp04_parity_hash() -> u64 {{
    run_scrp04_parity_corpus()
}}

#[unsafe(no_mangle)]
pub extern "C" fn scrp05_parity_hash() -> u64 {{
    run_scrp05_parity_corpus()
}}
"#
    );
    fs::write(probe_src.join("lib.rs"), lib_rs).expect("write probe lib.rs");

    let target_dir = scratch_dir("wasm_target");
    let build = Command::new(cargo_bin())
        .args([
            "build",
            "--offline",
            "--release",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .current_dir(&probe_root)
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()
        .expect("build wasm32 parity probe");
    assert!(
        build.status.success(),
        "wasm32 parity probe build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let wasm_path = target_dir
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("owo_script_wasm_parity_probe.wasm");
    assert!(
        wasm_path.exists(),
        "missing wasm artifact at {}",
        wasm_path.display()
    );

    // Instantiate with empty imports `{}` to prove zero JS/host imports leaked.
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
const h1 = BigInt.asUintN(64, inst.exports.scrp01_parity_hash()).toString(16).padStart(16, '0');
const h2 = BigInt.asUintN(64, inst.exports.scrp02_parity_hash()).toString(16).padStart(16, '0');
const h4 = BigInt.asUintN(64, inst.exports.scrp04_parity_hash()).toString(16).padStart(16, '0');
const h5 = BigInt.asUintN(64, inst.exports.scrp05_parity_hash()).toString(16).padStart(16, '0');
console.log(h1 + ' ' + h2 + ' ' + h4 + ' ' + h5);
"#;
    let run = Command::new("node")
        .args(["-e", js])
        .arg(&wasm_path)
        .output()
        .expect("execute wasm32 parity probe in node");
    assert!(
        run.status.success(),
        "node wasm execution failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let stdout = String::from_utf8_lossy(&run.stdout);
    let mut parts = stdout.split_whitespace();
    let wasm_scrp01_hex = parts.next().expect("scrp01 wasm hash");
    let wasm_scrp02_hex = parts.next().expect("scrp02 wasm hash");
    let wasm_scrp04_hex = parts.next().expect("scrp04 wasm hash");
    let wasm_scrp05_hex = parts.next().expect("scrp05 wasm hash");
    let native_scrp01_hex = format!("{native_scrp01_hash:016x}");
    let native_scrp02_hex = format!("{native_scrp02_hash:016x}");
    let native_scrp04_hex = format!("{native_scrp04_hash:016x}");
    let native_scrp05_hex = format!("{native_scrp05_hash:016x}");
    assert_eq!(
        native_scrp01_hex, wasm_scrp01_hex,
        "SCRP-01 native ({native_scrp01_hex}) and wasm32 ({wasm_scrp01_hex}) parity digests diverged"
    );
    assert_eq!(
        native_scrp02_hex, wasm_scrp02_hex,
        "SCRP-02 native ({native_scrp02_hex}) and wasm32 ({wasm_scrp02_hex}) parity digests diverged"
    );
    assert_eq!(
        native_scrp04_hex, wasm_scrp04_hex,
        "SCRP-04 native ({native_scrp04_hex}) and wasm32 ({wasm_scrp04_hex}) parity digests diverged"
    );
    assert_eq!(
        native_scrp05_hex, wasm_scrp05_hex,
        "SCRP-05 native ({native_scrp05_hex}) and wasm32 ({wasm_scrp05_hex}) parity digests diverged"
    );
}
