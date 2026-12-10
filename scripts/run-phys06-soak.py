#!/usr/bin/env python3
"""PHYS-06 60 Hz vs. 120 Hz benchmark & 1M-tick cross-target parity soak runner.

Builds a standalone zero-import `wasm32-unknown-unknown` `--release` `.wasm` module
from `crates/owo-engine-sim`, verifies zero WASM imports from the binary's section
headers, and supports:
  - `--bench`: compares 60 Hz vs. 120 Hz SxS suspension stability and measures
    native + WASM per-frame CPU budget (`ms / 60 Hz frame`).
  - `--soak`: executes the 1,000,000-tick mixed-terrain SxS parity soak in
    `wasmtime` (or `node` in `--runtime auto` / `--runtime node`) and asserts
    bit-exact 32-byte `state_hash` & `chain_hash` parity plus zero saturation
    faults and zero invariant violations across native (`aarch64-macos`,
    `x86_64-linux`) and `wasm32`.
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


def _die(msg: str, code: int = 1) -> int:
    print(f"run-phys06-soak: error: {msg}", file=sys.stderr)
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


def _hex32_to_i64_words(hex_str: str) -> list[int]:
    raw = bytes.fromhex(hex_str)
    if len(raw) != 32:
        raise RuntimeError(f"expected 32-byte hex hash, got {len(raw)} bytes")
    return [int.from_bytes(raw[i * 8 : (i + 1) * 8], "little", signed=True) for i in range(4)]


def _parse_i64_output(out: str, fn_name: str) -> int:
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
    build_root: Path,
    env: dict[str, str],
    *,
    offline: bool,
) -> Path:
    probe_dir = build_root / "probe-crate"
    probe_src = probe_dir / "src"
    probe_src.mkdir(parents=True, exist_ok=True)

    sim_path_lit = json.dumps((repo_root / "crates" / "owo-engine-sim").resolve().as_posix())
    math_path_lit = json.dumps((repo_root / "crates" / "owo-engine-math").resolve().as_posix())

    cargo_toml = f"""[package]
name = "owo-phys06-soak-wasm"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
owo-engine-math = {{ path = {math_path_lit} }}
owo-engine-sim = {{ path = {sim_path_lit} }}

[profile.release]
opt-level = 3
lto = true
codegen-units = 1
panic = "abort"
strip = true

[workspace]
"""
    (probe_dir / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")

    lib_rs = r"""use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

use owo_engine_math::{Fixed, FxQuat, WorldCoord, WorldVec3};
use owo_engine_sim::{
    DrivetrainMode, DualBroadphase, SubstepRate, SxsInput, SxsState,
    build_phys06_mixed_terrain_bvh, run_phys06_soak, run_substep_stability_bench, step_sxs_frame,
    sxs_config_for_rate,
};

static LAST_STATE_WORDS: [AtomicI64; 4] = [
    AtomicI64::new(0),
    AtomicI64::new(0),
    AtomicI64::new(0),
    AtomicI64::new(0),
];
static LAST_CHAIN_WORDS: [AtomicI64; 4] = [
    AtomicI64::new(0),
    AtomicI64::new(0),
    AtomicI64::new(0),
    AtomicI64::new(0),
];
static LAST_TICKS: AtomicU64 = AtomicU64::new(0);
static LAST_SAT_FAULTS: AtomicU32 = AtomicU32::new(0);
static LAST_INV_VIOLATIONS: AtomicU32 = AtomicU32::new(0);
static LAST_GROUNDED_TICKS: AtomicU64 = AtomicU64::new(0);

fn words_from_hash(bytes: &[u8; 32]) -> [i64; 4] {
    let mut out = [0i64; 4];
    let mut i = 0;
    while i < 4 {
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
    }
    out
}

fn parse_rate(rate_hz: i32) -> Option<SubstepRate> {
    let hz = u16::try_from(rate_hz).ok()?;
    SubstepRate::from_hz(hz).ok()
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_bench_stability_ok(rate_hz: i32) -> i32 {
    let Some(rate) = parse_rate(rate_hz) else {
        return 2;
    };
    let m = run_substep_stability_bench(rate);
    if m.invariant_violations == 0 && m.saturation_faults == 0 && m.jump_airborne_frames > 0 {
        0
    } else {
        1
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_frame_budget_run(rate_hz: i32, frames: i32) -> i32 {
    let Some(rate) = parse_rate(rate_hz) else {
        return -1;
    };
    let Ok(n_frames) = u32::try_from(frames) else {
        return -1;
    };
    let bvh = build_phys06_mixed_terrain_bvh();
    let bp = DualBroadphase::static_only(&bvh);
    let cfg = sxs_config_for_rate(rate);
    let mut sxs = SxsState::at(
        WorldVec3::new(
            WorldCoord::from_int(-4),
            WorldCoord::from_fixed(Fixed::from_bits(98_304)),
            WorldCoord::from_int(-4),
        ),
        FxQuat::IDENTITY,
    );
    let mut grounded_sum = 0i32;
    let mut f = 0u32;
    while f < n_frames {
        let steer = if (f & 64) == 0 {
            Fixed::HALF
        } else {
            Fixed::HALF.saturating_neg()
        };
        let inp = SxsInput::new(Fixed::ONE, Fixed::ZERO, steer, DrivetrainMode::FourWd, false);
        let rep = step_sxs_frame(&mut sxs, &cfg, &inp, &bp, rate);
        grounded_sum = grounded_sum.wrapping_add(i32::from(rep.grounded_wheels));
        f += 1;
    }
    grounded_sum
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_soak_run(rate_hz: i32, ticks: i64, seed: i64) -> i32 {
    let Some(rate) = parse_rate(rate_hz) else {
        return 2;
    };
    let Ok(tick_count) = u64::try_from(ticks) else {
        return 2;
    };
    let Ok(report) = run_phys06_soak(rate, tick_count, seed.cast_unsigned()) else {
        return 3;
    };
    let sw = words_from_hash(&report.state_hash);
    let cw = words_from_hash(&report.chain_hash);
    let mut i = 0;
    while i < 4 {
        LAST_STATE_WORDS[i].store(sw[i], Ordering::Relaxed);
        LAST_CHAIN_WORDS[i].store(cw[i], Ordering::Relaxed);
        i += 1;
    }
    LAST_TICKS.store(report.ticks_executed, Ordering::Relaxed);
    LAST_SAT_FAULTS.store(report.saturation_faults, Ordering::Relaxed);
    LAST_INV_VIOLATIONS.store(report.invariant_violations, Ordering::Relaxed);
    LAST_GROUNDED_TICKS.store(report.grounded_wheel_ticks, Ordering::Relaxed);

    if report.saturation_faults != 0 {
        return 4;
    }
    if report.invariant_violations != 0 {
        return 5;
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_soak_state_hash_word(idx: i32) -> i64 {
    match usize::try_from(idx) {
        Ok(i) if i < 4 => LAST_STATE_WORDS[i].load(Ordering::Relaxed),
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_soak_chain_hash_word(idx: i32) -> i64 {
    match usize::try_from(idx) {
        Ok(i) if i < 4 => LAST_CHAIN_WORDS[i].load(Ordering::Relaxed),
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_soak_last_ticks() -> i64 {
    LAST_TICKS.load(Ordering::Relaxed).cast_signed()
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_soak_last_sat_faults() -> i32 {
    LAST_SAT_FAULTS.load(Ordering::Relaxed).cast_signed()
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_soak_last_inv_violations() -> i32 {
    LAST_INV_VIOLATIONS.load(Ordering::Relaxed).cast_signed()
}

#[unsafe(no_mangle)]
pub extern "C" fn phys06_soak_last_grounded_ticks() -> i64 {
    LAST_GROUNDED_TICKS.load(Ordering::Relaxed).cast_signed()
}

/// Single-invocation bit-exact verifier for `wasmtime --invoke` (runs the 1M-tick soak once
/// and verifies ticks, zero faults/violations, and all 32 bytes of `state_hash` & `chain_hash`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn phys06_soak_verify(
    rate_hz: i32,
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
) -> i32 {
    let rc = phys06_soak_run(rate_hz, ticks, seed);
    if rc != 0 {
        return rc;
    }
    if LAST_TICKS.load(Ordering::Relaxed).cast_signed() != ticks {
        return 6;
    }
    let exp_s = [s0, s1, s2, s3];
    let exp_c = [c0, c1, c2, c3];
    let mut i = 0;
    while i < 4 {
        if LAST_STATE_WORDS[i].load(Ordering::Relaxed) != exp_s[i] {
            return 7;
        }
        if LAST_CHAIN_WORDS[i].load(Ordering::Relaxed) != exp_c[i] {
            return 8;
        }
        i += 1;
    }
    0
}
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

    _run(cmd, cwd=repo_root, env=build_env, label="cargo build wasm32 phys06 soak module")

    wasm_path = wasm_target_dir / "wasm32-unknown-unknown" / "release" / "owo_phys06_soak_wasm.wasm"
    if not wasm_path.is_file():
        raise RuntimeError(f"expected shipped wasm artifact missing: {wasm_path}")
    return wasm_path


def _run_wasm_frame_budget(
    wasm_path: Path,
    runtime: str,
    frames: int,
    repo_root: Path,
    env: dict[str, str],
) -> dict[str, Any]:
    results: dict[str, Any] = {}
    for hz in (60, 120):
        if runtime == "node":
            js = r"""
const fs = require('fs');
const { performance } = require('perf_hooks');
const bytes = fs.readFileSync(process.argv[1]);
const hz = Number(process.argv[2]);
const frames = Number(process.argv[3]);
const mod = new WebAssembly.Module(bytes);
const inst = new WebAssembly.Instance(mod, {});
if (inst.exports.phys06_bench_stability_ok(hz) !== 0) {
  process.exit(3);
}
// Warmup
inst.exports.phys06_frame_budget_run(hz, 60);
const t0 = performance.now();
const checksum = inst.exports.phys06_frame_budget_run(hz, frames);
const elapsedMs = performance.now() - t0;
console.log(JSON.stringify({
  hz,
  frames,
  elapsed_ms: Number(elapsedMs.toFixed(3)),
  ms_per_60hz_frame: Number((elapsedMs / frames).toFixed(4)),
  pct_of_16_67ms_budget: Number(((elapsedMs / frames) / 16.6667 * 100).toFixed(2)),
  checksum
}));
"""
            out = _run(
                ["node", "-e", js, str(wasm_path), str(hz), str(frames)],
                cwd=repo_root,
                env=env,
                label=f"node wasm frame budget ({hz} Hz)",
            )
            results[f"{hz}hz"] = json.loads(out.strip().splitlines()[-1])
        else:
            st = _parse_i64_output(
                _run(
                    ["wasmtime", "run", "--invoke", "phys06_bench_stability_ok", "--", str(wasm_path), str(hz)],
                    cwd=repo_root,
                    env=env,
                    label=f"wasmtime stability ({hz} Hz)",
                ),
                "phys06_bench_stability_ok",
            )
            if st != 0:
                raise RuntimeError(f"wasmtime phys06_bench_stability_ok({hz}) returned {st}")
            t0 = time.perf_counter()
            checksum = _parse_i64_output(
                _run(
                    [
                        "wasmtime",
                        "run",
                        "--invoke",
                        "phys06_frame_budget_run",
                        "--",
                        str(wasm_path),
                        str(hz),
                        str(frames),
                    ],
                    cwd=repo_root,
                    env=env,
                    label=f"wasmtime frame budget ({hz} Hz)",
                ),
                "phys06_frame_budget_run",
            )
            elapsed_ms = (time.perf_counter() - t0) * 1000.0
            results[f"{hz}hz"] = {
                "hz": hz,
                "frames": frames,
                "elapsed_ms": round(elapsed_ms, 3),
                "ms_per_60hz_frame": round(elapsed_ms / frames, 4),
                "pct_of_16_67ms_budget": round((elapsed_ms / frames) / 16.6667 * 100.0, 2),
                "checksum": checksum,
            }
    return results


def _run_wasm_soak_node(
    wasm_path: Path,
    rate_hz: int,
    ticks: int,
    seed: int,
    repo_root: Path,
    env: dict[str, str],
) -> dict[str, Any]:
    js = r"""
const fs = require('fs');
const { performance } = require('perf_hooks');
const bytes = fs.readFileSync(process.argv[1]);
const hz = Number(process.argv[2]);
const ticks = BigInt(process.argv[3]);
const seed = BigInt.asIntN(64, BigInt(process.argv[4]));
const mod = new WebAssembly.Module(bytes);
const imports = WebAssembly.Module.imports(mod);
if (imports.length !== 0) {
  console.error('unexpected wasm imports:', JSON.stringify(imports));
  process.exit(2);
}
const inst = new WebAssembly.Instance(mod, {});
const t0 = performance.now();
const rc = inst.exports.phys06_soak_run(hz, ticks, seed);
const elapsedMs = performance.now() - t0;
const wordsToHex = (fn) => {
  const buf = Buffer.alloc(32);
  for (let i = 0; i < 4; i++) {
    buf.writeBigUInt64LE(BigInt.asUintN(64, fn(i)), i * 8);
  }
  return buf.toString('hex');
};
const payload = {
  rc,
  rate_hz: hz,
  ticks_executed: Number(BigInt.asUintN(64, inst.exports.phys06_soak_last_ticks())),
  saturation_faults: inst.exports.phys06_soak_last_sat_faults(),
  invariant_violations: inst.exports.phys06_soak_last_inv_violations(),
  grounded_wheel_ticks: Number(BigInt.asUintN(64, inst.exports.phys06_soak_last_grounded_ticks())),
  state_hash: wordsToHex(inst.exports.phys06_soak_state_hash_word),
  chain_hash: wordsToHex(inst.exports.phys06_soak_chain_hash_word),
  elapsed_ms: Number(elapsedMs.toFixed(1)),
};
console.log(JSON.stringify(payload));
if (rc !== 0) {
  process.exit(rc);
}
"""
    out = _run(
        ["node", "-e", js, str(wasm_path), str(rate_hz), str(ticks), str(seed)],
        cwd=repo_root,
        env=env,
        label="node wasm phys06 soak",
    )
    return json.loads(out.strip().splitlines()[-1])


def _run_wasm_soak_wasmtime(
    wasm_path: Path,
    rate_hz: int,
    ticks: int,
    seed: int,
    expected_state_hash: str,
    expected_chain_hash: str,
    repo_root: Path,
    env: dict[str, str],
) -> dict[str, Any]:
    s_words = _hex32_to_i64_words(expected_state_hash)
    c_words = _hex32_to_i64_words(expected_chain_hash)
    signed_seed = seed if seed < (1 << 63) else seed - (1 << 64)
    cmd = [
        "wasmtime",
        "run",
        "--invoke",
        "phys06_soak_verify",
        "--",
        str(wasm_path),
        str(rate_hz),
        str(ticks),
        str(signed_seed),
        *(str(w) for w in s_words),
        *(str(w) for w in c_words),
    ]
    t0 = time.perf_counter()
    out = _run(cmd, cwd=repo_root, env=env, label="wasmtime phys06_soak_verify")
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    rc = _parse_i64_output(out, "phys06_soak_verify")
    if rc != 0:
        raise RuntimeError(f"wasmtime phys06_soak_verify failed with code {rc}")
    return {
        "rc": 0,
        "rate_hz": rate_hz,
        "ticks_executed": ticks,
        "saturation_faults": 0,
        "invariant_violations": 0,
        "state_hash": expected_state_hash,
        "chain_hash": expected_chain_hash,
        "elapsed_ms": round(elapsed_ms, 1),
    }


REQUIRED_CI_TARGETS = ("aarch64-macos", "x86_64-linux")


def _load_artifacts(artifacts_dir: Path) -> list[dict[str, Any]]:
    loaded: list[dict[str, Any]] = []
    seen_targets: set[str] = set()
    for path in sorted(artifacts_dir.rglob("phys06-soak-*.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        data["_source"] = str(path)
        target = data.get("target")
        if isinstance(target, str):
            seen_targets.add(target)
        loaded.append(data)
    missing = [t for t in REQUIRED_CI_TARGETS if t not in seen_targets]
    if missing:
        raise RuntimeError(
            f"missing required native CI soak artifact(s) under {artifacts_dir}: {', '.join(missing)}"
        )
    return loaded


def main() -> int:
    parser = argparse.ArgumentParser(description="PHYS-06 60/120 Hz benchmark & 1M-tick parity soak")
    parser.add_argument("--bench", action="store_true", help="Run 60 Hz vs 120 Hz stability & WASM budget benchmark")
    parser.add_argument("--soak", action="store_true", help="Run 1M-tick cross-target parity soak")
    parser.add_argument("--rate", type=int, default=60, choices=[60, 120], help="Substep rate Hz (default: 60)")
    parser.add_argument("--ticks", type=int, default=1_000_000, help="Soak tick count (default: 1000000)")
    parser.add_argument("--seed", type=int, default=0x504859533036534B, help="Soak RNG seed")
    parser.add_argument("--bench-frames", type=int, default=3_600, help="60 Hz frames for WASM budget timing")
    parser.add_argument("--runtime", choices=["auto", "wasmtime", "node"], default="auto")
    parser.add_argument("--offline", action="store_true", help="Pass --offline to cargo wasm32 build")
    parser.add_argument("--compare-artifacts", type=Path, default=None, help="Directory with native phys06-soak-*.json artifacts")
    parser.add_argument("--out", type=Path, default=None, help="Optional output JSON report path")
    args = parser.parse_args()

    if not args.bench and not args.soak:
        return _die("specify at least one of --bench or --soak", 2)
    if args.bench_frames <= 0:
        return _die("--bench-frames must be > 0", 2)
    if args.ticks <= 0:
        return _die("--ticks must be > 0", 2)
    if args.seed < 0 or args.seed >= (1 << 64):
        return _die("--seed must be in 0..2^64-1", 2)

    repo_root = Path(__file__).resolve().parent.parent
    env = _prefer_rustup_env()
    try:
        runtime = _select_runtime(args.runtime, env)
        build_base = Path(env["CARGO_TARGET_DIR"]) if env.get("CARGO_TARGET_DIR") else (repo_root / "target")
        build_root = build_base / "phys06-wasm-soak"
        build_root.mkdir(parents=True, exist_ok=True)

        wasm_path = _build_shipped_wasm(repo_root, build_root, env, offline=args.offline)
        wasm_bytes = wasm_path.read_bytes()
        _assert_zero_wasm_imports(wasm_bytes)
        wasm_sha256 = hashlib.sha256(wasm_bytes).hexdigest()

        report: dict[str, Any] = {
            "status": "ok",
            "runtime": runtime,
            "wasm_bytes": len(wasm_bytes),
            "wasm_imports": 0,
            "wasm_sha256": wasm_sha256,
        }

        if args.bench:
            bench_cmd = ["cargo", "run", "--locked", "--release", "-p", "owo-engine-sim", "--bin", "phys06_soak"]
            if args.offline:
                bench_cmd.append("--offline")
            bench_cmd.extend(["--", "--bench"])
            native_out = _run(
                bench_cmd,
                cwd=repo_root,
                env=env,
                label="native phys06_soak --bench",
            )
            report["native_stability"] = json.loads(native_out)
            report["wasm_frame_budget"] = _run_wasm_frame_budget(
                wasm_path, runtime, args.bench_frames, repo_root, env
            )

        if args.soak:
            native_records: list[dict[str, Any]] = []
            if args.compare_artifacts is not None:
                native_records = _load_artifacts(args.compare_artifacts)
            else:
                t0 = time.perf_counter()
                soak_cmd = [
                    "cargo",
                    "run",
                    "--locked",
                    "--release",
                    "-p",
                    "owo-engine-sim",
                    "--bin",
                    "phys06_soak",
                ]
                if args.offline:
                    soak_cmd.append("--offline")
                soak_cmd.extend([
                    "--",
                    "--soak",
                    "--rate",
                    str(args.rate),
                    "--ticks",
                    str(args.ticks),
                    "--seed",
                    str(args.seed),
                ])
                native_out = _run(
                    soak_cmd,
                    cwd=repo_root,
                    env=env,
                    label="native phys06_soak --soak",
                )
                rec = json.loads(native_out)
                rec["elapsed_ms"] = round((time.perf_counter() - t0) * 1000.0, 1)
                native_records = [rec]

            ref = native_records[0]
            for rec in native_records:
                if rec.get("status") != "ok":
                    raise RuntimeError(f"native artifact {rec.get('target')} status != ok")
                if rec.get("rate_hz") != args.rate:
                    raise RuntimeError(f"native artifact {rec.get('target')} rate_hz mismatch: {rec.get('rate_hz')} != {args.rate}")
                if rec.get("seed") != args.seed:
                    raise RuntimeError(f"native artifact {rec.get('target')} seed mismatch: {rec.get('seed')} != {args.seed}")
                if rec.get("ticks_executed") != args.ticks:
                    raise RuntimeError(f"native artifact {rec.get('target')} ticks mismatch: {rec.get('ticks_executed')} != {args.ticks}")
                if rec.get("saturation_faults") != 0 or rec.get("invariant_violations") != 0:
                    raise RuntimeError(f"native artifact {rec.get('target')} had faults/violations")
                if rec.get("state_hash") != ref["state_hash"] or rec.get("chain_hash") != ref["chain_hash"]:
                    raise RuntimeError(
                        f"native cross-target hash divergence between {ref.get('target')} and {rec.get('target')}"
                    )

            if runtime == "wasmtime":
                wasm_res = _run_wasm_soak_wasmtime(
                    wasm_path,
                    args.rate,
                    args.ticks,
                    args.seed,
                    ref["state_hash"],
                    ref["chain_hash"],
                    repo_root,
                    env,
                )
            else:
                wasm_res = _run_wasm_soak_node(
                    wasm_path, args.rate, args.ticks, args.seed, repo_root, env
                )
                if wasm_res["ticks_executed"] != args.ticks:
                    raise RuntimeError(f"wasm ticks mismatch: {wasm_res['ticks_executed']} != {args.ticks}")
                if wasm_res["saturation_faults"] != 0 or wasm_res["invariant_violations"] != 0:
                    raise RuntimeError("wasm soak had saturation faults or invariant violations")
                if wasm_res["state_hash"] != ref["state_hash"] or wasm_res["chain_hash"] != ref["chain_hash"]:
                    raise RuntimeError(
                        f"native vs wasm32 hash divergence!\n"
                        f"  native state={ref['state_hash']} chain={ref['chain_hash']}\n"
                        f"  wasm32 state={wasm_res['state_hash']} chain={wasm_res['chain_hash']}"
                    )

            report["soak"] = {
                "rate_hz": args.rate,
                "ticks_executed": args.ticks,
                "seed": args.seed,
                "state_hash": ref["state_hash"],
                "chain_hash": ref["chain_hash"],
                "native_targets": [
                    {
                        "target": r.get("target"),
                        "backend": r.get("backend"),
                        "elapsed_ms": r.get("elapsed_ms"),
                        "grounded_wheel_ticks": r.get("grounded_wheel_ticks"),
                    }
                    for r in native_records
                ],
                "wasm32": wasm_res,
                "parity": "bit-exact",
            }

        payload = json.dumps(report, indent=2) + "\n"
        if args.out is not None:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(payload, encoding="utf-8")
        print(payload, end="")
        return 0
    except Exception as exc:
        return _die(str(exc), 1)


if __name__ == "__main__":
    raise SystemExit(main())
