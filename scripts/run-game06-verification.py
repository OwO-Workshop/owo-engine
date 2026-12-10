#!/usr/bin/env python3
"""GAME-06 full 4-tier MVP dogfood WASM parity & 1M-tick autonomous SxS soak runner.

Builds a standalone zero-import `wasm32-unknown-unknown` `--release` `.wasm` module from
`games/sxs-sandbox/` that embeds the frozen additive-only 4-biome golden `.tape` corpus
(`tests/golden/sxs/*.tape`), verifies zero WASM imports directly from the binary's section
headers, executes it via `wasmtime` (or `node` in `--runtime auto` / `--runtime node`),
and asserts 100% bit-exact 32-byte parity across native (`aarch64-macos`, `x86_64-linux`)
and `wasm32-unknown-unknown` for:
  1. All 4 frozen biome golden `.tape` replays (`red-rock-canyon`, `desert-dunes`,
     `alpine-mud-forest`, `glacier-ridge`) + aggregate `corpus_hash`.
  2. The 1,000,000-tick autonomous SxS agent fuzzing soak (0 crashes, 0 hash divergences,
     0 fixed-point faults, 0 invariant violations, all 4 biomes visited).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any


BIOME_FILES = (
    ("red-rock-canyon", "red-rock-canyon-v1.tape"),
    ("desert-dunes", "desert-dunes-v1.tape"),
    ("alpine-mud-forest", "alpine-mud-forest-v1.tape"),
    ("glacier-ridge", "glacier-ridge-v1.tape"),
)

REQUIRED_CI_TARGETS = ("aarch64-macos", "x86_64-linux")
DEFAULT_SOAK_TICKS = 1_000_000
DEFAULT_SOAK_SEED = 0x5358_5306_0001_0000


def _die(msg: str, code: int = 1) -> int:
    print(f"run-game06-verification: error: {msg}", file=sys.stderr)
    return code


def _prefer_rustup_env() -> dict[str, str]:
    env = os.environ.copy()
    home = env.get("HOME", "")
    cargo_bin = Path(home) / ".cargo" / "bin" if home else None
    if cargo_bin and (cargo_bin / "cargo").is_file():
        env["PATH"] = f"{cargo_bin}:{env.get('PATH', '')}"
    return env


def _run(cmd: list[str], *, cwd: Path, env: dict[str, str], label: str) -> str:
    proc = subprocess.run(cmd, cwd=str(cwd), env=env, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"{label} failed (rc={proc.returncode}):\n"
            f"cmd: {' '.join(cmd)}\n"
            f"stdout:\n{proc.stdout}\n"
            f"stderr:\n{proc.stderr}"
        )
    return proc.stdout


def _read_leb128_u32(data: bytes, pos: int) -> tuple[int, int]:
    val = 0
    shift = 0
    while True:
        if pos >= len(data) or shift >= 35:
            raise RuntimeError("malformed LEB128 in wasm binary")
        b = data[pos]
        pos += 1
        val |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            return val, pos
        shift += 7


def _assert_zero_wasm_imports(wasm_bytes: bytes) -> None:
    """Parse WASM section headers and fail closed if the module declares any imports."""
    if len(wasm_bytes) < 8 or wasm_bytes[:4] != b"\x00asm" or wasm_bytes[4:8] != b"\x01\x00\x00\x00":
        raise RuntimeError("invalid WebAssembly v1 binary header")
    pos = 8
    while pos < len(wasm_bytes):
        sec_id = wasm_bytes[pos]
        pos += 1
        sec_len, pos = _read_leb128_u32(wasm_bytes, pos)
        sec_end = pos + sec_len
        if sec_end > len(wasm_bytes):
            raise RuntimeError("truncated WebAssembly section")
        if sec_id == 2:
            count, _ = _read_leb128_u32(wasm_bytes, pos)
            if count != 0:
                raise RuntimeError(f"shipped .wasm must have 0 imports, found {count}")
        pos = sec_end


def _hex32_to_i64_words(hex_str: str) -> list[int]:
    raw = bytes.fromhex(hex_str)
    if len(raw) != 32:
        raise RuntimeError(f"expected 32-byte hex hash, got {len(raw)} bytes")
    return [int.from_bytes(raw[i * 8 : (i + 1) * 8], "little", signed=True) for i in range(4)]


def _parse_int_output(out: str, fn_name: str) -> int:
    lines = [line.strip() for line in out.splitlines() if line.strip()]
    if not lines:
        raise RuntimeError(f"wasmtime --invoke {fn_name} produced empty output")
    return int(lines[-1])


def _select_runtime(requested: str, env: dict[str, str]) -> str:
    search_path = env.get("PATH")
    if requested == "wasmtime":
        if shutil.which("wasmtime", path=search_path) is None:
            raise RuntimeError("wasmtime not found in PATH (--runtime wasmtime requires wasmtime)")
        return "wasmtime"
    if requested == "node":
        if shutil.which("node", path=search_path) is None:
            raise RuntimeError("node not found in PATH (--runtime node requires node)")
        return "node"
    if shutil.which("wasmtime", path=search_path) is not None:
        return "wasmtime"
    if shutil.which("node", path=search_path) is not None:
        return "node"
    raise RuntimeError("neither wasmtime nor node found in PATH")


def _build_shipped_wasm(
    repo_root: Path,
    golden_dir: Path,
    build_root: Path,
    env: dict[str, str],
    *,
    offline: bool,
) -> Path:
    probe_dir = build_root / "probe-crate"
    probe_src = probe_dir / "src"
    probe_src.mkdir(parents=True, exist_ok=True)

    sxs_path_lit = json.dumps((repo_root / "games" / "sxs-sandbox").resolve().as_posix())
    tape_lits = [
        json.dumps((golden_dir / filename).resolve().as_posix())
        for _, filename in BIOME_FILES
    ]

    cargo_toml = f"""[package]
name = "owo-game06-parity-wasm"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
sxs-sandbox = {{ path = {sxs_path_lit} }}

[workspace]
"""
    (probe_dir / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")

    # Copy games/sxs-sandbox/Cargo.lock so --offline builds resolve strictly from locked crates.
    lock_src = repo_root / "games" / "sxs-sandbox" / "Cargo.lock"
    if lock_src.is_file():
        shutil.copy2(lock_src, probe_dir / "Cargo.lock")

    lib_rs = f"""use sxs_sandbox::{{
    aggregate_golden_corpus_hash, run_sxs_autonomous_soak, verify_biome_golden_tape_bytes,
}};

const T0: &[u8] = include_bytes!({tape_lits[0]});
const T1: &[u8] = include_bytes!({tape_lits[1]});
const T2: &[u8] = include_bytes!({tape_lits[2]});
const T3: &[u8] = include_bytes!({tape_lits[3]});

fn words_from_hash(bytes: &[u8; 32]) -> [i64; 4] {{
    let mut out = [0i64; 4];
    let mut i = 0;
    while i < 4 {{
        let base = i * 8;
        out[i] = i64::from_le_bytes([
            bytes[base],
            bytes[base + 1],
            bytes[base + 2],
            bytes[base + 3],
            bytes[base + 4],
            bytes[base + 5],
            bytes[base + 6],
            bytes[base + 7],
        ]);
        i += 1;
    }}
    out
}}

/// Single-invocation bit-exact verifier for all 4 frozen biome golden `.tape` baselines.
/// Returns `0` iff all 4 tapes verify and `corpus_hash` matches all 4 expected `i64` words.
#[unsafe(no_mangle)]
pub extern "C" fn game06_verify_golden_corpus(c0: i64, c1: i64, c2: i64, c3: i64) -> i32 {{
    let Ok(r0) = verify_biome_golden_tape_bytes(T0) else {{ return 10; }};
    let Ok(r1) = verify_biome_golden_tape_bytes(T1) else {{ return 11; }};
    let Ok(r2) = verify_biome_golden_tape_bytes(T2) else {{ return 12; }};
    let Ok(r3) = verify_biome_golden_tape_bytes(T3) else {{ return 13; }};
    let corpus = aggregate_golden_corpus_hash(&[r0, r1, r2, r3]);
    let w = words_from_hash(&corpus);
    if w == [c0, c1, c2, c3] {{ 0 }} else {{ 20 }}
}}

/// Single-invocation bit-exact verifier for the 1M-tick autonomous SxS agent fuzzing soak.
/// Returns `0` iff 0 faults, 0 invariant violations, all 4 biomes visited (when ticks >= 10_000),
/// and full 32-byte `state_hash` + `chain_hash` match all 8 expected `i64` words.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn game06_verify_soak(
    ticks: i64,
    seed: i64,
    s0: i64,
    s1: i64,
    s2: i64,
    s3: i64,
    c0: i64,
    c1: i64,
    c2: i64,
    c3: i64,
) -> i32 {{
    let Ok(tick_count) = u64::try_from(ticks) else {{ return 2; }};
    let Ok(report) = run_sxs_autonomous_soak(tick_count, seed.cast_unsigned()) else {{
        return 3;
    }};
    if report.fixed_point_faults != 0 {{
        return 4;
    }}
    if report.invariant_violations != 0 {{
        return 5;
    }}
    if tick_count >= 10_000 && report.visited_biomes_mask != 0b1111 {{
        return 6;
    }}
    let sw = words_from_hash(&report.state_hash);
    if sw != [s0, s1, s2, s3] {{
        return 7;
    }}
    let cw = words_from_hash(&report.chain_hash);
    if cw != [c0, c1, c2, c3] {{
        return 8;
    }}
    0
}}
"""
    (probe_src / "lib.rs").write_text(lib_rs, encoding="utf-8")

    wasm_target = build_root / "wasm-target"
    build_env = env.copy()
    build_env["CARGO_TARGET_DIR"] = str(wasm_target)
    cmd = [
        "cargo",
        "build",
        "--release",
        "--target",
        "wasm32-unknown-unknown",
        "--manifest-path",
        str(probe_dir / "Cargo.toml"),
    ]
    if offline:
        cmd.append("--offline")
    _run(cmd, cwd=repo_root, env=build_env, label="cargo build game06 wasm32")

    wasm_path = (
        wasm_target / "wasm32-unknown-unknown" / "release" / "owo_game06_parity_wasm.wasm"
    )
    if not wasm_path.is_file():
        raise RuntimeError(f"missing built wasm artifact: {wasm_path}")
    _assert_zero_wasm_imports(wasm_path.read_bytes())
    return wasm_path


def _invoke_wasm(
    runtime: str,
    wasm_path: Path,
    fn_name: str,
    int_args: list[int],
    cwd: Path,
    env: dict[str, str],
) -> int:
    if runtime == "wasmtime":
        cmd = ["wasmtime", "run", "--invoke", fn_name, "--", str(wasm_path)] + [
            str(a) for a in int_args
        ]
        out = _run(cmd, cwd=cwd, env=env, label=f"wasmtime --invoke {fn_name}")
        return _parse_int_output(out, fn_name)

    js_args = ", ".join(f"BigInt('{a}')" for a in int_args)
    node_script = (
        "const fs = require('fs');"
        "const bytes = fs.readFileSync(process.argv[1]);"
        f"WebAssembly.instantiate(bytes, {{}}).then(({{ instance }}) => {{"
        f"  const rc = instance.exports.{fn_name}({js_args});"
        "  console.log(rc.toString());"
        "}).catch((err) => { console.error(err); process.exit(1); });"
    )
    out = _run(
        ["node", "-e", node_script, str(wasm_path)],
        cwd=cwd,
        env=env,
        label=f"node {fn_name}",
    )
    return _parse_int_output(out, fn_name)


def _load_json_artifacts(artifacts_dir: Path, prefix: str) -> list[dict[str, Any]]:
    if not artifacts_dir.is_dir():
        raise RuntimeError(f"artifacts directory does not exist: {artifacts_dir}")
    files = sorted(artifacts_dir.glob(f"{prefix}*.json"))
    if not files:
        raise RuntimeError(f"no {prefix}*.json files found in {artifacts_dir}")
    out = []
    seen_targets: set[str] = set()
    for f in files:
        data = json.loads(f.read_text(encoding="utf-8"))
        if data.get("status") != "ok":
            raise RuntimeError(f"artifact {f.name} did not have status=ok")
        target = data.get("target")
        if not isinstance(target, str) or not target:
            raise RuntimeError(f"artifact {f.name} missing target")
        seen_targets.add(target)
        out.append(data)
    missing = [t for t in REQUIRED_CI_TARGETS if t not in seen_targets]
    if missing:
        raise RuntimeError(f"missing required CI target artifact(s) for {prefix}*: {missing}")
    return out


def _run_native_golden(
    repo_root: Path, golden_dir: Path, env: dict[str, str], *, offline: bool
) -> dict[str, Any]:
    cmd = ["cargo", "run", "--locked", "--release"]
    if offline:
        cmd.append("--offline")
    cmd += ["--bin", "sxs_golden", "--", "--verify-dir", str(golden_dir)]
    out = _run(cmd, cwd=repo_root / "games" / "sxs-sandbox", env=env, label="native sxs_golden --verify-dir")
    return json.loads(out)


def _run_native_soak(
    repo_root: Path, ticks: int, seed: int, env: dict[str, str], *, offline: bool
) -> dict[str, Any]:
    cmd = ["cargo", "run", "--locked", "--release"]
    if offline:
        cmd.append("--offline")
    cmd += ["--bin", "sxs_golden", "--", "--soak", "--ticks", str(ticks), "--seed", str(seed)]
    out = _run(cmd, cwd=repo_root / "games" / "sxs-sandbox", env=env, label="native sxs_golden --soak")
    return json.loads(out)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="GAME-06 4-biome golden .tape + 1M-tick autonomous SxS soak WASM parity verifier."
    )
    parser.add_argument("--runtime", choices=("auto", "wasmtime", "node"), default="auto")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--golden-dir", default="tests/golden/sxs")
    parser.add_argument("--soak-ticks", type=int, default=DEFAULT_SOAK_TICKS)
    parser.add_argument("--soak-seed", type=int, default=DEFAULT_SOAK_SEED)
    parser.add_argument("--compare-golden-artifacts", default=None)
    parser.add_argument("--compare-soak-artifacts", default=None)
    parser.add_argument("--out", default=None)
    args = parser.parse_args(argv)

    if args.soak_ticks <= 0:
        return _die("--soak-ticks must be positive", 2)
    if args.soak_seed < 0 or args.soak_seed >= (1 << 64):
        return _die("--soak-seed must be in [0, 2^64)", 2)

    repo_root = Path(__file__).resolve().parent.parent
    golden_dir = Path(args.golden_dir)
    if not golden_dir.is_absolute():
        golden_dir = (repo_root / golden_dir).resolve()
    for _, fname in BIOME_FILES:
        if not (golden_dir / fname).is_file():
            return _die(f"missing frozen biome golden tape: {golden_dir / fname}", 1)

    env = _prefer_rustup_env()
    try:
        runtime = _select_runtime(args.runtime, env)
    except RuntimeError as exc:
        return _die(str(exc), 1)

    base_target = Path(env.get("CARGO_TARGET_DIR", str(repo_root / "games" / "sxs-sandbox" / "target")))
    build_root = base_target / "game06-wasm-parity"
    build_root.mkdir(parents=True, exist_ok=True)

    try:
        wasm_path = _build_shipped_wasm(
            repo_root, golden_dir, build_root, env, offline=args.offline
        )
        wasm_bytes = wasm_path.read_bytes()
        wasm_sha256 = hashlib.sha256(wasm_bytes).hexdigest()

        result: dict[str, Any] = {
            "status": "ok",
            "runtime": runtime,
            "wasm_bytes": len(wasm_bytes),
            "wasm_sha256": wasm_sha256,
            "wasm_imports": 0,
        }

        if args.compare_golden_artifacts:
            golden_arts = _load_json_artifacts(Path(args.compare_golden_artifacts), "game06-golden-")
            ref_golden = golden_arts[0]
            for art in golden_arts:
                if art.get("biomes_verified") != len(BIOME_FILES):
                    raise RuntimeError(
                        f"golden artifact {art['target']} biomes_verified={art.get('biomes_verified')} != {len(BIOME_FILES)}"
                    )
                if art["corpus_hash"] != ref_golden["corpus_hash"]:
                    raise RuntimeError(
                        f"golden corpus_hash diverged between {ref_golden['target']} and {art['target']}"
                    )
            compared_targets = [a["target"] for a in golden_arts]
        else:
            ref_golden = _run_native_golden(repo_root, golden_dir, env, offline=args.offline)
            compared_targets = [ref_golden["target"]]

        t0 = time.monotonic()
        rc = _invoke_wasm(
            runtime,
            wasm_path,
            "game06_verify_golden_corpus",
            _hex32_to_i64_words(ref_golden["corpus_hash"]),
            repo_root,
            env,
        )
        elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)
        if rc != 0:
            raise RuntimeError(f"wasm32 4-biome golden corpus parity FAILED (rc={rc})")

        result["golden_corpus"] = {
            "biomes_verified": ref_golden["biomes_verified"],
            "corpus_hash": ref_golden["corpus_hash"],
            "targets_matched": compared_targets + ["wasm32-unknown-unknown"],
            "wasm_verify_ms": elapsed_ms,
        }

        if args.compare_soak_artifacts:
            soak_arts = _load_json_artifacts(Path(args.compare_soak_artifacts), "game06-soak-")
            ref_soak = soak_arts[0]
            for art in soak_arts:
                if art.get("ticks") != args.soak_ticks or art.get("seed") != args.soak_seed:
                    raise RuntimeError(
                        f"soak artifact {art['target']} ticks/seed mismatch: "
                        f"got ({art.get('ticks')}, {art.get('seed')}), expected ({args.soak_ticks}, {args.soak_seed})"
                    )
                if art.get("fixed_point_faults") != 0 or art.get("invariant_violations") != 0:
                    raise RuntimeError(
                        f"soak artifact {art['target']} reported faults={art.get('fixed_point_faults')} inv={art.get('invariant_violations')}"
                    )
                if args.soak_ticks >= 10_000 and art.get("visited_biomes_mask") != 0b1111:
                    raise RuntimeError(
                        f"soak artifact {art['target']} did not visit all 4 biomes: mask={art.get('visited_biomes_mask')}"
                    )
                if (
                    art["state_hash"] != ref_soak["state_hash"]
                    or art["chain_hash"] != ref_soak["chain_hash"]
                ):
                    raise RuntimeError(
                        f"1M-tick soak hash diverged between {ref_soak['target']} and {art['target']}"
                    )
            soak_targets = [a["target"] for a in soak_arts]
        else:
            ref_soak = _run_native_soak(
                repo_root, args.soak_ticks, args.soak_seed, env, offline=args.offline
            )
            soak_targets = [ref_soak["target"]]

        seed_i64 = args.soak_seed
        if seed_i64 >= (1 << 63):
            seed_i64 -= 1 << 64
        soak_args = (
            [args.soak_ticks, seed_i64]
            + _hex32_to_i64_words(ref_soak["state_hash"])
            + _hex32_to_i64_words(ref_soak["chain_hash"])
        )
        t0 = time.monotonic()
        rc = _invoke_wasm(
            runtime,
            wasm_path,
            "game06_verify_soak",
            soak_args,
            repo_root,
            env,
        )
        elapsed_s = round(time.monotonic() - t0, 3)
        if rc != 0:
            raise RuntimeError(f"wasm32 {args.soak_ticks}-tick autonomous SxS soak parity FAILED (rc={rc})")

        result["autonomous_soak"] = {
            "ticks": ref_soak["ticks"],
            "seed": ref_soak["seed"],
            "visited_biomes_mask": ref_soak["visited_biomes_mask"],
            "biome_transitions": ref_soak["biome_transitions"],
            "checkpoints_crossed": ref_soak["checkpoints_crossed"],
            "laps_completed": ref_soak["laps_completed"],
            "adversarial_perturbations": ref_soak["adversarial_perturbations"],
            "respawns": ref_soak.get("respawns", 0),
            "fixed_point_faults": ref_soak["fixed_point_faults"],
            "invariant_violations": ref_soak["invariant_violations"],
            "state_hash": ref_soak["state_hash"],
            "chain_hash": ref_soak["chain_hash"],
            "targets_matched": soak_targets + ["wasm32-unknown-unknown"],
            "wasm_soak_s": elapsed_s,
        }

        payload = json.dumps(result, indent=2) + "\n"
        if args.out:
            Path(args.out).write_text(payload, encoding="utf-8")
        print(payload, end="")
        return 0
    except RuntimeError as exc:
        return _die(str(exc), 1)


if __name__ == "__main__":
    raise SystemExit(main())
