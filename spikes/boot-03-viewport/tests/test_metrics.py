"""Tier 1 unit tests for BOOT-03 viewport benchmark metrics, CSV/JSON output, CSP checks, and 60/120 Hz resize-sync sim."""

from __future__ import annotations

import csv
import io
import json
import math
import sys
import unittest
from pathlib import Path

SPIKE_DIR = Path(__file__).resolve().parents[1]
if str(SPIKE_DIR) not in sys.path:
    sys.path.insert(0, str(SPIKE_DIR))

from metrics import (  # noqa: E402
    CspAuditResult,
    FrameStats,
    ResizeSyncTrace,
    format_benchmark_csv,
    format_benchmark_json,
    percentile,
    simulate_resize_sync,
    summarize_samples,
    validate_csp_audit,
)


class PercentileAndSummaryTests(unittest.TestCase):
    def test_percentile_nearest_rank_and_interpolation(self) -> None:
        samples = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]
        self.assertAlmostEqual(percentile(samples, 50.0), 5.5, places=6)
        self.assertAlmostEqual(percentile(samples, 95.0), 9.55, places=6)
        self.assertAlmostEqual(percentile(samples, 99.0), 9.91, places=6)
        self.assertAlmostEqual(percentile(samples, 0.0), 1.0, places=6)
        self.assertAlmostEqual(percentile(samples, 100.0), 10.0, places=6)

    def test_percentile_rejects_empty_or_non_finite(self) -> None:
        with self.assertRaises(ValueError):
            percentile([], 50.0)
        with self.assertRaises(ValueError):
            percentile([1.0, math.nan], 50.0)
        with self.assertRaises(ValueError):
            percentile([1.0, 2.0], -1.0)
        with self.assertRaises(ValueError):
            percentile([1.0, 2.0], 101.0)

    def test_summarize_samples_computes_drops_and_jitter(self) -> None:
        # 60 Hz budget = 16.6667 ms, 120 Hz budget = 8.3333 ms
        samples = [8.0, 8.2, 8.1, 18.0, 8.3, 9.5]
        stats = summarize_samples(samples)
        self.assertIsInstance(stats, FrameStats)
        self.assertEqual(stats.count, 6)
        self.assertAlmostEqual(stats.min_ms, 8.0, places=4)
        self.assertAlmostEqual(stats.max_ms, 18.0, places=4)
        self.assertEqual(stats.dropped_60hz, 1)  # 18.0 > 16.67 * 1.05 (17.5 ms)
        self.assertEqual(stats.dropped_120hz, 2)  # 18.0 and 9.5 > 8.33 * 1.05 (8.75 ms)
        self.assertGreater(stats.jitter_ms, 0.0)


class SerializationTests(unittest.TestCase):
    def test_csv_and_json_outputs_are_valid_and_deterministic(self) -> None:
        rows = [
            {
                "path": "path_a_wkwebview",
                "metric": "frame_time_ms",
                "stats": summarize_samples([16.5, 16.7, 16.8, 17.1]),
            },
            {
                "path": "path_b_metal_stage",
                "metric": "frame_time_ms",
                "stats": summarize_samples([8.2, 8.3, 8.4, 8.5]),
            },
        ]
        csv_text = format_benchmark_csv(rows)
        parsed = list(csv.DictReader(io.StringIO(csv_text)))
        self.assertEqual(len(parsed), 2)
        self.assertEqual(parsed[0]["path"], "path_a_wkwebview")
        self.assertEqual(parsed[1]["path"], "path_b_metal_stage")
        self.assertIn("p95_ms", parsed[0])
        self.assertIn("p99_ms", parsed[0])

        json_text = format_benchmark_json({"benchmark": "boot-03", "rows": rows})
        payload = json.loads(json_text)
        self.assertEqual(payload["benchmark"], "boot-03")
        self.assertEqual(len(payload["rows"]), 2)
        self.assertAlmostEqual(payload["rows"][1]["stats"]["p50_ms"], 8.35, places=4)


class CspAuditTests(unittest.TestCase):
    def test_csp_audit_passes_only_when_strict_blocks_wasm_and_eval_always_blocked(self) -> None:
        good = CspAuditResult(
            strict_wasm_blocked=True,
            strict_eval_blocked=True,
            strict_new_function_blocked=True,
            scoped_wasm_allowed=True,
            scoped_eval_blocked=True,
            scoped_new_function_blocked=True,
        )
        self.assertEqual(validate_csp_audit(good), [])

        bypass = CspAuditResult(
            strict_wasm_blocked=True,
            strict_eval_blocked=True,
            strict_new_function_blocked=False,
            scoped_wasm_allowed=True,
            scoped_eval_blocked=False,
            scoped_new_function_blocked=True,
        )
        errors = validate_csp_audit(bypass)
        self.assertTrue(any("eval" in e for e in errors))
        self.assertTrue(any("new Function" in e for e in errors))


class ResizeSyncSimTests(unittest.TestCase):
    def test_deterministic_60_and_120_hz_traces(self) -> None:
        trace_a = simulate_resize_sync(path="path_a_wkwebview", refresh_hz=120, seed=42, steps=40)
        trace_b = simulate_resize_sync(path="path_b_metal_stage", refresh_hz=120, seed=42, steps=40)
        trace_b_repeat = simulate_resize_sync(
            path="path_b_metal_stage", refresh_hz=120, seed=42, steps=40
        )

        self.assertIsInstance(trace_a, ResizeSyncTrace)
        self.assertEqual(trace_b, trace_b_repeat)
        self.assertEqual(trace_a.refresh_hz, 120)
        self.assertEqual(len(trace_a.events), 40)
        self.assertEqual(trace_b.stale_frames, 0)
        self.assertLess(trace_b.sync_latency.p95_ms, trace_a.sync_latency.p95_ms)

        # Centered on measured p50: simulated median stays within 0.5 ms of measured p50.
        centered = simulate_resize_sync(
            path="path_b_metal_stage", refresh_hz=120, seed=42, steps=60, measured_p50_ms=8.69
        )
        self.assertAlmostEqual(centered.sync_latency.p50_ms, 8.69, delta=0.5)


if __name__ == "__main__":
    unittest.main()
