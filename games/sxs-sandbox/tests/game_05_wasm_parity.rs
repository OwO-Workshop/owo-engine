//! Tier 3 (Sim, 2–10 s): `scripts/driver_bot.rhai` completes the full 4-biome loop
//! deterministically and `#tape=` ghost replay verifies with bit-exact `chain_hash`
//! between native and `wasm32-unknown-unknown`.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

include!("common/game05_corpus.rs");

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate_dir().join("target"));
    base.join("game-05-parity").join(name)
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
fn tier3_driver_bot_four_biome_loop_native_wasm32_bit_exact_parity() {
    let (state_h, bot_chain_h, ghost_chain_h, packed_meta) =
        run_game05_four_biome_bot_loop_parity();
    assert_ne!(state_h, 0, "native state_hash must be non-zero");
    assert_ne!(bot_chain_h, 0, "native bot chain_hash must be non-zero");
    assert_eq!(
        bot_chain_h, ghost_chain_h,
        "ghost chain_hash must match bot"
    );
    assert_eq!(
        (packed_meta >> 8) & 0xFF,
        0b1111,
        "all 4 biomes must be visited"
    );
    assert_eq!(packed_meta & 1, 1, "ghost chain must be verified");

    let pid = std::process::id();
    let probe_root = scratch_dir(&format!("wasm_probe_{pid}"));
    let _guard = DirGuard(probe_root.clone());
    let probe_src = probe_root.join("src");
    fs::create_dir_all(&probe_src).expect("create wasm probe dir");

    let manifest_dir = crate_dir();
    let sxs_path = manifest_dir.display().to_string().replace('\\', "/");
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("repo root");
    let math_path = repo_root
        .join("crates")
        .join("owo-engine-math")
        .display()
        .to_string()
        .replace('\\', "/");

    let cargo_toml = format!(
        r#"[package]
name = "sxs-game05-wasm-parity-probe"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
blake3 = {{ version = "1", default-features = false, features = ["pure"] }}
owo-engine-math = {{ path = "{math_path}" }}
sxs-sandbox = {{ path = "{sxs_path}" }}

[workspace]
"#
    );
    fs::write(probe_root.join("Cargo.toml"), cargo_toml).expect("write probe Cargo.toml");

    let corpus_body = include_str!("common/game05_corpus.rs");
    let lib_rs = format!(
        r#"{corpus_body}

#[unsafe(no_mangle)]
pub extern "C" fn game05_state_hash() -> u64 {{
    run_game05_four_biome_bot_loop_parity().0
}}

#[unsafe(no_mangle)]
pub extern "C" fn game05_bot_chain_hash() -> u64 {{
    run_game05_four_biome_bot_loop_parity().1
}}

#[unsafe(no_mangle)]
pub extern "C" fn game05_ghost_chain_hash() -> u64 {{
    run_game05_four_biome_bot_loop_parity().2
}}

#[unsafe(no_mangle)]
pub extern "C" fn game05_packed_meta() -> u64 {{
    run_game05_four_biome_bot_loop_parity().3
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
        .join("sxs_game05_wasm_parity_probe.wasm");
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
  fmt(inst.exports.game05_state_hash()),
  fmt(inst.exports.game05_bot_chain_hash()),
  fmt(inst.exports.game05_ghost_chain_hash()),
  fmt(inst.exports.game05_packed_meta()),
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
    let expected =
        format!("{state_h:016x},{bot_chain_h:016x},{ghost_chain_h:016x},{packed_meta:016x}");
    assert_eq!(
        expected, out,
        "native ({expected}) and wasm32 ({out}) GAME-05 4-biome bot loop parity diverged"
    );
}
