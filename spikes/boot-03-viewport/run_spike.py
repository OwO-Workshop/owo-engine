#!/usr/bin/env python3
"""BOOT-03 Gate #2 Spike Runner: compiles and executes Path A (WKWebView WebGPU + CSP)
and Path B (OwO Mux Docked 120 Hz Metal Stage), runs 60/120 Hz resize-sync simulations,
and writes deterministic CSV/JSON benchmark outputs.
"""

from __future__ import annotations

import argparse
import json
import platform
import subprocess
import sys
from pathlib import Path
from typing import Any

SPIKE_DIR = Path(__file__).resolve().parent
if str(SPIKE_DIR) not in sys.path:
    sys.path.insert(0, str(SPIKE_DIR))

from metrics import (  # noqa: E402
    CspAuditResult,
    format_benchmark_csv,
    format_benchmark_json,
    simulate_resize_sync,
    summarize_samples,
    validate_csp_audit,
)


def _run_cmd(cmd: list[str], *, timeout: int = 60) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed (exit {proc.returncode}): {' '.join(cmd)}\n"
            f"stderr: {proc.stderr.strip()}"
        )
    return proc


def compile_macos_spikes(build_dir: Path) -> tuple[Path, Path]:
    build_dir.mkdir(parents=True, exist_ok=True)
    path_a_src = SPIKE_DIR / "macos" / "path_a_wkwebview.swift"
    path_b_src = SPIKE_DIR / "macos" / "path_b_metal_stage.swift"
    path_a_bin = build_dir / "path_a_wkwebview"
    path_b_bin = build_dir / "path_b_metal_stage"

    _run_cmd(
        [
            "swiftc",
            "-O",
            "-framework",
            "Cocoa",
            "-framework",
            "WebKit",
            "-framework",
            "QuartzCore",
            str(path_a_src),
            "-o",
            str(path_a_bin),
        ]
    )
    _run_cmd(
        [
            "swiftc",
            "-O",
            "-framework",
            "Cocoa",
            "-framework",
            "Metal",
            "-framework",
            "QuartzCore",
            str(path_b_src),
            "-o",
            str(path_b_bin),
        ]
    )
    return path_a_bin, path_b_bin


def run_macos_spikes(
    build_dir: Path,
    *,
    fuzz: bool,
) -> tuple[dict[str, Any], dict[str, Any]]:
    path_a_bin, path_b_bin = compile_macos_spikes(build_dir)
    sock_path = build_dir / "stage.sock"
    if len(str(sock_path).encode("utf-8")) > 100:
        raise ValueError(
            f"--build-dir socket path exceeds AF_UNIX 100-byte limit ({len(str(sock_path))} bytes)"
        )

    cmd_a = [str(path_a_bin)] + (["--fuzz"] if fuzz else [])
    cmd_b = [str(path_b_bin), "--socket-path", str(sock_path)] + (["--fuzz"] if fuzz else [])

    raw_a = json.loads(_run_cmd(cmd_a, timeout=45).stdout)
    raw_b = json.loads(_run_cmd(cmd_b, timeout=45).stdout)
    return raw_a, raw_b


def verify_results(raw_a: dict[str, Any], raw_b: dict[str, Any], *, fuzz: bool) -> list[str]:
    strict = raw_a["strict_probe"]
    scoped = raw_a["scoped_probe"]
    csp = CspAuditResult(
        strict_wasm_blocked=not bool(strict["wasm_allowed"]),
        strict_eval_blocked=bool(strict["eval_blocked"]),
        strict_new_function_blocked=bool(strict["new_function_blocked"]),
        scoped_wasm_allowed=bool(scoped["wasm_allowed"]),
        scoped_eval_blocked=bool(scoped["eval_blocked"]),
        scoped_new_function_blocked=bool(scoped["new_function_blocked"]),
    )
    errors = validate_csp_audit(csp)
    if scoped.get("wasm_sum") != 42:
        errors.append(f"Path A WASM add(40, 2) returned {scoped.get('wasm_sum')!r}, expected 42")
    if raw_b.get("socket_mode") != "0600":
        errors.append(f"Path B watch-stage socket mode was {raw_b.get('socket_mode')!r}, expected 0600")
    expected_snaps = 144 if fuzz else 24
    if raw_b.get("snapshots_received") != expected_snaps:
        errors.append(
            f"Path B received {raw_b.get('snapshots_received')!r} snapshots, expected {expected_snaps}"
        )
    if raw_b.get("gpu_errors", 0) != 0:
        errors.append(f"Path B reported {raw_b.get('gpu_errors')} GPU errors")
    if fuzz:
        fa = raw_a["fuzz"]
        fb = raw_b["fuzz"]
        if (
            fa["deadlocks"] != 0
            or fa["surface_panics"] != 0
            or not fa["post_fuzz_csp_ok"]
            or fa.get("frames_rendered_during_fuzz", 0) <= 0
        ):
            errors.append(f"Path A fuzz failed: {fa}")
        if fb["deadlocks"] != 0 or fb["surface_panics"] != 0 or fb["nil_drawables"] != 0:
            errors.append(f"Path B fuzz failed: {fb}")
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run BOOT-03 Gate #2 viewport spike.")
    parser.add_argument(
        "--build-dir",
        type=Path,
        required=True,
        help="Directory for compiled Swift binaries and temporary 0600 AF_UNIX socket.",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        required=True,
        help="Directory to write benchmark.csv, benchmark.json, and resize_sync_traces.json.",
    )
    parser.add_argument(
        "--fuzz",
        action="store_true",
        help="Enable Tier 4 rapid resize, HiDPI scale switch, and focus/blur stress fuzzing.",
    )
    args = parser.parse_args(argv)

    if platform.system() != "Darwin" or platform.machine() != "arm64":
        print(
            f"error: BOOT-03 native spike requires Apple Silicon macOS (got {platform.system()} {platform.machine()})",
            file=sys.stderr,
        )
        return 2

    raw_a, raw_b = run_macos_spikes(args.build_dir, fuzz=args.fuzz)
    errors = verify_results(raw_a, raw_b, fuzz=args.fuzz)
    if errors:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1

    rows = [
        {
            "path": "path_a_wkwebview",
            "metric": "frame_time_ms",
            "stats": summarize_samples(raw_a["scoped_probe"]["frame_deltas_ms"]),
        },
        {
            "path": "path_a_wkwebview",
            "metric": "resize_sync_ms",
            "stats": summarize_samples(raw_a["resize_latencies_ms"]),
        },
        {
            "path": "path_a_wkwebview",
            "metric": "input_latency_ms",
            "stats": summarize_samples(raw_a["input_latencies_ms"]),
        },
        {
            "path": "path_b_metal_stage",
            "metric": "frame_time_ms",
            "stats": summarize_samples(raw_b["frame_deltas_ms"]),
        },
        {
            "path": "path_b_metal_stage",
            "metric": "gpu_exec_ms",
            "stats": summarize_samples(raw_b["gpu_exec_ms"]),
        },
        {
            "path": "path_b_metal_stage",
            "metric": "resize_sync_ms",
            "stats": summarize_samples(raw_b["resize_latencies_ms"]),
        },
        {
            "path": "path_b_metal_stage",
            "metric": "input_latency_ms",
            "stats": summarize_samples(raw_b["input_latencies_ms"]),
        },
    ]

    # Deterministic 60 Hz & 120 Hz resize-sync simulation centered on measured medians.
    a_resize_p50 = rows[1]["stats"].p50_ms
    b_resize_p50 = rows[5]["stats"].p50_ms

    def _compact_trace(path: str, refresh_hz: int, measured_p50_ms: float) -> dict[str, Any]:
        trace = simulate_resize_sync(
            path=path,
            refresh_hz=refresh_hz,
            seed=42,
            steps=60,
            measured_p50_ms=measured_p50_ms,
        )
        return {
            "path": trace.path,
            "refresh_hz": trace.refresh_hz,
            "seed": trace.seed,
            "steps": len(trace.events),
            "measured_p50_ms": round(measured_p50_ms, 4),
            "stale_frames": trace.stale_frames,
            "sync_latency": trace.sync_latency,
        }

    traces = {
        "60hz": {
            "path_a_wkwebview": _compact_trace("path_a_wkwebview", 60, a_resize_p50),
            "path_b_metal_stage": _compact_trace("path_b_metal_stage", 60, b_resize_p50),
        },
        "120hz": {
            "path_a_wkwebview": _compact_trace("path_a_wkwebview", 120, a_resize_p50),
            "path_b_metal_stage": _compact_trace("path_b_metal_stage", 120, b_resize_p50),
        },
    }

    summary_payload = {
        "environment": {
            "os": f"macOS {platform.mac_ver()[0]}",
            "arch": platform.machine(),
            "gpu": raw_b["gpu_name"],
        },
        "path_a": {
            "origin": raw_a["scoped_probe"]["origin"],
            "is_secure_context": raw_a["scoped_probe"]["is_secure_context"],
            "csp_strict_header": raw_a["csp_strict_header"],
            "csp_scoped_header": raw_a["csp_scoped_header"],
            "strict_wasm_blocked": not raw_a["strict_probe"]["wasm_allowed"],
            "strict_wasm_error": raw_a["strict_probe"]["wasm_error"].strip()
            if raw_a["strict_probe"].get("wasm_error")
            else None,
            "strict_eval_blocked": raw_a["strict_probe"]["eval_blocked"],
            "strict_new_function_blocked": raw_a["strict_probe"]["new_function_blocked"],
            "scoped_wasm_allowed": raw_a["scoped_probe"]["wasm_allowed"],
            "scoped_wasm_sum": raw_a["scoped_probe"]["wasm_sum"],
            "scoped_eval_blocked": raw_a["scoped_probe"]["eval_blocked"],
            "scoped_new_function_blocked": raw_a["scoped_probe"]["new_function_blocked"],
            "webgpu_supported": raw_a["scoped_probe"]["webgpu_supported"],
            "webgpu_adapter": raw_a["scoped_probe"]["webgpu_adapter"],
            "webgpu_device": raw_a["scoped_probe"]["webgpu_device"],
            "render_backend": raw_a["scoped_probe"]["render_backend"],
            "fuzz": raw_a["fuzz"],
        },
        "path_b": {
            "gpu_name": raw_b["gpu_name"],
            "socket_mode": raw_b["socket_mode"],
            "csp_opt_in_required": raw_b["csp_opt_in_required"],
            "target_refresh_hz": raw_b["target_refresh_hz"],
            "snapshots_received": raw_b["snapshots_received"],
            "fuzz": raw_b["fuzz"],
        },
        "metrics": rows,
    }

    args.out_dir.mkdir(parents=True, exist_ok=True)
    (args.out_dir / "benchmark.csv").write_text(format_benchmark_csv(rows), encoding="utf-8")
    (args.out_dir / "benchmark.json").write_text(
        format_benchmark_json(summary_payload), encoding="utf-8"
    )
    (args.out_dir / "resize_sync_traces.json").write_text(
        format_benchmark_json(traces), encoding="utf-8"
    )

    print(
        f"PASS: BOOT-03 spike complete ({summary_payload['environment']['os']} "
        f"{summary_payload['environment']['arch']}, {summary_payload['environment']['gpu']})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
