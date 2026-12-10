//! Tier 3 (Sim, `2–10 s`): Frozen additive-only 4-biome golden `.tape` corpus
//! verified 100% bit-exact across native and `wasm32-unknown-unknown`.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sxs_sandbox::{
    BIOME_COUNT, BiomeId, aggregate_golden_corpus_hash, verify_biome_golden_tape_bytes,
};

const RED_ROCK_TAPE: &[u8] = include_bytes!("../../../tests/golden/sxs/red-rock-canyon-v1.tape");
const DESERT_DUNES_TAPE: &[u8] = include_bytes!("../../../tests/golden/sxs/desert-dunes-v1.tape");
const ALPINE_MUD_TAPE: &[u8] =
    include_bytes!("../../../tests/golden/sxs/alpine-mud-forest-v1.tape");
const GLACIER_RIDGE_TAPE: &[u8] = include_bytes!("../../../tests/golden/sxs/glacier-ridge-v1.tape");

fn first_u64_le(bytes: [u8; 32]) -> u64 {
    let mut buf = [0_u8; 8];
    buf.copy_from_slice(&bytes[0..8]);
    u64::from_le_bytes(buf)
}

fn run_native_four_biome_golden_parity() -> (u64, u64, u64, u64, u64) {
    let r0 = verify_biome_golden_tape_bytes(RED_ROCK_TAPE).expect("red-rock-canyon golden");
    let r1 = verify_biome_golden_tape_bytes(DESERT_DUNES_TAPE).expect("desert-dunes golden");
    let r2 = verify_biome_golden_tape_bytes(ALPINE_MUD_TAPE).expect("alpine-mud-forest golden");
    let r3 = verify_biome_golden_tape_bytes(GLACIER_RIDGE_TAPE).expect("glacier-ridge golden");

    assert_eq!(r0.biome, BiomeId::RedRockCanyon);
    assert_eq!(r1.biome, BiomeId::DesertDunes);
    assert_eq!(r2.biome, BiomeId::AlpineMudForest);
    assert_eq!(r3.biome, BiomeId::GlacierRidge);

    let reports = [r0, r1, r2, r3];
    assert_eq!(reports.len(), BIOME_COUNT);
    let corpus_hash = aggregate_golden_corpus_hash(&reports);

    (
        first_u64_le(corpus_hash),
        first_u64_le(r0.final_chain_hash),
        first_u64_le(r1.final_chain_hash),
        first_u64_le(r2.final_chain_hash),
        first_u64_le(r3.final_chain_hash),
    )
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate_dir().join("target"));
    base.join("game-06-parity").join(name)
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
fn tier3_frozen_four_biome_golden_tapes_native_wasm32_bit_exact_parity() {
    let (corpus_h, h0, h1, h2, h3) = run_native_four_biome_golden_parity();
    assert_ne!(corpus_h, 0);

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
    let golden_dir = repo_root
        .join("tests")
        .join("golden")
        .join("sxs")
        .display()
        .to_string()
        .replace('\\', "/");

    let cargo_toml = format!(
        r#"[package]
name = "sxs-game06-wasm-parity-probe"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
sxs-sandbox = {{ path = "{sxs_path}" }}

[workspace]
"#
    );
    fs::write(probe_root.join("Cargo.toml"), cargo_toml).expect("write probe Cargo.toml");

    let lib_rs = format!(
        r#"use sxs_sandbox::{{aggregate_golden_corpus_hash, verify_biome_golden_tape_bytes}};

const T0: &[u8] = include_bytes!("{golden_dir}/red-rock-canyon-v1.tape");
const T1: &[u8] = include_bytes!("{golden_dir}/desert-dunes-v1.tape");
const T2: &[u8] = include_bytes!("{golden_dir}/alpine-mud-forest-v1.tape");
const T3: &[u8] = include_bytes!("{golden_dir}/glacier-ridge-v1.tape");

fn first_u64_le(bytes: [u8; 32]) -> u64 {{
    let mut buf = [0_u8; 8];
    buf.copy_from_slice(&bytes[0..8]);
    u64::from_le_bytes(buf)
}}

#[unsafe(no_mangle)]
pub extern "C" fn game06_corpus_hash() -> u64 {{
    let r0 = verify_biome_golden_tape_bytes(T0).expect("t0");
    let r1 = verify_biome_golden_tape_bytes(T1).expect("t1");
    let r2 = verify_biome_golden_tape_bytes(T2).expect("t2");
    let r3 = verify_biome_golden_tape_bytes(T3).expect("t3");
    first_u64_le(aggregate_golden_corpus_hash(&[r0, r1, r2, r3]))
}}

#[unsafe(no_mangle)]
pub extern "C" fn game06_biome_chain_hash(idx: u32) -> u64 {{
    let bytes = match idx {{
        0 => T0,
        1 => T1,
        2 => T2,
        3 => T3,
        _ => return 0,
    }};
    first_u64_le(verify_biome_golden_tape_bytes(bytes).expect("verify").final_chain_hash)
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
        .expect("invoke cargo build wasm32");
    assert!(
        build.status.success(),
        "wasm32 probe build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let wasm_path = target_dir
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("sxs_game06_wasm_parity_probe.wasm");
    assert!(
        wasm_path.is_file(),
        "expected wasm artifact at {wasm_path:?}"
    );

    let node_script = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
WebAssembly.instantiate(bytes, {}).then(({ instance }) => {
  const e = instance.exports;
  const vals = [
    BigInt.asUintN(64, e.game06_corpus_hash()).toString(),
    BigInt.asUintN(64, e.game06_biome_chain_hash(0)).toString(),
    BigInt.asUintN(64, e.game06_biome_chain_hash(1)).toString(),
    BigInt.asUintN(64, e.game06_biome_chain_hash(2)).toString(),
    BigInt.asUintN(64, e.game06_biome_chain_hash(3)).toString(),
  ];
  console.log(vals.join(' '));
}).catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

    let run = Command::new("node")
        .args(["-e", node_script])
        .arg(&wasm_path)
        .output()
        .expect("run node WebAssembly host");
    assert!(
        run.status.success(),
        "node wasm execution failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let stdout = String::from_utf8_lossy(&run.stdout);
    let parts: Vec<u64> = stdout
        .split_whitespace()
        .map(|s| s.parse::<u64>().expect("parse wasm u64"))
        .collect();
    assert_eq!(
        parts.len(),
        5,
        "expected 5 u64 hashes from wasm, got {stdout}"
    );
    assert_eq!(parts[0], corpus_h, "corpus_hash diverged native vs wasm32");
    assert_eq!(parts[1], h0, "red-rock-canyon chain_hash diverged");
    assert_eq!(parts[2], h1, "desert-dunes chain_hash diverged");
    assert_eq!(parts[3], h2, "alpine-mud-forest chain_hash diverged");
    assert_eq!(parts[4], h3, "glacier-ridge chain_hash diverged");
}
