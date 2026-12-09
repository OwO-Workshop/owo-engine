//! 4-Tier determinism & workspace guardrail verification for `BOOT-02` (`RULE-030`).
//!
//! Covers:
//! - Tier 1 (Unit): Compile-fail / Clippy negative tests proving `f32`, `f64`, `i128`, `u128`,
//!   `HashMap`, `HashSet`, `SystemTime`, `Instant`, and `rand::thread_rng` fail closed in
//!   `owo-engine-math` and `owo-engine-sim`.
//! - Tier 2 (Integration): Workspace member set (exact 9 engine crates) and `games/*` exclusion.
//! - Tier 3 (Sim): Native host vs. `wasm32-unknown-unknown` feature-resolution parity.
//! - Tier 4 (Agent Fuzzing): Adversarial lint-bypass cases (type aliases, nested modules,
//!   import renames, `#[allow(...)]` overrides, trait associated types, and macro expansions).

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const EXPECTED_CRATES: [&str; 9] = [
    "owo-engine-asset",
    "owo-engine-audio",
    "owo-engine-daemon",
    "owo-engine-editor-ir",
    "owo-engine-math",
    "owo-engine-render",
    "owo-engine-script",
    "owo-engine-sim",
    "owo-engine-web",
];

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/owo-engine-sim must live two levels below workspace root")
        .to_path_buf()
}

fn scratch_root(suite: &str) -> PathBuf {
    // Keep all probe artifacts under CARGO_TARGET_DIR (never /tmp or tracked paths).
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target"));
    base.join("determinism-guardrails").join(suite)
}

fn cargo_bin() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

fn run_clippy_probe(
    crate_dir_name: &str,
    case_name: &str,
    body: &str,
    needs_fake_rand: bool,
) -> Output {
    let root = workspace_root();
    let source_crate = root.join("crates").join(crate_dir_name);
    let source_clippy = source_crate.join("clippy.toml");
    let source_lib = source_crate.join("src").join("lib.rs");

    let clippy_toml = fs::read_to_string(&source_clippy)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", source_clippy.display()));
    let lib_src = fs::read_to_string(&source_lib)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", source_lib.display()));

    // Extract the crate's real `#![forbid(...)]` and `#![deny(...)]` lint header so probes
    // exercise the exact attributes committed in `owo-engine-math` and `owo-engine-sim`.
    let mut header_lines = Vec::new();
    let mut in_attr = false;
    for line in lib_src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("#![forbid(") || trimmed.starts_with("#![deny(") {
            in_attr = true;
        }
        if in_attr {
            header_lines.push(line);
            if trimmed.ends_with(")]") {
                in_attr = false;
            }
        }
    }
    assert!(
        !header_lines.is_empty(),
        "expected #![forbid]/#![deny] header in {}",
        source_lib.display()
    );

    let probe_root = scratch_root("probes").join(format!("{crate_dir_name}-{case_name}"));
    let probe_src = probe_root.join("src");
    fs::create_dir_all(&probe_src).expect("create probe src dir");

    // Local stub `rand` crate lets Clippy resolve the real `rand::thread_rng` path offline.
    let rand_dep = if needs_fake_rand {
        let fake_rand = scratch_root("fake-rand");
        let fake_rand_src = fake_rand.join("src");
        fs::create_dir_all(&fake_rand_src).expect("create fake-rand src dir");
        fs::write(
            fake_rand.join("Cargo.toml"),
            "[package]\nname = \"rand\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        )
        .expect("write fake-rand Cargo.toml");
        fs::write(
            fake_rand_src.join("lib.rs"),
            "pub fn thread_rng() -> u64 { 0 }\npub fn rng() -> u64 { 0 }\n",
        )
        .expect("write fake-rand lib.rs");
        format!("rand = {{ path = {:?} }}\n", fake_rand.to_string_lossy())
    } else {
        String::new()
    };

    let manifest = format!(
        "[package]\nname = \"probe_{case_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{rand_dep}"
    );
    fs::write(probe_root.join("Cargo.toml"), manifest).expect("write probe Cargo.toml");
    fs::write(probe_root.join("clippy.toml"), clippy_toml).expect("write probe clippy.toml");
    fs::write(
        probe_src.join("lib.rs"),
        format!("{}\n\n{body}\n", header_lines.join("\n")),
    )
    .expect("write probe lib.rs");

    let shared_target = scratch_root("probe-target");
    Command::new(cargo_bin())
        .args(["clippy", "--offline", "--", "-D", "warnings"])
        .current_dir(&probe_root)
        .env("CARGO_TARGET_DIR", &shared_target)
        .output()
        .expect("invoke cargo clippy on probe")
}

fn assert_rejected(
    crate_dir_name: &str,
    case_name: &str,
    body: &str,
    needs_fake_rand: bool,
    expected_needle: &str,
) {
    let output = run_clippy_probe(crate_dir_name, case_name, body, needs_fake_rand);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected {crate_dir_name}::{case_name} to fail clippy, but it succeeded.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(expected_needle),
        "expected stderr for {crate_dir_name}::{case_name} to contain `{expected_needle}`.\nstderr:\n{stderr}"
    );
}

#[test]
fn tier1_banned_constructs_fail_closed_in_math_and_sim() {
    let cases: [(&str, &str, bool, &str); 9] = [
        (
            "f32",
            "pub fn bad(x: f32) -> f32 { x }",
            false,
            "disallowed type `f32`",
        ),
        (
            "f64",
            "pub fn bad(x: f64) -> f64 { x }",
            false,
            "disallowed type `f64`",
        ),
        (
            "i128",
            "pub fn bad(x: i128) -> i128 { x }",
            false,
            "disallowed type `i128`",
        ),
        (
            "u128",
            "pub fn bad(x: u128) -> u128 { x }",
            false,
            "disallowed type `u128`",
        ),
        (
            "hashmap",
            "pub fn bad() -> std::collections::HashMap<u32, u32> { std::collections::HashMap::new() }",
            false,
            "disallowed type `std::collections::HashMap`",
        ),
        (
            "hashset",
            "pub fn bad() -> std::collections::HashSet<u32> { std::collections::HashSet::new() }",
            false,
            "disallowed type `std::collections::HashSet`",
        ),
        (
            "system_time",
            "pub fn bad() -> std::time::SystemTime { std::time::SystemTime::now() }",
            false,
            "disallowed",
        ),
        (
            "instant",
            "pub fn bad() -> std::time::Instant { std::time::Instant::now() }",
            false,
            "disallowed",
        ),
        (
            "thread_rng",
            "pub fn bad() -> u64 { rand::thread_rng() }",
            true,
            "disallowed method `rand::thread_rng`",
        ),
    ];

    for crate_name in ["owo-engine-math", "owo-engine-sim"] {
        for (case_name, body, needs_fake_rand, needle) in cases {
            assert_rejected(crate_name, case_name, body, needs_fake_rand, needle);
        }
    }
}

#[test]
fn tier2_workspace_has_exact_nine_crates_and_excludes_games() {
    let root = workspace_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");
    assert!(
        cargo_toml.contains("members = [\"crates/*\"]"),
        "root Cargo.toml must declare members = [\"crates/*\"]"
    );
    assert!(
        cargo_toml.contains("exclude = [\"games/*\"]"),
        "root Cargo.toml must declare exclude = [\"games/*\"]"
    );

    let output = Command::new(cargo_bin())
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(&root)
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);

    let mut found = BTreeSet::new();
    for expected in EXPECTED_CRATES {
        let needle = format!("\"name\":\"{expected}\"");
        if stdout.contains(&needle) {
            found.insert(expected);
        }
    }
    let expected_set: BTreeSet<&str> = EXPECTED_CRATES.into_iter().collect();
    assert_eq!(found, expected_set, "workspace member crates mismatch");

    // Verify a throwaway games/<title>/Cargo.toml is excluded from the root workspace.
    let shadow_root = scratch_root("games-exclude-check");
    let _ = fs::remove_dir_all(&shadow_root);
    fs::create_dir_all(shadow_root.join("crates/owo-engine-stub/src")).expect("create stub crate");
    fs::create_dir_all(shadow_root.join("games/smoke-game/src")).expect("create smoke game");
    fs::write(
        shadow_root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\nexclude = [\"games/*\"]\n",
    )
    .expect("write shadow Cargo.toml");
    fs::write(
        shadow_root.join("crates/owo-engine-stub/Cargo.toml"),
        "[package]\nname = \"owo-engine-stub\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write stub Cargo.toml");
    fs::write(shadow_root.join("crates/owo-engine-stub/src/lib.rs"), "").expect("write stub lib");
    fs::write(
        shadow_root.join("games/smoke-game/Cargo.toml"),
        "[workspace]\n[package]\nname = \"smoke-game\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write game Cargo.toml");
    fs::write(shadow_root.join("games/smoke-game/src/lib.rs"), "").expect("write game lib");

    let shadow_meta = Command::new(cargo_bin())
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(&shadow_root)
        .output()
        .expect("run cargo metadata on shadow workspace");
    assert!(shadow_meta.status.success(), "shadow metadata failed");
    let shadow_stdout = String::from_utf8_lossy(&shadow_meta.stdout);
    assert!(
        shadow_stdout.contains("\"name\":\"owo-engine-stub\"")
            && !shadow_stdout.contains("\"name\":\"smoke-game\""),
        "games/* must be excluded from workspace members"
    );
}

#[test]
fn tier3_native_and_wasm32_have_identical_feature_resolution() {
    let root = workspace_root();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let vv = Command::new(&rustc)
        .arg("-vV")
        .output()
        .expect("run rustc -vV");
    assert!(vv.status.success(), "rustc -vV failed");
    let vv_stdout = String::from_utf8_lossy(&vv.stdout);
    let host_triple = vv_stdout
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .expect("parse host triple from rustc -vV")
        .trim()
        .to_string();

    let native_meta = Command::new(cargo_bin())
        .args([
            "metadata",
            "--format-version",
            "1",
            "--filter-platform",
            &host_triple,
        ])
        .current_dir(&root)
        .output()
        .expect("cargo metadata native");
    assert!(native_meta.status.success(), "native metadata failed");

    let wasm_meta = Command::new(cargo_bin())
        .args([
            "metadata",
            "--format-version",
            "1",
            "--filter-platform",
            "wasm32-unknown-unknown",
        ])
        .current_dir(&root)
        .output()
        .expect("cargo metadata wasm32");
    assert!(wasm_meta.status.success(), "wasm32 metadata failed");

    assert_eq!(
        String::from_utf8_lossy(&native_meta.stdout),
        String::from_utf8_lossy(&wasm_meta.stdout),
        "native and wasm32-unknown-unknown must resolve identical crate graph and features"
    );
}

#[test]
fn tier4_adversarial_lint_bypasses_are_rejected() {
    let adversarial_cases: [(&str, &str, bool, &str); 10] = [
        (
            "alias_f32",
            "type Scalar = f32; pub fn bad(x: Scalar) -> Scalar { x }",
            false,
            "disallowed type `f32`",
        ),
        (
            "alias_i128",
            "type Wide = i128; pub fn bad(x: Wide) -> Wide { x }",
            false,
            "disallowed type `i128`",
        ),
        (
            "alias_hashmap",
            "type FastMap<K, V> = std::collections::HashMap<K, V>; pub fn bad() -> FastMap<u32, u32> { FastMap::new() }",
            false,
            "disallowed type `std::collections::HashMap`",
        ),
        (
            "nested_mod_f64",
            "pub mod outer { pub mod inner { pub fn bad(x: f64) -> f64 { x } } }",
            false,
            "disallowed type `f64`",
        ),
        (
            "import_rename_hashset",
            "use std::collections::HashSet as Set; pub fn bad() -> Set<u32> { Set::new() }",
            false,
            "disallowed type `std::collections::HashSet`",
        ),
        (
            "macro_expanded_float_arith",
            "macro_rules! sneaky { () => { pub fn bad() -> bool { (1.0 + 2.0) > 0.0 } }; } sneaky!();",
            false,
            "floating-point arithmetic detected",
        ),
        (
            "macro_expanded_u128_and_map",
            "macro_rules! sneaky { () => { pub fn bad(x: u128) -> std::collections::HashMap<u128, u128> { let mut m = std::collections::HashMap::new(); m.insert(x, x); m } }; } sneaky!();",
            false,
            "disallowed type",
        ),
        (
            "macro_expanded_thread_rng",
            "macro_rules! sneaky { () => { pub fn bad() -> u64 { rand::thread_rng() } }; } sneaky!();",
            true,
            "disallowed method `rand::thread_rng`",
        ),
        (
            "allow_override_forbid",
            "#[allow(clippy::disallowed_types)] pub fn bad(x: f32) -> f32 { x }",
            false,
            "overruled by previous forbid",
        ),
        (
            "trait_assoc_type_u128",
            "pub trait Hidden { type T; } pub struct S; impl Hidden for S { type T = u128; }",
            false,
            "disallowed type `u128`",
        ),
    ];

    for (case_name, body, needs_fake_rand, needle) in adversarial_cases {
        assert_rejected("owo-engine-sim", case_name, body, needs_fake_rand, needle);
    }
}
