#!/usr/bin/env python3
"""CORE-06 CI parity runner: native == exact shipped wasm32-unknown-unknown .wasm artifact.

Builds a standalone zero-import `wasm32-unknown-unknown` `--release` `.wasm` module that
embeds the golden Core Parity `.tape`, verifies zero WASM imports directly from the binary's
section headers, executes it via `wasmtime` (or `node` fallback in `--runtime auto` mode
when `wasmtime` is not installed locally), and asserts bit-exact `state_hash` and
`chain_hash` parity with native execution and any uploaded CI target artifacts
(`aarch64-macos`, `x86_64-linux`).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any


def _die(msg: str, code: int = 1) -> int:
    print(f"run-wasm-parity: error: {msg}", file=sys.stderr)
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
        if sec_id == 2:  # Import section
            count, _ = _read_leb128_u32(wasm_bytes, pos)
            if count != 0:
                raise RuntimeError(f"shipped .wasm must have 0 imports, found {count}")
        pos = sec_end


def _words_to_hex32(words: list[int]) -> str:
    if len(words) != 4:
        raise RuntimeError(f"expected 4 u64 words, got {len(words)}")
    raw = b"".join((w & 0xFFFFFFFFFFFFFFFF).to_bytes(8, "little") for w in words)
    return raw.hex()


def _parse_i64_output(out: str, fn_name: str) -> int:
    lines = [line.strip() for line in out.splitlines() if line.strip()]
    if not lines:
        raise RuntimeError(f"wasmtime --invoke {fn_name} produced empty output")
    return int(lines[-1])


def _build_shipped_wasm(
    repo_root: Path,
    tape_path: Path,
    build_root: Path,
    env: dict[str, str],
    *,
    offline: bool,
) -> Path:
    probe_dir = build_root / "probe-crate"
    probe_src = probe_dir / "src"
    probe_src.mkdir(parents=True, exist_ok=True)

    sim_path_lit = json.dumps((repo_root / "crates" / "owo-engine-sim").resolve().as_posix())
    tape_abs_lit = json.dumps(tape_path.resolve().as_posix())

    cargo_toml = f"""[package]
name = "owo-core-parity-wasm"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
owo-engine-sim = {{ path = {sim_path_lit} }}

[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
panic = "abort"
strip = true

[workspace]
"""
    (probe_dir / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")

    lib_rs = f"""use owo_engine_sim::{{Tape, verify_core_parity_tape}};

const GOLDEN_TAPE: &[u8] = include_bytes!({tape_abs_lit});

fn run_report() -> Option<(u64, [u8; 32], [u8; 32])> {{
    let tape = Tape::decode(GOLDEN_TAPE).ok()?;
    let report = verify_core_parity_tape(&tape).ok()?;
    Some((report.ticks_verified, report.final_state_hash, report.final_chain_hash))
}}

fn hash_word(bytes: &[u8; 32], idx: i32) -> i64 {{
    let Ok(slot) = usize::try_from(idx) else {{
        return 0;
    }};
    if slot >= 4 {{
        return 0;
    }}
    let base = slot * 8;
    let val = u64::from_le_bytes([
        bytes[base],
        bytes[base + 1],
        bytes[base + 2],
        bytes[base + 3],
        bytes[base + 4],
        bytes[base + 5],
        bytes[base + 6],
        bytes[base + 7],
    ]);
    i64::from_le_bytes(val.to_le_bytes())
}}

#[unsafe(no_mangle)]
pub extern "C" fn core_parity_verify() -> i32 {{
    if run_report().is_some() {{ 0 }} else {{ 1 }}
}}

#[unsafe(no_mangle)]
pub extern "C" fn core_parity_ticks() -> i64 {{
    match run_report() {{
        Some((ticks, _, _)) => i64::try_from(ticks).unwrap_or(-1),
        None => -1,
    }}
}}

#[unsafe(no_mangle)]
pub extern "C" fn core_parity_state_hash_word(idx: i32) -> i64 {{
    match run_report() {{
        Some((_, state_hash, _)) => hash_word(&state_hash, idx),
        None => 0,
    }}
}}

#[unsafe(no_mangle)]
pub extern "C" fn core_parity_chain_hash_word(idx: i32) -> i64 {{
    match run_report() {{
        Some((_, _, chain_hash)) => hash_word(&chain_hash, idx),
        None => 0,
    }}
}}
"""
    (probe_src / "lib.rs").write_text(lib_rs, encoding="utf-8")

    root_lock = repo_root / "Cargo.lock"
    if root_lock.is_file():
        shutil.copy2(root_lock, probe_dir / "Cargo.lock")

    wasm_target_dir = build_root / "wasm-target"
    build_env = env.copy()
    build_env["CARGO_TARGET_DIR"] = str(wasm_target_dir)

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

    _run(cmd, cwd=repo_root, env=build_env, label="cargo build wasm32 shipped parity module")

    wasm_path = wasm_target_dir / "wasm32-unknown-unknown" / "release" / "owo_core_parity_wasm.wasm"
    if not wasm_path.is_file():
        raise RuntimeError(f"expected shipped wasm artifact missing: {wasm_path}")
    return wasm_path


def _execute_in_wasmtime(wasm_path: Path, repo_root: Path, env: dict[str, str]) -> dict[str, Any]:
    rc_out = _run(
        ["wasmtime", "run", "--invoke", "core_parity_verify", str(wasm_path)],
        cwd=repo_root,
        env=env,
        label="wasmtime core_parity_verify",
    )
    status = _parse_i64_output(rc_out, "core_parity_verify")
    if status != 0:
        raise RuntimeError(f"wasmtime core_parity_verify returned non-zero status: {status}")

    ticks = _parse_i64_output(
        _run(
            ["wasmtime", "run", "--invoke", "core_parity_ticks", str(wasm_path)],
            cwd=repo_root,
            env=env,
            label="wasmtime core_parity_ticks",
        ),
        "core_parity_ticks",
    )
    state_words = [
        _parse_i64_output(
            _run(
                ["wasmtime", "run", "--invoke", "core_parity_state_hash_word", str(wasm_path), str(i)],
                cwd=repo_root,
                env=env,
                label=f"wasmtime core_parity_state_hash_word({i})",
            ),
            "core_parity_state_hash_word",
        )
        for i in range(4)
    ]
    chain_words = [
        _parse_i64_output(
            _run(
                ["wasmtime", "run", "--invoke", "core_parity_chain_hash_word", str(wasm_path), str(i)],
                cwd=repo_root,
                env=env,
                label=f"wasmtime core_parity_chain_hash_word({i})",
            ),
            "core_parity_chain_hash_word",
        )
        for i in range(4)
    ]
    return {
        "ticks_verified": ticks,
        "state_hash": _words_to_hex32(state_words),
        "chain_hash": _words_to_hex32(chain_words),
    }


def _execute_in_node(wasm_path: Path, repo_root: Path, env: dict[str, str]) -> dict[str, Any]:
    js = """
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
const mod = new WebAssembly.Module(bytes);
const inst = new WebAssembly.Instance(mod, {});
const ex = inst.exports;
const rc = ex.core_parity_verify();
if (rc !== 0) {
  console.error('core_parity_verify failed with rc=' + rc);
  process.exit(1);
}
const ticks = Number(ex.core_parity_ticks());
const readHex = (fn) => {
  const buf = Buffer.alloc(32);
  for (let i = 0; i < 4; i++) {
    buf.writeBigUInt64LE(BigInt.asUintN(64, fn(i)), i * 8);
  }
  return buf.toString('hex');
};
console.log(JSON.stringify({
  ticks_verified: ticks,
  state_hash: readHex(ex.core_parity_state_hash_word),
  chain_hash: readHex(ex.core_parity_chain_hash_word),
}));
"""
    out = _run(["node", "-e", js, str(wasm_path)], cwd=repo_root, env=env, label="node wasm parity")
    return json.loads(out)


def _run_native(repo_root: Path, tape_path: Path, env: dict[str, str]) -> dict[str, Any]:
    out = _run(
        [
            "cargo",
            "run",
            "--locked",
            "--release",
            "-p",
            "owo-engine-sim",
            "--bin",
            "core_parity",
            "--",
            "--tape",
            str(tape_path),
        ],
        cwd=repo_root,
        env=env,
        label="native core_parity",
    )
    return json.loads(out)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run CORE-06 bit-exact parity across native targets and exact shipped .wasm."
    )
    parser.add_argument(
        "--tape",
        default="tests/golden/core-parity-v1.tape",
        help="Path to golden Core Parity .tape file",
    )
    parser.add_argument(
        "--runtime",
        choices=("auto", "wasmtime", "node"),
        default="auto",
        help="WASM runtime to execute shipped .wasm (CI uses --runtime wasmtime)",
    )
    parser.add_argument(
        "--compare-artifacts",
        default=None,
        help="Directory containing parity-aarch64-macos.json and parity-x86_64-linux.json",
    )
    parser.add_argument(
        "--offline",
        action="store_true",
        help="Pass --offline to cargo build when building the shipped .wasm artifact",
    )
    parser.add_argument(
        "--repo-root",
        default=".",
        help="Repository root directory (default: .)",
    )
    args = parser.parse_args(argv)

    repo_root = Path(args.repo_root).resolve()
    tape_path = (repo_root / args.tape).resolve() if not Path(args.tape).is_absolute() else Path(args.tape).resolve()
    if not tape_path.is_file():
        return _die(f"golden tape file not found: {tape_path}", 2)

    env = _prefer_rustup_env()
    runtime = args.runtime
    if runtime == "auto":
        if shutil.which("wasmtime", path=env.get("PATH")):
            runtime = "wasmtime"
        elif shutil.which("node", path=env.get("PATH")):
            runtime = "node"
        else:
            return _die("neither wasmtime nor node found in PATH", 2)
    else:
        if not shutil.which(runtime, path=env.get("PATH")):
            return _die(f"requested runtime {runtime!r} not found in PATH", 2)

    target_base = Path(env.get("CARGO_TARGET_DIR") or (repo_root / "target")).resolve()
    build_root = target_base / "core-06-wasm-parity"
    build_root.mkdir(parents=True, exist_ok=True)

    try:
        wasm_path = _build_shipped_wasm(repo_root, tape_path, build_root, env, offline=args.offline)
        wasm_raw = wasm_path.read_bytes()
        _assert_zero_wasm_imports(wasm_raw)
        wasm_sha256 = hashlib.sha256(wasm_raw).hexdigest()
        wasm_bytes = len(wasm_raw)

        if runtime == "wasmtime":
            wasm_res = _execute_in_wasmtime(wasm_path, repo_root, env)
        else:
            wasm_res = _execute_in_node(wasm_path, repo_root, env)
    except Exception as exc:
        return _die(str(exc), 1)

    comparisons: dict[str, dict[str, Any]] = {}
    if args.compare_artifacts:
        art_dir = Path(args.compare_artifacts).resolve()
        for name in ("aarch64-macos", "x86_64-linux"):
            art_path = art_dir / f"parity-{name}.json"
            if not art_path.is_file():
                return _die(f"missing parity artifact for {name}: {art_path}", 1)
            data = json.loads(art_path.read_text(encoding="utf-8"))
            comparisons[name] = {
                "ticks_verified": data.get("ticks_verified"),
                "state_hash": data.get("state_hash"),
                "chain_hash": data.get("chain_hash"),
                "tape_blake3": data.get("tape_blake3"),
            }
        ref_name = "aarch64-macos"
        tape_blake3 = comparisons[ref_name]["tape_blake3"]
    else:
        try:
            native_res = _run_native(repo_root, tape_path, env)
        except Exception as exc:
            return _die(str(exc), 1)
        ref_name = "native"
        tape_blake3 = native_res["tape_blake3"]
        comparisons["native"] = {
            "ticks_verified": native_res["ticks_verified"],
            "state_hash": native_res["state_hash"],
            "chain_hash": native_res["chain_hash"],
            "tape_blake3": tape_blake3,
        }

    comparisons[f"wasm32-{runtime}"] = {
        "ticks_verified": wasm_res["ticks_verified"],
        "state_hash": wasm_res["state_hash"],
        "chain_hash": wasm_res["chain_hash"],
        "tape_blake3": tape_blake3,
    }

    ref = comparisons[ref_name]
    for key in ("ticks_verified", "state_hash", "chain_hash", "tape_blake3"):
        for name, data in comparisons.items():
            if data.get(key) != ref.get(key):
                return _die(
                    f"BIT-EXACT PARITY MISMATCH on {key}: {ref_name}={ref.get(key)!r} != {name}={data.get(key)!r}",
                    1,
                )

    summary = {
        "status": "pass",
        "runtime": runtime,
        "targets_verified": list(comparisons.keys()),
        "ticks_verified": ref["ticks_verified"],
        "tape_blake3": ref["tape_blake3"],
        "state_hash": ref["state_hash"],
        "chain_hash": ref["chain_hash"],
        "wasm_bytes": wasm_bytes,
        "wasm_sha256": wasm_sha256,
        "wasm_imports": 0,
    }
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
