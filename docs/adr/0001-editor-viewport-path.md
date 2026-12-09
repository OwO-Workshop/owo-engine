# ADR-0001: Editor Viewport Architecture — OwO Mux Docked 120 Hz Metal Stage (Path B)

- **Status:** Accepted (Locked before `EDIT-02`)
- **Date:** 2026-12-09
- **Ticket:** `#3` (`BOOT-03` — Gate #2 Spike)
- **Authors:** `constdecimalserrno` (`OwO-Workshop`)
- **Hardware / OS Verified:** Apple M4 (`arm64`), macOS `26.6.2`
- **Reproducible Harness:** `spikes/boot-03-viewport/run_spike.py`
- **Recorded Artifacts:** `spikes/boot-03-viewport/results/benchmark.csv`, `spikes/boot-03-viewport/results/benchmark.json`, `spikes/boot-03-viewport/results/resize_sync_traces.json`

## Context

`owo-engine` renders its editor chrome inside `OwO Mux` via `owo ui engine` (`owo-ui://engine/`), where baseline `OWO_UI_STRICT_CSP` (`policies/security.md:126-130`, `owo-mux/crates/owo-mux-core/src/owo_ui.rs:54`) enforces `script-src 'self'` without `'wasm-unsafe-eval'`. Gate #2 (`context/owo-engine-product-spec.html`) requires an empirical spike comparing two sanctioned viewport paths before `EDIT-02` begins:

- **Path A (Scoped CSP Opt-In):** Run the editor viewport inside `OwO Mux`'s `owo-ui://` `WKWebView` using `navigator.gpu` (WebGPU) and `WebAssembly.instantiateStreaming` under a component-scoped `'wasm-unsafe-eval'` CSP opt-in.
- **Path B (`OwO Mux` Docked 120 Hz Metal Stage):** Dock a native Metal/`wgpu` viewport window via `OwO Mux`'s zero-polling `ctl/watch_stage` (`StageRectHub`) NDJSON stream over `0600` `AF_UNIX` `control.sock`, leaving `owo ui engine` chrome on unmodified `OWO_UI_STRICT_CSP`.

## Empirical Findings (Apple M4, macOS 26.6.2)

### 1. CSP & WebGPU Verification (Path A)

Verified via real `WKWebView` + `WKURLSchemeHandler` serving `owo-ui://engine/`:

| Check | Baseline `OWO_UI_STRICT_CSP` | Scoped Path A (`'wasm-unsafe-eval'`) |
|---|---|---|
| `window.isSecureContext` | `true` (`owo-ui://engine`) | `true` (`owo-ui://engine`) |
| `WebAssembly.instantiateStreaming` | **Blocked** (`CompileError: Refused to create a WebAssembly object because 'unsafe-eval' or 'wasm-unsafe-eval' is not an allowed source of script in the following Content Security Policy directive: "script-src 'self'"`) | **Allowed** (`add(40, 2) === 42`) |
| JS `eval("1 + 1")` | **Blocked** | **Blocked** |
| JS `new Function("return 1 + 1;")` | **Blocked** | **Blocked** |
| `navigator.gpu` + adapter + device | N/A | **Supported** (`render_backend: "webgpu"`) |

Path A is technically viable on macOS 26.6.2 and preserves JS `eval()` / `new Function()` isolation, but requires relaxing `OWO_UI_STRICT_CSP` with `'wasm-unsafe-eval'`.

### 2. Frame Pacing, Resize Sync, and Input Latency (Path A vs. Path B)

Measured by `python3 spikes/boot-03-viewport/run_spike.py --build-dir <build-dir> --out-dir spikes/boot-03-viewport/results --fuzz` (`spikes/boot-03-viewport/results/benchmark.csv`):

| Metric | Path A (`WKWebView` WebGPU) | Path B (Docked Metal Stage) | Delta |
|---|---|---|---|
| **Frame pacing (`frame_time_ms`)** | p50 `17.00 ms`, p95 `18.05 ms`, p99 `19.00 ms`, jitter `1.59 ms` (60 Hz capped; `60/60` dropped @ 120 Hz, `13/60` @ 60 Hz) | **p50 `8.33 ms`, p95 `8.38 ms`, p99 `8.46 ms`, jitter `0.03 ms`** (true 120 Hz; `0/120` dropped @ 60 Hz, `0/120` @ 120 Hz) | **2.0x faster**, 48x lower jitter |
| **Metal GPU pass (`gpu_exec_ms`)** | N/A (behind WebKit compositor) | p50 `2.42 ms`, p95 `2.72 ms`, p99 `3.86 ms` (`0` drops) | Direct Metal submission |
| **Resize sync (`resize_sync_ms`)** | p50 `16.49 ms`, p95 `18.52 ms`, p99 `18.75 ms`, jitter `1.78 ms` | **p50 `8.32 ms`, p95 `9.74 ms`, p99 `10.19 ms`, jitter `1.20 ms`** | **2.0x faster** p50, **1.8x faster** p99 |
| **Input latency (`input_latency_ms`)** | p50 `16.67 ms`, p95 `17.87 ms`, p99 `18.91 ms` | **p50 `8.68 ms`, p95 `9.86 ms`, p99 `14.35 ms`** | **1.9x faster** p50 |
| **CSP opt-in required** | Yes (`'wasm-unsafe-eval'`) | **No** (`OWO_UI_STRICT_CSP` unchanged) | Zero policy relaxation |

### 3. Deterministic 60 / 120 Hz Resize-Sync Traces (Tier 3 Sim)

Centered on measured medians (`seed=42`, `steps=60`, `spikes/boot-03-viewport/results/resize_sync_traces.json`):

| Refresh Rate | Path A Stale Frames (`> budget`) | Path A p95 (`ms`) | Path B Stale Frames (`> budget`) | Path B p95 (`ms`) |
|---|---|---|---|---|
| **60 Hz** (`16.67 ms` budget) | `31 / 60` | `18.61 ms` | **`0 / 60`** | **`8.66 ms`** |
| **120 Hz** (`8.33 ms` budget) | `60 / 60` | `18.61 ms` | **`33 / 60`** (`2 / 60` > 5% tolerance `8.75 ms`) | **`8.66 ms`** |

### 4. Stress Fuzzing (Tier 4 Agent Fuzzing)

Both paths survived rapid randomized window resizes, HiDPI `contentsScale` switches (`1.0` / `2.0` / `3.0`), and visibility/focus-blur cycles during active rendering with zero failures:

- **Path A (`WKWebView`):** `80` resizes, `20` HiDPI scale switches, `16` focus/blur cycles, `17` active WebGPU `rAF` frames rendered during fuzz — `0` deadlocks, `0` surface panics, post-fuzz `eval()` / `new Function()` CSP checks passed (`post_fuzz_csp_ok: true`).
- **Path B (`CAMetalLayer` + `0600` `AF_UNIX` `watch-stage`):** `120` resizes, `120` HiDPI scale switches, `34` focus/blur cycles — `0` deadlocks, `0` surface panics, `0` nil drawables.

## Decision

1. **Lock Path B (`OwO Mux` Docked 120 Hz Metal Stage via `watch-stage` / `StageRectHub`) as the primary editor viewport architecture for `EDIT-02` and all subsequent macOS editor work.**
   - `owo-engine` runs a native `wgpu` Metal stage docked to `OwO Mux`'s Center Stage rect over `0600` `AF_UNIX` `ctl/watch_stage`.
   - `owo ui engine` inspector/hierarchy/timeline chrome remains on unmodified `OWO_UI_STRICT_CSP` (`script-src 'self'`, zero `'wasm-unsafe-eval'` opt-in).
2. **Retain Path A (`WKWebView` WebGPU + scoped `'wasm-unsafe-eval'`) strictly as an empirically verified fallback / standalone web-export preview path.**
   - Shipped games target web (`wasm32` + WebGPU), and Path A's proven `navigator.gpu` + `WebAssembly.instantiateStreaming` support confirms exported web bundles can be previewed in a browser or future scoped webview without architectural surprises.

## Consequences

- **`EDIT-02` unblocked:** Implement the editor viewport directly on native `wgpu` (Metal backend) + `OwO Mux` `ctl/watch_stage` NDJSON subscriber (`0600` `AF_UNIX`), with HiDPI `backing_scale` and `visible`/`mux_frontmost` handling matching `StageRectHub`.
- **No `owo-control` / `owo-mux` CSP exception needed for editor launch:** `OWO_UI_STRICT_CSP` remains untouched across the OwO ecosystem.
- **Re-verification trigger:** If future macOS/WebKit releases enable 120 Hz `WKWebView` `rAF` and sub-frame resize synchronization, re-run `python3 spikes/boot-03-viewport/run_spike.py --build-dir <build-dir> --out-dir spikes/boot-03-viewport/results --fuzz` and compare against `spikes/boot-03-viewport/results/benchmark.csv`.

## Sign-Off

- **Locked by:** `BOOT-03` Gate #2 empirical spike (`2026-12-09`)
- **Unblocks:** `EDIT-02`
