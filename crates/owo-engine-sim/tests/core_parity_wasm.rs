//! Tier 2 (Integration): Native == exact shipped `.wasm` bit-exact `state_hash` & `chain_hash`
//! parity over the Core Parity Fixture, plus additive golden `.tape` corpus verification.

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_engine_sim::{CORE_PARITY_MAP_HASH, Tape, verify_core_parity_tape, verify_reference_tape};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn tier2_golden_tape_corpus_replays_bit_exact() {
    let golden_dir = repo_root().join("tests").join("golden");
    let mut entries: Vec<PathBuf> = fs::read_dir(&golden_dir)
        .expect("read tests/golden")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("tape"))
        .collect();
    entries.sort();
    assert!(
        !entries.is_empty(),
        "tests/golden must contain at least one .tape fixture"
    );

    for path in entries {
        let raw = fs::read(&path).expect("read golden tape");
        let tape = Tape::decode(&raw).expect("decode golden tape");
        let report = if tape.header().map_hash == CORE_PARITY_MAP_HASH {
            verify_core_parity_tape(&tape).expect("verify core parity golden tape")
        } else {
            verify_reference_tape(&tape).expect("verify reference golden tape")
        };
        assert_eq!(report.ticks_verified, tape.total_ticks());
        assert_eq!(report.final_chain_hash, tape.header().expected_chain_hash);
    }
}

#[test]
fn tier2_native_and_shipped_wasm_core_parity_bit_exact() {
    let root = repo_root();
    let script = root.join("scripts").join("run-wasm-parity.py");
    let tape = root
        .join("tests")
        .join("golden")
        .join("core-parity-v1.tape");
    assert!(script.is_file(), "missing {}", script.display());
    assert!(tape.is_file(), "missing {}", tape.display());

    let out = Command::new("python3")
        .arg(&script)
        .args(["--repo-root"])
        .arg(&root)
        .args(["--runtime", "auto", "--tape"])
        .arg(&tape)
        .output()
        .expect("run scripts/run-wasm-parity.py");

    assert!(
        out.status.success(),
        "run-wasm-parity.py failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"status\": \"pass\""),
        "unexpected parity runner output:\n{stdout}"
    );
}
