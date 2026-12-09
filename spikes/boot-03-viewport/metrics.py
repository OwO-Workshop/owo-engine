"""Pure measurement, percentile math, CSP audit validation, serialization, and deterministic 60/120 Hz resize-sync simulation for BOOT-03."""

from __future__ import annotations

import csv
import dataclasses
import io
import json
import math
import random
from dataclasses import dataclass
from typing import Any, Mapping, Sequence

FRAME_BUDGET_60HZ_MS = 1000.0 / 60.0
FRAME_BUDGET_120HZ_MS = 1000.0 / 120.0
DROP_TOLERANCE = 1.05


@dataclass(frozen=True)
class FrameStats:
    count: int
    min_ms: float
    mean_ms: float
    p50_ms: float
    p95_ms: float
    p99_ms: float
    max_ms: float
    jitter_ms: float
    dropped_60hz: int
    dropped_120hz: int


@dataclass(frozen=True)
class CspAuditResult:
    strict_wasm_blocked: bool
    strict_eval_blocked: bool
    strict_new_function_blocked: bool
    scoped_wasm_allowed: bool
    scoped_eval_blocked: bool
    scoped_new_function_blocked: bool


@dataclass(frozen=True)
class ResizeSyncEvent:
    step: int
    width: int
    height: int
    backing_scale: float
    sync_latency_ms: float
    stale_frame: bool


@dataclass(frozen=True)
class ResizeSyncTrace:
    path: str
    refresh_hz: int
    seed: int
    events: tuple[ResizeSyncEvent, ...]
    sync_latency: FrameStats
    stale_frames: int


def _validate_samples(samples: Sequence[float]) -> list[float]:
    if not samples:
        raise ValueError("samples must not be empty")
    cleaned: list[float] = []
    for value in samples:
        fval = float(value)
        if not math.isfinite(fval):
            raise ValueError(f"sample must be finite, got {value!r}")
        cleaned.append(fval)
    return cleaned


def percentile(samples: Sequence[float], pct: float) -> float:
    """Linear-interpolated percentile over finite samples (pct in [0, 100])."""
    if not math.isfinite(pct) or pct < 0.0 or pct > 100.0:
        raise ValueError(f"percentile must be in [0, 100], got {pct!r}")
    ordered = sorted(_validate_samples(samples))
    if len(ordered) == 1:
        return ordered[0]
    rank = (pct / 100.0) * (len(ordered) - 1)
    lo = math.floor(rank)
    hi = math.ceil(rank)
    if lo == hi:
        return ordered[lo]
    weight = rank - lo
    return ordered[lo] + (ordered[hi] - ordered[lo]) * weight


def summarize_samples(samples: Sequence[float]) -> FrameStats:
    """Compute summary statistics, consecutive-delta jitter, and 60/120 Hz drop counts."""
    values = _validate_samples(samples)
    count = len(values)
    mean_ms = sum(values) / count
    jitter_ms = (
        sum(abs(b - a) for a, b in zip(values, values[1:])) / (count - 1)
        if count > 1
        else 0.0
    )
    budget_60 = FRAME_BUDGET_60HZ_MS * DROP_TOLERANCE
    budget_120 = FRAME_BUDGET_120HZ_MS * DROP_TOLERANCE
    return FrameStats(
        count=count,
        min_ms=min(values),
        mean_ms=mean_ms,
        p50_ms=percentile(values, 50.0),
        p95_ms=percentile(values, 95.0),
        p99_ms=percentile(values, 99.0),
        max_ms=max(values),
        jitter_ms=jitter_ms,
        dropped_60hz=sum(1 for v in values if v > budget_60),
        dropped_120hz=sum(1 for v in values if v > budget_120),
    )


def validate_csp_audit(result: CspAuditResult) -> list[str]:
    """Return a list of CSP boundary violations (empty list means fail-closed pass)."""
    errors: list[str] = []
    if not result.strict_wasm_blocked:
        errors.append("strict OWO_UI_STRICT_CSP failed to block WebAssembly instantiation")
    if not result.strict_eval_blocked:
        errors.append("strict OWO_UI_STRICT_CSP failed to block JS eval()")
    if not result.strict_new_function_blocked:
        errors.append("strict OWO_UI_STRICT_CSP failed to block new Function()")
    if not result.scoped_wasm_allowed:
        errors.append("scoped Path A 'wasm-unsafe-eval' CSP failed to allow WebAssembly")
    if not result.scoped_eval_blocked:
        errors.append("CSP bypass: scoped Path A 'wasm-unsafe-eval' allowed JS eval()")
    if not result.scoped_new_function_blocked:
        errors.append("CSP bypass: scoped Path A 'wasm-unsafe-eval' allowed new Function()")
    return errors


def _to_plain(obj: Any) -> Any:
    if dataclasses.is_dataclass(obj):
        return {k: _to_plain(v) for k, v in dataclasses.asdict(obj).items()}
    if isinstance(obj, Mapping):
        return {str(k): _to_plain(v) for k, v in obj.items()}
    if isinstance(obj, (list, tuple)):
        return [_to_plain(item) for item in obj]
    return obj


def format_benchmark_csv(rows: Sequence[Mapping[str, Any]]) -> str:
    """Serialize benchmark summary rows to deterministic CSV."""
    fieldnames = [
        "path",
        "metric",
        "count",
        "min_ms",
        "mean_ms",
        "p50_ms",
        "p95_ms",
        "p99_ms",
        "max_ms",
        "jitter_ms",
        "dropped_60hz",
        "dropped_120hz",
    ]
    buf = io.StringIO()
    writer = csv.DictWriter(buf, fieldnames=fieldnames, lineterminator="\n")
    writer.writeheader()
    for row in rows:
        stats = row["stats"]
        if isinstance(stats, FrameStats):
            stats_dict = dataclasses.asdict(stats)
        else:
            stats_dict = dict(stats)
        writer.writerow(
            {
                "path": row["path"],
                "metric": row["metric"],
                **{
                    k: (f"{v:.4f}" if isinstance(v, float) else v)
                    for k, v in stats_dict.items()
                },
            }
        )
    return buf.getvalue()


def format_benchmark_json(payload: Mapping[str, Any]) -> str:
    """Serialize benchmark payload to deterministic, pretty-printed JSON."""
    return json.dumps(_to_plain(payload), indent=2, sort_keys=True) + "\n"


def simulate_resize_sync(
    *,
    path: str,
    refresh_hz: int,
    seed: int = 42,
    steps: int = 60,
    measured_p50_ms: float | None = None,
) -> ResizeSyncTrace:
    """Deterministic 60/120 Hz resize-sync trace model centered on measured or baseline p50 timing."""
    if refresh_hz not in (60, 120):
        raise ValueError(f"refresh_hz must be 60 or 120, got {refresh_hz}")
    if steps <= 0:
        raise ValueError(f"steps must be > 0, got {steps}")
    if path not in ("path_a_wkwebview", "path_b_metal_stage"):
        raise ValueError(f"unknown path: {path!r}")

    rng = random.Random(seed)
    budget_ms = 1000.0 / float(refresh_hz)
    # Path A traverses AppKit -> WKWebView IPC -> WebContent layout -> ResizeObserver -> rAF -> compositor.
    # Path B traverses StageRectHub AF_UNIX self-pipe -> NSWindow/CAMetalLayer drawableSize on next vsync.
    spread_ms = 4.5 if path == "path_a_wkwebview" else 0.7
    if measured_p50_ms is not None:
        base_ms = max(0.1, measured_p50_ms - spread_ms / 2.0)
    else:
        base_ms = 11.5 if path == "path_a_wkwebview" else 1.4

    events: list[ResizeSyncEvent] = []
    width = 1280
    height = 720
    scales = (1.0, 2.0, 2.0, 3.0)
    for step in range(steps):
        width = max(320, min(2560, width + rng.choice((-96, -32, 32, 96))))
        height = max(240, min(1440, height + rng.choice((-64, -16, 16, 64))))
        scale = scales[(step // 10) % len(scales)]
        scale_penalty = (2.2 if path == "path_a_wkwebview" else 0.4) if (step % 10 == 0 and step > 0) else 0.0
        latency_ms = max(0.1, base_ms + rng.uniform(0.0, spread_ms) + scale_penalty)
        stale_frame = latency_ms > budget_ms
        events.append(
            ResizeSyncEvent(
                step=step,
                width=width,
                height=height,
                backing_scale=scale,
                sync_latency_ms=round(latency_ms, 4),
                stale_frame=stale_frame,
            )
        )

    latencies = [e.sync_latency_ms for e in events]
    return ResizeSyncTrace(
        path=path,
        refresh_hz=refresh_hz,
        seed=seed,
        events=tuple(events),
        sync_latency=summarize_samples(latencies),
        stale_frames=sum(1 for e in events if e.stale_frame),
    )
